//! A small public face of the workflow runner for other crates (the diagram view): start a
//! workflow that is already loaded, follow its run, open the chat of one of its tasks, and find
//! the latest run of a diagram again. Everything is carried out by [`crate::workflow_run`]; this
//! only checks what a caller may ask for and wraps the run in a [`RunHandle`].

use crate::{
    AgentChatSettings,
    agent_panel::{agent_chat_enabled, open_chat, store_for},
    workflow_run::{StatusSource, agent_id, live_driver, runs_directory, show, start_new_run},
};
use gpui::{App, Context, SharedString, Subscription, TaskExt as _, Window};
use i18n::t;
use orchestrator::{Run, Workflow, diagram::run_source};
use settings::Settings as _;
use std::path::Path;
use workspace::Workspace;

/// A run started by agent chat, or one saved by it earlier. Cheap to clone.
#[derive(Clone)]
pub struct RunHandle(StatusSource);

impl RunHandle {
    /// A run that is not being carried out, such as one read back from disk. It never changes.
    pub fn from_saved(run: Run) -> Self {
        Self(StatusSource::Saved(Box::new(run)))
    }

    /// The run as it stands now.
    pub fn run<'a>(&'a self, cx: &'a App) -> &'a Run {
        self.0.run(cx)
    }

    /// Whether the run is being carried out in this session (and so may still change).
    pub fn is_live(&self) -> bool {
        matches!(self.0, StatusSource::Live(_))
    }

    /// Re-renders `view` whenever the run changes. A saved run never changes, so its
    /// subscription does nothing.
    pub fn observe<V: 'static>(&self, cx: &mut Context<V>) -> Subscription {
        self.0
            .observe(cx)
            .unwrap_or_else(|| Subscription::new(|| {}))
    }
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
    start(workspace, workflow, None, window, cx)
}

/// Like [`run_loaded_workflow`], for the workflow of diagram `diagram_id`. The run records the
/// diagram as its source, so [`run_for_diagram`] finds it again, after a restart too.
pub fn run_diagram(
    workspace: &mut Workspace,
    diagram_id: &str,
    workflow: Workflow,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Option<RunHandle> {
    start(
        workspace,
        workflow,
        Some(run_source(diagram_id)),
        window,
        cx,
    )
}

fn start(
    workspace: &mut Workspace,
    workflow: Workflow,
    source: Option<String>,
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
    let driver = start_new_run(workspace, run, cx)?;
    Some(RunHandle(StatusSource::Live(driver)))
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

/// The latest run of diagram `diagram_id`: the one being carried out, or else the latest saved.
pub fn run_for_diagram(diagram_id: &str, cx: &App) -> Option<RunHandle> {
    run_for_diagram_in(&runs_directory(), diagram_id, cx)
}

fn run_for_diagram_in(directory: &Path, diagram_id: &str, cx: &App) -> Option<RunHandle> {
    let source = run_source(diagram_id);
    if let Some(driver) = live_driver(cx, |run| run.source.as_deref() == Some(source.as_str())) {
        return Some(RunHandle(StatusSource::Live(driver)));
    }
    Run::latest_from(directory, &source).map(|(_, run)| RunHandle::from_saved(run))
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
            retries: 0,
            coordinator: false,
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
        };
        refused(fine, &workspace, cx);
    }

    #[gpui::test]
    fn the_handle_reports_the_latest_run_of_a_diagram_after_a_restart(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let path = |name: &str| directory.path().join(name);
        let run_of = |diagram: Option<&str>| {
            let workflow = Workflow {
                name: "Release".into(),
                tasks: vec![task("plan", &[]), task("build", &["plan"])],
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
    }
}
