//! Carries out a workflow written as TOML: each task becomes a chat in its own worktree, started
//! as soon as the tasks it waits for are done and branched from their results.

use crate::{
    AgentChatSettings, AgentKind,
    agent_panel::{create_session_in_worktree_from, store_for},
    session::{AgentSession, AgentStore, SessionEvent},
    turn_history,
};
use collections::HashMap;
use editor::Editor;
use gpui::{
    App, AppContext as _, Context, Entity, Global, Subscription, WeakEntity, Window,
};
use i18n::t;
use orchestrator::{Run, Status, TaskSpec, Workflow};
use project::Project;
use settings::Settings as _;
use std::path::PathBuf;
use util::ResultExt as _;
use workspace::{Toast, Workspace, notifications::NotificationId};

struct WorkflowToast;

/// Keeps the runs alive for as long as the app lives.
#[derive(Default)]
struct Drivers(Vec<Entity<Driver>>);

impl Global for Drivers {}

struct Driver {
    run: Run,
    run_path: PathBuf,
    project: Entity<Project>,
    store: Entity<AgentStore>,
    workspace: WeakEntity<Workspace>,
    /// The commit each finished task ended on, which the tasks after it start from.
    results: HashMap<String, String>,
    /// The chat of each running task's current attempt. A chat of an earlier attempt that
    /// finishes late must not count for the new one.
    active: HashMap<String, gpui::EntityId>,
    _subscriptions: Vec<Subscription>,
}

fn show(workspace: &mut Workspace, message: String, cx: &mut Context<Workspace>) {
    workspace.show_toast(
        Toast::new(NotificationId::unique::<WorkflowToast>(), message).autohide(),
        cx,
    );
}

fn agent_for(task: &TaskSpec, cx: &App) -> Option<AgentKind> {
    match task.agent.as_deref().map(str::to_ascii_lowercase).as_deref() {
        Some("claude") => Some(AgentKind::Claude),
        Some("codex") => Some(AgentKind::Codex),
        Some("opencode") => Some(AgentKind::Opencode),
        Some(_) => None,
        None => AgentChatSettings::get_global(cx).agents().first().copied(),
    }
}

/// Runs the workflow in the file open in the active editor.
pub(crate) fn run_workflow(
    workspace: &mut Workspace,
    _window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(editor) = workspace.active_item_as::<Editor>(cx) else {
        show(workspace, t!("Open a file first.").to_string(), cx);
        return;
    };
    let source = editor.update(cx, |editor, cx| {
        editor
            .buffer()
            .read(cx)
            .as_singleton()
            .map(|buffer| buffer.read(cx).text())
    });
    let Some(source) = source else {
        show(workspace, t!("Open a file first.").to_string(), cx);
        return;
    };
    let run = match Workflow::parse(&source).and_then(Run::new) {
        Ok(run) => run,
        Err(error) => {
            show(
                workspace,
                t!(
                    "Couldn't read the workflow: {error}",
                    error = format!("{error:#}")
                )
                .to_string(),
                cx,
            );
            return;
        }
    };
    let unknown = run.workflow.tasks.iter().find(|task| {
        agent_for(task, cx).is_none()
    });
    if let Some(task) = unknown {
        show(
            workspace,
            t!(
                "Task '{task}' names an agent that is not available.",
                task = task.id.clone()
            )
            .to_string(),
            cx,
        );
        return;
    }
    let project = workspace.project().clone();
    let store = store_for(workspace, cx);
    let run_path = crate::note_blocks::notes_directory()
        .join("workflow_runs")
        .join(format!("{}.json", uuid::Uuid::new_v4()));
    let total = run.workflow.tasks.len();
    let name = run.workflow.name.clone();
    let weak = cx.entity().downgrade();
    let driver = cx.new(|_| Driver {
        run,
        run_path,
        project,
        store,
        workspace: weak,
        results: HashMap::default(),
        active: HashMap::default(),
        _subscriptions: Vec::new(),
    });
    if !cx.has_global::<Drivers>() {
        cx.set_global(Drivers::default());
    }
    cx.global_mut::<Drivers>().0.push(driver.clone());
    show(
        workspace,
        t!(
            "Workflow '{name}' started: {total} tasks",
            name = name,
            total = total
        )
        .to_string(),
        cx,
    );
    driver.update(cx, |driver, cx| driver.advance(cx));
}

impl Driver {
    fn toast(&self, message: String, cx: &mut Context<Self>) {
        self.workspace
            .update(cx, |workspace, cx| show(workspace, message, cx))
            .log_err();
    }

    fn save(&self) {
        self.run.save(&self.run_path).log_err();
    }

    /// Starts every task that may start, and says so when nothing more can happen.
    fn advance(&mut self, cx: &mut Context<Self>) {
        let ready: Vec<TaskSpec> = self.run.ready().into_iter().cloned().collect();
        for task in ready {
            if self.run.start(&task.id).is_ok() {
                self.launch(task, cx);
            }
        }
        self.save();
        if self.run.is_finished() {
            let (done, total) = self.run.progress();
            let failed = self
                .run
                .states
                .values()
                .filter(|state| state.status == Status::Failed)
                .count();
            let stuck = self.run.stuck().len();
            self.toast(
                t!(
                    "Workflow '{name}' ended: {done} of {total} tasks done, {failed} failed, {stuck} never started",
                    name = self.run.workflow.name.clone(),
                    done = done,
                    total = total,
                    failed = failed,
                    stuck = stuck
                )
                .to_string(),
                cx,
            );
        }
    }

    fn launch(&mut self, task: TaskSpec, cx: &mut Context<Self>) {
        let Some(kind) = agent_for(&task, cx) else {
            self.fail(&task.id, "the agent is not available".into(), cx);
            return;
        };
        let commits: Vec<String> = task
            .depends_on
            .iter()
            .filter_map(|dependency| self.results.get(dependency).cloned())
            .collect();
        let creating = create_session_in_worktree_from(
            self.project.clone(),
            self.store.clone(),
            kind,
            commits,
            cx,
        );
        cx.spawn(async move |this, cx| {
            let created = creating.await;
            this.update(cx, |this, cx| match created {
                Ok(session) => this.watch(task, session, cx),
                Err(error) => this.fail(&task.id, format!("{error:#}"), cx),
            })
            .log_err();
        })
        .detach();
    }

    /// Sends the task's prompt and follows the chat until its turn ends.
    fn watch(&mut self, task: TaskSpec, session: Entity<AgentSession>, cx: &mut Context<Self>) {
        let id = task.id.clone();
        let watched = session.clone();
        self.active.insert(id.clone(), session.entity_id());
        let subscription = cx.subscribe(&session, move |this, _, event: &SessionEvent, cx| {
            if this.active.get(&id) != Some(&watched.entity_id()) {
                return;
            }
            if let SessionEvent::Finished { errored } = event {
                if *errored {
                    this.fail(&id, "the agent stopped with an error".into(), cx);
                } else {
                    this.complete(&id, &watched, cx);
                }
            }
        });
        self._subscriptions.push(subscription);
        session.update(cx, |session, cx| session.send_message(task.prompt.clone(), cx));
    }

    /// Saves what the task's worktree holds, so the tasks after it can start from it.
    fn complete(&mut self, id: &str, session: &Entity<AgentSession>, cx: &mut Context<Self>) {
        if self.run.status(id) != Some(Status::Running) {
            return;
        }
        let (worktree, session_id, base) = {
            let metadata = session.read(cx).metadata();
            (
                metadata.cwd.clone(),
                metadata.id.clone(),
                metadata.base_commit.clone(),
            )
        };
        let id = id.to_string();
        let saving = cx.background_spawn(async move {
            turn_history::snapshot_commit(
                &worktree,
                &session_id,
                base.as_deref(),
                "Result of a workflow task",
            )
            .await
        });
        cx.spawn(async move |this, cx| {
            let saved = saving.await;
            this.update(cx, |this, cx| match saved {
                Ok(commit) => {
                    this.results.insert(id.clone(), commit);
                    this.run.finish(&id).log_err();
                    this.report_progress(cx);
                    this.advance(cx);
                }
                Err(error) => this.fail(&id, format!("{error:#}"), cx),
            })
            .log_err();
        })
        .detach();
    }

    fn fail(&mut self, id: &str, error: String, cx: &mut Context<Self>) {
        if self.run.fail(id, error.clone()).is_ok() {
            let retrying = self.run.status(id) == Some(Status::Ready);
            self.toast(
                if retrying {
                    t!("Task '{task}' failed and will be tried again: {error}", task = id.to_string(), error = error)
                } else {
                    t!("Task '{task}' failed: {error}", task = id.to_string(), error = error)
                }
                .to_string(),
                cx,
            );
        }
        self.advance(cx);
    }

    fn report_progress(&self, cx: &mut Context<Self>) {
        let (done, total) = self.run.progress();
        self.toast(
            t!(
                "Workflow '{name}': {done} of {total} tasks done",
                name = self.run.workflow.name.clone(),
                done = done,
                total = total
            )
            .to_string(),
            cx,
        );
    }
}
