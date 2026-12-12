//! Carries out a workflow written as TOML: each task becomes a chat in its own worktree, started
//! as soon as the tasks it waits for are done and branched from their results.

use crate::{
    AgentChatSettings, AgentKind,
    agent_panel::{chat_roots, create_session_in_worktree_from, open_chat, store_for},
    scratch_repo::ScratchRepo,
    session::{AgentSession, AgentStore, RunSettings, SessionEvent},
    turn_history,
};
use agent_harness::{PermissionMode, ReasoningLevel};
use collections::HashMap;
use editor::Editor;
use gpui::{
    App, AppContext as _, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    Global, InteractiveElement as _, IntoElement, ParentElement, Render, StatefulInteractiveElement as _,
    Styled, Subscription, TaskExt as _, WeakEntity, Window, div, px,
};
use i18n::t;
use orchestrator::{
    Request, Run, Status, TaskResult, TaskSettings, TaskSpec, Workflow, requests_directory, take_requests,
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
    /// Whether the tasks work in worktrees of the run's scratchpad (see [`ScratchRepo`]) rather
    /// than of the project's repository. Decided before the first task starts.
    in_scratch: Option<bool>,
    /// Where the tasks will work is being decided (and the project copied into the scratchpad
    /// if it comes to that); no task starts until it is.
    preparing: bool,
    /// Why the project could not be copied into the scratchpad: every task fails with it.
    snapshot_error: Option<String>,
    /// The files of each running task that merging what it builds on left with conflict
    /// markers, for it to resolve.
    conflicted: HashMap<String, Vec<String>>,
    /// Messages for each running task, given to it when its current turn ends (see
    /// [`Self::turn_ended`]): sent to a busy chat they would only be queued, and the task would
    /// count as done before reading them.
    inbox: HashMap<String, Vec<String>>,
    /// How many turns each running task took to read its messages, at most [`MESSAGE_TURNS`].
    message_turns: HashMap<String, u32>,
    _subscriptions: Vec<Subscription>,
}

/// The most extra turns a task takes to read messages, so tasks cannot keep each other going.
const MESSAGE_TURNS: u32 = 3;

pub(crate) fn show(workspace: &mut Workspace, message: String, cx: &mut Context<Workspace>) {
    workspace.show_toast(
        Toast::new(NotificationId::unique::<WorkflowToast>(), message).autohide(),
        cx,
    );
}

/// A run started from a diagram tells how it goes on the diagram's canvas, not in toasts.
fn reported_on_canvas(run: &Run) -> bool {
    run.source
        .as_deref()
        .is_some_and(|source| source.starts_with("diagram:"))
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

/// Puts the task's own model, effort, permission and options on the chat made for it, before
/// its prompt is sent: model and effort are launch flags. A value the agent does not know is
/// left out, and so is what the task does not set. Not remembered as the default of new chats.
fn apply_task_settings(session: &Entity<AgentSession>, task: &TaskSettings, cx: &mut App) {
    if task.is_empty() {
        return;
    }
    session.update(cx, |session, cx| {
        session.pin_settings(|settings| task_run_settings(task, settings), cx)
    });
}

/// `settings` with what `task` sets, as [`apply_task_settings`] applies it.
pub(crate) fn task_run_settings(task: &TaskSettings, settings: &mut RunSettings) {
    fn parse<T: serde::de::DeserializeOwned>(text: &str) -> Option<T> {
        serde_json::from_value(serde_json::Value::String(text.to_string())).ok()
    }
    if let Some(model) = task.model.as_ref().filter(|model| !model.is_empty()) {
        settings.model = Some(model.clone());
    }
    if let Some(effort) = task.effort.as_deref().and_then(parse::<ReasoningLevel>) {
        settings.reasoning = Some(effort);
    }
    if let Some(permission) = task.permission.as_deref().and_then(parse::<PermissionMode>) {
        settings.permission = permission;
    }
    for (option, choice) in &task.options {
        settings
            .options
            .insert(option.clone(), serde_json::Value::String(choice.clone()));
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
    if let Some((from, result, round)) = run.loop_feedback(id) {
        prompt.push_str(&format!(
            "This is round {round} of a loop in the workflow: the tasks from you through task \
             `{from}` run again, and your working directory holds the code as `{from}` left it. \
             What `{from}` said at the end of the last round:\n\n## Task `{from}`\n{}\n\n",
            result.summary.trim()
        ));
    }
    if let Some((repeat, round)) = run.closing_round(id) {
        let rounds = repeat.rounds();
        if round < rounds {
            prompt.push_str(&format!(
                "You close round {round} of at most {rounds} of a loop: when you are done, the \
                 tasks from `{}` through you run again with your final reply as feedback.",
                repeat.to
            ));
            let stop_when = repeat.stop_when.trim();
            if !stop_when.is_empty() {
                prompt.push_str(&format!(
                    " If no other round is needed, include `{stop_when}` in your final reply."
                ));
            }
            prompt.push_str("\n\n");
        } else {
            prompt.push_str(&format!(
                "You close the last round ({round} of {rounds}) of a loop: the workflow goes on \
                 after you.\n\n"
            ));
        }
    }
    let failures = run.failed_before(id);
    if !failures.is_empty() {
        prompt.push_str(
            "These tasks of the workflow ran before you and failed; their changes are not in your \
             working directory. Take it into account:\n\n",
        );
        for (earlier, error) in failures {
            prompt.push_str(&format!("## Task `{earlier}` failed\n{}\n\n", error.trim()));
        }
    }
    let siblings = run.workflow.siblings(id);
    if !siblings.is_empty() && !task.coordinator {
        let (command, run_path) = (command.display(), run_path.display());
        let names: Vec<String> = siblings.iter().map(|sibling| format!("`{sibling}`")).collect();
        prompt.push_str(&format!(
            "Other tasks of this workflow may be working at the same time as you: {}. Each of \
             you works in a copy of its own, so you cannot overwrite each other's files; your \
             work is merged afterwards. When you change something another task likely touches \
             too (rename a function, move a file, change a shared type), tell it, then carry on \
             without waiting for a reply:\n\
             - `{command} message {run_path} --from {id} --to TASK --text \"...\"` sends a message to a running task.\n\
             - `{command} status {run_path}` shows every task and its state.\n\n",
            names.join(", ")
        ));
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

/// The folder a run copies or branches from: the project's first folder. `None` with no folder
/// open (the chats then fall back to the home folder) or when the folder is the home folder or
/// the root of the disk, too big to copy: the tasks then start in an empty scratchpad.
fn project_folder(project: &Entity<Project>, cx: &App) -> Option<PathBuf> {
    let folder = project
        .read(cx)
        .visible_worktrees(cx)
        .next()
        .map(|worktree| worktree.read(cx).abs_path().to_path_buf())?;
    is_project_folder(&folder).then_some(folder)
}

fn is_project_folder(folder: &Path) -> bool {
    folder.parent().is_some() && folder != paths::home_dir().as_path()
}

/// When a turn of task `id` ends: the messages left for it, as the prompt of one more turn, while
/// it has had fewer than [`MESSAGE_TURNS`] such turns. `None` means the task is done, and its
/// inbox and count are cleared.
fn next_message_turn(
    inbox: &mut HashMap<String, Vec<String>>,
    turns: &mut HashMap<String, u32>,
    id: &str,
) -> Option<String> {
    let taken = turns.get(id).copied().unwrap_or(0);
    let messages = inbox.remove(id).filter(|messages| !messages.is_empty());
    match messages {
        Some(messages) if taken < MESSAGE_TURNS => {
            turns.insert(id.to_string(), taken + 1);
            Some(format!(
                "{}\n\n---\n\nTake these messages into account in your work, then end with \
                 your final report again.",
                messages.join("\n\n---\n\n")
            ))
        }
        _ => {
            turns.remove(id);
            None
        }
    }
}

/// What a task whose start merged conflicting results is told first: the files with conflict
/// markers, and the tasks whose work met there.
fn conflict_note(run: &Run, id: &str, files: &[String]) -> String {
    let tasks: Vec<String> = run
        .dependency_results(id)
        .into_iter()
        .map(|(dependency, _)| format!("`{dependency}`"))
        .collect();
    let files: Vec<String> = files.iter().map(|file| format!("`{file}`")).collect();
    format!(
        "Before your task: the tasks {} worked in parallel and changed the same lines, so merging \
         their work left conflict markers (<<<<<<<, =======, >>>>>>>) in {}. Resolve them first, \
         keeping what each task meant (their reports are below), and remove every marker: the \
         task fails if one is left.\n\n",
        tasks.join(", "),
        files.join(", ")
    )
}

/// The command that comes with Crab for coordinators, next to its own executable.
fn workflow_command() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|executable| Some(executable.parent()?.join("crab-workflow")))
        .unwrap_or_else(|| PathBuf::from("crab-workflow"))
}

/// What a finished run says: how many tasks were done, failed and never started, then why the
/// first failed task (in the workflow's order) failed, and how many more did.
fn ended_message(run: &Run) -> String {
    let (done, total) = run.progress();
    let failures: Vec<(&str, &str)> = run
        .workflow
        .tasks
        .iter()
        .filter_map(|task| {
            let state = run.states.get(&task.id)?;
            (state.status == Status::Failed)
                .then(|| (task.id.as_str(), state.error.as_deref().unwrap_or_default()))
        })
        .collect();
    let mut message = t!(
        "Workflow '{name}' ended: {done} of {total} tasks done, {failed} failed, {stuck} never started",
        name = run.workflow.name.clone(),
        done = done,
        total = total,
        failed = failures.len(),
        stuck = run.stuck().len()
    )
    .to_string();
    if let Some((task, error)) = failures.first() {
        message.push_str(". ");
        message.push_str(
            &t!(
                "Task '{task}' failed: {error}",
                task = task.to_string(),
                error = error.to_string()
            )
            .to_string(),
        );
        if failures.len() > 1 {
            message.push(' ');
            message.push_str(
                &t!("({count} more failed)", count = failures.len() - 1).to_string(),
            );
        }
    }
    message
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
    mut run: Run,
    cx: &mut Context<Workspace>,
) -> Option<Entity<Driver>> {
    run.started_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|elapsed| elapsed.as_secs());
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
    if !reported_on_canvas(&run) {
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
    }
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
        in_scratch: None,
        preparing: false,
        snapshot_error: None,
        conflicted: HashMap::default(),
        inbox: HashMap::default(),
        message_turns: HashMap::default(),
        _subscriptions: Vec::new(),
    });
    if !cx.has_global::<Drivers>() {
        cx.set_global(Drivers::default());
    }
    cx.global_mut::<Drivers>().0.push(driver.clone());
    driver.update(cx, |driver, cx| {
        driver.advance(cx);
        // Only a workflow with a coordinator, or with tasks that run side by side and may
        // message each other, is asked for things while it runs.
        let workflow = &driver.run.workflow;
        if workflow
            .tasks
            .iter()
            .any(|task| task.coordinator || !workflow.siblings(&task.id).is_empty())
        {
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

/// How often the requests tasks left are looked at.
const REQUEST_INTERVAL: Duration = Duration::from_secs(2);

impl Driver {
    /// Where the run is saved.
    pub(crate) fn run_path(&self) -> &Path {
        &self.run_path
    }

    fn toast(&self, message: String, cx: &mut Context<Self>) {
        if reported_on_canvas(&self.run) {
            return;
        }
        self.workspace
            .update(cx, |workspace, cx| show(workspace, message, cx))
            .log_err();
    }

    fn save(&self, cx: &mut Context<Self>) {
        self.run.save(&self.run_path).log_err();
        cx.notify();
    }

    /// Sets what the user wrote about the run, and saves it.
    pub(crate) fn set_note(&mut self, note: Option<String>, cx: &mut Context<Self>) {
        self.run.note = note;
        self.save(cx);
    }

    /// Ends the run at the user's request: the running agents are stopped and nothing more
    /// starts (see [`Run::stop`]).
    pub(crate) fn stop(&mut self, cx: &mut Context<Self>) {
        if self.run.is_finished() {
            return;
        }
        let running: Vec<Entity<AgentSession>> = self
            .chats
            .iter()
            .filter(|(id, _)| self.run.status(id) == Some(Status::Running))
            .map(|(_, session)| session.clone())
            .collect();
        self.run.stop();
        // Their chats stopping late must not count as failures of their own.
        self.active.clear();
        self.inbox.clear();
        self.message_turns.clear();
        for session in running {
            session.update(cx, |session, cx| session.stop(cx));
        }
        self.save(cx);
        self.toast(ended_message(&self.run), cx);
    }

    /// Starts every task that may start, and says so when nothing more can happen. Before the
    /// first one it decides where tasks work (see [`Self::prepare`]).
    fn advance(&mut self, cx: &mut Context<Self>) {
        // A stopped run said it ended when it was stopped.
        if self.run.stopped {
            self.save(cx);
            return;
        }
        if !self.run.ready().is_empty() && self.needs_preparing() {
            self.prepare(cx);
            return;
        }
        let ready: Vec<TaskSpec> = self.run.ready().into_iter().cloned().collect();
        for task in ready {
            if self.run.start(&task.id).is_ok() {
                self.launch(task, cx);
            }
        }
        self.save(cx);
        if self.run.is_finished() {
            // One toast at a time: this one replaces a failure's, so it says why itself.
            self.toast(ended_message(&self.run), cx);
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
                Ok(Request::Message { to, text, from }) => {
                    if self.chats.contains_key(&to)
                        && self.run.status(&to) == Some(Status::Running)
                    {
                        let text = match from {
                            Some(from) => format!(
                                "Message from task `{from}` of the workflow, which works in \
                                 parallel with you (no reply needed unless it asks):\n\n{text}"
                            ),
                            None => text,
                        };
                        self.inbox.entry(to).or_default().push(text);
                        Ok(())
                    } else {
                        Err(format!("task `{to}` is not running"))
                    }
                }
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
        // A task a loop went back to starts from what the loop's last task left, which already
        // holds what it builds on: merging those again changes nothing.
        let mut commits: Vec<String> = self
            .run
            .loop_feedback(&task.id)
            .map(|(_, result, _)| result.commit.clone())
            .into_iter()
            .collect();
        for (_, result) in self.run.dependency_results(&task.id) {
            if !commits.contains(&result.commit) {
                commits.push(result.commit.clone());
            }
        }
        let prompt = task_prompt(&self.run, &task.id, &self.run_path, &workflow_command());
        if self.in_scratch == Some(true) {
            match (self.run.scratch_base.clone(), self.snapshot_error.clone()) {
                (Some(base), _) => self.launch_in_scratch(task, kind, prompt, base, commits, cx),
                (None, error) => self.fail(
                    &task.id,
                    error.unwrap_or_else(|| "the project was not copied yet".into()),
                    cx,
                ),
            }
            return;
        }
        let creating = create_session_in_worktree_from(
            self.project.clone(),
            self.store.clone(),
            kind,
            commits,
            cx,
        );
        cx.spawn(async move |this, cx| {
            let created = creating.await;
            this.update(cx, |this, cx| this.created(task, prompt, created, cx))
                .log_err();
        })
        .detach();
    }

    /// Starts the task in the chat made for it. When merging what it builds on conflicted, the
    /// task resolves the conflicts first: it is told which files hold markers, and it fails if
    /// it leaves any (see [`Self::record_result`]).
    fn created(
        &mut self,
        task: TaskSpec,
        prompt: String,
        created: anyhow::Result<(Entity<AgentSession>, Vec<String>)>,
        cx: &mut Context<Self>,
    ) {
        // The run was stopped while the chat was being made: it never gets the prompt.
        if self.run.status(&task.id) != Some(Status::Running) {
            return;
        }
        match created {
            Ok((session, conflicted)) => {
                apply_task_settings(&session, &task.settings, cx);
                let prompt = if conflicted.is_empty() {
                    self.conflicted.remove(&task.id);
                    prompt
                } else {
                    let note = conflict_note(&self.run, &task.id, &conflicted);
                    self.conflicted.insert(task.id.clone(), conflicted);
                    format!("{note}{prompt}")
                };
                self.watch(task, prompt, session, cx)
            }
            Err(error) => self.fail(&task.id, format!("{error:#}"), cx),
        }
    }

    /// Whether tasks still wait for [`Self::prepare`].
    fn needs_preparing(&self) -> bool {
        match self.in_scratch {
            None => true,
            Some(true) => self.run.scratch_base.is_none() && self.snapshot_error.is_none(),
            Some(false) => false,
        }
    }

    fn scratch(&self) -> ScratchRepo {
        ScratchRepo::new(
            orchestrator::scratch_root(paths::data_dir()).join(orchestrator::scratch_key(
                self.run.source.as_deref(),
                &self.run_path,
            )),
        )
    }

    fn run_name(&self) -> String {
        self.run_path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_else(|| "run".into())
    }

    /// Decides, once per run, where its tasks work, then starts them. A project whose folder has
    /// a git commit (asked of git on disk: the app's view of the repository may still be loading)
    /// gives worktrees of its own repository. Otherwise, or with no folder open, the project is
    /// copied into the run's scratchpad and the tasks work there; a run resumed from a scratchpad
    /// stays in it. A copy that fails fails the tasks that were to start, with its reason.
    fn prepare(&mut self, cx: &mut Context<Self>) {
        if self.preparing {
            return;
        }
        self.preparing = true;
        let resumed = self.run.scratch_base.is_some();
        let scratch = self.scratch();
        let project = project_folder(&self.project, cx);
        let deciding = cx.background_spawn(async move {
            if resumed {
                return Ok(Some(None));
            }
            if let Some(project) = &project
                && turn_history::run_git(project, None, &["rev-parse", "--verify", "--quiet", "HEAD"])
                    .await
                    .is_ok()
            {
                return Ok(None);
            }
            scratch.snapshot(project.as_deref()).await.map(|base| Some(Some(base)))
        });
        cx.spawn(async move |this, cx| {
            // `None`: the project's repository; `Some(base)`: the scratchpad, copied at `base`
            // (`None` for a resumed run, which has its base already).
            let decided: anyhow::Result<Option<Option<String>>> = deciding.await;
            this.update(cx, |this, cx| {
                this.preparing = false;
                match decided {
                    Ok(None) => this.in_scratch = Some(false),
                    Ok(Some(base)) => {
                        this.in_scratch = Some(true);
                        if let Some(base) = base {
                            this.run.scratch_base = Some(base);
                        }
                    }
                    Err(error) => {
                        this.in_scratch = Some(true);
                        this.snapshot_error = Some(format!("{error:#}"));
                    }
                }
                this.advance(cx);
            })
            .log_err();
        })
        .detach();
    }

    /// [`Self::launch`] in the scratchpad: a worktree from the first result the task builds on
    /// (else the snapshot), with the other results merged in.
    fn launch_in_scratch(
        &mut self,
        task: TaskSpec,
        kind: AgentKind,
        prompt: String,
        snapshot: String,
        commits: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        let scratch = self.scratch();
        let run_name = self.run_name();
        let store = self.store.clone();
        let project_root = chat_roots(&self.project, cx)
            .into_iter()
            .next()
            .unwrap_or_else(|| paths::home_dir().clone());
        let prompt = if project_folder(&self.project, cx).is_some() {
            format!(
                "Your working directory is a copy of the project made for this workflow; what \
                 you change there does not reach the project itself.\n\n{prompt}"
            )
        } else {
            format!(
                "Your working directory is a folder made for this workflow; it holds only what \
                 the tasks before you left there.\n\n{prompt}"
            )
        };
        cx.spawn(async move |this, cx| {
            let created: anyhow::Result<(Entity<AgentSession>, Vec<String>)> = async {
                let mut commits = commits.into_iter();
                let base = commits.next().unwrap_or(snapshot);
                let (path, branch) = scratch.add_worktree(&run_name, &task.id, &base).await?;
                let conflicted = turn_history::merge_keeping_conflicts(&path, commits).await?;
                // After merges the chat counts from the merge, so what it leaves descends from
                // both sides.
                let base = turn_history::merged_head(&path).await?;
                let session = store.update(cx, |store, cx| {
                    store.create_session_in(
                        kind,
                        path,
                        Some(project_root),
                        Some(branch),
                        Some(base),
                        cx,
                    )
                });
                Ok((session, conflicted))
            }
            .await;
            this.update(cx, |this, cx| this.created(task, prompt, created, cx))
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
        self.run.set_prompt(&id, prompt.clone()).log_err();
        self.save(cx);
        let subscription = cx.subscribe(&session, move |this, _, event: &SessionEvent, cx| {
            if this.active.get(&id) != Some(&watched.entity_id()) {
                return;
            }
            match event {
                SessionEvent::Finished { errored: true } => {
                    // The chat's own error says why, such as an agent that is not installed.
                    let error = watched
                        .read(cx)
                        .last_error()
                        .unwrap_or_else(|| "the agent stopped with an error".into());
                    this.fail(&id, error, cx)
                }
                SessionEvent::Finished { errored: false } => this.turn_ended(&id, &watched, cx),
                SessionEvent::Stopped => this.fail(&id, "stopped by the user".into(), cx),
                _ => {}
            }
        });
        self._subscriptions.push(subscription);
        session.update(cx, |session, cx| session.send_message(prompt, cx));
    }

    /// A turn of task `id` ended well. Messages left for it while it worked are given to it in
    /// one more turn (up to [`MESSAGE_TURNS`]); otherwise the task is done.
    fn turn_ended(&mut self, id: &str, session: &Entity<AgentSession>, cx: &mut Context<Self>) {
        if self.run.status(id) != Some(Status::Running) {
            return;
        }
        match next_message_turn(&mut self.inbox, &mut self.message_turns, id) {
            Some(text) => session.update(cx, |session, cx| session.send_message(text, cx)),
            None => self.complete(id, session, cx),
        }
    }

    /// Saves what the task's worktree holds, so the tasks after it can start from it.
    fn complete(&mut self, id: &str, session: &Entity<AgentSession>, cx: &mut Context<Self>) {
        if self.run.status(id) != Some(Status::Running) {
            return;
        }
        self.active.remove(id);
        let reply = session.read(cx).last_reply(cx).unwrap_or_default();
        // Read from the whole reply: the stop words may come after where the summary is cut.
        let stop = self
            .run
            .closing_round(id)
            .is_some_and(|(repeat, _)| repeat.says_stop(&reply));
        let summary = truncated(&reply);
        let (worktree, session_id, base) = {
            let metadata = session.read(cx).metadata();
            (
                metadata.cwd.clone(),
                metadata.id.clone(),
                metadata.base_commit.clone(),
            )
        };
        let id = id.to_string();
        let conflicted = self.conflicted.remove(&id).unwrap_or_default();
        let saving = cx.background_spawn(async move {
            let left = turn_history::still_conflicted(&worktree, &conflicted);
            anyhow::ensure!(
                left.is_empty(),
                "conflict markers are left in {}",
                left.join(", ")
            );
            let commit = turn_history::snapshot_commit(
                &worktree,
                &session_id,
                base.as_deref(),
                "Result of a workflow task",
            )
            .await?;
            // Where both commits stay readable once the worktree is gone, for the files the
            // task changed (see `task_file_changes`).
            let repository = turn_history::git_common_directory(&worktree).await.log_err();
            anyhow::Ok((commit, base, repository))
        });
        cx.spawn(async move |this, cx| {
            let saved = saving.await;
            this.update(cx, |this, cx| match saved {
                Ok((commit, base, repository)) => {
                    this.run
                        .set_result(
                            &id,
                            TaskResult {
                                commit,
                                summary,
                                stop,
                                base,
                                repository,
                            },
                        )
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
        self.inbox.remove(id);
        self.message_turns.remove(id);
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

    #[test]
    fn a_task_sets_the_model_effort_permission_and_options_of_its_chat() {
        let mut settings = RunSettings {
            model: Some("sonnet".into()),
            ..RunSettings::default()
        };
        task_run_settings(&TaskSettings::default(), &mut settings);
        assert_eq!(settings.model.as_deref(), Some("sonnet"), "nothing set, nothing changed");

        let task = TaskSettings {
            model: Some("opus".into()),
            effort: Some("xhigh".into()),
            permission: Some("full_access".into()),
            options: [("agent".to_string(), "build".to_string())].into(),
        };
        task_run_settings(&task, &mut settings);
        assert_eq!(settings.model.as_deref(), Some("opus"));
        assert_eq!(settings.reasoning, Some(ReasoningLevel::XHigh));
        assert_eq!(settings.permission, PermissionMode::FullAccess);
        assert_eq!(settings.options.get("agent"), Some(&serde_json::json!("build")));

        // What the agent doesn't know is left as it was.
        let unknown = TaskSettings {
            effort: Some("loud".into()),
            permission: Some("whatever".into()),
            ..TaskSettings::default()
        };
        task_run_settings(&unknown, &mut settings);
        assert_eq!(settings.reasoning, Some(ReasoningLevel::XHigh));
        assert_eq!(settings.permission, PermissionMode::FullAccess);
    }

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
    fn a_run_that_ended_says_why_its_first_task_failed() {
        let mut run = run();
        run.start("api").unwrap();
        run.fail("api", "This project is not a git repository.").unwrap();
        assert!(run.is_finished());
        assert_eq!(
            ended_message(&run),
            "Workflow 'w' ended: 0 of 2 tasks done, 1 failed, 1 never started. \
             Task 'api' failed: This project is not a git repository."
        );

        let mut two = Run::new(
            Workflow::parse(
                "name = \"w\"\n[[task]]\nid = \"a\"\nprompt = \"x\"\n\
                 [[task]]\nid = \"b\"\nprompt = \"y\"\n",
            )
            .unwrap(),
        )
        .unwrap();
        for id in ["a", "b"] {
            two.start(id).unwrap();
            two.fail(id, format!("{id} broke")).unwrap();
        }
        assert!(
            ended_message(&two).ends_with("Task 'a' failed: a broke (1 more failed)"),
            "{}",
            ended_message(&two)
        );

        let mut fine = Run::new(
            Workflow::parse("name = \"w\"\n[[task]]\nid = \"a\"\nprompt = \"x\"\n").unwrap(),
        )
        .unwrap();
        fine.start("a").unwrap();
        fine.finish("a").unwrap();
        assert_eq!(
            ended_message(&fine),
            "Workflow 'w' ended: 1 of 1 tasks done, 0 failed, 0 never started"
        );
    }

    #[test]
    fn a_task_after_a_failed_one_is_told_why_it_failed() {
        let mut run = Run::new(
            Workflow::parse(
                "name = \"w\"\n[[task]]\nid = \"api\"\nprompt = \"write the api\"\n\
                 [[task]]\nid = \"report\"\nprompt = \"report\"\nafter = [\"api\"]\n",
            )
            .unwrap(),
        )
        .unwrap();
        run.start("api").unwrap();
        run.fail("api", "tests did not pass").unwrap();
        let prompt = task_prompt(
            &run,
            "report",
            Path::new("/runs/one.json"),
            Path::new("/bin/crab-workflow"),
        );
        assert!(prompt.contains("## Task `api` failed\ntests did not pass\n"), "{prompt}");
        assert!(prompt.ends_with("Your task:\nreport"));
    }

    #[test]
    fn the_home_folder_and_the_root_are_not_copied_into_a_run() {
        assert!(!is_project_folder(paths::home_dir()));
        assert!(!is_project_folder(Path::new("/")));
        assert!(is_project_folder(&paths::home_dir().join("project")));
    }

    #[test]
    fn messages_left_during_a_turn_get_a_turn_of_their_own_a_few_times_at_most() {
        let mut inbox: HashMap<String, Vec<String>> = HashMap::default();
        let mut turns = HashMap::default();
        assert_eq!(next_message_turn(&mut inbox, &mut turns, "ui"), None, "no mail: done");

        for round in 1..=MESSAGE_TURNS {
            inbox
                .entry("ui".into())
                .or_default()
                .extend([format!("first {round}"), format!("second {round}")]);
            let prompt = next_message_turn(&mut inbox, &mut turns, "ui").expect("one more turn");
            assert!(prompt.starts_with(&format!("first {round}\n\n---\n\nsecond {round}")));
        }
        inbox.entry("ui".into()).or_default().push("again".into());
        assert_eq!(
            next_message_turn(&mut inbox, &mut turns, "ui"),
            None,
            "after {MESSAGE_TURNS} extra turns the task is done"
        );
        assert!(inbox.is_empty() && turns.is_empty());
    }

    #[test]
    fn a_task_that_merged_conflicting_work_is_told_to_resolve_it_first() {
        let mut run = Run::new(
            Workflow::parse(
                "name = \"w\"\n[[task]]\nid = \"api\"\nprompt = \"api\"\n\
                 [[task]]\nid = \"ui\"\nprompt = \"ui\"\n\
                 [[task]]\nid = \"ship\"\nprompt = \"ship\"\ndepends_on = [\"api\", \"ui\"]\n",
            )
            .unwrap(),
        )
        .unwrap();
        for id in ["api", "ui"] {
            run.start(id).unwrap();
            run.set_result(
                id,
                TaskResult {
                    commit: format!("{id}-1"),
                    summary: format!("{id} done"),
                    ..Default::default()
                },
            )
            .unwrap();
            run.finish(id).unwrap();
        }
        let note = conflict_note(&run, "ship", &["src/main.rs".into()]);
        assert!(note.contains("the tasks `api`, `ui` worked in parallel"), "{note}");
        assert!(note.contains("conflict markers (<<<<<<<, =======, >>>>>>>) in `src/main.rs`"));
        // `ship` waits for both: it has no siblings to message.
        let prompt =
            task_prompt(&run, "ship", Path::new("/runs/one.json"), Path::new("/bin/crab-workflow"));
        assert!(!prompt.contains("at the same time"), "{prompt}");
        assert_eq!(run.workflow.siblings("api"), ["ui"]);
    }

    #[test]
    fn the_tasks_of_a_loop_are_told_about_it() {
        let mut run = Run::new(
            Workflow::parse(
                "name = \"w\"\n[[task]]\nid = \"write\"\nprompt = \"write\"\n\
                 [[task]]\nid = \"review\"\nprompt = \"review\"\ndepends_on = [\"write\"]\n\
                 [[loop]]\nfrom = \"review\"\nto = \"write\"\nrounds = 2\nstop_when = \"LGTM\"\n",
            )
            .unwrap(),
        )
        .unwrap();
        let prompt_of = |run: &Run, id: &str| {
            task_prompt(run, id, Path::new("/runs/one.json"), Path::new("/bin/crab-workflow"))
        };
        assert_eq!(prompt_of(&run, "write"), "write", "round 1 has no feedback");
        let finish = |run: &mut Run, id: &str, summary: &str| {
            run.start(id).unwrap();
            run.set_result(
                id,
                TaskResult {
                    commit: format!("{id}-1"),
                    summary: summary.into(),
                    ..Default::default()
                },
            )
            .unwrap();
            run.finish(id).unwrap();
        };
        finish(&mut run, "write", "wrote it");
        let review = prompt_of(&run, "review");
        assert!(review.contains("round 1 of at most 2"), "{review}");
        assert!(review.contains("include `LGTM` in your final reply"), "{review}");

        finish(&mut run, "review", "rename the function");
        let write = prompt_of(&run, "write");
        assert!(write.contains("This is round 2 of a loop"), "{write}");
        assert!(write.contains("## Task `review`\nrename the function\n"), "{write}");
        assert!(write.ends_with("Your task:\nwrite"));
        finish(&mut run, "write", "renamed");
        let review = prompt_of(&run, "review");
        assert!(review.contains("the last round (2 of 2)"), "{review}");
        assert!(!review.contains("LGTM"), "{review}");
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
                ..Default::default()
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
        // Side by side with the lead, the worker may message it, but not add tasks.
        let worker = prompt_of("worker");
        assert!(!worker.contains("add-task"), "{worker}");
        assert!(worker.contains("at the same time as you: `lead`"), "{worker}");
        assert!(worker.contains("message /runs/one.json --from worker --to TASK"), "{worker}");
        assert!(worker.ends_with("Your task:\ndo it"));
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
