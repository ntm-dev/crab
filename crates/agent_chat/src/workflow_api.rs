//! A small public face of the workflow runner for other crates (the diagram view): start a
//! workflow that is already loaded, follow its run, open the chat of one of its tasks, and find
//! the latest run of a diagram again. Everything is carried out by [`crate::workflow_run`]; this
//! only checks what a caller may ask for and wraps the run in a [`RunHandle`].

use crate::{
    AgentChatSettings,
    agent_panel::{agent_chat_enabled, chat_view_for, create_session, open_chat, store_for},
    turn_history,
    workflow_run::{
        Driver, StatusSource, agent_id, agent_named, live_driver, runs_directory, show,
        start_new_run,
    },
};
use gpui::{
    App, AppContext as _, Context, Entity, SharedString, Subscription, Task, TaskExt as _, Window,
};
use i18n::t;
use orchestrator::{Diagram, Run, TaskResult, Workflow, diagram::run_source};
use settings::Settings as _;
use std::{
    path::{Path, PathBuf},
    time::SystemTime,
};
use workspace::Workspace;

/// A run started by agent chat, or one saved by it earlier. Cheap to clone.
#[derive(Clone)]
pub struct RunHandle(StatusSource, Option<PathBuf>);

impl RunHandle {
    /// A run that is not being carried out, such as one read back from disk. It never changes.
    pub fn from_saved(run: Run) -> Self {
        Self(StatusSource::Saved(Box::new(run)), None)
    }

    /// Like [`Self::from_saved`], for the run saved at `path`.
    pub fn from_saved_at(run: Run, path: PathBuf) -> Self {
        Self(StatusSource::Saved(Box::new(run)), Some(path))
    }

    fn live(driver: Entity<Driver>, cx: &App) -> Self {
        let path = driver.read(cx).run_path().to_path_buf();
        Self(StatusSource::Live(driver), Some(path))
    }

    /// The run as it stands now.
    pub fn run<'a>(&'a self, cx: &'a App) -> &'a Run {
        self.0.run(cx)
    }

    /// Where the run is saved, when that is known.
    pub fn path(&self) -> Option<&Path> {
        self.1.as_deref()
    }

    /// Whether the run is being carried out in this session (and so may still change).
    pub fn is_live(&self) -> bool {
        matches!(self.0, StatusSource::Live(_))
    }

    /// Sets what the user wrote about the run and saves it: in the run being carried out, or in
    /// this copy of a saved run and its file.
    pub fn set_note(&mut self, note: Option<String>, cx: &mut App) {
        match &mut self.0 {
            StatusSource::Live(driver) => driver.update(cx, |driver, cx| driver.set_note(note, cx)),
            StatusSource::Saved(run) => {
                run.note = note;
                if let Some(path) = &self.1 {
                    util::ResultExt::log_err(run.save(path));
                }
            }
        }
    }

    /// Sends `text` to the chats of the running tasks `ids`, each reading it in one more turn
    /// after the one it is in. Returns the ids it was not left for, each with why: a task that
    /// ended or never started refuses, and so does any task of a run that is not being carried
    /// out.
    pub fn message_tasks(
        &self,
        ids: &[String],
        text: &str,
        cx: &mut App,
    ) -> Vec<(String, String)> {
        let StatusSource::Live(driver) = &self.0 else {
            return ids
                .iter()
                .map(|id| (id.clone(), "the run is not going on".to_string()))
                .collect();
        };
        driver
            .update(cx, |driver, cx| driver.message_tasks(ids, text, cx))
            .into_iter()
            .filter_map(|(id, outcome)| outcome.err().map(|error| (id, error)))
            .collect()
    }

    /// Stops a run being carried out (see [`orchestrator::Run::stop`]). A saved run is left as
    /// it is.
    pub fn stop(&self, cx: &mut App) {
        if let StatusSource::Live(driver) = &self.0 {
            driver.update(cx, |driver, cx| driver.stop(cx));
        }
    }

    /// Re-renders `view` whenever the run changes. A saved run never changes, so its
    /// subscription does nothing.
    pub fn observe<V: 'static>(&self, cx: &mut Context<V>) -> Subscription {
        self.0
            .observe(cx)
            .unwrap_or_else(|| Subscription::new(|| {}))
    }
}

/// One run of a diagram, for its run history.
#[derive(Clone)]
pub struct PastRun {
    pub handle: RunHandle,
    /// When it was started (for a run saved before that was recorded: last saved).
    pub started: SystemTime,
}

/// Every run of diagram `diagram_id`, newest first: the one being carried out, if any, then
/// those saved on disk. The files are read in the background.
pub fn runs_of_diagram(diagram_id: &str, cx: &App) -> Task<Vec<PastRun>> {
    runs_of_diagram_in(runs_directory(), diagram_id, cx)
}

fn runs_of_diagram_in(directory: PathBuf, diagram_id: &str, cx: &App) -> Task<Vec<PastRun>> {
    let source = run_source(diagram_id);
    let live = live_driver(cx, |run| run.source.as_deref() == Some(source.as_str())).map(
        |driver| {
            let handle = RunHandle::live(driver, cx);
            let started = started_at(handle.run(cx)).unwrap_or_else(SystemTime::now);
            PastRun { handle, started }
        },
    );
    cx.background_executor().spawn(async move {
        let live_path = live
            .as_ref()
            .and_then(|live| live.handle.path().map(Path::to_path_buf));
        let saved = Run::all_from(&directory, &source)
            .into_iter()
            .filter(|saved| Some(&saved.path) != live_path.as_ref())
            .map(|saved| PastRun {
                started: saved.started(),
                handle: RunHandle::from_saved_at(saved.run, saved.path),
            });
        let mut runs: Vec<PastRun> = live.into_iter().chain(saved).collect();
        // The live run first, then by when each was started.
        runs.sort_by_key(|past| (!past.handle.is_live(), std::cmp::Reverse(past.started)));
        runs
    })
}

/// When a diagram's runs last started: any run, the last one that failed and the last one that
/// carried out every task. For sorting the list of diagrams.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DiagramRuns {
    pub last_run: Option<SystemTime>,
    pub last_failed: Option<SystemTime>,
    pub last_succeeded: Option<SystemTime>,
}

/// [`DiagramRuns`] of every diagram that has run, by diagram id. The runs are read in the
/// background.
pub fn runs_of_diagrams(cx: &App) -> Task<collections::HashMap<String, DiagramRuns>> {
    let directory = runs_directory();
    cx.background_executor()
        .spawn(async move { diagram_runs_in(&directory) })
}

fn diagram_runs_in(directory: &Path) -> collections::HashMap<String, DiagramRuns> {
    let mut diagrams = collections::HashMap::<String, DiagramRuns>::default();
    for saved in Run::saved_runs(directory) {
        let Some(id) = saved
            .run
            .source
            .as_deref()
            .and_then(|source| source.strip_prefix("diagram:"))
        else {
            continue;
        };
        let started = saved.started();
        let latest = |time: &mut Option<SystemTime>| {
            *time = Some(time.map_or(started, |time| time.max(started)));
        };
        let runs = diagrams.entry(id.to_string()).or_default();
        latest(&mut runs.last_run);
        let states = || saved.run.states.values();
        if states().any(|state| state.status == orchestrator::Status::Failed) {
            latest(&mut runs.last_failed);
        } else if states().all(|state| state.status == orchestrator::Status::Done) {
            latest(&mut runs.last_succeeded);
        }
    }
    diagrams
}

fn started_at(run: &Run) -> Option<SystemTime> {
    run.started_at
        .map(|seconds| std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds))
}

/// Starts `workflow`: one chat per task, each in its own worktree, in dependency order. Refused,
/// with a toast saying why and before any chat is made, when agent chat is turned off, when the
/// workflow is not valid (no tasks, an empty prompt, a dependency loop, …) or when a task names
/// an agent that is not available.
pub fn run_loaded_workflow(
    workspace: &mut Workspace,
    workflow: Workflow,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Option<RunHandle> {
    start(workspace, workflow, None, None, window, cx)
}

/// Like [`run_loaded_workflow`], for `workflow`, the workflow of `diagram`. The run records the
/// diagram as its source, so [`run_for_diagram`] finds it again, after a restart too, and keeps
/// a copy of it, so the run history draws the run on the diagram as it was.
pub fn run_diagram(
    workspace: &mut Workspace,
    diagram: &Diagram,
    workflow: Workflow,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Option<RunHandle> {
    start(
        workspace,
        workflow,
        Some(run_source(&diagram.id)),
        Some(diagram.clone()),
        window,
        cx,
    )
}

fn start(
    workspace: &mut Workspace,
    workflow: Workflow,
    source: Option<String>,
    diagram: Option<Diagram>,
    _window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Option<RunHandle> {
    if !agent_chat_enabled(cx) {
        show(
            workspace,
            t!("Turn on Agent Chat to run a workflow.").to_string(),
            cx,
        );
        return None;
    }
    let mut run = match Run::new(workflow) {
        Ok(run) => run,
        Err(error) => {
            show(
                workspace,
                t!(
                    "Couldn't start the workflow: {error}",
                    error = format!("{error:#}")
                )
                .to_string(),
                cx,
            );
            return None;
        }
    };
    run.source = source;
    run.diagram = diagram;
    let driver = start_new_run(workspace, run, cx)?;
    Some(RunHandle::live(driver, cx))
}

/// Opens the chat of task `task_id` of the run. Returns whether there is one to open: the task
/// has started at least once and agent chat is on.
pub fn open_task_chat(
    workspace: &mut Workspace,
    handle: &RunHandle,
    task_id: &str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> bool {
    if !agent_chat_enabled(cx) {
        return false;
    }
    let Some(chat) = handle
        .run(cx)
        .states
        .get(task_id)
        .and_then(|state| state.chat.clone())
    else {
        return false;
    };
    let store = store_for(workspace, cx);
    let opening = store.update(cx, |store, cx| store.open_session(&chat, cx));
    cx.spawn_in(window, async move |workspace, cx| {
        let session = opening.await?;
        workspace.update_in(cx, |workspace, window, cx| {
            open_chat(workspace, session, window, cx)
        })?;
        anyhow::Ok(())
    })
    .detach_and_log_err(cx);
    true
}

/// Opens a terminal in the folder task `task_id` works in (its worktree), to follow what it does
/// or step in. Returns whether the task has a chat to take the folder from: it has started at
/// least once and agent chat is on.
pub fn open_task_terminal(
    workspace: &mut Workspace,
    handle: &RunHandle,
    task_id: &str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> bool {
    if !agent_chat_enabled(cx) {
        return false;
    }
    let Some(chat) = handle
        .run(cx)
        .states
        .get(task_id)
        .and_then(|state| state.chat.clone())
    else {
        return false;
    };
    let store = store_for(workspace, cx);
    let opening = store.update(cx, |store, cx| store.open_session(&chat, cx));
    cx.spawn_in(window, async move |workspace, cx| {
        let session = opening.await?;
        let working_directory = session.read_with(cx, |session, _| session.metadata().cwd.clone());
        workspace.update_in(cx, |_, window, cx| {
            window.dispatch_action(
                gpui::Action::boxed_clone(&workspace::OpenTerminal {
                    working_directory,
                    local: false,
                }),
                cx,
            )
        })?;
        anyhow::Ok(())
    })
    .detach_and_log_err(cx);
    true
}

/// A file a finished task changed, with the lines it added and removed; `None` counts for a
/// binary file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangedFile {
    pub path: String,
    pub added: Option<u32>,
    pub removed: Option<u32>,
}

/// The files a finished task changed: its result against the commit it started from. None for a
/// result saved before the task's start was recorded.
pub fn task_changed_files(result: &TaskResult, cx: &App) -> Task<anyhow::Result<Vec<ChangedFile>>> {
    let (Some(base), Some(repository)) = (result.base.clone(), result.repository.clone()) else {
        return Task::ready(Ok(Vec::new()));
    };
    let commit = result.commit.clone();
    cx.background_spawn(async move {
        let changes = turn_history::diff_trees(&repository, &base, &commit).await?;
        Ok(changes
            .into_iter()
            .map(|change| ChangedFile {
                path: change.path,
                added: change.added,
                removed: change.removed,
            })
            .collect())
    })
}

/// Opens, in a tab of the workspace, what a finished task changed in file `path`: the file as
/// the task found it beside the file as it left it. The two sides are written to a temporary
/// folder first, since the task's worktree may be gone.
pub fn open_task_file_diff(
    workspace: &mut Workspace,
    result: &TaskResult,
    path: &str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let (Some(base), Some(repository)) = (result.base.clone(), result.repository.clone()) else {
        return;
    };
    let (commit, path) = (result.commit.clone(), path.to_string());
    let folder = paths::temp_dir().join("workflow-diffs").join(&commit);
    let writing = cx.background_spawn(async move {
        let (before, after) =
            turn_history::file_before_after(&repository, &base, &commit, &path).await?;
        let write = |side: &str, text: &str| -> anyhow::Result<PathBuf> {
            let file = folder.join(side).join(&path);
            if let Some(parent) = file.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&file, text)?;
            Ok(file)
        };
        anyhow::Ok((
            write("before", before.as_deref().unwrap_or_default())?,
            write("after", &after)?,
        ))
    });
    let weak = workspace.weak_handle();
    cx.spawn_in(window, async move |_, cx| {
        let (before, after) = writing.await?;
        cx.update(|window, cx| {
            git_ui_core::file_diff_view::FileDiffView::open(before, after, None, weak, window, cx)
        })?
        .await?;
        anyhow::Ok(())
    })
    .detach_and_log_err(cx);
}

/// Opens a new chat with `agent` (an id as [`workflow_agent_ids`] spells it; `None` for the first
/// enabled agent) and puts `prompt` in its composer, verbatim and not sent: the user reads it and
/// sends it. Returns whether the chat was opened. Refused, with a toast saying why, when agent
/// chat is turned off or `agent` names no agent, like a workflow task naming one; a chat in a
/// remote project is refused by the chat itself.
pub fn open_chat_with_prompt(
    workspace: &mut Workspace,
    agent: Option<&str>,
    prompt: String,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> bool {
    if !agent_chat_enabled(cx) {
        show(
            workspace,
            t!("Turn on Agent Chat to open a chat.").to_string(),
            cx,
        );
        return false;
    }
    let kind = match agent {
        Some(name) => agent_named(name),
        None => AgentChatSettings::get_global(cx).agents().first().copied(),
    };
    let Some(kind) = kind else {
        show(
            workspace,
            t!(
                "The agent '{agent}' is not available.",
                agent = agent.unwrap_or_default().to_string()
            )
            .to_string(),
            cx,
        );
        return false;
    };
    let Some(session) = create_session(workspace, kind, cx) else {
        return false;
    };
    open_chat(workspace, session.clone(), window, cx);
    let Some(view) = chat_view_for(workspace, &session, cx) else {
        return false;
    };
    view.update(cx, |view, cx| view.set_draft(prompt, window, cx));
    true
}

/// The latest run of diagram `diagram_id`: the one being carried out, or else the latest saved.
pub fn run_for_diagram(diagram_id: &str, cx: &App) -> Option<RunHandle> {
    run_for_diagram_in(&runs_directory(), diagram_id, cx)
}

fn run_for_diagram_in(directory: &Path, diagram_id: &str, cx: &App) -> Option<RunHandle> {
    let source = run_source(diagram_id);
    if let Some(driver) = live_driver(cx, |run| run.source.as_deref() == Some(source.as_str())) {
        return Some(RunHandle::live(driver, cx));
    }
    Run::latest_from(directory, &source).map(|(path, run)| RunHandle::from_saved_at(run, path))
}

/// The agents a workflow task can name, as the task's `agent` field spells them: the enabled
/// ones, in the order of the settings.
pub fn workflow_agent_ids(cx: &App) -> Vec<SharedString> {
    AgentChatSettings::get_global(cx)
        .agents()
        .iter()
        .map(|kind| SharedString::new_static(agent_id(*kind)))
        .collect()
}

/// One choice of a [`WorkflowAgent`]: the id a task spells, and the label shown for it.
#[derive(Clone, Debug, PartialEq)]
pub struct WorkflowChoice {
    pub id: SharedString,
    pub label: SharedString,
}

/// An option of a [`WorkflowModel`], such as opencode's "agent".
#[derive(Clone, Debug, PartialEq)]
pub struct WorkflowOption {
    pub id: SharedString,
    pub label: SharedString,
    pub choices: Vec<WorkflowChoice>,
    pub default_choice: SharedString,
}

/// A model a task can run on, with the efforts and options it offers.
#[derive(Clone, Debug, PartialEq)]
pub struct WorkflowModel {
    pub id: SharedString,
    pub label: SharedString,
    pub efforts: Vec<WorkflowChoice>,
    /// The effort a chat on this model starts with.
    pub default_effort: Option<SharedString>,
    pub options: Vec<WorkflowOption>,
}

/// What a workflow task can choose for one enabled agent: how a task names it, how it is shown,
/// and its permission modes and models (see [`workflow_agents`]).
#[derive(Clone, Debug, PartialEq)]
pub struct WorkflowAgent {
    /// As a task's `agent` field spells it, like [`workflow_agent_ids`].
    pub id: SharedString,
    pub label: SharedString,
    pub icon: ui::IconName,
    /// The color of the agent's brand mark, when it has one.
    pub tint: Option<gpui::Hsla>,
    pub permissions: Vec<WorkflowChoice>,
    /// The permission mode a new chat starts in.
    pub default_permission: SharedString,
    /// Its models, the one a new chat starts with first; empty until they are known.
    pub models: Vec<WorkflowModel>,
}

/// How a task spells `value`: the way a run's settings are saved.
fn spelled(value: impl serde::Serialize) -> SharedString {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(|text| SharedString::from(text.to_string())))
        .unwrap_or_default()
}

/// The enabled agents with what a task can choose for each, in the order of the settings. The
/// models are those agent chat found so far (see [`load_workflow_models`]).
pub fn workflow_agents(cx: &App) -> Vec<WorkflowAgent> {
    use agent_harness::{PermissionMode, view};
    let store = crate::session::global_store(cx);
    AgentChatSettings::get_global(cx)
        .agents()
        .iter()
        .map(|&kind| {
            let harness = kind.harness_id();
            let catalog = store
                .as_ref()
                .map(|store| store.read(cx).models(kind).to_vec())
                .unwrap_or_default();
            let default = view::default_model(&catalog).map(|model| model.id.clone());
            let mut models: Vec<WorkflowModel> = catalog
                .iter()
                .map(|model| WorkflowModel {
                    id: model.id.clone().into(),
                    label: model.label.clone().into(),
                    efforts: model
                        .reasoning_levels
                        .iter()
                        .map(|&level| WorkflowChoice {
                            id: spelled(level),
                            label: view::reasoning_label(level),
                        })
                        .collect(),
                    default_effort: view::default_reasoning(&model.reasoning_levels)
                        .map(spelled),
                    options: model
                        .options
                        .iter()
                        .map(|option| WorkflowOption {
                            id: option.id.clone().into(),
                            label: option.label.clone().into(),
                            choices: option
                                .choices
                                .iter()
                                .map(|choice| WorkflowChoice {
                                    id: choice.id.clone().into(),
                                    label: choice.label.clone().into(),
                                })
                                .collect(),
                            default_choice: option.default_choice.clone().into(),
                        })
                        .collect(),
                })
                .collect();
            // The one a new chat starts with first.
            if let Some(index) = models
                .iter()
                .position(|model| Some(model.id.as_ref()) == default.as_deref())
            {
                let model = models.remove(index);
                models.insert(0, model);
            }
            WorkflowAgent {
                id: SharedString::new_static(agent_id(kind)),
                label: SharedString::new_static(kind.label()),
                icon: crate::model_picker::agent_icon_name(kind),
                tint: crate::model_picker::brand_tint(kind),
                permissions: PermissionMode::choices(harness)
                    .iter()
                    .map(|&mode| WorkflowChoice {
                        id: spelled(mode),
                        label: view::permission_label(mode, harness),
                    })
                    .collect(),
                default_permission: spelled(PermissionMode::default()),
                models,
            }
        })
        .collect()
}

/// Asks each enabled agent which models it offers, once; [`observe_workflow_agents`] tells when
/// they are known.
pub fn load_workflow_models(cx: &mut App) {
    let Some(store) = crate::session::global_store(cx) else {
        return;
    };
    let kinds = AgentChatSettings::get_global(cx).agents().to_vec();
    store.update(cx, |store, cx| {
        for kind in kinds {
            store.ensure_models(kind, cx);
        }
    });
}

/// Calls `changed` whenever agent chat's chats or models change, so [`workflow_agents`] may
/// answer differently. `None` while agent chat has no store.
pub fn observe_workflow_agents<V: 'static>(
    cx: &mut Context<V>,
    mut changed: impl FnMut(&mut V, &mut Context<V>) + 'static,
) -> Option<Subscription> {
    let store = crate::session::global_store(cx)?;
    Some(cx.observe(&store, move |view, _, cx| changed(view, cx)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ChatView;
    use gpui::{TestAppContext, UpdateGlobal as _, VisualTestContext};
    use orchestrator::{Status, TaskSpec};
    use project::FakeFs;
    use settings::SettingsStore;

    async fn workspace(
        cx: &mut TestAppContext,
    ) -> (gpui::Entity<Workspace>, &mut VisualTestContext) {
        cx.update(|cx| {
            workspace::AppState::test(cx);
            editor::init(cx);
        });
        let project = project::Project::test(FakeFs::new(cx.executor()), [], cx).await;
        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
        (workspace, cx)
    }

    fn task(id: &str, depends_on: &[&str]) -> TaskSpec {
        TaskSpec {
            id: id.into(),
            agent: None,
            prompt: format!("do {id}"),
            depends_on: depends_on.iter().map(|id| id.to_string()).collect(),
            after: Vec::new(),
            retries: 0,
            coordinator: false,
            integrator: false,
            settings: Default::default(),
        }
    }

    /// Whether the run was refused: nothing returned, a toast shown, and no run or chat made.
    fn refused(
        workflow: Workflow,
        workspace: &gpui::Entity<Workspace>,
        cx: &mut VisualTestContext,
    ) {
        let handle = workspace.update_in(cx, |workspace, window, cx| {
            run_loaded_workflow(workspace, workflow, window, cx)
        });
        cx.run_until_parked();
        assert!(handle.is_none(), "no run is returned");
        workspace.read_with(cx, |workspace, cx| {
            assert!(
                !workspace.notification_ids().is_empty(),
                "the user is told why"
            );
            assert_eq!(workspace.items_of_type::<ChatView>(cx).count(), 0);
        });
        assert!(
            cx.update(|_, cx| live_driver(cx, |_| true)).is_none(),
            "nothing is being run"
        );
    }

    #[gpui::test]
    async fn running_a_workflow_with_a_cycle_is_refused_before_any_chat_is_created(
        cx: &mut TestAppContext,
    ) {
        let (workspace, cx) = workspace(cx).await;
        let looped = Workflow {
            name: "Loop".into(),
            tasks: vec![task("a", &["b"]), task("b", &["a"])],
            loops: Vec::new(),
        };
        refused(looped, &workspace, cx);
    }

    #[gpui::test]
    async fn running_a_workflow_with_agent_chat_off_is_refused(cx: &mut TestAppContext) {
        let (workspace, cx) = workspace(cx).await;
        cx.update(|_, cx| {
            SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |content| {
                    content.agent_chat.get_or_insert_default().enabled = Some(false);
                })
            })
        });
        let fine = Workflow {
            name: "Fine".into(),
            tasks: vec![task("a", &[]), task("b", &["a"])],
            loops: Vec::new(),
        };
        refused(fine, &workspace, cx);
    }

    fn turn_agent_chat_off(cx: &mut VisualTestContext) {
        cx.update(|_, cx| {
            SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |content| {
                    content.agent_chat.get_or_insert_default().enabled = Some(false);
                })
            })
        });
    }

    fn chats(
        workspace: &gpui::Entity<Workspace>,
        cx: &mut VisualTestContext,
    ) -> Vec<gpui::Entity<ChatView>> {
        workspace.read_with(cx, |workspace, cx| {
            workspace.items_of_type::<ChatView>(cx).collect()
        })
    }

    /// The text in the focused composer, read the way the user would copy it.
    fn focused_draft(cx: &mut VisualTestContext) -> String {
        cx.dispatch_action(editor::actions::SelectAll);
        cx.dispatch_action(editor::actions::Copy);
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .unwrap_or_default()
    }

    #[gpui::test]
    async fn opening_a_chat_with_a_prompt_fills_the_composer_without_sending_it(
        cx: &mut TestAppContext,
    ) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let (workspace, cx) = workspace(cx).await;
        let store = crate::session::tests::new_global_store(directory.path(), cx);
        let prompt = "# Task `{node}`\n\n```text\nKeep {braces}, \"quotes\" and {{doubled}}.\n```\n\n- last line"
            .to_string();

        let opened = workspace.update_in(cx, |workspace, window, cx| {
            open_chat_with_prompt(workspace, Some("CLAUDE"), prompt.clone(), window, cx)
        });
        cx.run_until_parked();

        assert!(opened, "the chat is opened");
        let chats = chats(&workspace, cx);
        assert_eq!(chats.len(), 1, "one new chat");
        let session = chats[0].read_with(cx, |chat, _| chat.session().clone());
        session.read_with(cx, |session, _| {
            assert_eq!(session.kind(), crate::AgentKind::Claude);
            assert!(session.entries().is_empty(), "nothing is sent");
            assert!(!session.is_working());
        });
        assert_eq!(
            store.read_with(cx, |store, _| store.sessions_metadata().count()),
            1
        );
        assert_eq!(
            focused_draft(cx),
            prompt,
            "the prompt waits in the composer, verbatim"
        );
        assert!(
            session.read_with(cx, |session, _| session.entries().is_empty()),
            "still nothing is sent"
        );

        // Without an agent, the chat uses the first enabled one.
        let opened = workspace.update_in(cx, |workspace, window, cx| {
            open_chat_with_prompt(workspace, None, "Explain it".into(), window, cx)
        });
        cx.run_until_parked();
        assert!(opened);
        let chats = self::chats(&workspace, cx);
        assert_eq!(chats.len(), 2, "always a new chat");
        assert_eq!(focused_draft(cx), "Explain it");
    }

    #[gpui::test]
    async fn opening_a_chat_with_a_prompt_is_refused_when_agent_chat_is_off_or_the_agent_is_unknown(
        cx: &mut TestAppContext,
    ) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let (workspace, cx) = workspace(cx).await;
        let store = crate::session::tests::new_global_store(directory.path(), cx);

        let opened = workspace.update_in(cx, |workspace, window, cx| {
            open_chat_with_prompt(workspace, Some("gpt"), "Do it".into(), window, cx)
        });
        cx.run_until_parked();
        assert!(!opened, "an unknown agent is refused");
        assert!(workspace.read_with(cx, |workspace, _| !workspace.notification_ids().is_empty()));

        turn_agent_chat_off(cx);
        let opened = workspace.update_in(cx, |workspace, window, cx| {
            open_chat_with_prompt(workspace, None, "Do it".into(), window, cx)
        });
        cx.run_until_parked();
        assert!(!opened, "agent chat is off");
        assert!(chats(&workspace, cx).is_empty(), "no chat is opened");
        assert_eq!(
            store.read_with(cx, |store, _| store.sessions_metadata().count()),
            0,
            "no chat is made"
        );
    }

    #[gpui::test]
    async fn a_task_chat_is_not_opened_before_the_task_has_one_or_with_agent_chat_off(
        cx: &mut TestAppContext,
    ) {
        let (workspace, cx) = workspace(cx).await;
        let workflow = Workflow {
            name: "Release".into(),
            tasks: vec![task("plan", &[]), task("build", &["plan"])],
            loops: Vec::new(),
        };
        let mut run = Run::new(workflow).expect("a valid workflow");
        run.start("plan").expect("started");
        run.set_chat("plan", "chat-1").expect("chat set");
        let handle = RunHandle::from_saved(run);
        let open = |task: &str, cx: &mut VisualTestContext| {
            workspace.update_in(cx, |workspace, window, cx| {
                open_task_chat(workspace, &handle, task, window, cx)
            })
        };

        assert!(
            !open("build", cx),
            "build has not started, so it has no chat"
        );
        assert!(!open("missing", cx), "no such task");
        turn_agent_chat_off(cx);
        assert!(!open("plan", cx), "agent chat is off");
        cx.run_until_parked();
        assert!(chats(&workspace, cx).is_empty());
    }

    #[gpui::test]
    async fn the_handle_reports_the_latest_run_of_a_diagram_after_a_restart(
        cx: &mut TestAppContext,
    ) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let path = |name: &str| directory.path().join(name);
        let run_of = |diagram: Option<&str>| {
            let workflow = Workflow {
                name: "Release".into(),
                tasks: vec![task("plan", &[]), task("build", &["plan"])],
                loops: Vec::new(),
            };
            let mut run = Run::new(workflow).expect("a valid workflow");
            run.source = diagram.map(run_source);
            run
        };
        let older = run_of(Some("one"));
        older.save(&path("older.json")).expect("saved");
        let mut newer = run_of(Some("one"));
        newer.start("plan").expect("started");
        newer.set_chat("plan", "chat-1").expect("chat set");
        newer.save(&path("newer.json")).expect("saved");
        run_of(Some("two"))
            .save(&path("other.json"))
            .expect("saved");
        run_of(None).save(&path("untagged.json")).expect("saved");
        let now = std::time::SystemTime::now();
        for (age, name) in [
            (40, "older.json"),
            (30, "newer.json"),
            (20, "other.json"),
            (10, "untagged.json"),
        ] {
            std::fs::File::options()
                .write(true)
                .open(path(name))
                .and_then(|file| file.set_modified(now - std::time::Duration::from_secs(age)))
                .expect("dated");
        }

        cx.update(|cx| {
            let handle = run_for_diagram_in(directory.path(), "one", cx).expect("the run is found");
            assert!(!handle.is_live());
            let run = handle.run(cx);
            assert_eq!(run, &newer);
            assert_eq!(run.status("plan"), Some(Status::Running));
            assert_eq!(run.states["plan"].chat.as_deref(), Some("chat-1"));
            assert!(run_for_diagram_in(directory.path(), "three", cx).is_none());
        });

        // The history: both runs of "one", newest first, each with where it is saved. A run
        // that says when it started is dated by that, not by when it was last saved.
        let runs = cx
            .update(|cx| runs_of_diagram_in(directory.path().to_path_buf(), "one", cx))
            .await;
        let paths: Vec<_> = runs
            .iter()
            .map(|past| past.handle.path().unwrap().to_path_buf())
            .collect();
        assert_eq!(paths, [path("newer.json"), path("older.json")]);
        assert!(runs.iter().all(|past| !past.handle.is_live()));

        let mut oldest_started = run_of(Some("one"));
        oldest_started.started_at = Some(1);
        oldest_started
            .save(&path("started.json"))
            .expect("saved");
        let runs = cx
            .update(|cx| runs_of_diagram_in(directory.path().to_path_buf(), "one", cx))
            .await;
        assert_eq!(runs.len(), 3);
        assert_eq!(runs[2].handle.path(), Some(path("started.json").as_path()));
        assert_eq!(
            runs[2].started,
            std::time::UNIX_EPOCH + std::time::Duration::from_secs(1)
        );
    }

    #[test]
    fn each_diagram_says_when_it_last_ran_failed_and_succeeded() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let at = |seconds: u64| std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds);
        let save = |diagram: Option<&str>, started: u64, ending: &str, name: &str| {
            let workflow = Workflow {
                name: "Release".into(),
                tasks: vec![task("plan", &[])],
                loops: Vec::new(),
            };
            let mut run = Run::new(workflow).expect("a valid workflow");
            run.source = diagram.map(run_source);
            run.started_at = Some(started);
            match ending {
                "done" => {
                    run.start("plan").expect("started");
                    run.finish("plan").expect("finished");
                }
                "failed" => {
                    run.start("plan").expect("started");
                    run.fail("plan", "tests failed").expect("failed");
                }
                _ => {}
            }
            run.save(&directory.path().join(name)).expect("saved");
        };
        save(Some("one"), 10, "done", "a.json");
        save(Some("one"), 20, "failed", "b.json");
        save(Some("one"), 30, "stopped", "c.json");
        save(Some("two"), 5, "done", "d.json");
        save(None, 50, "done", "e.json");

        let runs = diagram_runs_in(directory.path());
        assert_eq!(
            runs.get("one"),
            Some(&DiagramRuns {
                last_run: Some(at(30)),
                last_failed: Some(at(20)),
                last_succeeded: Some(at(10)),
            })
        );
        assert_eq!(
            runs.get("two"),
            Some(&DiagramRuns {
                last_run: Some(at(5)),
                last_failed: None,
                last_succeeded: Some(at(5)),
            })
        );
        assert_eq!(runs.len(), 2, "a run of no diagram is left out");
    }
}
