//! Carries out a workflow written as TOML: each task becomes a chat in its own worktree, started
//! as soon as the tasks it waits for are done and branched from their results.

use crate::{
    AgentChatSettings, AgentKind,
    agent_panel::{create_session_in_worktree_from, open_chat, store_for},
    session::{AgentSession, AgentStore, SessionEvent},
    turn_history,
};
use collections::HashMap;
use editor::Editor;
use gpui::{
    App, AppContext as _, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    Global, InteractiveElement as _, IntoElement, ParentElement, Render, StatefulInteractiveElement as _,
    Styled, Subscription, TaskExt as _, WeakEntity, Window, div, px,
};
use i18n::t;
use orchestrator::{
    Request, Run, Status, TaskResult, TaskSpec, Workflow, requests_directory, take_requests,
    write_result,
};
use project::Project;
use settings::Settings as _;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use theme::ActiveTheme as _;
use ui::prelude::*;
use util::ResultExt as _;
use workspace::{ModalView, Toast, Workspace, notifications::NotificationId};

/// How much of an agent's last message is handed on to the tasks after it.
const SUMMARY_LIMIT: usize = 4000;

struct WorkflowToast;

/// Keeps the runs alive for as long as the app lives.
#[derive(Default)]
struct Drivers(Vec<Entity<Driver>>);

impl Global for Drivers {}

pub(crate) struct Driver {
    run: Run,
    run_path: PathBuf,
    project: Entity<Project>,
    store: Entity<AgentStore>,
    workspace: WeakEntity<Workspace>,
    /// The chat of each running task's current attempt. A chat of an earlier attempt that
    /// finishes late must not count for the new one.
    active: HashMap<String, gpui::EntityId>,
    /// The chat of each task that has one, for messages sent to it.
    chats: HashMap<String, Entity<AgentSession>>,
    _subscriptions: Vec<Subscription>,
}

pub(crate) fn show(workspace: &mut Workspace, message: String, cx: &mut Context<Workspace>) {
    workspace.show_toast(
        Toast::new(NotificationId::unique::<WorkflowToast>(), message).autohide(),
        cx,
    );
}

pub(crate) fn runs_directory() -> PathBuf {
    crate::note_blocks::notes_directory().join("workflow_runs")
}

fn agent_for(task: &TaskSpec, cx: &App) -> Option<AgentKind> {
    match task.agent.as_deref() {
        Some(name) => agent_named(name),
        None => AgentChatSettings::get_global(cx).agents().first().copied(),
    }
}

/// The agent a task names, in any case: `claude`, `codex` or `opencode`.
pub(crate) fn agent_named(name: &str) -> Option<AgentKind> {
    match name.to_ascii_lowercase().as_str() {
        "claude" => Some(AgentKind::Claude),
        "codex" => Some(AgentKind::Codex),
        "opencode" => Some(AgentKind::Opencode),
        _ => None,
    }
}

/// The name a task gives to run on `kind`, as [`agent_named`] reads it.
pub(crate) fn agent_id(kind: AgentKind) -> &'static str {
    match kind {
        AgentKind::Claude => "claude",
        AgentKind::Codex => "codex",
        AgentKind::Opencode => "opencode",
    }
}

/// What to tell the agent for a task: its prompt, after what the tasks it builds on reported.
fn task_prompt(run: &Run, id: &str, run_path: &Path, command: &Path) -> String {
    let Some(task) = run.workflow.tasks.iter().find(|task| task.id == id) else {
        return String::new();
    };
    let mut prompt = String::new();
    let results = run.dependency_results(id);
    if !results.is_empty() {
        prompt.push_str(
            "You are one task of a larger workflow. The tasks you build on are finished and \
             their code is already in your working directory. What each of them reported:\n\n",
        );
        for (dependency, result) in results {
            prompt.push_str(&format!("## Task `{dependency}`\n{}\n\n", result.summary.trim()));
        }
    }
    if task.coordinator {
        let (command, run_path) = (command.display(), run_path.display());
        prompt.push_str(&format!(
            "You coordinate this workflow. While it runs, use this command in your terminal:\n\
             - `{command} status {run_path}` shows every task, its state and what finished tasks reported.\n\
             - `{command} add-task {run_path} --id ID --prompt \"...\" [--depends-on a,b] [--agent claude]` \
             adds a task; it starts by itself once what it depends on is done.\n\
             - `{command} message {run_path} --to TASK --text \"...\"` sends a message to a running task.\n\n"
        ));
    }
    if prompt.is_empty() {
        return task.prompt.clone();
    }
    prompt.push_str("---\n\nYour task:\n");
    prompt.push_str(&task.prompt);
    prompt
}

/// The command that comes with Crab for coordinators, next to its own executable.
fn workflow_command() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|executable| Some(executable.parent()?.join("crab-workflow")))
        .unwrap_or_else(|| PathBuf::from("crab-workflow"))
}

fn truncated(text: &str) -> String {
    match text.char_indices().nth(SUMMARY_LIMIT) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_string(),
    }
}

const WORKFLOW_EXAMPLE: &str = r#"name = "Add login"

[[task]]
id = "api"
prompt = "Write the login endpoint in src/api.rs, with tests"

[[task]]
id = "ui"
agent = "claude"
prompt = "Write the login form that calls the endpoint"
depends_on = ["api"]
retries = 1
"#;

/// What to ask an agent so it turns a spec into a workflow file `RunWorkflow` accepts.
fn spec_prompt(spec: &str) -> String {
    format!(
        "Split the specification below into tasks for separate coding agents and write them to a \
         file named workflow.toml in the project root. Rules:\n\
         - One [[task]] per piece of work an agent can finish alone, small enough for one chat.\n\
         - `id` is a short unique name. `prompt` says exactly what to do, with the files involved; \
         the agent sees only this prompt and the reports of the tasks it depends on.\n\
         - `depends_on` lists the ids of tasks that must be done first. Tasks with no dependency \
         between them run in parallel, so only add a dependency when one task needs the other's code.\n\
         - `agent` (claude, codex or opencode) and `retries` are optional.\n\
         - No dependency loops. Write only the file, do not start the work.\n\n\
         Format, as an example:\n\n```toml\n{WORKFLOW_EXAMPLE}```\n\nSpecification:\n\n{spec}"
    )
}

/// Opens a chat that turns the spec in the active file into a workflow file.
pub(crate) fn generate_workflow_from_spec(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let spec = workspace
        .active_item_as::<Editor>(cx)
        .and_then(|editor| {
            editor.update(cx, |editor, cx| {
                editor
                    .buffer()
                    .read(cx)
                    .as_singleton()
                    .map(|buffer| buffer.read(cx).text())
            })
        })
        .filter(|spec| !spec.trim().is_empty());
    let Some(spec) = spec else {
        show(workspace, t!("Open a file first.").to_string(), cx);
        return;
    };
    let Some(kind) = AgentChatSettings::get_global(cx).agents().first().copied() else {
        show(workspace, t!("No agent is enabled.").to_string(), cx);
        return;
    };
    if let Some(session) = crate::agent_panel::create_session(workspace, kind, cx) {
        session.update(cx, |session, cx| session.send_message(spec_prompt(&spec), cx));
        open_chat(workspace, session, window, cx);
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
    start_new_run(workspace, run, cx);
}

/// Starts a run that has not been saved yet, after checking that every task's agent is
/// available, and says so. Returns `None`, with a toast saying why, when an agent is missing.
pub(crate) fn start_new_run(
    workspace: &mut Workspace,
    run: Run,
    cx: &mut Context<Workspace>,
) -> Option<Entity<Driver>> {
    if let Some(task) = run
        .workflow
        .tasks
        .iter()
        .find(|task| agent_for(task, cx).is_none())
    {
        show(
            workspace,
            t!(
                "Task '{task}' names an agent that is not available.",
                task = task.id.clone()
            )
            .to_string(),
            cx,
        );
        return None;
    }
    let run_path = runs_directory().join(format!("{}.json", uuid::Uuid::new_v4()));
    let total = run.workflow.tasks.len();
    let name = run.workflow.name.clone();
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
    Some(start_driver(workspace, run, run_path, cx))
}

/// Carries on with the last workflow that was left unfinished, for instance when Crab was closed.
/// Tasks that were running have lost their agent and start again.
pub(crate) fn resume_workflow(
    workspace: &mut Workspace,
    _window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some((run_path, mut run)) = Run::latest_unfinished(&runs_directory()) else {
        show(
            workspace,
            t!("There is no unfinished workflow to resume.").to_string(),
            cx,
        );
        return;
    };
    let already_running = cx.has_global::<Drivers>()
        && cx
            .global::<Drivers>()
            .0
            .iter()
            .any(|driver| driver.read(cx).run_path == run_path);
    if already_running {
        show(
            workspace,
            t!("That workflow is already running.").to_string(),
            cx,
        );
        return;
    }
    run.recover_after_restart();
    show(
        workspace,
        t!(
            "Resuming workflow '{name}'",
            name = run.workflow.name.clone()
        )
        .to_string(),
        cx,
    );
    start_driver(workspace, run, run_path, cx);
}

fn start_driver(
    workspace: &mut Workspace,
    run: Run,
    run_path: PathBuf,
    cx: &mut Context<Workspace>,
) -> Entity<Driver> {
    let project = workspace.project().clone();
    let store = store_for(workspace, cx);
    let weak = cx.entity().downgrade();
    let driver = cx.new(|_| Driver {
        run,
        run_path,
        project,
        store,
        workspace: weak,
        active: HashMap::default(),
        chats: HashMap::default(),
        _subscriptions: Vec::new(),
    });
    if !cx.has_global::<Drivers>() {
        cx.set_global(Drivers::default());
    }
    cx.global_mut::<Drivers>().0.push(driver.clone());
    driver.update(cx, |driver, cx| {
        driver.advance(cx);
        // Only a workflow with a coordinator is asked for things while it runs.
        if driver.run.workflow.tasks.iter().any(|task| task.coordinator) {
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(REQUEST_INTERVAL).await;
                    if this.update(cx, |this, cx| this.answer_requests(cx)).is_err() {
                        break;
                    }
                }
            })
            .detach();
        }
    });
    driver
}

/// How often the requests a coordinator left are looked at.
const REQUEST_INTERVAL: Duration = Duration::from_secs(2);

impl Driver {
    fn toast(&self, message: String, cx: &mut Context<Self>) {
        self.workspace
            .update(cx, |workspace, cx| show(workspace, message, cx))
            .log_err();
    }

    fn save(&self, cx: &mut Context<Self>) {
        self.run.save(&self.run_path).log_err();
        cx.notify();
    }

    /// Starts every task that may start, and says so when nothing more can happen.
    fn advance(&mut self, cx: &mut Context<Self>) {
        let ready: Vec<TaskSpec> = self.run.ready().into_iter().cloned().collect();
        for task in ready {
            if self.run.start(&task.id).is_ok() {
                self.launch(task, cx);
            }
        }
        self.save(cx);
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

    /// Does what a coordinator asked for with `crab-workflow`, and answers each request.
    fn answer_requests(&mut self, cx: &mut Context<Self>) {
        let mut added = false;
        for (path, request) in take_requests(&requests_directory(&self.run_path)) {
            let outcome: Result<(), String> = match request {
                Err(error) => Err(format!("{error:#}")),
                Ok(Request::AddTask { task }) => {
                    if agent_for(&task, cx).is_none() {
                        Err(format!("task `{}` names an agent that is not available", task.id))
                    } else {
                        let outcome = self.run.add_task(task).map_err(|error| format!("{error:#}"));
                        added |= outcome.is_ok();
                        outcome
                    }
                }
                Ok(Request::Message { to, text }) => match self.chats.get(&to) {
                    Some(chat) if self.run.status(&to) == Some(Status::Running) => {
                        chat.update(cx, |chat, cx| chat.send_message(text, cx));
                        Ok(())
                    }
                    _ => Err(format!("task `{to}` is not running")),
                },
            };
            write_result(&path, &outcome);
        }
        if added {
            self.advance(cx);
        }
    }

    fn launch(&mut self, task: TaskSpec, cx: &mut Context<Self>) {
        let Some(kind) = agent_for(&task, cx) else {
            self.fail(&task.id, "the agent is not available".into(), cx);
            return;
        };
        let commits: Vec<String> = self
            .run
            .dependency_results(&task.id)
            .into_iter()
            .map(|(_, result)| result.commit.clone())
            .collect();
        let prompt = task_prompt(&self.run, &task.id, &self.run_path, &workflow_command());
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
                Ok(session) => this.watch(task, prompt, session, cx),
                Err(error) => this.fail(&task.id, format!("{error:#}"), cx),
            })
            .log_err();
        })
        .detach();
    }

    /// Sends the task's prompt and follows the chat until its turn ends.
    fn watch(
        &mut self,
        task: TaskSpec,
        prompt: String,
        session: Entity<AgentSession>,
        cx: &mut Context<Self>,
    ) {
        let id = task.id.clone();
        let watched = session.clone();
        self.active.insert(id.clone(), session.entity_id());
        self.chats.insert(id.clone(), session.clone());
        let chat_id = session.read(cx).metadata().id.clone();
        self.run.set_chat(&id, chat_id).log_err();
        self.save(cx);
        let subscription = cx.subscribe(&session, move |this, _, event: &SessionEvent, cx| {
            if this.active.get(&id) != Some(&watched.entity_id()) {
                return;
            }
            match event {
                SessionEvent::Finished { errored: true } => {
                    this.fail(&id, "the agent stopped with an error".into(), cx)
                }
                SessionEvent::Finished { errored: false } => this.complete(&id, &watched, cx),
                SessionEvent::Stopped => this.fail(&id, "stopped by the user".into(), cx),
                _ => {}
            }
        });
        self._subscriptions.push(subscription);
        session.update(cx, |session, cx| session.send_message(prompt, cx));
    }

    /// Saves what the task's worktree holds, so the tasks after it can start from it.
    fn complete(&mut self, id: &str, session: &Entity<AgentSession>, cx: &mut Context<Self>) {
        if self.run.status(id) != Some(Status::Running) {
            return;
        }
        self.active.remove(id);
        let summary = session
            .read(cx)
            .last_reply(cx)
            .map(|reply| truncated(&reply))
            .unwrap_or_default();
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
                    this.run
                        .set_result(&id, TaskResult { commit, summary })
                        .log_err();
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
        self.active.remove(id);
        if self.run.fail(id, error.clone()).is_ok() {
            let retrying = self.run.status(id) == Some(Status::Ready);
            self.toast(
                if retrying {
                    t!(
                        "Task '{task}' failed and will be tried again: {error}",
                        task = id.to_string(),
                        error = error
                    )
                } else {
                    t!(
                        "Task '{task}' failed: {error}",
                        task = id.to_string(),
                        error = error
                    )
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

/// Shows the tasks of the latest workflow with how each one is doing; a click opens its chat.
pub(crate) fn show_workflow_status(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(source) = current_source(cx) else {
        show(
            workspace,
            t!("No workflow has been run yet.").to_string(),
            cx,
        );
        return;
    };
    let store = store_for(workspace, cx);
    let weak = cx.entity().downgrade();
    workspace.toggle_modal(window, cx, |window, cx| {
        StatusModal::new(source, store, weak, window, cx)
    });
}

/// The run to show: the one being carried out, or else the latest one saved.
#[derive(Clone)]
pub(crate) enum StatusSource {
    Live(Entity<Driver>),
    Saved(Box<Run>),
}

pub(crate) fn current_source(cx: &App) -> Option<StatusSource> {
    let live = cx
        .has_global::<Drivers>()
        .then(|| cx.global::<Drivers>().0.last().cloned())
        .flatten();
    match live {
        Some(driver) => Some(StatusSource::Live(driver)),
        None => Run::latest(&runs_directory()).map(|(_, run)| StatusSource::Saved(Box::new(run))),
    }
}

/// The latest run being carried out that `matches`, if any.
pub(crate) fn live_driver(cx: &App, matches: impl Fn(&Run) -> bool) -> Option<Entity<Driver>> {
    cx.try_global::<Drivers>()?
        .0
        .iter()
        .rev()
        .find(|driver| matches(&driver.read(cx).run))
        .cloned()
}

impl StatusSource {
    pub(crate) fn run<'a>(&'a self, cx: &'a App) -> &'a Run {
        match self {
            StatusSource::Live(driver) => &driver.read(cx).run,
            StatusSource::Saved(run) => run,
        }
    }

    /// Re-renders `view` whenever a live run changes.
    pub(crate) fn observe<V: 'static>(&self, cx: &mut Context<V>) -> Option<Subscription> {
        match self {
            StatusSource::Live(driver) => Some(cx.observe(driver, |_, _, cx| cx.notify())),
            StatusSource::Saved(_) => None,
        }
    }
}

struct StatusModal {
    source: StatusSource,
    store: Entity<AgentStore>,
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    _observation: Option<Subscription>,
}

impl StatusModal {
    fn new(
        source: StatusSource,
        store: Entity<AgentStore>,
        workspace: WeakEntity<Workspace>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let observation = source.observe(cx);
        Self {
            source,
            store,
            workspace,
            focus_handle: cx.focus_handle(),
            _observation: observation,
        }
    }

    fn run<'a>(&'a self, cx: &'a App) -> &'a Run {
        self.source.run(cx)
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }
}

impl EventEmitter<DismissEvent> for StatusModal {}

impl Focusable for StatusModal {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ModalView for StatusModal {}

pub(crate) fn status_label(status: Status) -> String {
    match status {
        Status::Blocked => t!("waiting for other tasks"),
        Status::Ready => t!("ready to start"),
        Status::Running => t!("running"),
        Status::Done => t!("done"),
        Status::Failed => t!("failed"),
    }
    .to_string()
}

impl Render for StatusModal {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let run = self.run(cx);
        let (done, total) = run.progress();
        let heading = t!(
            "Workflow '{name}': {done} of {total} tasks done",
            name = run.workflow.name.clone(),
            done = done,
            total = total
        )
        .to_string();
        let colors = cx.theme().colors().clone();
        let rows: Vec<_> = run
            .workflow
            .tasks
            .iter()
            .enumerate()
            .map(|(index, task)| {
                let state = run.states.get(&task.id);
                let status = state.map_or(Status::Blocked, |state| state.status);
                let chat = state.and_then(|state| state.chat.clone());
                let detail = state
                    .and_then(|state| state.error.clone())
                    .map(|error| format!(" — {error}"))
                    .unwrap_or_default();
                let row = div()
                    .id(("workflow-task", index))
                    .flex()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .text_color(colors.text)
                    .child(div().w(px(160.)).child(task.id.clone()))
                    .child(
                        div()
                            .flex_1()
                            .text_color(colors.text_muted)
                            .child(format!("{}{detail}", status_label(status))),
                    );
                match chat {
                    Some(chat) => {
                        let store = self.store.clone();
                        let workspace = self.workspace.clone();
                        row.cursor_pointer()
                            .hover(|style| style.bg(colors.element_hover))
                            .on_click(cx.listener(move |_, _, window, cx| {
                                let opening =
                                    store.update(cx, |store, cx| store.open_session(&chat, cx));
                                let workspace = workspace.clone();
                                cx.spawn_in(window, async move |this, cx| {
                                    let session = opening.await?;
                                    workspace.update_in(cx, |workspace, window, cx| {
                                        open_chat(workspace, session, window, cx)
                                    })?;
                                    this.update(cx, |_, cx| cx.emit(DismissEvent))?;
                                    anyhow::Ok(())
                                })
                                .detach_and_log_err(cx);
                            }))
                            .into_any_element()
                    }
                    None => row.into_any_element(),
                }
            })
            .collect();
        v_flex()
            .key_context("AgentChatWorkflowStatus")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::cancel))
            .elevation_3(cx)
            .w(px(560.))
            .p_3()
            .gap_1()
            .child(div().pb_1().text_color(colors.text).child(heading))
            .children(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run() -> Run {
        Run::new(
            Workflow::parse(
                "name = \"w\"\n[[task]]\nid = \"api\"\nprompt = \"write the api\"\n\
                 [[task]]\nid = \"ui\"\nprompt = \"write the form\"\ndepends_on = [\"api\"]\n",
            )
            .unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn a_task_is_told_what_the_tasks_before_it_reported() {
        let mut run = run();
        let prompt_of = |run: &Run, id: &str| task_prompt(run, id, Path::new("/runs/one.json"), Path::new("/bin/crab-workflow"));
        assert_eq!(prompt_of(&run, "api"), "write the api");
        // Nothing is handed on until the earlier task is done and left a result.
        assert_eq!(prompt_of(&run, "ui"), "write the form");
        run.start("api").unwrap();
        run.set_result(
            "api",
            TaskResult {
                commit: "abc".into(),
                summary: "  POST /login is in src/api.rs  ".into(),
            },
        )
        .unwrap();
        run.finish("api").unwrap();

        let prompt = prompt_of(&run, "ui");
        assert!(prompt.contains("## Task `api`\nPOST /login is in src/api.rs\n"));
        assert!(prompt.ends_with("Your task:\nwrite the form"));
        assert_eq!(prompt_of(&run, "ghost"), "");
    }

    #[test]
    fn only_a_coordinator_is_told_how_to_control_the_workflow() {
        let run = Run::new(
            Workflow::parse(
                "name = \"w\"\n[[task]]\nid = \"lead\"\nprompt = \"plan it\"\ncoordinator = true\n\
                 [[task]]\nid = \"worker\"\nprompt = \"do it\"\n",
            )
            .unwrap(),
        )
        .unwrap();
        let prompt_of = |id: &str| {
            task_prompt(&run, id, Path::new("/runs/one.json"), Path::new("/bin/crab-workflow"))
        };
        assert_eq!(prompt_of("worker"), "do it");
        let lead = prompt_of("lead");
        assert!(lead.contains("/bin/crab-workflow status /runs/one.json"));
        assert!(lead.contains("add-task /runs/one.json --id ID"));
        assert!(lead.contains("message /runs/one.json --to TASK"));
        assert!(lead.ends_with("Your task:\nplan it"));
    }

    #[test]
    fn the_example_in_the_spec_prompt_is_a_workflow_that_runs() {
        let workflow = Workflow::parse(WORKFLOW_EXAMPLE).unwrap();
        assert_eq!(workflow.tasks.len(), 2);
        assert_eq!(workflow.tasks[1].depends_on, ["api"]);
        let prompt = spec_prompt("Users can log in");
        assert!(prompt.contains("workflow.toml"));
        assert!(prompt.contains("```toml\nname = \"Add login\""));
        assert!(prompt.ends_with("Specification:\n\nUsers can log in"));
    }

    #[test]
    fn every_agent_id_names_its_own_agent() {
        for kind in AgentKind::ALL {
            assert_eq!(agent_named(agent_id(kind)), Some(kind), "{kind:?}");
            assert_eq!(
                agent_named(&agent_id(kind).to_ascii_uppercase()),
                Some(kind)
            );
        }
        assert_eq!(agent_named("gemini"), None);
    }

    #[test]
    fn long_summaries_are_cut_without_splitting_a_character() {
        assert_eq!(truncated("short"), "short");
        let long = "é".repeat(SUMMARY_LIMIT + 10);
        let cut = truncated(&long);
        assert_eq!(cut.chars().count(), SUMMARY_LIMIT + 1);
        assert!(cut.ends_with('…'));
    }
}
