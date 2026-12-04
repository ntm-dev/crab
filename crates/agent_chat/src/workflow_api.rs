//! A small public face of the workflow runner for other crates (the diagram view): start a
//! workflow that is already loaded, follow its run, open the chat of one of its tasks, and find
//! the latest run of a diagram again. Everything is carried out by [`crate::workflow_run`]; this
//! only checks what a caller may ask for and wraps the run in a [`RunHandle`].

use crate::{
    AgentChatSettings,
    agent_panel::{agent_chat_enabled, chat_view_for, create_session, open_chat, store_for},
    workflow_run::{
        StatusSource, agent_id, agent_named, live_driver, runs_directory, show, start_new_run,
    },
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
