//! Carries out a workflow written as TOML: each task becomes a chat in its own worktree, started
//! as soon as the tasks it waits for are done and branched from their results.

use crate::{
    AgentChatSettings, AgentKind,
    agent_panel::{
        agent_chat_enabled, chat_roots, create_session_in_worktree_from, open_chat, store_for,
    },
    scratch_repo::ScratchRepo,
    session::{AgentSession, AgentStore, RunSettings, SessionEvent, WORKFLOW_RUNS_DIRECTORY},
    turn_history, workflow_worktrees,
};
use agent_harness::{Interruption, InterruptionCause, PermissionMode, ReasoningLevel};
use collections::{HashMap, HashSet};
use editor::Editor;
use gpui::{
    App, AppContext as _, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    Global, InteractiveElement as _, IntoElement, ParentElement, Render, StatefulInteractiveElement as _,
    Styled, Subscription, TaskExt as _, WeakEntity, Window, div, px,
};
use i18n::t;
use orchestrator::{
    Pause, PauseCause, Request, Run, Status, TaskResult, TaskSettings, TaskSpec, Workflow,
    requests_directory, take_requests, write_result,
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
pub(crate) struct Drivers(Vec<Entity<Driver>>);

impl Global for Drivers {}

impl Drivers {
    /// The runs carried out since the app started, with where each is saved, the last one first.
    pub(crate) fn runs(cx: &App) -> Vec<(&Path, &Run)> {
        cx.try_global::<Drivers>()
            .into_iter()
            .flat_map(|drivers| drivers.0.iter().rev())
            .map(|driver| {
                let driver = driver.read(cx);
                (driver.run_path.as_path(), &driver.run)
            })
            .collect()
    }
}

/// What a chat's worktree holds, kept as a commit.
struct SavedWork {
    commit: String,
    /// Where the commit stays readable once the worktree is gone, for the files the task changed
    /// (see `task_file_changes`).
    repository: Option<PathBuf>,
    head: Option<String>,
}

async fn save_work(
    worktree: &Path,
    chat: &str,
    base: Option<&str>,
    from_head: bool,
) -> anyhow::Result<SavedWork> {
    let message = "Result of a workflow task";
    let commit = if from_head {
        turn_history::snapshot_from_head(worktree, chat, message).await?
    } else {
        turn_history::snapshot_commit(worktree, chat, base, message).await?
    };
    Ok(SavedWork {
        commit,
        repository: turn_history::git_common_directory(worktree).await.log_err(),
        head: turn_history::merged_head(worktree).await.log_err(),
    })
}

/// What the tasks after one are told of it once its user went on in its chat: they need what it
/// first reported as well as what changed since.
fn later_summary(summary: &str, reply: &str) -> String {
    if reply.is_empty() || summary == truncated(reply) {
        return summary.to_string();
    }
    format!(
        "{summary}\n\nThe user then went on with this task. What it reported last, which counts \
         where the two differ:\n{}",
        truncated(reply)
    )
}

/// Gives done task `id` of the ended run saved at `run_path` what its chat, `session`, holds now
/// as its result, and runs the tasks after it again.
pub(crate) fn use_new_result(
    workspace: &mut Workspace,
    run_path: PathBuf,
    id: String,
    session: Entity<AgentSession>,
    cx: &mut Context<Workspace>,
) -> gpui::Task<anyhow::Result<()>> {
    let reply = session.read(cx).last_reply(cx).unwrap_or_default();
    let metadata = session.read(cx).metadata();
    let (chat, worktree, base) = (
        metadata.id.clone(),
        metadata.cwd.clone(),
        metadata.base_commit.clone(),
    );
    let project_root = metadata.project_root().to_path_buf();
    let in_project = chat_roots(workspace.project(), cx).contains(&project_root);
    let saving =
        cx.background_spawn(
            async move { save_work(&worktree, &chat, base.as_deref(), false).await },
        );
    cx.spawn(async move |workspace, cx| {
        let work = saving.await?;
        workspace.update(cx, |workspace, cx| {
            let use_it = |run: &mut Run| {
                let earlier = run
                    .states
                    .get(&id)
                    .and_then(|state| state.result.clone())
                    .unwrap_or_default();
                let result = TaskResult {
                    summary: later_summary(&earlier.summary, &reply),
                    commit: work.commit,
                    repository: work.repository.or(earlier.repository),
                    head: work.head.or(earlier.head),
                    ..earlier
                };
                run.use_result(&id, result)
            };
            let driver = cx.try_global::<Drivers>().and_then(|drivers| {
                drivers
                    .0
                    .iter()
                    .find(|driver| driver.read(cx).run_path == run_path)
                    .cloned()
            });
            if let Some(driver) = driver {
                return driver.update(cx, |driver, cx| {
                    use_it(&mut driver.run)?;
                    driver.advance(cx);
                    anyhow::Ok(())
                });
            }
            // The tasks start in the project of this window.
            anyhow::ensure!(
                in_project,
                "open {} in this window first",
                project_root.display()
            );
            let lock = RunLock::take(&run_path)?;
            anyhow::ensure!(lock.is_some(), "the workflow is open in another Crab");
            let mut run = Run::load(&run_path)?;
            if let Some(message) = missing_agent(&run.workflow, cx) {
                anyhow::bail!(message);
            }
            use_it(&mut run)?;
            start_driver(workspace, run, run_path, lock, cx);
            anyhow::Ok(())
        })?
    })
}

pub(crate) struct Driver {
    run: Run,
    run_path: PathBuf,
    _lock: Option<RunLock>,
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
    /// The tasks whose turn ended while subagents they started still work in the background (see
    /// [`Self::wait_for_subagents`]).
    settling: HashMap<String, gpui::Task<()>>,
    /// The paused tasks whose chat is being opened again, after Crab was closed meanwhile.
    reopening: HashSet<String>,
    /// What waits for the coordinator between its turns.
    coordinators: Coordinators,
    /// Removes the worktrees that are not needed once the run has ended.
    cleaning: gpui::Task<()>,
    _subscriptions: Vec<Subscription>,
}

/// The most extra turns a task takes to read messages, so tasks cannot keep each other going.
const MESSAGE_TURNS: u32 = 3;

/// How long an agent that waited for its subagents must do nothing before its task is done. Each
/// one that ends gives the agent a turn of its own, whose first words can take seconds to come.
const SETTLE_DELAY: Duration = Duration::from_secs(10);
/// How often such an agent is looked at.
const SETTLE_INTERVAL: Duration = Duration::from_secs(1);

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
    crate::note_blocks::notes_directory().join(WORKFLOW_RUNS_DIRECTORY)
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
    let never_ran = run.never_ran_before(id);
    if !never_ran.is_empty() {
        let names: Vec<String> = never_ran.iter().map(|task| format!("`{task}`")).collect();
        prompt.push_str(&format!(
            "These tasks never ran, because a task they needed failed: {}.\n\n",
            names.join(", ")
        ));
    }
    if task.integrator {
        prompt.push_str(
            "You integrate this workflow: every other task has ended, and you run last. Their \
             results are above, and the code the finished ones left is merged in your working \
             directory. Check that the pieces fit: resolve any conflict, remove what is \
             duplicated, and make the project build and its tests pass. A task that failed left \
             nothing, so see whether what it was for is missing. End with your report: what each \
             task did, what you had to fix or resolve, and what is still open.\n\n",
        );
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
             - `{command} add-task {run_path} --id ID --title \"...\" --prompt \"...\" [--depends-on a,b] [--agent claude]` \
             adds a task; it starts by itself once what it depends on is done.\n\
             - `{command} message {run_path} --to TASK --text \"...\"` sends a message to a running task.\n\
             You are woken with each result of a task you add; end your turn to wait for them. \
             You are done when you end a turn and none of your tasks is left. End every turn \
             with your full report so far: you do not know which turn is your last, and the \
             reply that ends it is your report.\n\n"
        ));
        let done = added_results(run, id);
        if !done.is_empty() {
            prompt.push_str("These tasks you added are already done and merged:\n\n");
            for (added, result) in done {
                let title = task_title(run, added);
                prompt.push_str(&format!("## Task `{title}`\n{}\n\n", result.summary.trim()));
            }
        }
        let failed: Vec<(&str, &str)> = added_tasks(run, id)
            .filter(|added| run.status(added) == Some(Status::Failed))
            .map(|added| {
                let error = run.states.get(added).and_then(|state| state.error.as_deref());
                (added, error.unwrap_or_default())
            })
            .collect();
        if !failed.is_empty() {
            prompt.push_str("These tasks you added failed:\n\n");
            for (added, error) in failed {
                let title = task_title(run, added);
                prompt.push_str(&format!("## Task `{title}` failed\n{}\n\n", error.trim()));
            }
        }
        let waiting: Vec<String> = added_tasks(run, id)
            .filter(|added| !matches!(run.status(added), Some(Status::Done | Status::Failed)))
            .map(|added| {
                let title = task_title(run, added);
                if title == added {
                    format!("`{added}`")
                } else {
                    format!("`{added}` ({title})")
                }
            })
            .collect();
        if !waiting.is_empty() {
            prompt.push_str(&format!(
                "Still running or waiting, tasks you added: {}. You are woken with each of their \
                 results.\n\n",
                waiting.join(", ")
            ));
        }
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
    let tasks: Vec<String> = start_sources(run, id)
        .into_iter()
        .map(|(task, _)| format!("`{task}`"))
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

/// The most turns a coordinator is woken for, by the results of the tasks it added and by
/// messages. Past it, results are still merged into its working directory, without a turn.
const COORDINATOR_TURNS: u32 = 20;

/// Why the tasks a coordinator added fail when it ends for good.
const COORDINATOR_ENDED: &str = "the coordinator ended";

/// What the driver does next for a coordinator, as [`Coordinators`] decides it.
#[derive(Debug, PartialEq)]
enum CoordinatorStep {
    /// Nothing for now: the coordinator is working, or waits for what it added.
    Nothing,
    /// Merge the results of the done ones among `tasks` into the coordinator's working
    /// directory, then give it a turn with what each of them reported ([`wake_text`]) and
    /// `messages`.
    Wake {
        tasks: Vec<String>,
        messages: Vec<String>,
    },
    /// Merge the results of the done ones among `tasks` without a turn (it had all its turns),
    /// then ask [`Coordinators::merged`] what comes next.
    Merge { tasks: Vec<String> },
    /// The coordinator is done: save its result.
    Complete,
}

/// Where each running coordinator is between its turns. It is woken by every result of a task it
/// added and by messages, and is done only when a turn ends with nothing it added left.
#[derive(Default)]
struct Coordinators {
    /// The added tasks that ended while their coordinator worked, by coordinator, for its next
    /// turn. Ids, not texts: a report names the files merging left with conflicts, known only
    /// once the result is merged, which waits until the coordinator's turn has ended.
    reports: HashMap<String, Vec<String>>,
    /// How many times each coordinator was woken, at most [`COORDINATOR_TURNS`].
    wakes: HashMap<String, u32>,
    /// The coordinators whose turn ended and who wait for what they added.
    idle: HashSet<String>,
}

impl Coordinators {
    /// Added task `task` ended for good, done or failed: its coordinator is woken if it waits,
    /// else the result waits for its turn to end. A coordinator that is not running hears of it
    /// when it starts again (see [`Self::launched`]).
    fn result_arrived(
        &mut self,
        run: &Run,
        task: &str,
        inbox: &mut HashMap<String, Vec<String>>,
    ) -> CoordinatorStep {
        let Some(coordinator) = run.added_by.get(task) else {
            return CoordinatorStep::Nothing;
        };
        if !has_agent(run, coordinator) || run.reported.contains(task) {
            return CoordinatorStep::Nothing;
        }
        let queued = self.reports.entry(coordinator.clone()).or_default();
        if !queued.iter().any(|id| id == task) {
            queued.push(task.to_string());
        }
        self.wake(run, coordinator, inbox)
    }

    /// A message for `coordinator` was left in `inbox`: it is woken if it waits.
    fn message_arrived(
        &mut self,
        run: &Run,
        coordinator: &str,
        inbox: &mut HashMap<String, Vec<String>>,
    ) -> CoordinatorStep {
        self.wake(run, coordinator, inbox)
    }

    fn wake(
        &mut self,
        run: &Run,
        coordinator: &str,
        inbox: &mut HashMap<String, Vec<String>>,
    ) -> CoordinatorStep {
        if self.idle.remove(coordinator) {
            self.next(run, coordinator, inbox)
        } else {
            CoordinatorStep::Nothing
        }
    }

    /// A turn of `coordinator` ended well.
    fn turn_ended(
        &mut self,
        run: &Run,
        coordinator: &str,
        inbox: &mut HashMap<String, Vec<String>>,
    ) -> CoordinatorStep {
        self.idle.remove(coordinator);
        self.next(run, coordinator, inbox)
    }

    /// What a [`CoordinatorStep::Merge`] merged is in the coordinator's working directory.
    fn merged(
        &mut self,
        run: &Run,
        coordinator: &str,
        inbox: &mut HashMap<String, Vec<String>>,
    ) -> CoordinatorStep {
        self.next(run, coordinator, inbox)
    }

    /// Whether `coordinator` may still be woken.
    fn takes_turns(&self, coordinator: &str) -> bool {
        self.wakes.get(coordinator).copied().unwrap_or(0) < COORDINATOR_TURNS
    }

    /// The coordinator is between turns: what waits for it goes out in one turn, or is merged
    /// once it had all its turns (messages it can no longer read are dropped). With nothing
    /// waiting it waits for what it added, or is done.
    fn next(
        &mut self,
        run: &Run,
        coordinator: &str,
        inbox: &mut HashMap<String, Vec<String>>,
    ) -> CoordinatorStep {
        let tasks = self.reports.remove(coordinator).unwrap_or_default();
        let messages = inbox.remove(coordinator).unwrap_or_default();
        if !self.takes_turns(coordinator) {
            if !tasks.is_empty() {
                return CoordinatorStep::Merge { tasks };
            }
        } else if !tasks.is_empty() || !messages.is_empty() {
            *self.wakes.entry(coordinator.to_string()).or_default() += 1;
            return CoordinatorStep::Wake { tasks, messages };
        }
        if run.waits_on_added(coordinator) {
            self.idle.insert(coordinator.to_string());
            CoordinatorStep::Nothing
        } else {
            CoordinatorStep::Complete
        }
    }

    /// Task `id` starts. A coordinator starts afresh: its prompt lists what it added that already
    /// ended (see [`task_prompt`]), which therefore counts as reported, and its wakes count from 0.
    fn launched(&mut self, run: &mut Run, id: &str) {
        if run.workflow.coordinator() != Some(id) {
            return;
        }
        self.forget(id);
        let ended: Vec<String> = added_tasks(run, id)
            .filter(|task| matches!(run.status(task), Some(Status::Done | Status::Failed)))
            .map(str::to_string)
            .collect();
        run.reported.extend(ended);
    }

    fn forget(&mut self, coordinator: &str) {
        self.reports.remove(coordinator);
        self.wakes.remove(coordinator);
        self.idle.remove(coordinator);
    }

    /// Paused task `id` goes on in its chat after Crab was closed: a coordinator is yet to hear
    /// of what ended meanwhile.
    fn reopened(&mut self, run: &Run, id: &str) {
        if run.workflow.coordinator() != Some(id) {
            return;
        }
        let ended = added_tasks(run, id)
            .filter(|task| matches!(run.status(task), Some(Status::Done | Status::Failed)))
            .filter(|task| !run.reported.contains(*task))
            .map(str::to_string)
            .collect();
        self.reports.insert(id.to_string(), ended);
    }
}

/// Whether task `id` has an agent that hears what is left for it: at work, or cut off and to go
/// on in the same chat.
fn has_agent(run: &Run, id: &str) -> bool {
    matches!(run.status(id), Some(Status::Running | Status::Paused))
}

/// What the agent of a task that was cut off is told, in the chat it was cut off in.
const CARRY_ON: &str = "You were cut off before you finished: the service you run on could not \
                        be reached or refused to go on. That is over now. Look at what you had \
                        already done, do not start over, and carry on from there. End with the \
                        report your task asks for.";

/// How long a task whose agent was cut off waits, in minutes, by how many times it was before.
const PAUSE_MINUTES: [u64; 5] = [1, 2, 5, 10, 15];

/// A usage limit is given this long after the time it is said to reset at.
const RESET_MARGIN: Duration = Duration::from_secs(60);

/// When, in milliseconds since the Unix epoch, a task cut off at `now` is worth another go.
fn resume_time(interruption: Interruption, pauses: u32, now: u64) -> Option<u64> {
    let in_minutes = |minutes: u64| now + minutes * 60 * 1_000;
    let waited = PAUSE_MINUTES
        .get(pauses as usize)
        .or(PAUSE_MINUTES.last())
        .copied()
        .unwrap_or(1);
    match interruption.cause {
        InterruptionCause::UsageLimit => Some(
            interruption
                .resets_at
                .and_then(|seconds| u64::try_from(seconds).ok())
                .map(|seconds| seconds.saturating_mul(1_000) + RESET_MARGIN.as_millis() as u64)
                .filter(|at| *at > now)
                .unwrap_or_else(|| in_minutes(15)),
        ),
        InterruptionCause::Network | InterruptionCause::Unavailable => Some(in_minutes(waited)),
        InterruptionCause::SignIn | InterruptionCause::Billing => None,
    }
}

fn pause_cause(cause: InterruptionCause) -> PauseCause {
    match cause {
        InterruptionCause::UsageLimit => PauseCause::UsageLimit,
        InterruptionCause::Network => PauseCause::Network,
        InterruptionCause::Unavailable => PauseCause::Unavailable,
        InterruptionCause::SignIn => PauseCause::SignIn,
        InterruptionCause::Billing => PauseCause::Billing,
    }
}

/// Why a task is paused, and when or how it goes on, in one line.
pub fn pause_label(pause: &Pause, cx: &App) -> SharedString {
    let reason = match pause.cause {
        PauseCause::UsageLimit => t!("The agent's usage limit is used up."),
        PauseCause::Network => t!("The agent has no connection to its service."),
        PauseCause::Unavailable => t!("The agent's service is overloaded or down."),
        PauseCause::SignIn => t!("The agent has to be signed in again."),
        PauseCause::Billing => t!("There is a problem with the agent's plan or payment."),
    };
    let now = orchestrator::now_ms();
    let automatic = AgentChatSettings::get_global(cx).resume_paused_workflows;
    let next = match pause.resume_at {
        Some(at) if automatic && at > now => t!(
            "It goes on by itself at {time}.",
            time = orchestrator::schedule::clock_label(at, now)
        ),
        Some(_) if automatic => t!("It is about to go on by itself."),
        Some(at) if at > now && pause.cause == PauseCause::UsageLimit => t!(
            "The limit resets at {time}; then click Continue.",
            time = orchestrator::schedule::clock_label(at, now)
        ),
        _ => t!("Click Continue once that is solved."),
    };
    format!("{reason} {next}").into()
}

/// The tasks `coordinator` added, in the order it added them.
fn added_tasks<'a>(run: &'a Run, coordinator: &'a str) -> impl Iterator<Item = &'a str> + 'a {
    run.workflow
        .tasks
        .iter()
        .map(|task| task.id.as_str())
        .filter(move |id| run.added_by.get(*id).is_some_and(|by| by == coordinator))
}

/// What the diagram shows for task `id`: the title its node has, else the id.
fn task_title(run: &Run, id: &str) -> String {
    run.diagram
        .as_ref()
        .and_then(|diagram| diagram.nodes.iter().find(|node| node.id == id))
        .map(|node| node.title.clone())
        .filter(|title| !title.trim().is_empty())
        .unwrap_or_else(|| id.to_string())
}

/// Adds the task the coordinator asked for to the run, and its box to the run's diagram. A
/// refused task changes nothing.
fn add_requested(run: &mut Run, task: TaskSpec, title: Option<String>) -> Result<(), String> {
    let coordinator = run
        .workflow
        .coordinator()
        .ok_or_else(|| "the workflow has no coordinator".to_string())?
        .to_string();
    run.add_task_by(&coordinator, task.clone())
        .map_err(|error| format!("{error:#}"))?;
    if let Some(diagram) = &mut run.diagram {
        let title = title
            .filter(|title| !title.trim().is_empty())
            .unwrap_or_else(|| task.id.clone());
        diagram.place_added(&task, &title, &coordinator);
    }
    Ok(())
}

/// The commits task `id` starts from, merged in this order. A task a loop went back to starts
/// from what the loop's last task left, which already holds what it builds on. A task the
/// coordinator added starts from what the coordinator started from, then what it waits for; a
/// coordinator also starts from the results of the tasks it added that are done.
fn start_commits(run: &Run, id: &str) -> Vec<String> {
    start_sources(run, id)
        .into_iter()
        .map(|(_, commit)| commit.to_string())
        .collect()
}

/// [`start_commits`] with the task that left each commit.
fn start_sources<'a>(run: &'a Run, id: &'a str) -> Vec<(&'a str, &'a str)> {
    // A task a loop went back to starts from what the loop's last task left, which already
    // holds what it builds on: merging those again changes nothing.
    let mut sources: Vec<(&str, &TaskResult)> = run
        .loop_feedback(id)
        .map(|(from, result, _)| (from, result))
        .into_iter()
        .collect();
    if let Some(coordinator) = run.added_by.get(id) {
        sources.extend(run.dependency_results(coordinator));
    }
    sources.extend(run.dependency_results(id));
    if run.workflow.coordinator() == Some(id) {
        sources.extend(added_results(run, id));
    }
    let mut unique: Vec<(&str, &str)> = Vec::new();
    for (task, result) in sources {
        if !unique.iter().any(|(_, commit)| *commit == result.commit) {
            unique.push((task, result.commit.as_str()));
        }
    }
    unique
}

/// The results of the tasks `coordinator` added that are done.
fn added_results<'a>(run: &'a Run, coordinator: &'a str) -> Vec<(&'a str, &'a TaskResult)> {
    added_tasks(run, coordinator)
        .filter(|id| run.status(id) == Some(Status::Done))
        .filter_map(|id| Some((id, run.states.get(id)?.result.as_ref()?)))
        .collect()
}

/// What the coordinator is told when task `id` it added ended: done with its report, or failed
/// with why, and the files merging its result left with conflict markers.
fn report_text(run: &Run, id: &str, conflicted: &[String]) -> String {
    let title = task_title(run, id);
    let state = run.states.get(id);
    let mut text = if state.is_some_and(|state| state.status == Status::Done) {
        let summary = state
            .and_then(|state| state.result.as_ref())
            .map(|result| result.summary.trim())
            .unwrap_or_default();
        format!("Task `{title}` you added is done: {summary}")
    } else {
        let error = state
            .and_then(|state| state.error.as_deref())
            .map(str::trim)
            .unwrap_or_default();
        format!("Task `{title}` you added failed: {error}")
    };
    if !conflicted.is_empty() {
        let files: Vec<String> = conflicted.iter().map(|file| format!("`{file}`")).collect();
        text.push_str(&format!(
            "\n\nIts work was merged into your working directory and changed the same lines as \
             yours, leaving conflict markers (<<<<<<<, =======, >>>>>>>) in {}. Resolve them, \
             keeping what both sides meant, and remove every marker: your task fails if one is \
             left.",
            files.join(", ")
        ));
    }
    text
}

/// The prompt of a coordinator's wake turn: the report of each task in `merged` (with the files
/// merging it left with conflicts), then the messages left for it.
/// Its last turn's reply is the coordinator's report, so every turn ends by asking for it.
fn wake_text(run: &Run, merged: &[(String, Vec<String>)], messages: &[String]) -> String {
    merged
        .iter()
        .map(|(id, conflicted)| report_text(run, id, conflicted))
        .chain(messages.iter().cloned())
        .chain([WAKE_CLOSING.to_string()])
        .collect::<Vec<_>>()
        .join("\n\n---\n\n")
}

/// How every wake turn of a coordinator ends.
const WAKE_CLOSING: &str = "Take this into account, then end your turn with your full report \
                            so far: you do not know which turn is your last.";

/// When `id` is the coordinator and failed for good: ends the tasks it added that have not, and
/// returns the ones that were running, whose agents must be stopped.
fn end_what_it_added(run: &mut Run, id: &str) -> Vec<String> {
    if run.workflow.coordinator() != Some(id) || run.status(id) != Some(Status::Failed) {
        return Vec::new();
    }
    run.end_added_by(id, COORDINATOR_ENDED)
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
                task = task,
                error = error
            ),
        );
        if failures.len() > 1 {
            message.push(' ');
            message.push_str(&t!("({count} more failed)", count = failures.len() - 1));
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

/// Says which task of `workflow` names an agent that is not available, if one does.
pub(crate) fn missing_agent(workflow: &orchestrator::Workflow, cx: &App) -> Option<String> {
    let task = workflow
        .tasks
        .iter()
        .find(|task| agent_for(task, cx).is_none())?;
    Some(
        t!(
            "Task '{task}' names an agent that is not available.",
            task = task.id.clone()
        )
        .to_string(),
    )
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
    if let Some(message) = missing_agent(&run.workflow, cx) {
        show(workspace, message, cx);
        return None;
    }
    let run_path = runs_directory().join(format!("{}.json", uuid::Uuid::new_v4()));
    if !reported_on_canvas(&run) {
        let total = run.workflow.tasks.len();
        show(
            workspace,
            t!(
                "Workflow '{name}' started: {total} tasks",
                name = run.workflow.name,
                total = total
            )
            .to_string(),
            cx,
        );
    }
    let mut roots = chat_roots(workspace.project(), cx);
    if roots.is_empty() {
        roots.push(paths::home_dir().clone());
    }
    clean_up_earlier_runs(&run, roots, store_for(workspace, cx), cx);
    let lock = RunLock::take(&run_path).log_err().flatten();
    Some(start_driver(workspace, run, run_path, lock, cx))
}

/// Held for as long as this process has a run open, so that another Crab, which shares the saved
/// runs, does not clean up under it. The system lets go of it when the process ends in any way.
struct RunLock {
    path: PathBuf,
    _file: std::fs::File,
}

impl RunLock {
    fn path(run_path: &Path) -> PathBuf {
        run_path.with_extension("lock")
    }

    /// `None` when another process has the run open.
    fn take(run_path: &Path) -> anyhow::Result<Option<Self>> {
        let path = Self::path(run_path);
        if let Some(directory) = path.parent() {
            std::fs::create_dir_all(directory)?;
        }
        let file = std::fs::File::create(&path)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self { path, _file: file })),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
        }
    }

    /// Whether some process, this one included, has the run open.
    fn is_held(run_path: &Path) -> bool {
        let file = match std::fs::File::open(Self::path(run_path)) {
            Ok(file) => file,
            Err(error) => return error.kind() != std::io::ErrorKind::NotFound,
        };
        file.try_lock().is_err()
    }
}

impl Drop for RunLock {
    fn drop(&mut self) {
        std::fs::remove_file(&self.path).log_err();
    }
}

/// The runs that must be left alone: those going on here, and all that another process has open.
pub(crate) struct RunsInUse {
    going: HashSet<PathBuf>,
    open_here: HashSet<PathBuf>,
}

impl RunsInUse {
    pub(crate) fn new(cx: &App) -> Self {
        Self {
            going: going_runs(cx),
            open_here: cx
                .try_global::<Drivers>()
                .map(|drivers| {
                    let drivers = drivers.0.iter().map(|driver| driver.read(cx));
                    drivers
                        .filter(|driver| driver._lock.is_some())
                        .map(|driver| driver.run_path.clone())
                        .collect()
                })
                .unwrap_or_default(),
        }
    }

    pub(crate) fn contains(&self, run_path: &Path) -> bool {
        self.going.contains(run_path)
            || (!self.open_here.contains(run_path) && RunLock::is_held(run_path))
    }
}

/// The saved runs being carried out that have not ended, by where each is saved.
fn going_runs(cx: &App) -> HashSet<PathBuf> {
    cx.try_global::<Drivers>()
        .map(|drivers| {
            drivers
                .0
                .iter()
                .map(|driver| driver.read(cx))
                .filter(|driver| !driver.run.is_finished())
                .map(|driver| driver.run_path.clone())
                .collect()
        })
        .unwrap_or_default()
}

/// `run` takes the place of the earlier runs of its workflow in the project with folders `roots`:
/// the worktrees those kept go. It must not be saved yet, or it would count as one of them.
fn clean_up_earlier_runs(run: &Run, roots: Vec<PathBuf>, store: Entity<AgentStore>, cx: &App) {
    if !AgentChatSettings::get_global(cx).clean_up_workflow_worktrees {
        return;
    }
    let (source, name) = workflow_worktrees::workflow_of(run);
    let (source, name) = (source.map(str::to_string), name.to_string());
    let in_use = RunsInUse::new(cx);
    let started_at = run.started_at;
    cx.spawn(async move |cx| {
        let chats = cx
            .background_spawn(async move {
                Run::saved_runs(&runs_directory())
                    .into_iter()
                    .filter(|saved| {
                        workflow_worktrees::workflow_of(&saved.run)
                            == (source.as_deref(), name.as_str())
                            // The run may have been saved by the time the files are read.
                            && saved.run.started_at < started_at
                            && !in_use.contains(&saved.path)
                    })
                    .flat_map(|saved| {
                        workflow_worktrees::chats_to_clean(
                            &saved.run,
                            workflow_worktrees::Scope::Superseded,
                        )
                    })
                    .collect()
            })
            .await;
        let removing = cx.update(|cx| {
            let mut worktrees = workflow_worktrees::worktrees_of(chats, &store, cx);
            worktrees.retain(|worktree| roots.contains(&worktree.project));
            workflow_worktrees::remove_worktrees(worktrees, store.clone(), cx)
        });
        removing.await;
    })
    .detach();
}

/// Forgets the runs saved at `paths`, which are deleted.
pub(crate) fn forget_runs(paths: &[PathBuf], cx: &mut App) {
    if cx.has_global::<Drivers>() {
        let drivers = std::mem::take(&mut cx.global_mut::<Drivers>().0);
        let drivers = drivers
            .into_iter()
            .filter(|driver| !paths.contains(&driver.read(cx).run_path))
            .collect();
        cx.global_mut::<Drivers>().0 = drivers;
    }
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
    if let Some(driver) = driver_at(&run_path, cx) {
        if driver.read(cx).run.paused().is_empty() {
            show(
                workspace,
                t!("That workflow is already running.").to_string(),
                cx,
            );
        } else {
            driver.update(cx, |driver, cx| driver.resume_paused(cx));
        }
        return;
    }
    let lock = match RunLock::take(&run_path) {
        Ok(Some(lock)) => Some(lock),
        Ok(None) => {
            show(
                workspace,
                t!("That workflow is running in another Crab.").to_string(),
                cx,
            );
            return;
        }
        Err(error) => {
            log::error!("locking {}: {error:#}", run_path.display());
            None
        }
    };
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
    start_driver(workspace, run, run_path, lock, cx)
        .update(cx, |driver, cx| driver.resume_paused(cx));
}

fn driver_at(run_path: &Path, cx: &App) -> Option<Entity<Driver>> {
    cx.try_global::<Drivers>()?
        .0
        .iter()
        .find(|driver| driver.read(cx).run_path == run_path)
        .cloned()
}

/// Has the paused tasks of the run saved at `run_path` go on now. A run nobody carries out any
/// more, since Crab was closed, is carried out in `workspace` again, which must have its project
/// open.
pub(crate) fn resume_paused_run(
    workspace: &mut Workspace,
    run_path: &Path,
    cx: &mut Context<Workspace>,
) -> anyhow::Result<()> {
    let driver = match driver_at(run_path, cx) {
        Some(driver) => driver,
        None => {
            let run = Run::load(run_path)?;
            if let Some(message) = missing_agent(&run.workflow, cx) {
                anyhow::bail!(message);
            }
            let store = store_for(workspace, cx);
            if let Some(project) = project_of(&run, store.read(cx)) {
                anyhow::ensure!(
                    chat_roots(workspace.project(), cx).contains(&project),
                    t!(
                        "open {folder} in this window first",
                        folder = project.display()
                    )
                );
            }
            reopen_run(workspace, run_path, cx)?
        }
    };
    driver.update(cx, |driver, cx| driver.resume_paused(cx));
    Ok(())
}

/// Carries out the run saved at `run_path` in `workspace` again, with its paused tasks still
/// paused.
fn reopen_run(
    workspace: &mut Workspace,
    run_path: &Path,
    cx: &mut Context<Workspace>,
) -> anyhow::Result<Entity<Driver>> {
    let lock = RunLock::take(run_path)?;
    anyhow::ensure!(lock.is_some(), t!("the workflow is open in another Crab"));
    // Read only now that no other Crab can carry it on.
    let mut run = Run::load(run_path)?;
    anyhow::ensure!(!run.paused().is_empty(), t!("none of its tasks is paused"));
    run.recover_after_restart();
    Ok(start_driver(workspace, run, run_path.to_path_buf(), lock, cx))
}

/// The project the tasks of `run` work on, as the chat of one of them remembers it.
fn project_of(run: &Run, store: &AgentStore) -> Option<PathBuf> {
    let chats: HashSet<&str> = run
        .states
        .values()
        .filter_map(|state| state.chat.as_deref())
        .collect();
    store
        .sessions_metadata()
        .find(|metadata| chats.contains(metadata.id.as_str()))
        .map(|metadata| metadata.project_root().to_path_buf())
}

/// How often the paused runs left when Crab was closed are looked for: their project may be
/// opened at any time.
const PICK_UP_INTERVAL: Duration = Duration::from_secs(15);

/// Goes on with the runs that were paused when Crab was closed, each once a window has its
/// project open, unless the user turned that off. Only the app itself calls this: tests must not
/// carry out the user's runs.
pub fn watch_paused_workflows(cx: &mut App) {
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(PICK_UP_INTERVAL).await;
            let looking = cx.update(|cx| {
                agent_chat_enabled(cx)
                    && AgentChatSettings::get_global(cx).resume_paused_workflows
            });
            if looking {
                let found = cx
                    .background_spawn(async { paused_runs(&runs_directory()) })
                    .await;
                cx.update(|cx| pick_up(found, cx));
            }
        }
    })
    .detach();
}

/// The saved runs in `directory` with paused tasks, but not those whose workflow ran again since.
fn paused_runs(directory: &Path) -> Vec<(PathBuf, Run)> {
    let runs = Run::saved_runs(directory);
    runs.iter()
        .filter(|saved| !saved.run.paused().is_empty())
        .filter(|saved| {
            !runs.iter().any(|other| {
                workflow_worktrees::workflow_of(&other.run)
                    == workflow_worktrees::workflow_of(&saved.run)
                    && other.run.started_at > saved.run.started_at
            })
        })
        .map(|saved| (saved.path.clone(), saved.run.clone()))
        .collect()
}

fn pick_up(found: Vec<(PathBuf, Run)>, cx: &mut App) {
    for (run_path, run) in found {
        if driver_at(&run_path, cx).is_some()
            || RunLock::is_held(&run_path)
            || missing_agent(&run.workflow, cx).is_some()
        {
            continue;
        }
        let windows = cx
            .windows()
            .into_iter()
            .filter_map(|window| window.downcast::<workspace::MultiWorkspace>())
            .collect::<Vec<_>>();
        for window in windows {
            let picked = window.update(cx, |windows, _, cx| {
                let workspaces: Vec<Entity<Workspace>> = windows.workspaces().cloned().collect();
                workspaces.into_iter().any(|workspace| {
                    workspace.update(cx, |workspace, cx| {
                        let store = store_for(workspace, cx);
                        let is_open = project_of(&run, store.read(cx)).is_some_and(|project| {
                            chat_roots(workspace.project(), cx).contains(&project)
                        });
                        is_open
                            && reopen_run(workspace, &run_path, cx)
                                .log_err()
                                .inspect(|driver| {
                                    driver.update(cx, |driver, cx| driver.report_pause(cx))
                                })
                                .is_some()
                    })
                })
            });
            if picked.log_err() == Some(true) {
                break;
            }
        }
    }
}

fn start_driver(
    workspace: &mut Workspace,
    run: Run,
    run_path: PathBuf,
    lock: Option<RunLock>,
    cx: &mut Context<Workspace>,
) -> Entity<Driver> {
    let project = workspace.project().clone();
    let store = store_for(workspace, cx);
    // The run goes on after the window it was started in, if that is not the main one, is closed.
    let main = workspace.main_handle();
    let driver = cx.new(|_| Driver::new(run, run_path, lock, project, store, main));
    if !cx.has_global::<Drivers>() {
        cx.set_global(Drivers::default());
    }
    cx.global_mut::<Drivers>().0.push(driver.clone());
    driver.update(cx, |driver, cx| {
        driver.advance(cx);
        // Any run may be asked for things while it goes on: by a coordinator, by tasks that run
        // side by side, or by an agent outside the run through `crab-workflow mcp`.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(REQUEST_INTERVAL).await;
                let looked = this.update(cx, |this, cx| {
                    this.answer_requests(cx);
                    this.start_due(cx);
                    this.resume_due(orchestrator::now_ms(), cx);
                });
                if looked.is_err() {
                    break;
                }
            }
        })
        .detach();
    });
    driver
}

/// How often the requests tasks left are looked at.
const REQUEST_INTERVAL: Duration = Duration::from_secs(2);

impl Driver {
    fn new(
        run: Run,
        run_path: PathBuf,
        lock: Option<RunLock>,
        project: Entity<Project>,
        store: Entity<AgentStore>,
        workspace: WeakEntity<Workspace>,
    ) -> Self {
        Self {
            run,
            run_path,
            _lock: lock,
            project,
            store,
            workspace,
            active: HashMap::default(),
            chats: HashMap::default(),
            in_scratch: None,
            preparing: false,
            snapshot_error: None,
            conflicted: HashMap::default(),
            inbox: HashMap::default(),
            message_turns: HashMap::default(),
            settling: HashMap::default(),
            reopening: HashSet::default(),
            coordinators: Coordinators::default(),
            cleaning: gpui::Task::ready(()),
            _subscriptions: Vec::new(),
        }
    }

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
        // Those who only watch which runs are going (see `observe_live_runs`) hear of it too.
        cx.default_global::<Drivers>();
    }

    /// Sets what the user wrote about the run, and saves it.
    pub(crate) fn set_note(&mut self, note: Option<String>, cx: &mut Context<Self>) {
        self.run.note = note;
        self.save(cx);
    }

    pub(crate) fn set_scheduled(&mut self, cx: &mut Context<Self>) {
        self.run.scheduled = true;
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
        self.settling.clear();
        self.coordinators = Coordinators::default();
        for session in running {
            session.update(cx, |session, cx| session.stop(cx));
        }
        self.save(cx);
        self.report_pause(cx);
        self.toast(ended_message(&self.run), cx);
        self.clean_up(cx);
    }

    /// The agent of running task `id` was cut off, which `message` tells: the task waits, and
    /// goes on in the same chat (see [`Self::resume_due`]).
    fn pause(
        &mut self,
        id: &str,
        interruption: Interruption,
        message: String,
        cx: &mut Context<Self>,
    ) {
        self.settling.remove(id);
        // A turn the user gave a waiting coordinator may be the one cut off: what arrives now
        // waits for it to go on.
        self.coordinators.idle.remove(id);
        let pauses = self.run.states.get(id).map_or(0, |state| state.pauses);
        let pause = Pause {
            cause: pause_cause(interruption.cause),
            message,
            resume_at: resume_time(interruption, pauses, orchestrator::now_ms()),
            conflicted: self.conflicted.get(id).cloned().unwrap_or_default(),
        };
        self.run.pause(id, pause).log_err();
        self.save(cx);
        self.report_pause(cx);
    }

    /// Paused task `id` is at work again, whoever saw to that.
    fn unpause(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.run.status(id) != Some(Status::Paused) {
            return;
        }
        if let Some(pause) = self.run.resume(id).log_err()
            && !pause.conflicted.is_empty()
        {
            self.conflicted.insert(id.to_string(), pause.conflicted);
        }
        self.save(cx);
        self.report_pause(cx);
    }

    /// Has the paused tasks go on whose time has come at `now`, if the user wants that. One whose
    /// chat the user carried on with is at work again as it is.
    fn resume_due(&mut self, now: u64, cx: &mut Context<Self>) {
        let paused: Vec<(String, bool)> = self
            .run
            .paused()
            .into_iter()
            .map(|(id, pause)| (id.to_string(), pause.resume_at.is_some_and(|at| at <= now)))
            .collect();
        for (id, is_due) in paused {
            let is_at_work = self
                .chats
                .get(&id)
                .is_some_and(|session| session.read(cx).is_working());
            if is_at_work {
                self.unpause(&id, cx);
            } else if is_due && AgentChatSettings::get_global(cx).resume_paused_workflows {
                self.resume_task(&id, cx);
            }
        }
    }

    /// Has every paused task go on now.
    pub(crate) fn resume_paused(&mut self, cx: &mut Context<Self>) {
        let paused: Vec<String> = self
            .run
            .paused()
            .into_iter()
            .map(|(id, _)| id.to_string())
            .collect();
        for id in paused {
            self.resume_task(&id, cx);
        }
    }

    fn resume_task(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(session) = self.chats.get(id).cloned() {
            self.carry_on(id, &session, cx);
            return;
        }
        let Some(chat) = self.run.states.get(id).and_then(|state| state.chat.clone()) else {
            return;
        };
        if !self.reopening.insert(id.to_string()) {
            return;
        }
        let opening = self
            .store
            .update(cx, |store, cx| store.open_session(&chat, cx));
        let id = id.to_string();
        cx.spawn(async move |this, cx| {
            let opened = opening.await;
            this.update(cx, |this, cx| {
                this.reopening.remove(&id);
                if this.run.status(&id) != Some(Status::Paused) {
                    return;
                }
                match opened {
                    Ok(session) => {
                        this.chats.insert(id.clone(), session.clone());
                        this.coordinators.reopened(&this.run, &id);
                        this.follow(id.clone(), &session, cx);
                        this.carry_on(&id, &session, cx);
                    }
                    Err(error) => {
                        this.unpause(&id, cx);
                        let error = t!(
                            "its chat couldn't be opened again: {error}",
                            error = format!("{error:#}")
                        );
                        this.fail(&id, error.to_string(), cx);
                    }
                }
            })
            .log_err();
        })
        .detach();
    }

    /// Paused task `id` goes on in its chat, `session`.
    fn carry_on(&mut self, id: &str, session: &Entity<AgentSession>, cx: &mut Context<Self>) {
        self.unpause(id, cx);
        if session.read(cx).is_working() {
            return;
        }
        // An agent that was cut off before its chat even began knows nothing of the task.
        let knows_task = session.read(cx).metadata().native_session_id.is_some();
        let sent = self
            .run
            .states
            .get(id)
            .and_then(|state| state.tries.last()?.prompt.clone())
            .filter(|_| !knows_task);
        let prompt = sent.unwrap_or_else(|| CARRY_ON.to_string());
        session.update(cx, |session, cx| session.carry_on(prompt, cx));
    }

    /// Keeps a message up for as long as tasks of the run are paused, with why and a way to have
    /// them go on.
    fn report_pause(&self, cx: &mut Context<Self>) {
        struct Paused;
        let id = NotificationId::composite::<Paused>(SharedString::from(
            self.run_path.to_string_lossy().into_owned(),
        ));
        let toast = self.run.paused().first().map(|(_, pause)| {
            let driver = cx.entity().downgrade();
            let message = t!(
                "Workflow '{name}' is paused. {reason}",
                name = self.run.workflow.name.clone(),
                reason = pause_label(pause, cx)
            );
            Toast::new(id.clone(), message.to_string()).on_click(
                t!("Continue").to_string(),
                move |_, cx| {
                    driver
                        .update(cx, |driver, cx| driver.resume_paused(cx))
                        .log_err();
                },
            )
        });
        let workspace = self.workspace.clone();
        // The click on the message comes while the workspace shows it.
        cx.defer(move |cx| {
            workspace
                .update(cx, |workspace, cx| match toast {
                    Some(toast) => workspace.show_toast(toast, cx),
                    None => workspace.dismiss_toast(&id, cx),
                })
                .log_err();
        });
    }

    /// Removes the worktrees of the tasks whose results others took in, now that the run ended.
    /// Those of failed tasks and of the last results stay until the next run of the workflow.
    fn clean_up(&mut self, cx: &mut Context<Self>) {
        if !AgentChatSettings::get_global(cx).clean_up_workflow_worktrees {
            return;
        }
        let previous = std::mem::replace(&mut self.cleaning, gpui::Task::ready(()));
        self.cleaning = cx.spawn(async move |this, cx| {
            previous.await;
            let removing = this.update(cx, |this, cx| {
                // It goes on after all: a coordinator, or the user, had a task run again.
                if !this.run.is_finished() {
                    return None;
                }
                let chats = workflow_worktrees::chats_to_clean(
                    &this.run,
                    workflow_worktrees::Scope::Ended,
                );
                let worktrees = workflow_worktrees::worktrees_of(chats, &this.store, cx);
                Some(workflow_worktrees::remove_worktrees(
                    worktrees,
                    this.store.clone(),
                    cx,
                ))
            });
            if let Ok(Some(removing)) = removing {
                removing.await;
            }
        });
    }

    /// Starts every task that may start, and says so when nothing more can happen. Before the
    /// first one it decides where tasks work (see [`Self::prepare`]).
    fn advance(&mut self, cx: &mut Context<Self>) {
        // A stopped run said it ended when it was stopped.
        if self.run.stopped {
            self.save(cx);
            return;
        }
        // A task that waits for its time is started by `start_due`. Preparing waits for it too: the
        // files are copied as they are when the first task starts.
        let due: Vec<TaskSpec> = self
            .run
            .due(orchestrator::now_ms())
            .into_iter()
            .cloned()
            .collect();
        if !due.is_empty() && self.needs_preparing() {
            self.prepare(cx);
            return;
        }
        for task in due {
            if self.run.start(&task.id).is_ok() {
                self.launch(task, cx);
            }
        }
        self.save(cx);
        if self.run.is_finished() {
            // One toast at a time: this one replaces a failure's, so it says why itself.
            self.toast(ended_message(&self.run), cx);
            self.clean_up(cx);
        }
    }

    /// Starts the tasks whose time has come since the last look. The clock is looked at now and
    /// then rather than slept towards, so a computer that slept does not start them late.
    fn start_due(&mut self, cx: &mut Context<Self>) {
        if !self.run.stopped && !self.preparing && !self.run.due(orchestrator::now_ms()).is_empty()
        {
            self.advance(cx);
        }
    }

    /// Does what a coordinator asked for with `crab-workflow`, and answers each request.
    fn answer_requests(&mut self, cx: &mut Context<Self>) {
        let mut added = false;
        let mut woken = Vec::new();
        for (path, request) in take_requests(&requests_directory(&self.run_path)) {
            let outcome: Result<(), String> = match request {
                Err(error) => Err(format!("{error:#}")),
                Ok(Request::AddTask { task, title }) => {
                    if agent_for(&task, cx).is_none() {
                        Err(format!("task `{}` names an agent that is not available", task.id))
                    } else {
                        let outcome = add_requested(&mut self.run, task, title);
                        added |= outcome.is_ok();
                        outcome
                    }
                }
                Ok(Request::Rerun { task }) => {
                    let outcome = self.run.retry(&task).map_err(|error| format!("{error:#}"));
                    added |= outcome.is_ok();
                    outcome
                }
                Ok(Request::Message { to, text, from }) => {
                    let text = match from {
                        Some(from) => format!(
                            "Message from task `{from}` of the workflow, which works in \
                             parallel with you (no reply needed unless it asks):\n\n{text}"
                        ),
                        None => text,
                    };
                    self.leave_message(&to, text, &mut woken)
                }
            };
            write_result(&path, &outcome);
        }
        self.wake_coordinators(woken, cx);
        if added {
            self.advance(cx);
        }
    }

    /// Leaves `text` for running task `to`, which reads it in one more turn after the one it is
    /// in. A coordinator that gets one is added to `woken`.
    fn leave_message(
        &mut self,
        to: &str,
        text: String,
        woken: &mut Vec<String>,
    ) -> Result<(), String> {
        let to_coordinator = self.run.workflow.coordinator() == Some(to);
        if !self.chats.contains_key(to) || !has_agent(&self.run, to) {
            return Err(format!("task `{to}` is not running"));
        }
        if to_coordinator && !self.coordinators.takes_turns(to) {
            return Err(format!("task `{to}` has had all its turns"));
        }
        self.inbox.entry(to.to_string()).or_default().push(text);
        if to_coordinator && !woken.iter().any(|woken| woken == to) {
            woken.push(to.to_string());
        }
        Ok(())
    }

    /// A coordinator waiting for what it added reads its messages at once, all of a batch in
    /// one turn.
    fn wake_coordinators(&mut self, woken: Vec<String>, cx: &mut Context<Self>) {
        for coordinator in woken {
            self.note_user_turn(&coordinator, cx);
            let step = self
                .coordinators
                .message_arrived(&self.run, &coordinator, &mut self.inbox);
            self.take_step(&coordinator, step, cx);
        }
    }

    /// Leaves `text` for each of the tasks `ids`, as the user's own words. Returns what became
    /// of each: a task that has ended, or never started, refuses.
    pub(crate) fn message_tasks(
        &mut self,
        ids: &[String],
        text: &str,
        cx: &mut Context<Self>,
    ) -> Vec<(String, Result<(), String>)> {
        let mut woken = Vec::new();
        let outcomes = ids
            .iter()
            .map(|id| {
                let outcome = self.leave_message(id, text.to_string(), &mut woken);
                (id.clone(), outcome)
            })
            .collect();
        self.wake_coordinators(woken, cx);
        outcomes
    }

    /// Carries out what [`Coordinators`] decided for `coordinator`.
    fn take_step(&mut self, coordinator: &str, step: CoordinatorStep, cx: &mut Context<Self>) {
        match step {
            CoordinatorStep::Nothing => {}
            CoordinatorStep::Wake { tasks, messages } => {
                self.merge_for_coordinator(coordinator, tasks, Some(messages), cx)
            }
            CoordinatorStep::Merge { tasks } => {
                self.merge_for_coordinator(coordinator, tasks, None, cx)
            }
            CoordinatorStep::Complete => {
                if let Some(session) = self.chats.get(coordinator).cloned() {
                    self.complete(coordinator, &session, cx);
                }
            }
        }
    }

    /// Merges the results of the done ones among `tasks` into the coordinator's working
    /// directory, one after the other, and counts all of `tasks` as reported to it. With
    /// `messages`, it then gets a turn with the reports and the messages; without,
    /// [`Coordinators::merged`] decides what comes next. The coordinator is between turns, so
    /// nothing else writes there meanwhile.
    fn merge_for_coordinator(
        &mut self,
        coordinator: &str,
        tasks: Vec<String>,
        messages: Option<Vec<String>>,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.chats.get(coordinator).cloned() else {
            return;
        };
        let worktree = session.read(cx).metadata().cwd.clone();
        let commits: Vec<(String, Option<String>)> = tasks
            .into_iter()
            .map(|id| {
                let commit = self
                    .run
                    .states
                    .get(&id)
                    .filter(|state| state.status == Status::Done)
                    .and_then(|state| Some(state.result.as_ref()?.commit.clone()));
                (id, commit)
            })
            .collect();
        let merging = cx.background_spawn(async move {
            let mut merged = Vec::new();
            for (id, commit) in commits {
                let conflicted = match commit {
                    Some(commit) => turn_history::merge_into_working(&worktree, vec![commit]).await?,
                    None => Vec::new(),
                };
                merged.push((id, conflicted));
            }
            anyhow::Ok(merged)
        });
        let coordinator = coordinator.to_string();
        cx.spawn(async move |this, cx| {
            let merged = merging.await;
            this.update(cx, |this, cx| {
                // It ended, or started again in a new chat, while the results were merged.
                if this.run.status(&coordinator) != Some(Status::Running)
                    || this.active.get(&coordinator) != Some(&session.entity_id())
                {
                    return;
                }
                let merged = match merged {
                    Ok(merged) => merged,
                    Err(error) => {
                        this.fail(&coordinator, format!("{error:#}"), cx);
                        return;
                    }
                };
                let files = this.conflicted.entry(coordinator.clone()).or_default();
                for (id, conflicted) in &merged {
                    for file in conflicted {
                        if !files.contains(file) {
                            files.push(file.clone());
                        }
                    }
                    this.run.reported.insert(id.clone());
                }
                this.save(cx);
                match messages {
                    Some(messages) => {
                        let text = wake_text(&this.run, &merged, &messages);
                        session.update(cx, |session, cx| session.send_message(text, cx));
                    }
                    None => {
                        let step =
                            this.coordinators
                                .merged(&this.run, &coordinator, &mut this.inbox);
                        this.take_step(&coordinator, step, cx);
                    }
                }
            })
            .log_err();
        })
        .detach();
    }

    /// Task `id` ended for good, done or failed. When the coordinator added it, the coordinator
    /// hears of it.
    fn added_ended(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(coordinator) = self.run.added_by.get(id).cloned() else {
            return;
        };
        self.note_user_turn(&coordinator, cx);
        let step = self
            .coordinators
            .result_arrived(&self.run, id, &mut self.inbox);
        self.take_step(&coordinator, step, cx);
    }

    /// A waiting coordinator whose chat works again was given a turn by the user: it counts as
    /// mid-turn, so what arrives waits for that turn to end instead of being merged under it.
    fn note_user_turn(&mut self, coordinator: &str, cx: &App) {
        if self.coordinators.idle.contains(coordinator)
            && self
                .chats
                .get(coordinator)
                .is_some_and(|session| session.read(cx).is_working())
        {
            self.coordinators.idle.remove(coordinator);
        }
    }

    /// When `id` is the coordinator and failed for good: the tasks it added end too, and the
    /// agents of the running ones are stopped.
    fn end_what_coordinator_added(&mut self, id: &str, cx: &mut Context<Self>) {
        for task in end_what_it_added(&mut self.run, id) {
            // Its chat stopping must not count as a failure of its own.
            self.active.remove(&task);
            self.settling.remove(&task);
            self.inbox.remove(&task);
            self.message_turns.remove(&task);
            if let Some(session) = self.chats.get(&task).cloned() {
                session.update(cx, |session, cx| session.stop(cx));
            }
        }
    }

    fn launch(&mut self, task: TaskSpec, cx: &mut Context<Self>) {
        let Some(kind) = agent_for(&task, cx) else {
            self.fail(&task.id, "the agent is not available".into(), cx);
            return;
        };
        let commits = start_commits(&self.run, &task.id);
        self.coordinators.launched(&mut self.run, &task.id);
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
        if let Ok((session, _)) = &created {
            let scheduled = self.run.scheduled;
            session.update(cx, |session, cx| {
                session.update_metadata(
                    |metadata| {
                        metadata.workflow = true;
                        metadata.scheduled = scheduled;
                    },
                    cx,
                )
            });
        }
        // The run was stopped while the chat was being made: it never gets the prompt.
        if self.run.status(&task.id) != Some(Status::Running) {
            return;
        }
        match created {
            Ok((session, conflicted)) => {
                // Only a task with nothing finished before it starts where the run did: an older
                // run being resumed is past that.
                if self.run.base.is_none()
                    && self.run.states.values().all(|state| state.result.is_none())
                {
                    self.run.base = session.read(cx).metadata().base_commit.clone();
                }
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
        let id = task.id;
        self.chats.insert(id.clone(), session.clone());
        let chat_id = session.read(cx).metadata().id.clone();
        self.run.set_chat(&id, chat_id).log_err();
        self.run.set_prompt(&id, prompt.clone()).log_err();
        self.save(cx);
        self.follow(id, &session, cx);
        session.update(cx, |session, cx| session.send_message(prompt, cx));
    }

    fn follow(&mut self, id: String, session: &Entity<AgentSession>, cx: &mut Context<Self>) {
        let watched = session.clone();
        self.active.insert(id.clone(), session.entity_id());
        self.settling.remove(&id);
        session.update(cx, |session, _| session.take_subagent_watch());
        let subscription = cx.subscribe(session, move |this, _, event: &SessionEvent, cx| {
            if this.active.get(&id) != Some(&watched.entity_id()) {
                return;
            }
            let spent = watched.read(cx).metadata().spent;
            if this.run.set_spent(&id, spent) {
                cx.notify();
            }
            match event {
                SessionEvent::Finished { errored: true } => {
                    // The user may have gone on with a paused task's chat.
                    this.unpause(&id, cx);
                    // The chat's own error says why, such as an agent that is not installed.
                    let error = watched
                        .read(cx)
                        .last_error()
                        .unwrap_or_else(|| "the agent stopped with an error".into());
                    this.cut_off(&id, &watched, error, cx)
                }
                SessionEvent::Finished { errored: false } => {
                    this.unpause(&id, cx);
                    if this.settling.contains_key(&id) {
                        return;
                    }
                    if watched.read(cx).subagent_watch().started {
                        this.wait_for_subagents(id.clone(), watched.clone(), cx);
                    } else {
                        this.turn_ended(&id, &watched, cx);
                    }
                }
                SessionEvent::Stopped => {
                    this.unpause(&id, cx);
                    this.fail(&id, "stopped by the user".into(), cx)
                }
                _ => {}
            }
        });
        self._subscriptions.push(subscription);
    }

    /// The agent of task `id` ended with `error`: the task waits if its chat can carry on from
    /// there, else that was a failed try.
    fn cut_off(
        &mut self,
        id: &str,
        session: &Entity<AgentSession>,
        error: String,
        cx: &mut Context<Self>,
    ) {
        match session.read(cx).interruption() {
            Some(interruption) => self.pause(id, interruption, error, cx),
            None => self.fail(id, error, cx),
        }
    }

    /// The turn of task `id` ended, but its agent started subagents in the background. What they
    /// do is part of the task, and the agent goes on when they report back, so the turn counts as
    /// ended only once all of them did and the agent has nothing more to say. One that ended just
    /// before the turn did has yet to report back too.
    fn wait_for_subagents(
        &mut self,
        id: String,
        session: Entity<AgentSession>,
        cx: &mut Context<Self>,
    ) {
        let waiting = cx.spawn({
            let id = id.clone();
            async move |this, cx| {
                let mut quiet = Duration::ZERO;
                while quiet < SETTLE_DELAY {
                    cx.background_executor().timer(SETTLE_INTERVAL).await;
                    let is_at_work = session.read_with(cx, |session, _| {
                        session.is_working() || session.has_background_subagents()
                    });
                    quiet = if is_at_work {
                        Duration::ZERO
                    } else {
                        quiet + SETTLE_INTERVAL
                    };
                }
                this.update(cx, |this, cx| {
                    this.settling.remove(&id);
                    if this.active.get(&id) != Some(&session.entity_id()) {
                        return;
                    }
                    let watch = session.update(cx, |session, _| session.take_subagent_watch());
                    if watch.cut_off {
                        let error = "the agent stopped before its subagents were done";
                        this.cut_off(&id, &session, error.into(), cx);
                    } else {
                        this.turn_ended(&id, &session, cx);
                    }
                })
                .log_err();
            }
        });
        self.settling.insert(id, waiting);
    }

    /// A turn of task `id` ended well. Messages left for it while it worked are given to it in
    /// one more turn (up to [`MESSAGE_TURNS`]); otherwise the task is done. A coordinator goes
    /// on as [`Coordinators::turn_ended`] decides.
    fn turn_ended(&mut self, id: &str, session: &Entity<AgentSession>, cx: &mut Context<Self>) {
        if self.run.status(id) != Some(Status::Running) {
            return;
        }
        if self.run.workflow.coordinator() == Some(id) {
            let step = self
                .coordinators
                .turn_ended(&self.run, id, &mut self.inbox);
            self.take_step(id, step, cx);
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
        // A coordinator that was given results of tasks it added has them merged on its HEAD,
        // which its chat's own snapshots do not descend from.
        let from_head = self.run.workflow.coordinator() == Some(id)
            && added_tasks(&self.run, id).any(|task| self.run.reported.contains(task));
        self.coordinators.forget(id);
        let id = id.to_string();
        let conflicted = self.conflicted.remove(&id).unwrap_or_default();
        let saving = cx.background_spawn(async move {
            let left = turn_history::still_conflicted(&worktree, &conflicted);
            anyhow::ensure!(
                left.is_empty(),
                "conflict markers are left in {}",
                left.join(", ")
            );
            let work = save_work(&worktree, &session_id, base.as_deref(), from_head).await?;
            anyhow::Ok((work, base))
        });
        cx.spawn(async move |this, cx| {
            let saved = saving.await;
            this.update(cx, |this, cx| match saved {
                Ok((work, base)) => {
                    this.run
                        .set_result(
                            &id,
                            TaskResult {
                                commit: work.commit,
                                summary,
                                stop,
                                base,
                                repository: work.repository,
                                head: work.head,
                            },
                        )
                        .log_err();
                    this.run.finish(&id).log_err();
                    this.report_progress(cx);
                    this.added_ended(&id, cx);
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
        self.settling.remove(id);
        self.inbox.remove(id);
        self.message_turns.remove(id);
        // The files left with conflict markers were those of the worktree it failed in.
        self.conflicted.remove(id);
        // A coordinator tried again starts afresh (see `Coordinators::launched`).
        self.coordinators.forget(id);
        if self.run.fail(id, error.clone()).is_ok() {
            let retrying = self.run.status(id) == Some(Status::Ready);
            if !retrying {
                self.end_what_coordinator_added(id, cx);
                self.added_ended(id, cx);
            }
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
        Status::Paused => t!("paused"),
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
                    .and_then(|state| match &state.pause {
                        Some(pause) => Some(pause_label(pause, cx).to_string()),
                        None => state.error.clone(),
                    })
                    .map(|error| format!(" — {error}"))
                    .unwrap_or_default();
                let now = orchestrator::now_ms();
                let status = match run.starts_later(&task.id, now) {
                    Some(at) if matches!(self.source, StatusSource::Live(_)) => t!(
                        "starts at {time}",
                        time = orchestrator::schedule::clock_label(at, now)
                    )
                    .to_string(),
                    _ => status_label(status),
                };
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
                            .child(format!("{status}{detail}")),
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
    use crate::session::tests::{end_process, feed_between_turns, feed_events, new_global_store};
    use agent_harness::{AgentEvent, BackgroundTaskInfo, BackgroundTaskKind, DoneStatus};
    use gpui::TestAppContext;
    use orchestrator::{Diagram, STOPPED_ERROR};

    fn background(kind: BackgroundTaskKind, ids: &[&str]) -> AgentEvent {
        AgentEvent::BackgroundTasksChanged {
            tasks: ids
                .iter()
                .map(|id| BackgroundTaskInfo {
                    task_id: id.to_string(),
                    kind,
                    description: String::new(),
                })
                .collect(),
        }
    }

    fn says(text: &str) -> AgentEvent {
        AgentEvent::TextDelta { text: text.into() }
    }

    fn turn_done() -> AgentEvent {
        AgentEvent::Done {
            status: DoneStatus::Completed,
            result: None,
            error: None,
            session_id: None,
        }
    }

    /// A driver that follows the chat of its only task, "a", which is running.
    async fn followed(
        directory: &Path,
        cx: &mut TestAppContext,
    ) -> (Entity<Driver>, Entity<AgentSession>) {
        cx.update(|cx| {
            workspace::AppState::test(cx);
            editor::init(cx);
        });
        let store = new_global_store(directory, cx);
        let project = Project::test(project::FakeFs::new(cx.executor()), [], cx).await;
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.to_path_buf(), cx)
        });
        let mut diagram = Diagram::new("Release");
        diagram.add_node("a", 0., 0.);
        diagram.nodes[0].prompt = "Do it".into();
        let mut run = Run::new(diagram.to_workflow().unwrap()).unwrap();
        run.start("a").unwrap();
        let run_path = directory.join("run.json");
        let driver = cx.new(|_| {
            Driver::new(run, run_path, None, project, store, WeakEntity::new_invalid())
        });
        driver.update(cx, |driver, cx| driver.follow("a".into(), &session, cx));
        (driver, session)
    }

    fn is_active(driver: &Entity<Driver>, cx: &mut TestAppContext) -> bool {
        cx.run_until_parked();
        driver.read_with(cx, |driver, _| driver.active.contains_key("a"))
    }

    #[gpui::test]
    async fn a_task_waits_for_the_subagents_it_left_in_the_background(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let (driver, session) = followed(directory.path(), cx).await;
        let subagents = |ids: &[&str]| background(BackgroundTaskKind::Agent, ids);

        feed_events(
            &session,
            vec![says("Started two."), subagents(&["one", "two"]), turn_done()],
            cx,
        );
        cx.executor().advance_clock(SETTLE_DELAY * 6);
        assert!(is_active(&driver, cx), "both still work");

        feed_events(
            &session,
            vec![subagents(&["two"]), says("One is back."), turn_done()],
            cx,
        );
        cx.executor().advance_clock(SETTLE_DELAY * 2);
        assert!(is_active(&driver, cx), "the second still works");

        feed_between_turns(&session, vec![subagents(&[])], cx);
        cx.executor().advance_clock(SETTLE_DELAY / 2);
        assert!(is_active(&driver, cx), "the agent has yet to hear of it");
        feed_events(&session, vec![says("Two is back.")], cx);
        cx.executor().advance_clock(SETTLE_DELAY * 2);
        assert!(is_active(&driver, cx), "the agent is at work on it");
        let cost = AgentEvent::Cost {
            total_micro_usd: 19_366,
        };
        feed_events(&session, vec![cost, turn_done()], cx);
        cx.executor().advance_clock(SETTLE_DELAY + SETTLE_INTERVAL);
        assert!(!is_active(&driver, cx), "nothing is left to wait for");
        driver.read_with(cx, |driver, _| {
            assert_eq!(driver.run.spent_by("a").micro_usd, 19_366);
            assert!(driver.settling.is_empty());
        });
    }

    #[gpui::test]
    async fn a_task_whose_subagents_end_without_a_word_is_done_all_the_same(
        cx: &mut TestAppContext,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let (driver, session) = followed(directory.path(), cx).await;
        let one = background(BackgroundTaskKind::Agent, &["one"]);
        feed_events(&session, vec![says("Started."), one, turn_done()], cx);
        cx.executor().advance_clock(SETTLE_DELAY);
        assert!(is_active(&driver, cx));
        let none = background(BackgroundTaskKind::Agent, &[]);
        feed_between_turns(&session, vec![none], cx);
        cx.executor().advance_clock(SETTLE_DELAY + SETTLE_INTERVAL);
        assert!(!is_active(&driver, cx));
    }

    #[gpui::test]
    async fn a_subagent_that_ends_just_before_the_turn_is_still_heard_of(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let (driver, session) = followed(directory.path(), cx).await;
        let subagents = |ids: &[&str]| background(BackgroundTaskKind::Agent, ids);
        feed_events(
            &session,
            vec![
                says("I will report."),
                subagents(&["one"]),
                subagents(&[]),
                turn_done(),
            ],
            cx,
        );
        cx.executor().advance_clock(SETTLE_DELAY / 2);
        assert!(is_active(&driver, cx), "its report is on the way");
        feed_events(&session, vec![says("It says hi."), turn_done()], cx);
        cx.executor().advance_clock(SETTLE_DELAY + SETTLE_INTERVAL);
        assert!(!is_active(&driver, cx));
    }

    #[gpui::test]
    async fn a_task_whose_agent_dies_before_its_subagents_are_done_fails(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let (driver, session) = followed(directory.path(), cx).await;
        let one = background(BackgroundTaskKind::Agent, &["one"]);
        feed_events(&session, vec![says("Started."), one, turn_done()], cx);
        end_process(&session, cx);
        cx.executor().advance_clock(SETTLE_DELAY + SETTLE_INTERVAL);
        assert!(!is_active(&driver, cx));
        driver.read_with(cx, |driver, _| {
            let error = driver.run.states["a"].error.as_deref();
            assert_eq!(error, Some("the agent stopped before its subagents were done"));
        });
    }

    fn cut_off_by(cause: InterruptionCause, resets_at: Option<i64>) -> Vec<AgentEvent> {
        vec![
            says("Half of it."),
            AgentEvent::Interruption(Interruption { cause, resets_at }),
            AgentEvent::Done {
                status: DoneStatus::Errored,
                result: None,
                error: Some("no connection".into()),
                session_id: None,
            },
        ]
    }

    /// Like [`followed`], with the chat known to the run as [`Driver::watch`] leaves it.
    async fn at_work(
        directory: &Path,
        cx: &mut TestAppContext,
    ) -> (Entity<Driver>, Entity<AgentSession>) {
        // What a task leaves is saved as a commit.
        crate::turn_history::tests::git(directory, &["init", "-b", "main"]);
        let (driver, session) = followed(directory, cx).await;
        driver.update(cx, |driver, cx| {
            let chat = session.read(cx).metadata().id.clone();
            driver.run.set_chat("a", chat).unwrap();
            driver.run.set_prompt("a", "Do it".to_string()).unwrap();
            driver.chats.insert("a".into(), session.clone());
        });
        (driver, session)
    }

    fn status(driver: &Entity<Driver>, cx: &mut TestAppContext) -> Status {
        driver.read_with(cx, |driver, _| driver.run.status("a").unwrap())
    }

    fn continue_by_itself(value: bool, cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.update_global::<settings::SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |content| {
                    content
                        .agent_chat
                        .get_or_insert_default()
                        .resume_paused_workflows = Some(value);
                });
            })
        });
    }

    #[gpui::test]
    async fn a_task_cut_off_waits_and_then_goes_on_in_its_chat(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let (driver, session) = at_work(directory.path(), cx).await;
        feed_events(&session, cut_off_by(InterruptionCause::Network, None), cx);
        cx.run_until_parked();
        assert_eq!(status(&driver, cx), Status::Paused);
        let resume_at = driver.read_with(cx, |driver, cx| {
            let state = &driver.run.states["a"];
            assert!(state.error.is_none());
            let pause = state.pause.as_ref().unwrap();
            assert_eq!(pause.cause, PauseCause::Network);
            assert_eq!(pause.message, "no connection");
            assert!(pause_label(pause, cx).contains("no connection"));
            pause.resume_at.unwrap()
        });
        let saved = Run::load(&directory.path().join("run.json")).unwrap();
        assert_eq!(saved.status("a"), Some(Status::Paused));

        driver.update(cx, |driver, cx| driver.resume_due(resume_at - 1, cx));
        assert_eq!(status(&driver, cx), Status::Paused, "not yet");
        driver.update(cx, |driver, cx| driver.resume_due(resume_at, cx));
        assert_eq!(status(&driver, cx), Status::Running);
        session.read_with(cx, |session, _| {
            assert!(session.is_working());
            assert!(session.interruption().is_none());
        });

        feed_events(&session, vec![says("All of it."), turn_done()], cx);
        assert!(!is_active(&driver, cx));
        crate::session::tests::run_until(cx, |cx| status(&driver, cx) == Status::Done);
        driver.read_with(cx, |driver, _| {
            assert_eq!(driver.run.states["a"].attempts, 1, "it was no failed try");
        });
    }

    #[gpui::test]
    async fn a_paused_task_waits_for_the_user_when_told_to(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let (driver, session) = at_work(directory.path(), cx).await;
        continue_by_itself(false, cx);
        feed_events(&session, cut_off_by(InterruptionCause::Network, None), cx);
        driver.update(cx, |driver, cx| driver.resume_due(u64::MAX, cx));
        assert_eq!(status(&driver, cx), Status::Paused);
        driver.update(cx, |driver, cx| driver.resume_paused(cx));
        assert_eq!(status(&driver, cx), Status::Running);
    }

    #[gpui::test]
    async fn a_task_that_needs_the_user_is_never_tried_by_itself(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let (driver, session) = at_work(directory.path(), cx).await;
        feed_events(&session, cut_off_by(InterruptionCause::SignIn, None), cx);
        driver.update(cx, |driver, cx| driver.resume_due(u64::MAX, cx));
        assert_eq!(status(&driver, cx), Status::Paused);
    }

    #[gpui::test]
    async fn the_user_may_go_on_with_a_paused_task_in_its_chat(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let (driver, session) = at_work(directory.path(), cx).await;
        feed_events(&session, cut_off_by(InterruptionCause::Network, None), cx);
        cx.run_until_parked();
        feed_events(&session, vec![says("The user's turn.")], cx);
        driver.update(cx, |driver, cx| driver.resume_due(0, cx));
        assert_eq!(status(&driver, cx), Status::Running);
        feed_events(&session, vec![turn_done()], cx);
        assert!(!is_active(&driver, cx));
        crate::session::tests::run_until(cx, |cx| status(&driver, cx) == Status::Done);
    }

    #[gpui::test]
    async fn a_paused_task_goes_on_after_crab_was_closed(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let (driver, session) = at_work(directory.path(), cx).await;
        feed_events(&session, cut_off_by(InterruptionCause::Network, None), cx);
        cx.run_until_parked();
        let run_path = directory.path().join("run.json");
        let reopened = driver.update(cx, |driver, cx| {
            driver.active.clear();
            let mut run = Run::load(&run_path).unwrap();
            run.recover_after_restart();
            let (project, store) = (driver.project.clone(), driver.store.clone());
            cx.new(|_| {
                Driver::new(run, run_path, None, project, store, WeakEntity::new_invalid())
            })
        });
        reopened.update(cx, |driver, cx| {
            driver.resume_paused(cx);
            driver.resume_paused(cx);
        });
        crate::session::tests::run_until(cx, |cx| status(&reopened, cx) != Status::Paused);
        reopened.read_with(cx, |driver, _| {
            assert!(driver.chats.contains_key("a"));
            assert!(driver.reopening.is_empty());
            assert_eq!(driver.run.states["a"].attempts, 1);
        });
    }

    #[test]
    fn a_task_cut_off_is_tried_again_when_that_makes_sense() {
        let minute = 60_000;
        let now = 1_000 * minute;
        let at = |cause, resets_at, pauses| {
            resume_time(Interruption { cause, resets_at }, pauses, now)
        };
        use InterruptionCause::*;
        assert_eq!(at(Network, None, 0), Some(now + minute));
        assert_eq!(at(Unavailable, None, 2), Some(now + 5 * minute));
        assert_eq!(at(Network, None, 99), Some(now + 15 * minute));
        let resets_at = (now + 30 * minute) / 1_000;
        assert_eq!(
            at(UsageLimit, Some(resets_at as i64), 0),
            Some(now + 31 * minute)
        );
        assert_eq!(at(UsageLimit, Some(5), 0), Some(now + 15 * minute));
        assert_eq!(at(UsageLimit, None, 0), Some(now + 15 * minute));
        assert_eq!(at(SignIn, None, 0), None);
        assert_eq!(at(Billing, Some(resets_at as i64), 0), None);
    }

    #[test]
    fn only_the_latest_run_of_a_workflow_is_gone_on_with() {
        let directory = tempfile::tempdir().unwrap();
        let mut diagram = Diagram::new("Release");
        diagram.add_node("a", 0., 0.);
        diagram.nodes[0].prompt = "Do it".into();
        let save = |name: &str, started_at: u64| {
            let mut run = Run::new(diagram.to_workflow().unwrap()).unwrap();
            run.started_at = Some(started_at);
            run.start("a").unwrap();
            let pause = Pause {
                cause: PauseCause::Network,
                message: String::new(),
                resume_at: None,
                conflicted: Vec::new(),
            };
            run.pause("a", pause).unwrap();
            run.save(&directory.path().join(name)).unwrap();
        };
        save("earlier.json", 1);
        save("later.json", 2);
        let found = paused_runs(directory.path());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].0, directory.path().join("later.json"));
    }

    #[gpui::test]
    async fn a_task_does_not_wait_for_a_server_it_left_running(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let (driver, session) = followed(directory.path(), cx).await;
        let server = background(BackgroundTaskKind::Shell, &["server"]);
        feed_events(&session, vec![says("It runs."), server, turn_done()], cx);
        assert!(!is_active(&driver, cx));
    }

    #[test]
    fn a_run_is_held_for_as_long_as_it_is_open() {
        let directory = tempfile::tempdir().unwrap();
        let run_path = directory.path().join("runs/1234.json");
        assert!(!RunLock::is_held(&run_path));
        let lock = RunLock::take(&run_path).unwrap().unwrap();
        assert!(RunLock::is_held(&run_path));
        assert!(RunLock::take(&run_path).unwrap().is_none());

        let elsewhere = RunsInUse {
            going: HashSet::default(),
            open_here: HashSet::default(),
        };
        assert!(elsewhere.contains(&run_path));
        let ended_here = RunsInUse {
            going: HashSet::default(),
            open_here: HashSet::from_iter([run_path.clone()]),
        };
        assert!(!ended_here.contains(&run_path));

        drop(lock);
        assert!(!RunLock::is_held(&run_path));
        assert!(!RunLock::path(&run_path).exists());
    }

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
    fn a_later_reply_is_added_to_what_the_task_first_reported() {
        assert_eq!(later_summary("Wrote it.", "Wrote it."), "Wrote it.");
        assert_eq!(later_summary("Wrote it.", ""), "Wrote it.");
        let later = later_summary("Wrote it.", "Renamed the endpoint.");
        assert!(later.starts_with("Wrote it.") && later.ends_with("Renamed the endpoint."));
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
    fn only_an_integrator_is_told_to_gather_what_the_others_left() {
        let mut run = Run::new(
            Workflow::parse(
                "name = \"w\"\n[[task]]\nid = \"a\"\nprompt = \"one\"\n\
                 [[task]]\nid = \"b\"\nprompt = \"two\"\n\
                 [[task]]\nid = \"c\"\nprompt = \"three\"\ndepends_on = [\"b\"]\n\
                 [[task]]\nid = \"gather\"\nprompt = \"put together\"\nintegrator = true\n\
                 after = [\"a\", \"b\", \"c\"]\n",
            )
            .unwrap(),
        )
        .unwrap();
        let prompt_of = |run: &Run, id: &str| {
            task_prompt(run, id, Path::new("/runs/one.json"), Path::new("/bin/crab-workflow"))
        };
        run.start("a").unwrap();
        run.start("b").unwrap();
        run.set_result("a", TaskResult { commit: "c1".into(), summary: "did A".into(), ..Default::default() }).unwrap();
        run.finish("a").unwrap();
        run.fail("b", "broke").unwrap();
        assert_eq!(run.status("gather"), Some(Status::Ready), "both ended, one failed");

        let prompt = prompt_of(&run, "gather");
        assert!(prompt.contains("You integrate this workflow"));
        assert!(prompt.contains("## Task `a`\ndid A"));
        assert!(prompt.contains("## Task `b` failed\nbroke"));
        assert!(prompt.contains("never ran, because a task they needed failed: `c`."));
        assert!(!prompt_of(&run, "a").contains("You integrate"));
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
        assert!(lead.contains("add-task /runs/one.json --id ID --title \"...\" --prompt"), "{lead}");
        assert!(lead.contains("message /runs/one.json --to TASK"));
        assert!(
            lead.contains(
                "You are woken with each result of a task you add; end your turn to wait for \
                 them. You are done when you end a turn and none of your tasks is left."
            ),
            "{lead}"
        );
        assert!(
            lead.contains(
                "End every turn with your full report so far: you do not know which turn is \
                 your last, and the reply that ends it is your report."
            ),
            "{lead}"
        );
        assert!(!lead.contains("you added are already done"), "nothing was added yet");
        assert!(lead.ends_with("Your task:\nplan it"));
    }

    /// `plan`, done, then `lead`, the coordinator, running. `lead` may be tried `retries` more times.
    fn coordinated_run(retries: u32) -> Run {
        let mut run = Run::new(
            Workflow::parse(&format!(
                "name = \"w\"\n[[task]]\nid = \"plan\"\nprompt = \"plan\"\n\
                 [[task]]\nid = \"lead\"\nprompt = \"lead it\"\ncoordinator = true\n\
                 depends_on = [\"plan\"]\nretries = {retries}\n"
            ))
            .unwrap(),
        )
        .unwrap();
        finish(&mut run, "plan", "planned");
        run.start("lead").unwrap();
        run
    }

    fn added(id: &str, depends_on: &[&str]) -> TaskSpec {
        TaskSpec {
            id: id.into(),
            agent: None,
            prompt: format!("do {id}"),
            depends_on: depends_on.iter().map(|id| id.to_string()).collect(),
            after: Vec::new(),
            retries: 0,
            coordinator: false,
            integrator: false,
            settings: TaskSettings::default(),
            start: None,
            waits: Default::default(),
        }
    }

    /// Starts task `id` if it is ready, and finishes it with a result.
    fn finish(run: &mut Run, id: &str, summary: &str) {
        if run.status(id) == Some(Status::Ready) {
            run.start(id).unwrap();
        }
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
    }

    fn fail(run: &mut Run, id: &str, error: &str) {
        if run.status(id) == Some(Status::Ready) {
            run.start(id).unwrap();
        }
        run.fail(id, error).unwrap();
    }

    fn wake(tasks: &[&str], messages: &[&str]) -> CoordinatorStep {
        CoordinatorStep::Wake {
            tasks: tasks.iter().map(|id| id.to_string()).collect(),
            messages: messages.iter().map(|text| text.to_string()).collect(),
        }
    }

    #[test]
    fn the_coordinator_is_woken_with_each_result_of_a_task_it_added() {
        let mut run = coordinated_run(0);
        let mut coordinators = Coordinators::default();
        let mut inbox: HashMap<String, Vec<String>> = HashMap::default();
        add_requested(&mut run, added("api", &[]), None).unwrap();
        add_requested(&mut run, added("ui", &[]), None).unwrap();
        assert_eq!(
            coordinators.turn_ended(&run, "lead", &mut inbox),
            CoordinatorStep::Nothing,
            "it waits for what it added"
        );
        assert!(coordinators.idle.contains("lead"));
        assert_eq!(run.status("lead"), Some(Status::Running));

        finish(&mut run, "api", "  POST /login works  ");
        assert_eq!(coordinators.result_arrived(&run, "api", &mut inbox), wake(&["api"], &[]));
        assert!(!coordinators.idle.contains("lead"), "it works on the result");
        let text = wake_text(&run, &[("api".into(), Vec::new())], &[]);
        assert_eq!(
            text,
            "Task `api` you added is done: POST /login works\n\n---\n\n\
             Take this into account, then end your turn with your full report so far: you do \
             not know which turn is your last."
        );
        run.reported.insert("api".into());
        assert_eq!(coordinators.turn_ended(&run, "lead", &mut inbox), CoordinatorStep::Nothing);

        // A message to it while it waits wakes it the same way; messages left together go out in
        // one turn.
        inbox
            .entry("lead".into())
            .or_default()
            .extend(["hello".to_string(), "again".to_string()]);
        assert_eq!(
            coordinators.message_arrived(&run, "lead", &mut inbox),
            wake(&[], &["hello", "again"])
        );
        assert_eq!(coordinators.turn_ended(&run, "lead", &mut inbox), CoordinatorStep::Nothing);

        // A failure, once no retry is left, wakes it too.
        fail(&mut run, "ui", "the form does not build");
        assert_eq!(coordinators.result_arrived(&run, "ui", &mut inbox), wake(&["ui"], &[]));
        run.reported.insert("ui".into());
        assert_eq!(coordinators.wakes.get("lead"), Some(&3));
        assert_eq!(coordinators.turn_ended(&run, "lead", &mut inbox), CoordinatorStep::Complete);

        // An added task starts from what the coordinator started from, then what it waits for.
        add_requested(&mut run, added("docs", &["api"]), None).unwrap();
        assert_eq!(start_commits(&run, "docs"), ["plan-1", "api-1"]);
    }

    #[test]
    fn results_that_arrive_while_the_coordinator_works_wait_for_its_next_turn() {
        let mut run = coordinated_run(0);
        let mut coordinators = Coordinators::default();
        let mut inbox: HashMap<String, Vec<String>> = HashMap::default();
        for id in ["api", "ui", "docs"] {
            add_requested(&mut run, added(id, &[]), None).unwrap();
        }
        finish(&mut run, "api", "api done");
        fail(&mut run, "ui", "broke");
        assert_eq!(coordinators.result_arrived(&run, "api", &mut inbox), CoordinatorStep::Nothing);
        assert_eq!(coordinators.result_arrived(&run, "ui", &mut inbox), CoordinatorStep::Nothing);
        inbox.entry("lead".into()).or_default().push("from docs".into());
        assert_eq!(
            coordinators.turn_ended(&run, "lead", &mut inbox),
            wake(&["api", "ui"], &["from docs"]),
            "all of it goes out together in one turn"
        );
        assert!(coordinators.reports.is_empty() && inbox.is_empty());
        let text = wake_text(
            &run,
            &[("api".into(), Vec::new()), ("ui".into(), Vec::new())],
            &["from docs".into()],
        );
        assert_eq!(
            text,
            "Task `api` you added is done: api done\n\n---\n\n\
             Task `ui` you added failed: broke\n\n---\n\nfrom docs\n\n---\n\n\
             Take this into account, then end your turn with your full report so far: you do \
             not know which turn is your last."
        );
        run.reported.extend(["api".to_string(), "ui".to_string()]);
        // A result it was already given is not given again.
        assert_eq!(coordinators.result_arrived(&run, "api", &mut inbox), CoordinatorStep::Nothing);
        assert!(coordinators.reports.is_empty());
    }

    #[test]
    fn the_coordinator_is_done_only_when_nothing_it_added_is_left() {
        let mut coordinators = Coordinators::default();
        let mut inbox: HashMap<String, Vec<String>> = HashMap::default();
        let run = coordinated_run(0);
        assert_eq!(
            coordinators.turn_ended(&run, "lead", &mut inbox),
            CoordinatorStep::Complete,
            "it added nothing"
        );

        let mut run = coordinated_run(0);
        add_requested(&mut run, added("api", &[]), None).unwrap();
        add_requested(&mut run, added("ui", &["api"]), None).unwrap();
        assert_eq!(coordinators.turn_ended(&run, "lead", &mut inbox), CoordinatorStep::Nothing);
        finish(&mut run, "api", "api done");
        assert_eq!(coordinators.result_arrived(&run, "api", &mut inbox), wake(&["api"], &[]));
        run.reported.insert("api".into());
        assert_eq!(run.status("ui"), Some(Status::Ready));
        assert_eq!(
            coordinators.turn_ended(&run, "lead", &mut inbox),
            CoordinatorStep::Nothing,
            "`ui` is not over"
        );
        finish(&mut run, "ui", "ui done");
        assert_eq!(coordinators.result_arrived(&run, "ui", &mut inbox), wake(&["ui"], &[]));
        run.reported.insert("ui".into());
        assert_eq!(coordinators.turn_ended(&run, "lead", &mut inbox), CoordinatorStep::Complete);
        assert!(coordinators.idle.is_empty());
    }

    #[test]
    fn after_twenty_wakes_results_are_merged_without_a_turn() {
        let mut run = coordinated_run(0);
        let mut coordinators = Coordinators::default();
        let mut inbox: HashMap<String, Vec<String>> = HashMap::default();
        // `slow` keeps it waiting throughout.
        add_requested(&mut run, added("slow", &[]), None).unwrap();
        assert_eq!(coordinators.turn_ended(&run, "lead", &mut inbox), CoordinatorStep::Nothing);
        for round in 0..COORDINATOR_TURNS {
            let id = format!("task-{round}");
            add_requested(&mut run, added(&id, &[]), None).unwrap();
            finish(&mut run, &id, "done");
            assert_eq!(coordinators.result_arrived(&run, &id, &mut inbox), wake(&[&id], &[]));
            run.reported.insert(id);
            assert_eq!(coordinators.turn_ended(&run, "lead", &mut inbox), CoordinatorStep::Nothing);
        }
        assert!(!coordinators.takes_turns("lead"));

        add_requested(&mut run, added("late", &[]), None).unwrap();
        finish(&mut run, "late", "done");
        assert_eq!(
            coordinators.result_arrived(&run, "late", &mut inbox),
            CoordinatorStep::Merge {
                tasks: vec!["late".into()]
            }
        );
        run.reported.insert("late".into());
        assert_eq!(
            coordinators.merged(&run, "lead", &mut inbox),
            CoordinatorStep::Nothing,
            "`slow` is not over"
        );
        assert!(coordinators.idle.contains("lead"));
        finish(&mut run, "slow", "done");
        assert_eq!(
            coordinators.result_arrived(&run, "slow", &mut inbox),
            CoordinatorStep::Merge {
                tasks: vec!["slow".into()]
            }
        );
        run.reported.insert("slow".into());
        assert_eq!(coordinators.merged(&run, "lead", &mut inbox), CoordinatorStep::Complete);
        assert_eq!(coordinators.wakes.get("lead"), Some(&COORDINATOR_TURNS));
    }

    #[test]
    fn stopping_the_coordinator_stops_what_it_added() {
        let mut run = coordinated_run(0);
        add_requested(&mut run, added("api", &[]), None).unwrap();
        add_requested(&mut run, added("ui", &["api"]), None).unwrap();
        add_requested(&mut run, added("docs", &[]), None).unwrap();
        run.start("api").unwrap();
        finish(&mut run, "docs", "docs done");
        assert!(end_what_it_added(&mut run, "api").is_empty(), "not the coordinator");

        run.fail("lead", STOPPED_ERROR).unwrap();
        assert_eq!(end_what_it_added(&mut run, "lead"), ["api"], "its agent must be stopped");
        for id in ["api", "ui"] {
            assert_eq!(run.status(id), Some(Status::Failed), "{id}");
            assert_eq!(run.states[id].error.as_deref(), Some(COORDINATOR_ENDED));
        }
        assert_eq!(run.status("docs"), Some(Status::Done));
        assert!(run.is_finished());

        // With a retry left, what it added goes on.
        let mut run = coordinated_run(1);
        add_requested(&mut run, added("api", &[]), None).unwrap();
        run.start("api").unwrap();
        run.fail("lead", "the agent crashed").unwrap();
        assert!(end_what_it_added(&mut run, "lead").is_empty());
        assert_eq!(run.status("api"), Some(Status::Running));
    }

    #[test]
    fn a_relaunched_coordinator_starts_with_the_results_it_had() {
        let mut run = coordinated_run(1);
        let mut coordinators = Coordinators::default();
        let mut inbox: HashMap<String, Vec<String>> = HashMap::default();
        coordinators.launched(&mut run, "lead");
        assert_eq!(start_commits(&run, "lead"), ["plan-1"]);
        run.diagram = Some(orchestrator::Diagram::new("w"));
        for id in ["api", "ui"] {
            add_requested(&mut run, added(id, &[]), None).unwrap();
        }
        add_requested(&mut run, added("slow", &[]), Some("Slow job".into())).unwrap();
        add_requested(&mut run, added("next", &["slow"]), None).unwrap();
        run.start("slow").unwrap();
        finish(&mut run, "api", "api done");
        fail(&mut run, "ui", "broke");
        assert_eq!(coordinators.result_arrived(&run, "api", &mut inbox), CoordinatorStep::Nothing);
        coordinators.wakes.insert("lead".into(), 5);

        run.fail("lead", "the agent crashed").unwrap();
        assert_eq!(run.status("lead"), Some(Status::Ready));
        run.start("lead").unwrap();
        coordinators.launched(&mut run, "lead");
        assert!(coordinators.reports.is_empty() && coordinators.idle.is_empty());
        assert_eq!(coordinators.wakes.get("lead"), None, "the wake count restarts");
        assert_eq!(start_commits(&run, "lead"), ["plan-1", "api-1"]);
        let prompt =
            task_prompt(&run, "lead", Path::new("/runs/one.json"), Path::new("/bin/crab-workflow"));
        assert!(
            prompt.contains("These tasks you added are already done and merged:\n\n## Task `api`\napi done\n"),
            "{prompt}"
        );
        assert!(prompt.contains("## Task `ui` failed\nbroke\n"), "{prompt}");
        // The ones still running or waiting are named too, with their titles.
        assert_eq!(run.status("next"), Some(Status::Blocked));
        assert!(
            prompt.contains("Still running or waiting, tasks you added: `slow` (Slow job), `next`."),
            "{prompt}"
        );
        assert!(prompt.ends_with("Your task:\nlead it"));
        // What its prompt told it is not reported again, and is remembered with the run.
        assert!(run.reported.contains("api") && run.reported.contains("ui"));
        assert!(!run.reported.contains("slow") && !run.reported.contains("next"));
        assert_eq!(coordinators.result_arrived(&run, "api", &mut inbox), CoordinatorStep::Nothing);
        assert!(coordinators.reports.is_empty());
    }

    #[test]
    fn a_conflict_note_names_every_task_whose_work_was_merged() {
        // Orchestration only: the coordinator waits for nothing.
        let mut run = Run::new(
            Workflow::parse(
                "name = \"w\"\n[[task]]\nid = \"lead\"\nprompt = \"lead it\"\n\
                 coordinator = true\nretries = 1\n",
            )
            .unwrap(),
        )
        .unwrap();
        run.start("lead").unwrap();
        for id in ["api", "ui"] {
            add_requested(&mut run, added(id, &[]), None).unwrap();
            finish(&mut run, id, "done");
        }
        run.fail("lead", "the agent crashed").unwrap();
        run.start("lead").unwrap();
        assert_eq!(start_commits(&run, "lead"), ["api-1", "ui-1"]);
        let note = conflict_note(&run, "lead", &["src/main.rs".into()]);
        assert!(note.contains("the tasks `api`, `ui` worked in parallel"), "{note}");

        // A task it adds re-merges what the coordinator started from.
        let mut run = coordinated_run(0);
        add_requested(&mut run, added("api", &[]), None).unwrap();
        finish(&mut run, "api", "done");
        add_requested(&mut run, added("docs", &["api"]), None).unwrap();
        let note = conflict_note(&run, "docs", &["README.md".into()]);
        assert!(note.contains("the tasks `plan`, `api` worked in parallel"), "{note}");
    }

    #[test]
    fn an_added_task_lands_on_the_runs_diagram() {
        let mut run = coordinated_run(0);
        let mut diagram = Diagram::new("Test");
        assert_eq!(diagram.add_node("plan", 0., 0.), "plan");
        assert_eq!(diagram.add_node("lead", 400., 0.), "lead");
        run.diagram = Some(diagram);

        add_requested(&mut run, added("tests", &[]), Some("Write the tests".into())).unwrap();
        add_requested(&mut run, added("docs", &[]), None).unwrap();
        assert_eq!(run.added_by.get("tests").map(String::as_str), Some("lead"));
        let diagram = run.diagram.as_ref().unwrap();
        let title = |id: &str| {
            diagram
                .nodes
                .iter()
                .find(|node| node.id == id)
                .map(|node| node.title.clone())
        };
        assert_eq!(title("tests").as_deref(), Some("Write the tests"));
        assert_eq!(title("docs").as_deref(), Some("docs"), "no title: the id");
        assert!(diagram.edges.iter().any(|edge| edge.from == "lead" && edge.to == "tests"));
        finish(&mut run, "tests", "they pass");
        assert_eq!(report_text(&run, "tests", &[]), "Task `Write the tests` you added is done: they pass");

        // A refused task changes neither the run nor its diagram.
        let before = run.clone();
        assert!(add_requested(&mut run, added("tests", &[]), None).is_err());
        assert!(add_requested(&mut run, added("loop", &["lead"]), None).is_err());
        assert_eq!(run, before);

        let mut plain = Run::new(
            Workflow::parse("name = \"w\"\n[[task]]\nid = \"a\"\nprompt = \"x\"\n").unwrap(),
        )
        .unwrap();
        plain.start("a").unwrap();
        assert_eq!(
            add_requested(&mut plain, added("b", &[]), None),
            Err("the workflow has no coordinator".to_string())
        );
    }

    #[test]
    fn a_report_says_how_an_added_task_ended() {
        let mut run = coordinated_run(0);
        add_requested(&mut run, added("api", &[]), None).unwrap();
        add_requested(&mut run, added("ui", &[]), None).unwrap();
        finish(&mut run, "api", "  POST /login is in src/api.rs\n");
        fail(&mut run, "ui", "tests did not pass");
        assert_eq!(
            report_text(&run, "api", &[]),
            "Task `api` you added is done: POST /login is in src/api.rs"
        );
        assert_eq!(report_text(&run, "ui", &[]), "Task `ui` you added failed: tests did not pass");
        let conflicts = report_text(&run, "api", &["src/main.rs".into(), "Cargo.toml".into()]);
        assert!(
            conflicts.starts_with("Task `api` you added is done: POST /login is in src/api.rs\n\n"),
            "{conflicts}"
        );
        assert!(
            conflicts.contains(
                "conflict markers (<<<<<<<, =======, >>>>>>>) in `src/main.rs`, `Cargo.toml`"
            ),
            "{conflicts}"
        );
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
