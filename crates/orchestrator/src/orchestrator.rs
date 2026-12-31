//! A workflow is a set of tasks for agents, some of which wait for others. A run walks the
//! workflow: it says which tasks may start, and records how each one ended. Nothing here starts an
//! agent or touches the UI; the caller does that and reports back.

use anyhow::{Context as _, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

pub mod diagram;
pub mod diagram_store;
mod mcp;
mod node_task;
pub mod schedule;

pub use schedule::{TaskStart, TimeOfDay};
pub use diagram::{
    Diagram, DiagramError, DiagramSettings, Edge, EdgeKind, LayoutAlign, MAX_NODE_HEIGHT, MAX_NODE_WIDTH, MIN_NODE_HEIGHT,
    MIN_NODE_WIDTH, Node, Side, Viewport, is_valid_color,
};
pub use diagram_store::{
    DiagramStore, DiagramSummary, LoadError, diagrams_directory, scratch_key, scratch_root,
};
pub use mcp::serve_mcp;
pub use node_task::{NodeBrief, brief_for_node, explain_prompt, render_task};

/// How a task's chat runs: its model, effort, permission and the agent's own options, each
/// spelled as the agent spells it. What is not set is the chat's default.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// A reasoning level: "low", "medium", "high", …
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// A permission mode: "ask", "accept_edits", "auto", "full_access", …
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission: Option<String>,
    /// Option id to choice id, such as opencode's "agent".
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub options: BTreeMap<String, String>,
}

impl TaskSettings {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// One job for one agent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskSpec {
    pub id: String,
    /// "claude", "codex" or "opencode". The caller picks its default when absent.
    #[serde(default)]
    pub agent: Option<String>,
    /// What to ask the agent.
    pub prompt: String,
    /// Tasks that must be done before this one starts.
    #[serde(default)]
    pub depends_on: Vec<String>,
    /// Tasks that must have ended, done or failed, before this one starts. A failure here does
    /// not stop this task: it is told about it instead.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<String>,
    /// How many times a failed attempt is tried again.
    #[serde(default)]
    pub retries: u32,
    /// A coordinator is told how to add tasks and message other tasks while the workflow runs.
    #[serde(default)]
    pub coordinator: bool,
    /// An integrator runs last, when every other task has ended, and gathers what they left:
    /// it is told every result and failure, and its working directory holds the code they
    /// left merged, conflicts to resolve included. A diagram makes it wait for all other tasks;
    /// in a workflow file, list what it waits for. At most one, and no task waits for it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub integrator: bool,
    /// How the task's chat runs.
    #[serde(default, skip_serializing_if = "TaskSettings::is_empty")]
    pub settings: TaskSettings,
    /// When it starts once the tasks it waits for let it: `start = { after_minutes = 10 }` or
    /// `start = { at = "09:30" }`. Right away when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<TaskStart>,
    /// Minutes to wait once a task it waits for has ended, by that task's id:
    /// `waits = { api = 60 }`. [`Self::start`] counts from the end of the longest of them.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub waits: BTreeMap<String, u32>,
}

impl TaskSpec {
    /// Every task this one waits for, in [`Self::depends_on`] then [`Self::after`].
    pub fn waits_for(&self) -> impl Iterator<Item = &String> {
        self.depends_on.iter().chain(&self.after)
    }
}

/// The fewest and most rounds a loop may have, the first pass included.
pub const LOOP_ROUNDS: std::ops::RangeInclusive<u32> = 2..=10;
/// The rounds of a loop that does not say.
pub const DEFAULT_LOOP_ROUNDS: u32 = 3;

pub(crate) fn default_loop_rounds() -> u32 {
    DEFAULT_LOOP_ROUNDS
}

/// A way back: when task `from` is done, the tasks from `to` through `from` run again, with what
/// `from` said given to `to`, until `from` says `stop_when` or the loop has run `rounds` times.
/// `from` must wait for `to`, directly or through other tasks. A loop is not something a task
/// waits for, so the tasks still wait for each other without a cycle.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Loop {
    pub from: String,
    pub to: String,
    /// How many times the loop runs, the first pass included; kept within [`LOOP_ROUNDS`].
    #[serde(default = "default_loop_rounds")]
    pub rounds: u32,
    /// Words that end the loop early when `from`'s final reply contains them, ignoring case.
    /// Empty: the loop always runs `rounds` times.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub stop_when: String,
}

impl Loop {
    /// [`Self::rounds`] kept within [`LOOP_ROUNDS`].
    pub fn rounds(&self) -> u32 {
        self.rounds
            .clamp(*LOOP_ROUNDS.start(), *LOOP_ROUNDS.end())
    }

    /// Whether `reply` asks to end the loop.
    pub fn says_stop(&self, reply: &str) -> bool {
        let stop_when = self.stop_when.trim();
        !stop_when.is_empty() && reply.to_lowercase().contains(&stop_when.to_lowercase())
    }
}

/// Something a running task asks of the workflow it belongs to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    /// Adds a task to the run.
    AddTask {
        task: TaskSpec,
        /// What the diagram shows on the new node; the task id when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
    /// Sends a message to the chat of a task, which must be running, from task `from` if given.
    Message {
        to: String,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<String>,
    },
    /// Starts a failed task over (see [`Run::retry`]).
    Rerun { task: String },
}

/// Where the requests for the run saved at `run_path` are left for the app to pick up.
pub fn requests_directory(run_path: &Path) -> std::path::PathBuf {
    run_path.with_extension("requests")
}

/// Leaves `request` for the app. Returns the file the app will answer next to, by replacing
/// its `.json` with `.result`.
pub fn write_request(directory: &Path, request: &Request) -> Result<std::path::PathBuf> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    std::fs::create_dir_all(directory)?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let name = format!(
        "{stamp:040}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let temporary = directory.join(format!("{name}.tmp"));
    std::fs::write(&temporary, serde_json::to_vec(request)?)?;
    let path = directory.join(format!("{name}.json"));
    std::fs::rename(&temporary, &path)?;
    Ok(path)
}

/// How long [`send_request`] waits for the app to answer.
pub const ANSWER_WITHIN: std::time::Duration = std::time::Duration::from_secs(20);

/// Leaves `request` for the app that carries out the run saved at `run_file`, and waits for its
/// answer: `Ok` when it was done, or the reason it was refused. Fails too when the app does not
/// answer in time, such as when the run is not going on.
pub fn send_request(run_file: &Path, request: &Request) -> Result<()> {
    let request_file = write_request(&requests_directory(run_file), request)?;
    let answer_file = request_file.with_extension("result");
    let started = std::time::Instant::now();
    while started.elapsed() < ANSWER_WITHIN {
        if let Ok(answer) = std::fs::read_to_string(&answer_file) {
            std::fs::remove_file(&answer_file).ok();
            return match answer.strip_prefix("error: ") {
                Some(reason) => bail!("{reason}"),
                None => Ok(()),
            };
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    std::fs::remove_file(&request_file).ok();
    bail!(
        "Crab did not answer within {} seconds; is the workflow still running?",
        ANSWER_WITHIN.as_secs()
    )
}

/// Takes the pending requests, oldest first, removing their files. A file that cannot be read
/// is removed too and comes back as an error, so it is not tried again and again.
pub fn take_requests(directory: &Path) -> Vec<(std::path::PathBuf, Result<Request>)> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut files: Vec<_> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "json"))
        .collect();
    files.sort();
    files
        .into_iter()
        .map(|path| {
            let request = std::fs::read(&path)
                .map_err(anyhow::Error::from)
                .and_then(|bytes| Ok(serde_json::from_slice::<Request>(&bytes)?));
            std::fs::remove_file(&path).ok();
            (path, request)
        })
        .collect()
}

/// Answers the request that was left at `request_path`: `Ok` or the reason it was refused.
pub fn write_result(request_path: &Path, outcome: &std::result::Result<(), String>) {
    let text = match outcome {
        Ok(()) => "ok".to_string(),
        Err(reason) => format!("error: {reason}"),
    };
    std::fs::write(request_path.with_extension("result"), text).ok();
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Workflow {
    pub name: String,
    #[serde(rename = "task", default)]
    pub tasks: Vec<TaskSpec>,
    #[serde(rename = "loop", default, skip_serializing_if = "Vec::is_empty")]
    pub loops: Vec<Loop>,
}

impl Workflow {
    /// Reads a workflow written as TOML:
    ///
    /// ```toml
    /// name = "Add login"
    /// [[task]]
    /// id = "api"
    /// prompt = "Write the login endpoint"
    /// [[task]]
    /// id = "ui"
    /// prompt = "Write the login form"
    /// depends_on = ["api"]
    /// ```
    pub fn parse(source: &str) -> Result<Self> {
        let workflow: Workflow = toml::from_str(source).context("the workflow is not valid TOML")?;
        workflow.validate()?;
        Ok(workflow)
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(!self.tasks.is_empty(), "the workflow has no tasks");
        let mut ids = BTreeSet::new();
        for task in &self.tasks {
            ensure!(!task.id.trim().is_empty(), "a task has an empty id");
            ensure!(
                !task.prompt.trim().is_empty(),
                "task `{}` has an empty prompt",
                task.id
            );
            ensure!(ids.insert(task.id.as_str()), "task id `{}` is used twice", task.id);
            let own_wait = match task.start {
                Some(TaskStart::AfterMinutes(minutes)) => Some(minutes),
                _ => None,
            };
            ensure!(
                own_wait
                    .iter()
                    .chain(task.waits.values())
                    .all(|minutes| *minutes <= schedule::MAX_WAIT_MINUTES),
                "task `{}` waits longer than a week",
                task.id
            );
            if let Some(stranger) = task
                .waits
                .keys()
                .find(|earlier| !task.waits_for().any(|waited| waited == *earlier))
            {
                bail!(
                    "task `{}` has a wait after `{stranger}`, which it does not depend on",
                    task.id
                );
            }
        }
        for task in &self.tasks {
            for dependency in task.waits_for() {
                ensure!(
                    dependency != &task.id,
                    "task `{}` depends on itself",
                    task.id
                );
                ensure!(
                    ids.contains(dependency.as_str()),
                    "task `{}` depends on `{dependency}`, which does not exist",
                    task.id
                );
            }
        }
        if let Some(integrator) = self.tasks.iter().find(|task| task.integrator) {
            ensure!(
                self.tasks.iter().filter(|task| task.integrator).count() == 1,
                "only one task can integrate"
            );
            ensure!(!integrator.coordinator, "the coordinator cannot be the integrator");
            ensure!(
                self.tasks
                    .iter()
                    .all(|task| task.id == integrator.id
                        || task.waits_for().all(|waited| *waited != integrator.id)),
                "the integrator runs last: no task can wait for `{}`",
                integrator.id
            );
        }
        if let Some(cycle) = self.find_cycle() {
            bail!("tasks wait for each other in a loop: {}", cycle.join(" → "));
        }
        ensure!(
            self.tasks.iter().filter(|task| task.coordinator).count() <= 1,
            "only one task can coordinate"
        );
        let mut closing = BTreeSet::new();
        for repeat in &self.loops {
            for end in [&repeat.from, &repeat.to] {
                ensure!(
                    ids.contains(end.as_str()),
                    "a loop goes through `{end}`, which does not exist"
                );
            }
            ensure!(
                repeat.from != repeat.to,
                "task `{}` loops back to itself",
                repeat.from
            );
            ensure!(
                self.waits_on(&repeat.from, &repeat.to),
                "the loop from `{}` back to `{}` goes nowhere: `{}` does not run after `{}`",
                repeat.from,
                repeat.to,
                repeat.from,
                repeat.to
            );
            ensure!(
                closing.insert(repeat.from.as_str()),
                "task `{}` loops back twice",
                repeat.from
            );
            ensure!(
                self.loop_body(repeat).into_iter().all(|id| {
                    self.tasks
                        .iter()
                        .find(|task| task.id == id)
                        .is_none_or(|task| !task.coordinator)
                }),
                "the coordinator cannot be inside a loop"
            );
            ensure!(
                self.loop_body(repeat).into_iter().all(|id| {
                    self.tasks
                        .iter()
                        .find(|task| task.id == id)
                        .is_none_or(|task| !task.integrator)
                }),
                "the integrator cannot be inside a loop"
            );
        }
        Ok(())
    }

    /// The task that coordinates the run, if the workflow has one.
    pub fn coordinator(&self) -> Option<&str> {
        self.tasks
            .iter()
            .find(|task| task.coordinator)
            .map(|task| task.id.as_str())
    }

    /// The tasks that may run at the same time as task `id`: those it does not wait for and that
    /// do not wait for it, in the order the workflow lists them.
    pub fn siblings(&self, id: &str) -> Vec<&str> {
        self.tasks
            .iter()
            .map(|task| task.id.as_str())
            .filter(|other| *other != id && !self.waits_on(id, other) && !self.waits_on(other, id))
            .collect()
    }

    /// Whether task `id` waits for task `earlier`, directly or through other tasks.
    pub fn waits_on(&self, id: &str, earlier: &str) -> bool {
        let mut seen = vec![id];
        let mut index = 0;
        while let Some(&current) = seen.get(index) {
            index += 1;
            let Some(task) = self.tasks.iter().find(|task| task.id == current) else {
                continue;
            };
            for dependency in task.waits_for() {
                if dependency == earlier {
                    return true;
                }
                if !seen.contains(&dependency.as_str()) {
                    seen.push(dependency);
                }
            }
        }
        false
    }

    /// The tasks a loop runs again: `to`, `from`, and every task between them (waiting for
    /// `to` and waited for by `from`), in the order the workflow lists them.
    pub fn loop_body(&self, repeat: &Loop) -> Vec<&str> {
        self.tasks
            .iter()
            .map(|task| task.id.as_str())
            .filter(|id| {
                (*id == repeat.to || self.waits_on(id, &repeat.to))
                    && (*id == repeat.from || self.waits_on(&repeat.from, id))
            })
            .collect()
    }

    /// The loop that goes back from task `id`, if any.
    pub fn loop_from(&self, id: &str) -> Option<&Loop> {
        self.loops.iter().find(|repeat| repeat.from == id)
    }

    /// The ids of one dependency loop, if there is any.
    fn find_cycle(&self) -> Option<Vec<String>> {
        let tasks: BTreeMap<&str, &TaskSpec> = self
            .tasks
            .iter()
            .map(|task| (task.id.as_str(), task))
            .collect();
        #[derive(Clone, Copy, PartialEq)]
        enum Mark {
            Visiting,
            Done,
        }
        fn visit<'a>(
            id: &'a str,
            tasks: &BTreeMap<&'a str, &'a TaskSpec>,
            marks: &mut BTreeMap<&'a str, Mark>,
            path: &mut Vec<&'a str>,
        ) -> Option<Vec<String>> {
            match marks.get(id) {
                Some(Mark::Done) => return None,
                Some(Mark::Visiting) => {
                    let start = path.iter().position(|visited| *visited == id).unwrap_or(0);
                    let mut cycle: Vec<String> =
                        path[start..].iter().map(|id| id.to_string()).collect();
                    cycle.push(id.to_string());
                    return Some(cycle);
                }
                None => {}
            }
            marks.insert(id, Mark::Visiting);
            path.push(id);
            for dependency in tasks[id].waits_for() {
                if let Some(cycle) = visit(dependency, tasks, marks, path) {
                    return Some(cycle);
                }
            }
            path.pop();
            marks.insert(id, Mark::Done);
            None
        }
        let mut marks = BTreeMap::new();
        for task in &self.tasks {
            if let Some(cycle) = visit(&task.id, &tasks, &mut marks, &mut Vec::new()) {
                return Some(cycle);
            }
        }
        None
    }

    /// The tasks grouped by how many tasks they wait for in a row: layer 0 waits for nothing,
    /// layer 1 only for layer 0, and so on. Inside a layer tasks keep the order they are listed in.
    /// Meant for drawing the workflow left to right.
    pub fn layers(&self) -> Vec<Vec<&str>> {
        fn depth<'a>(
            id: &'a str,
            tasks: &BTreeMap<&'a str, &'a TaskSpec>,
            known: &mut BTreeMap<&'a str, usize>,
        ) -> usize {
            if let Some(depth) = known.get(id) {
                return *depth;
            }
            let value = tasks
                .get(id)
                .map(|task| {
                    task.waits_for()
                        .map(|dependency| depth(dependency, tasks, known) + 1)
                        .max()
                        .unwrap_or(0)
                })
                .unwrap_or(0);
            known.insert(id, value);
            value
        }
        let tasks: BTreeMap<&str, &TaskSpec> = self
            .tasks
            .iter()
            .map(|task| (task.id.as_str(), task))
            .collect();
        let mut known = BTreeMap::new();
        let mut layers: Vec<Vec<&str>> = Vec::new();
        for task in &self.tasks {
            let layer = depth(&task.id, &tasks, &mut known);
            if layers.len() <= layer {
                layers.resize_with(layer + 1, Vec::new);
            }
            layers[layer].push(task.id.as_str());
        }
        layers
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Waiting for tasks it depends on.
    Blocked,
    /// May start now.
    Ready,
    Running,
    /// Its agent was cut off through no fault of the task, which goes on in the same chat once
    /// it can (see [`Pause`]).
    Paused,
    Done,
    /// Out of attempts.
    Failed,
}

/// Why the agent of a task was cut off.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PauseCause {
    UsageLimit,
    /// The agent's service could not be reached.
    Network,
    /// The agent's service is overloaded or failing.
    Unavailable,
    SignIn,
    Billing,
}

/// How a [`Status::Paused`] task came to stop, and when it may go on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pause {
    pub cause: PauseCause,
    /// What the agent said.
    #[serde(default)]
    pub message: String,
    /// When it is worth going on, in milliseconds since the Unix epoch; `None` when only the
    /// user can do something about the cause.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_at: Option<u64>,
    /// The files the task was still to clear of conflict markers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflicted: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskState {
    pub status: Status,
    /// How many times the task was started.
    pub attempts: u32,
    /// Why the last attempt failed.
    #[serde(default)]
    pub error: Option<String>,
    /// The chat running the latest attempt, by the caller's id.
    #[serde(default)]
    pub chat: Option<String>,
    /// What a finished task left behind.
    #[serde(default)]
    pub result: Option<TaskResult>,
    /// Every start of the task, the first one first: retries and loop rounds each add one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tries: Vec<Try>,
    /// For a task with a [`TaskSpec::start`] or [`TaskSpec::waits`], once it is ready: when it
    /// starts, in milliseconds since the Unix epoch. It stays when the task is tried again, which
    /// it is right away.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_at: Option<u64>,
    /// Set while the task is [`Status::Paused`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause: Option<Pause>,
    /// How many times the latest try was paused.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub pauses: u32,
}

fn is_zero(count: &u32) -> bool {
    *count == 0
}

/// What an agent used: tokens read and written, and what that cost.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Spent {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    /// In millionths of a US dollar; zero for an agent that doesn't report a cost.
    #[serde(default)]
    pub micro_usd: u64,
}

impl Spent {
    pub fn tokens(&self) -> u64 {
        self.input_tokens + self.output_tokens
    }

    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    pub fn usd(&self) -> f64 {
        self.micro_usd as f64 / 1_000_000.0
    }
}

impl std::ops::AddAssign for Spent {
    fn add_assign(&mut self, other: Self) {
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.micro_usd += other.micro_usd;
    }
}

/// One start of a task, for showing when and how it ran.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Try {
    /// When it started, in milliseconds since the Unix epoch.
    pub started_at: u64,
    /// When it ended, in milliseconds since the Unix epoch; `None` while it runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<u64>,
    /// [`Status::Done`] or [`Status::Failed`] once it ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<Status>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The chat that ran it, by the caller's id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat: Option<String>,
    /// The whole prompt the agent was sent, with what the caller added to the task's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// What the chat that ran it used, as far as it is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spent: Option<Spent>,
}

/// Now, in milliseconds since the Unix epoch.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

/// What a finished task left behind for the tasks after it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskResult {
    /// The code as the task left it, as a commit the caller can start from.
    pub commit: String,
    /// What the agent said at the end.
    pub summary: String,
    /// The task closes a loop and its whole final reply asked to end the loop
    /// ([`Loop::says_stop`]); the summary may be too short to tell.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stop: bool,
    /// The commit the task started from: what `commit` changed is the difference from it.
    /// Results saved before this was recorded have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// The git directory both commits are in (the project's, or the scratchpad's), which
    /// outlives the task's worktree. Results saved before this was recorded have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<std::path::PathBuf>,
    /// The commit checked out in the task's worktree when it ended: one made there later is
    /// someone's own. Results saved before this was recorded have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
}

/// A workflow being carried out. Not `Eq`: the diagram it keeps has `f32` positions.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Run {
    pub workflow: Workflow,
    pub states: BTreeMap<String, TaskState>,
    /// Where the run was started from, such as [`diagram::run_source`] for a diagram. Runs saved
    /// before this field existed, and runs of a TOML file, have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// For a project that is not a git repository: the commit of the scratchpad repository the
    /// run snapshotted the project into, which the tasks start from. Kept so a resumed run starts
    /// its tasks from the same files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scratch_base: Option<String>,
    /// The commit the run's first task started from: what the whole run changed is the
    /// difference from it. Runs saved before this field existed have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// How many times each loop went back, by the task it goes back from ([`Loop::from`]).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub looped: BTreeMap<String, u32>,
    /// When the run was started, in seconds since the Unix epoch. Runs saved before this field
    /// existed have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<u64>,
    /// The diagram the run was started from, as it was then, so the run history can draw the
    /// run on the nodes it had even after the diagram changed. Runs of a TOML file, and runs
    /// saved before this field existed, have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagram: Option<Diagram>,
    /// The user stopped the run (see [`Run::stop`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stopped: bool,
    /// When the run finished or was stopped, in milliseconds since the Unix epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<u64>,
    /// What the user wrote about the run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// The coordinator that added each task it added, by task id.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub added_by: BTreeMap<String, String>,
    /// The added tasks whose result the coordinator was given.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub reported: BTreeSet<String>,
    /// Started by its schedule and not by the user. Runs saved before this field existed do not
    /// say.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub scheduled: bool,
}

/// Ends the latest try of `state` if it is still open.
fn close_try(state: &mut TaskState, outcome: Status, error: Option<&str>) {
    if let Some(latest) = state.tries.last_mut()
        && latest.ended_at.is_none()
    {
        latest.ended_at = Some(now_ms());
        latest.outcome = Some(outcome);
        latest.error = error.map(str::to_string);
    }
}

/// Why the tasks a stopped run cut short failed.
pub const STOPPED_ERROR: &str = "stopped by the user";

/// A run read back from disk, by [`Run::all_from`].
#[derive(Clone, Debug)]
pub struct SavedRun {
    pub path: std::path::PathBuf,
    /// When the file was last written.
    pub modified: std::time::SystemTime,
    pub run: Run,
}

impl SavedRun {
    /// When the run was started, or, for a run that doesn't say, when it was last saved.
    pub fn started(&self) -> std::time::SystemTime {
        self.run
            .started_at
            .map(|seconds| std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds))
            .unwrap_or(self.modified)
    }
}

impl Run {
    pub fn new(workflow: Workflow) -> Result<Self> {
        workflow.validate()?;
        let states = workflow
            .tasks
            .iter()
            .map(|task| {
                let status = if task.waits_for().next().is_none() {
                    Status::Ready
                } else {
                    Status::Blocked
                };
                (
                    task.id.clone(),
                    TaskState {
                        status,
                        attempts: 0,
                        error: None,
                        chat: None,
                        result: None,
                        tries: Vec::new(),
                        start_at: None,
                        pause: None,
                        pauses: 0,
                    },
                )
            })
            .collect();
        let mut run = Self {
            workflow,
            states,
            source: None,
            scratch_base: None,
            base: None,
            looped: BTreeMap::new(),
            started_at: None,
            diagram: None,
            stopped: false,
            ended_at: None,
            note: None,
            added_by: BTreeMap::new(),
            reported: BTreeSet::new(),
            scheduled: false,
        };
        run.set_start_times();
        Ok(run)
    }

    /// Decides when each ready task with a [`TaskSpec::start`] or [`TaskSpec::waits`] starts,
    /// where that is not decided.
    fn set_start_times(&mut self) {
        let now = now_ms();
        let run_started = self.started_at.map_or(now, |seconds| seconds * 1000);
        for task in &self.workflow.tasks {
            if task.start.is_none() && task.waits.is_empty() {
                continue;
            }
            // Each wait counts from the end of its own task, which may be long before the last
            // task ended and made this one ready.
            let waited = task
                .waits
                .iter()
                .filter_map(|(earlier, minutes)| {
                    let ended = self.states.get(earlier)?.tries.last()?.ended_at?;
                    Some(ended.saturating_add(u64::from(*minutes) * schedule::MINUTE_MS))
                })
                .fold(now, u64::max);
            if let Some(state) = self.states.get_mut(&task.id)
                && state.status == Status::Ready
                && state.start_at.is_none()
            {
                let start_at = task.start.map_or(waited, |start| {
                    start.starts_at(waited, run_started, &chrono::Local)
                });
                state.start_at = Some(start_at.max(waited));
            }
        }
    }

    /// Ends the run: the tasks running or about to start fail with [`STOPPED_ERROR`], and no
    /// other task starts, not even one that runs whatever the outcome of those.
    pub fn stop(&mut self) {
        self.stopped = true;
        for state in self.states.values_mut() {
            if matches!(
                state.status,
                Status::Running | Status::Paused | Status::Ready
            ) {
                if state.status != Status::Ready {
                    close_try(state, Status::Failed, Some(STOPPED_ERROR));
                }
                state.pause = None;
                state.status = Status::Failed;
                state.error = Some(STOPPED_ERROR.to_string());
            }
        }
        self.note_end();
    }

    /// Remembers when the run ended, once it has.
    fn note_end(&mut self) {
        if self.ended_at.is_none() && self.is_finished() {
            self.ended_at = Some(now_ms());
        }
    }

    /// Remembers the whole prompt the latest try of running task `id` was sent.
    pub fn set_prompt(&mut self, id: &str, prompt: impl Into<String>) -> Result<()> {
        self.expect_running(id)?;
        let state = self.states.get_mut(id).context("unknown task")?;
        if let Some(latest) = state.tries.last_mut() {
            latest.prompt = Some(prompt.into());
        }
        Ok(())
    }

    /// The round of the loop going back from `id` that the task is in, counting from 1, with
    /// the loop; `None` when no loop goes back from it.
    pub fn closing_round(&self, id: &str) -> Option<(&Loop, u32)> {
        let repeat = self.workflow.loop_from(id)?;
        Some((repeat, self.looped.get(id).copied().unwrap_or(0) + 1))
    }

    /// For a task a loop went back to: the task the loop came from, with what it left, and the
    /// round about to run (2 or more).
    pub fn loop_feedback(&self, id: &str) -> Option<(&str, &TaskResult, u32)> {
        self.workflow
            .loops
            .iter()
            .filter(|repeat| repeat.to == id)
            .find_map(|repeat| {
                let looped = *self.looped.get(&repeat.from)?;
                let result = self.states.get(&repeat.from)?.result.as_ref()?;
                (looped > 0).then(|| (repeat.from.as_str(), result, looped + 1))
            })
    }

    /// Sends the run back through the loop leaving `id` when it has rounds left and `id` did not
    /// ask to stop: the tasks of the loop wait again as if they never ran, keeping what they last
    /// left until they leave something new. Loops lying wholly inside start counting afresh.
    fn go_round(&mut self, id: &str) {
        let Some((repeat, round)) = self.closing_round(id) else {
            return;
        };
        let stop = self
            .states
            .get(id)
            .and_then(|state| state.result.as_ref())
            .is_some_and(|result| result.stop);
        if stop || round >= repeat.rounds() {
            return;
        }
        let body: Vec<String> = self
            .workflow
            .loop_body(repeat)
            .into_iter()
            .map(str::to_string)
            .collect();
        for task in &body {
            if let Some(state) = self.states.get_mut(task) {
                state.status = Status::Blocked;
                state.attempts = 0;
                state.error = None;
                state.start_at = None;
            }
        }
        let inner: Vec<String> = self
            .workflow
            .loops
            .iter()
            .filter(|inner| inner.from != id && body.contains(&inner.from) && body.contains(&inner.to))
            .map(|inner| inner.from.clone())
            .collect();
        for from in inner {
            self.looped.remove(&from);
        }
        self.looped.insert(id.to_string(), round);
    }

    fn spec(&self, id: &str) -> Result<&TaskSpec> {
        self.workflow
            .tasks
            .iter()
            .find(|task| task.id == id)
            .with_context(|| format!("there is no task `{id}`"))
    }

    pub fn status(&self, id: &str) -> Option<Status> {
        self.states.get(id).map(|state| state.status)
    }

    /// Whether what `task` waits for lets it start: every [`TaskSpec::depends_on`] done, every
    /// [`TaskSpec::after`] done or failed. The integrator, which gathers whatever is left, does
    /// not wait for those that will never run.
    fn may_start(&self, task: &TaskSpec) -> bool {
        task.depends_on
            .iter()
            .all(|dependency| self.status(dependency) == Some(Status::Done))
            && task.after.iter().all(|earlier| {
                matches!(self.status(earlier), Some(Status::Done | Status::Failed))
                    || (task.integrator && self.stuck().contains(&earlier.as_str()))
            })
    }

    /// Makes ready the blocked tasks that may start now.
    fn free_blocked(&mut self) {
        let freed: Vec<String> = self
            .workflow
            .tasks
            .iter()
            .filter(|task| self.status(&task.id) == Some(Status::Blocked) && self.may_start(task))
            .map(|task| task.id.clone())
            .collect();
        for id in freed {
            if let Some(state) = self.states.get_mut(&id) {
                state.status = Status::Ready;
            }
        }
        self.set_start_times();
    }

    /// The ready tasks whose time to start has come at `now`, in milliseconds since the Unix
    /// epoch.
    pub fn due(&self, now: u64) -> Vec<&TaskSpec> {
        self.ready()
            .into_iter()
            .filter(|task| self.starts_later(&task.id, now).is_none())
            .collect()
    }

    /// When ready task `id` starts, if that is after `now`; both in milliseconds since the Unix
    /// epoch.
    pub fn starts_later(&self, id: &str, now: u64) -> Option<u64> {
        let state = self.states.get(id)?;
        state
            .start_at
            .filter(|at| state.status == Status::Ready && *at > now)
    }

    /// The tasks that may start now, or at the time they are to (see [`Self::due`]), in the order
    /// the workflow lists them.
    pub fn ready(&self) -> Vec<&TaskSpec> {
        self.workflow
            .tasks
            .iter()
            .filter(|task| self.status(&task.id) == Some(Status::Ready))
            .collect()
    }

    /// Marks a ready task as running. Starting any other task is a mistake of the caller.
    pub fn start(&mut self, id: &str) -> Result<()> {
        self.spec(id)?;
        let state = self.states.get_mut(id).context("unknown task")?;
        ensure!(
            state.status == Status::Ready,
            "task `{id}` is {:?}, not ready",
            state.status
        );
        state.status = Status::Running;
        state.pause = None;
        state.pauses = 0;
        state.attempts += 1;
        state.tries.push(Try {
            started_at: now_ms(),
            ended_at: None,
            outcome: None,
            error: None,
            chat: None,
            prompt: None,
            spent: None,
        });
        Ok(())
    }

    /// Adds a task while the run is going. It waits for its dependencies like any other task and
    /// starts at once when they are all done. A task that is refused leaves the run unchanged.
    pub fn add_task(&mut self, task: TaskSpec) -> Result<()> {
        ensure!(!self.stopped, "the run was stopped");
        let mut workflow = self.workflow.clone();
        workflow.tasks.push(task.clone());
        workflow.validate()?;
        let ready = self.may_start(&task);
        self.states.insert(
            task.id,
            TaskState {
                status: if ready { Status::Ready } else { Status::Blocked },
                attempts: 0,
                error: None,
                chat: None,
                result: None,
                tries: Vec::new(),
                start_at: None,
                pause: None,
                pauses: 0,
            },
        );
        self.workflow = workflow;
        self.set_start_times();
        Ok(())
    }

    /// Adds a task on behalf of the running coordinator `coordinator`, which must not end up
    /// waiting for it: the coordinator itself and what waits for the coordinator are refused as
    /// dependencies. A task that is refused leaves the run unchanged.
    pub fn add_task_by(&mut self, coordinator: &str, task: TaskSpec) -> Result<()> {
        ensure!(
            self.status(coordinator) == Some(Status::Running),
            "the coordinator is not running"
        );
        ensure!(!task.coordinator, "a task the coordinator adds cannot coordinate");
        ensure!(
            !self.states.contains_key(&task.id),
            "task id `{}` is used twice",
            task.id
        );
        ensure!(
            task.waits_for().all(|dependency| {
                dependency != coordinator && !self.workflow.waits_on(dependency, coordinator)
            }),
            "a task the coordinator adds cannot wait for it"
        );
        let id = task.id.clone();
        self.add_task(task)?;
        self.added_by.insert(id, coordinator.to_string());
        Ok(())
    }

    /// Holds running task `id`, whose agent was cut off. Unlike [`Self::fail`] this uses up no
    /// retry and leaves its try open: the same chat goes on with it (see [`Self::resume`]).
    pub fn pause(&mut self, id: &str, pause: Pause) -> Result<()> {
        self.expect_running(id)?;
        let state = self.states.get_mut(id).context("unknown task")?;
        state.status = Status::Paused;
        state.pause = Some(pause);
        state.pauses += 1;
        Ok(())
    }

    /// Paused task `id` goes on in its chat. Returns what held it.
    pub fn resume(&mut self, id: &str) -> Result<Pause> {
        self.spec(id)?;
        let state = self.states.get_mut(id).context("unknown task")?;
        ensure!(
            state.status == Status::Paused,
            "task `{id}` is {:?}, not paused",
            state.status
        );
        let pause = state.pause.take().context("the pause is not known")?;
        state.status = Status::Running;
        Ok(pause)
    }

    /// The paused tasks and what holds each, in the order the workflow lists them.
    pub fn paused(&self) -> Vec<(&str, &Pause)> {
        self.workflow
            .tasks
            .iter()
            .filter(|task| self.status(&task.id) == Some(Status::Paused))
            .filter_map(|task| Some((task.id.as_str(), self.states.get(&task.id)?.pause.as_ref()?)))
            .collect()
    }

    /// Whether a task coordinator `coordinator` added is still blocked, ready, running or paused.
    pub fn waits_on_added(&self, coordinator: &str) -> bool {
        self.added_by
            .iter()
            .filter(|(_, by)| by.as_str() == coordinator)
            .any(|(id, _)| {
                matches!(
                    self.status(id),
                    Some(Status::Blocked | Status::Ready | Status::Running | Status::Paused)
                )
            })
    }

    /// Fails every task `coordinator` added that has not ended, with `error` and without a retry,
    /// and returns the ones that were running or paused, whose agents the caller must stop.
    pub fn end_added_by(&mut self, coordinator: &str, error: &str) -> Vec<String> {
        let mut running = Vec::new();
        for (id, _) in self.added_by.iter().filter(|(_, by)| by.as_str() == coordinator) {
            let Some(state) = self.states.get_mut(id) else {
                continue;
            };
            match state.status {
                Status::Running | Status::Paused => {
                    close_try(state, Status::Failed, Some(error));
                    state.pause = None;
                    running.push(id.clone());
                }
                Status::Blocked | Status::Ready => {}
                Status::Done | Status::Failed => continue,
            }
            state.status = Status::Failed;
            state.error = Some(error.to_string());
        }
        self.free_blocked();
        self.note_end();
        running
    }

    /// Remembers which chat runs the task's current attempt.
    pub fn set_chat(&mut self, id: &str, chat: impl Into<String>) -> Result<()> {
        self.spec(id)?;
        let state = self.states.get_mut(id).context("unknown task")?;
        let chat = chat.into();
        if state.status == Status::Running
            && let Some(latest) = state.tries.last_mut()
        {
            latest.chat = Some(chat.clone());
        }
        state.chat = Some(chat);
        Ok(())
    }

    /// Remembers what the chat of the latest try of `id` has used so far. Returns whether that
    /// changed anything.
    pub fn set_spent(&mut self, id: &str, spent: Spent) -> bool {
        let Some(latest) = self
            .states
            .get_mut(id)
            .and_then(|state| state.tries.last_mut())
        else {
            return false;
        };
        if latest.spent == Some(spent) {
            return false;
        }
        latest.spent = Some(spent);
        true
    }

    /// What every try of task `id` used, retries and loop rounds included.
    pub fn spent_by(&self, id: &str) -> Spent {
        let mut total = Spent::default();
        for attempt in self.states.get(id).into_iter().flat_map(|state| &state.tries) {
            total += attempt.spent.unwrap_or_default();
        }
        total
    }

    /// What the whole run used.
    pub fn total_spent(&self) -> Spent {
        let mut total = Spent::default();
        for id in self.states.keys() {
            total += self.spent_by(id);
        }
        total
    }

    /// Whether `later` waits for `earlier`, directly or through other tasks.
    fn waits_through(&self, later: &str, earlier: &str) -> bool {
        let mut seen = BTreeSet::new();
        let mut pending = vec![later];
        while let Some(id) = pending.pop() {
            let Ok(spec) = self.spec(id) else {
                continue;
            };
            for dependency in spec.waits_for() {
                if dependency == earlier {
                    return true;
                }
                if seen.insert(dependency.as_str()) {
                    pending.push(dependency);
                }
            }
        }
        false
    }

    /// Whether what `earlier` left is part of what `later` works on. A coordinator is given the
    /// work of the tasks it added, and passes it on to what waits for the coordinator.
    fn builds_on(&self, later: &str, earlier: &str) -> bool {
        self.waits_through(later, earlier)
            || self.added_by.get(earlier).is_some_and(|coordinator| {
                coordinator == later || self.waits_through(later, coordinator)
            })
    }

    /// The other tasks that changed a file task `id` changed too, with those files, sorted. Only
    /// tasks that could run side by side count: one that waits for the other, even through
    /// others, started from what the other left. `changed` gives the files a task changed, or
    /// `None` while they are not known.
    pub fn file_clashes<'a>(
        &self,
        id: &str,
        changed: impl Fn(&str) -> Option<Vec<&'a str>>,
    ) -> BTreeMap<String, Vec<String>> {
        let mut clashes = BTreeMap::new();
        let Some(mine) = changed(id) else {
            return clashes;
        };
        for other in self.workflow.tasks.iter().map(|task| task.id.as_str()) {
            if other == id || self.builds_on(id, other) || self.builds_on(other, id) {
                continue;
            }
            let Some(theirs) = changed(other) else {
                continue;
            };
            let shared: BTreeSet<&str> = mine
                .iter()
                .copied()
                .filter(|path| theirs.contains(path))
                .collect();
            if !shared.is_empty() {
                clashes.insert(
                    other.to_string(),
                    shared.into_iter().map(str::to_string).collect(),
                );
            }
        }
        clashes
    }

    /// Starts failed task `id` over: it is ready again, and what waited for it may start once it
    /// is done. Refused for a run the user stopped, and for a task that did not fail.
    pub fn retry(&mut self, id: &str) -> Result<()> {
        ensure!(!self.stopped, "the run was stopped");
        self.spec(id)?;
        let state = self.states.get_mut(id).context("unknown task")?;
        ensure!(
            state.status == Status::Failed,
            "task `{id}` is {:?}, not failed",
            state.status
        );
        state.status = Status::Ready;
        state.error = None;
        self.ended_at = None;
        Ok(())
    }

    /// Stores what a running task left behind; call before `finish`.
    pub fn set_result(&mut self, id: &str, result: TaskResult) -> Result<()> {
        self.expect_running(id)?;
        self.states.get_mut(id).context("unknown task")?.result = Some(result);
        Ok(())
    }

    /// The tasks that wait for task `id`, directly or through others, in the order the workflow
    /// lists them.
    pub fn tasks_after(&self, id: &str) -> Vec<&str> {
        self.workflow
            .tasks
            .iter()
            .map(|task| task.id.as_str())
            .filter(|other| *other != id && self.workflow.waits_on(other, id))
            .collect()
    }

    /// Whether [`Self::use_result`] may give done task `id` another result; the error says why
    /// not. A coordinator, and a task it added, may not: what the coordinator made of the results
    /// was decided in turns that are over.
    pub fn may_use_result(&self, id: &str) -> Result<()> {
        self.spec(id)?;
        let status = self.status(id);
        ensure!(
            status == Some(Status::Done),
            "task `{id}` is {status:?}, not done"
        );
        ensure!(self.is_finished(), "the run has not ended");
        let coordinator = self.workflow.coordinator();
        ensure!(
            coordinator != Some(id) && !self.added_by.contains_key(id),
            "task `{id}` is the coordinator or was added by it"
        );
        ensure!(
            coordinator.is_none_or(|coordinator| !self.workflow.waits_on(coordinator, id)),
            "the coordinator runs after task `{id}`"
        );
        Ok(())
    }

    /// Gives task `id` of a run that ended another `result`, and has every task after it run
    /// again as if it never had. Returns how many those are. The loops going back from them count
    /// afresh; one going back from `id` itself is not entered again.
    pub fn use_result(&mut self, id: &str, result: TaskResult) -> Result<usize> {
        self.may_use_result(id)?;
        let after: Vec<String> = self
            .tasks_after(id)
            .into_iter()
            .map(str::to_string)
            .collect();
        self.states.get_mut(id).context("unknown task")?.result = Some(result);
        if after.is_empty() {
            return Ok(0);
        }
        for task in &after {
            self.looped.remove(task);
            if let Some(state) = self.states.get_mut(task) {
                state.status = Status::Blocked;
                state.attempts = 0;
                state.error = None;
                state.result = None;
                state.start_at = None;
            }
        }
        self.stopped = false;
        self.ended_at = None;
        self.free_blocked();
        self.note_end();
        Ok(after.len())
    }

    /// The results of the tasks `id` waits for, in the order it lists them. Tasks without a
    /// result (they left nothing, or are not done) are skipped.
    pub fn dependency_results(&self, id: &str) -> Vec<(&str, &TaskResult)> {
        let Ok(spec) = self.spec(id) else {
            return Vec::new();
        };
        spec.waits_for()
            .filter_map(|dependency| {
                let result = self.states.get(dependency)?.result.as_ref()?;
                Some((dependency.as_str(), result))
            })
            .collect()
    }

    /// The tasks `id` runs after that failed, with why, in the order it lists them.
    pub fn failed_before(&self, id: &str) -> Vec<(&str, &str)> {
        let Ok(spec) = self.spec(id) else {
            return Vec::new();
        };
        spec.after
            .iter()
            .filter_map(|earlier| {
                let state = self.states.get(earlier)?;
                (state.status == Status::Failed)
                    .then(|| (earlier.as_str(), state.error.as_deref().unwrap_or_default()))
            })
            .collect()
    }

    /// The tasks `id` runs after that never ran, as one they need failed, in the order it lists
    /// them.
    pub fn never_ran_before(&self, id: &str) -> Vec<&str> {
        let Ok(spec) = self.spec(id) else {
            return Vec::new();
        };
        let stuck = self.stuck();
        spec.after
            .iter()
            .map(String::as_str)
            .filter(|earlier| stuck.contains(earlier))
            .collect()
    }

    /// The most recent run saved in `directory`, if any; damaged files are skipped.
    pub fn latest(directory: &Path) -> Option<(std::path::PathBuf, Run)> {
        Self::saved_runs(directory)
            .into_iter()
            .next()
            .map(|saved| (saved.path, saved.run))
    }

    /// The most recent run in `directory` that is not finished, if any.
    pub fn latest_unfinished(directory: &Path) -> Option<(std::path::PathBuf, Run)> {
        Self::saved_runs(directory)
            .into_iter()
            .find(|saved| !saved.run.is_finished())
            .map(|saved| (saved.path, saved.run))
    }

    /// The most recent run in `directory` whose [`Run::source`] is `source`, if any.
    pub fn latest_from(directory: &Path, source: &str) -> Option<(std::path::PathBuf, Run)> {
        Self::all_from(directory, source)
            .into_iter()
            .next()
            .map(|saved| (saved.path, saved.run))
    }

    /// Every readable run in `directory` whose [`Run::source`] is `source`, the most recently
    /// saved first.
    pub fn all_from(directory: &Path, source: &str) -> Vec<SavedRun> {
        Self::saved_runs(directory)
            .into_iter()
            .filter(|saved| saved.run.source.as_deref() == Some(source))
            .collect()
    }

    /// Every readable run in `directory`, the most recently saved first.
    pub fn saved_runs(directory: &Path) -> Vec<SavedRun> {
        let Ok(entries) = std::fs::read_dir(directory) else {
            return Vec::new();
        };
        let mut files: Vec<_> = entries
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
            .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
            .collect();
        files.sort_by_key(|b| std::cmp::Reverse(b.0));
        files
            .into_iter()
            .filter_map(|(modified, path)| {
                Some(SavedRun {
                    run: Run::load(&path).ok()?,
                    path,
                    modified,
                })
            })
            .collect()
    }

    /// Marks a running task as done and frees the tasks that were only waiting for it. When a
    /// loop goes back from it with rounds left, the loop runs again first (see [`Loop`]).
    pub fn finish(&mut self, id: &str) -> Result<()> {
        self.expect_running(id)?;
        let state = self.states.get_mut(id).context("unknown task")?;
        close_try(state, Status::Done, None);
        state.status = Status::Done;
        state.error = None;
        self.go_round(id);
        self.free_blocked();
        self.note_end();
        Ok(())
    }

    /// Records a failed attempt. The task becomes ready again while it has retries left,
    /// otherwise it is failed: what depends on it stays blocked, and what runs after it whatever
    /// its outcome may start.
    pub fn fail(&mut self, id: &str, error: impl Into<String>) -> Result<()> {
        self.expect_running(id)?;
        let retries = self.spec(id)?.retries;
        let state = self.states.get_mut(id).context("unknown task")?;
        let error = error.into();
        close_try(state, Status::Failed, Some(&error));
        state.error = Some(error);
        state.status = if state.attempts <= retries {
            Status::Ready
        } else {
            Status::Failed
        };
        if state.status == Status::Failed {
            self.free_blocked();
        }
        self.note_end();
        Ok(())
    }

    fn expect_running(&self, id: &str) -> Result<()> {
        self.spec(id)?;
        let status = self.status(id);
        ensure!(
            status == Some(Status::Running),
            "task `{id}` is {status:?}, not running"
        );
        Ok(())
    }

    /// A task that was running when the app closed has no agent any more: it goes back to ready,
    /// without using up a retry.
    pub fn recover_after_restart(&mut self) {
        for state in self.states.values_mut() {
            if state.status == Status::Running {
                state.status = Status::Ready;
                state.attempts = state.attempts.saturating_sub(1);
            }
        }
    }

    /// When the first of the tasks waiting for their time at `now` starts; both in milliseconds
    /// since the Unix epoch.
    pub fn next_timed_start(&self, now: u64) -> Option<u64> {
        self.states
            .keys()
            .filter_map(|id| self.starts_later(id, now))
            .min()
    }

    /// How many tasks with a [`TaskSpec::start`] or [`TaskSpec::waits`] have yet to start at
    /// `now`: those waiting for their time, and those that will once the tasks before them end.
    pub fn timed_to_start(&self, now: u64) -> usize {
        let stuck = self.stuck();
        self.workflow
            .tasks
            .iter()
            .filter(|task| match self.status(&task.id) {
                Some(Status::Ready) => self.starts_later(&task.id, now).is_some(),
                Some(Status::Blocked) => {
                    (task.start.is_some() || !task.waits.is_empty())
                        && !stuck.contains(&task.id.as_str())
                }
                _ => false,
            })
            .count()
    }

    /// Blocked tasks that can never start: something they need to succeed failed or never
    /// starts, or something they run after never starts. A failure alone does not hold back a
    /// task that runs after it, and the integrator goes on without those that never start.
    pub fn stuck(&self) -> Vec<&str> {
        let failed: BTreeSet<&str> = self
            .states
            .iter()
            .filter(|(_, state)| state.status == Status::Failed)
            .map(|(id, _)| id.as_str())
            .collect();
        let mut never: BTreeSet<&str> = BTreeSet::new();
        loop {
            let before = never.len();
            for task in &self.workflow.tasks {
                let doomed = |id: &String| never.contains(id.as_str());
                if self.status(&task.id) == Some(Status::Blocked)
                    && (task.depends_on.iter().any(|dependency| {
                        failed.contains(dependency.as_str()) || doomed(dependency)
                    }) || (!task.integrator && task.after.iter().any(doomed)))
                {
                    never.insert(task.id.as_str());
                }
            }
            if never.len() == before {
                break;
            }
        }
        self.workflow
            .tasks
            .iter()
            .map(|task| task.id.as_str())
            .filter(|id| never.contains(id))
            .collect()
    }

    /// `(done, total)`.
    pub fn progress(&self) -> (usize, usize) {
        let done = self
            .states
            .values()
            .filter(|state| state.status == Status::Done)
            .count();
        (done, self.states.len())
    }

    /// Nothing is running or can start: everything is done, or the rest is stuck behind failures.
    pub fn is_finished(&self) -> bool {
        self.states.values().all(|state| {
            matches!(
                state.status,
                Status::Done | Status::Failed | Status::Blocked
            )
        }) && self.ready().is_empty()
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let parent = path.parent().context("the path has no folder")?;
        std::fs::create_dir_all(parent)?;
        let temporary = path.with_extension("tmp");
        std::fs::write(&temporary, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(&temporary, path)?;
        Ok(())
    }

    pub fn load(path: &Path) -> Result<Self> {
        let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        let run: Run = serde_json::from_slice(&bytes).context("the saved run is damaged")?;
        run.workflow.validate()?;
        ensure!(
            run.workflow
                .tasks
                .iter()
                .all(|task| run.states.contains_key(&task.id)),
            "the saved run is missing the state of some tasks"
        );
        Ok(run)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: &str = r#"
name = "Add login"

[[task]]
id = "api"
prompt = "Write the login endpoint"
retries = 1

[[task]]
id = "ui"
agent = "codex"
prompt = "Write the login form"
depends_on = ["api"]

[[task]]
id = "docs"
prompt = "Document it"
depends_on = ["api", "ui"]
"#;

    fn run() -> Run {
        Run::new(Workflow::parse(SOURCE).unwrap()).unwrap()
    }

    fn ready_ids(run: &Run) -> Vec<&str> {
        run.ready().iter().map(|task| task.id.as_str()).collect()
    }

    fn left(commit: &str) -> TaskResult {
        TaskResult {
            commit: commit.into(),
            ..TaskResult::default()
        }
    }

    fn do_task(run: &mut Run, id: &str, commit: &str) {
        run.start(id).unwrap();
        run.set_result(id, left(commit)).unwrap();
        run.finish(id).unwrap();
    }

    #[test]
    fn a_new_result_has_only_the_tasks_after_it_run_again() {
        let mut run = run();
        do_task(&mut run, "api", "a1");
        assert!(run.use_result("api", left("a2")).is_err(), "it goes on");
        do_task(&mut run, "ui", "u1");
        do_task(&mut run, "docs", "d1");
        assert!(run.ended_at.is_some());

        assert_eq!(run.use_result("ui", left("u2")).unwrap(), 1);
        assert_eq!(run.status("api"), Some(Status::Done));
        assert_eq!(run.status("ui"), Some(Status::Done));
        assert_eq!(ready_ids(&run), ["docs"]);
        assert_eq!(run.ended_at, None);
        let commits: Vec<_> = run
            .dependency_results("docs")
            .into_iter()
            .map(|(_, result)| result.commit.clone())
            .collect();
        assert_eq!(commits, ["a1", "u2"]);
        do_task(&mut run, "docs", "d2");
        assert_eq!(run.states["docs"].tries.len(), 2, "the first run stays listed");

        // Nothing comes after the last one: its result changes and the run stays ended.
        assert_eq!(run.use_result("docs", left("d3")).unwrap(), 0);
        assert!(run.is_finished() && run.ended_at.is_some());
        assert_eq!(run.states["docs"].result, Some(left("d3")));
    }

    #[test]
    fn a_new_result_carries_on_a_run_that_was_stopped_or_failed_after_it() {
        let mut stopped = run();
        do_task(&mut stopped, "api", "a1");
        stopped.start("ui").unwrap();
        stopped.stop();
        assert!(stopped.use_result("ui", left("u")).is_err(), "it never ended well");
        assert_eq!(stopped.use_result("api", left("a2")).unwrap(), 2);
        assert!(!stopped.stopped);
        assert_eq!(ready_ids(&stopped), ["ui"]);

        let mut failed = run();
        do_task(&mut failed, "api", "a1");
        failed.start("ui").unwrap();
        failed.fail("ui", "broke").unwrap();
        failed.use_result("api", left("a2")).unwrap();
        assert_eq!(ready_ids(&failed), ["ui"]);
        assert_eq!(failed.states["ui"].error, None);
    }

    #[test]
    fn a_coordinator_and_what_it_added_keep_their_results() {
        let mut run = Run::new(
            Workflow::parse(
                "name = \"w\"\n[[task]]\nid = \"first\"\nprompt = \"a\"\n\
                 [[task]]\nid = \"lead\"\nprompt = \"b\"\ncoordinator = true\ndepends_on = [\"first\"]\n\
                 [[task]]\nid = \"last\"\nprompt = \"c\"\ndepends_on = [\"lead\"]\n",
            )
            .unwrap(),
        )
        .unwrap();
        for id in ["first", "lead", "last"] {
            do_task(&mut run, id, id);
        }
        assert!(run.may_use_result("first").is_err());
        assert!(run.may_use_result("lead").is_err());
        assert!(run.may_use_result("last").is_ok());
        run.added_by.insert("last".into(), "lead".into());
        assert!(run.may_use_result("last").is_err());
    }

    #[test]
    fn what_each_try_used_adds_up_over_tasks_and_the_run() {
        let spent = |input_tokens, micro_usd| Spent {
            input_tokens,
            output_tokens: 1,
            micro_usd,
        };
        let mut run = run();
        assert!(!run.set_spent("api", spent(1, 1)), "no try has started");
        run.start("api").unwrap();
        assert!(run.set_spent("api", spent(10, 500)));
        assert!(!run.set_spent("api", spent(10, 500)));
        run.fail("api", "again").unwrap();
        run.start("api").unwrap();
        assert!(run.set_spent("api", spent(20, 700)));
        run.finish("api").unwrap();
        run.start("ui").unwrap();
        assert!(run.set_spent("ui", spent(5, 0)));
        assert_eq!(
            run.spent_by("api"),
            Spent {
                input_tokens: 30,
                output_tokens: 2,
                micro_usd: 1200
            }
        );
        assert_eq!(run.spent_by("docs"), Spent::default());
        assert_eq!(run.total_spent().input_tokens, 35);
        assert_eq!(run.total_spent().micro_usd, 1200);
    }

    #[test]
    fn tasks_that_could_run_side_by_side_clash_on_a_shared_file() {
        let mut workflow = Workflow::parse(SOURCE).unwrap();
        let mut side = workflow.tasks[0].clone();
        side.id = "side".into();
        side.depends_on.clear();
        workflow.tasks.push(side);
        let run = Run::new(workflow).unwrap();
        let files = |id: &str| -> Option<Vec<&'static str>> {
            match id {
                "api" | "ui" | "docs" => Some(vec!["a.rs", "shared.rs"]),
                "side" => Some(vec!["shared.rs", "z.rs"]),
                _ => None,
            }
        };
        assert_eq!(
            run.file_clashes("api", files),
            BTreeMap::from([("side".to_string(), vec!["shared.rs".to_string()])]),
            "api, ui and docs wait for each other, so only side runs beside api"
        );
        assert_eq!(run.file_clashes("side", files).len(), 3);
        assert!(run.file_clashes("api", |_| None).is_empty());
        assert!(
            run.file_clashes("api", |id| (id == "api").then(|| vec!["a.rs"]))
                .is_empty(),
            "a task whose files are not known clashes with nothing"
        );
    }

    #[test]
    fn a_failed_task_can_be_started_over_and_frees_what_waited_for_it() {
        let mut run = run();
        run.start("api").unwrap();
        run.fail("api", "no").unwrap();
        run.start("api").unwrap();
        run.fail("api", "no again").unwrap();
        assert_eq!(run.status("api"), Some(Status::Failed));
        assert!(run.retry("ui").unwrap_err().to_string().contains("not failed"));
        assert!(run.retry("ghost").is_err());

        run.retry("api").unwrap();
        assert_eq!(run.status("api"), Some(Status::Ready));
        assert_eq!(run.states["api"].error, None);
        run.start("api").unwrap();
        run.finish("api").unwrap();
        assert_eq!(run.status("ui"), Some(Status::Ready), "it was waiting for api");

        let mut stopped = Run::new(Workflow::parse(SOURCE).unwrap()).unwrap();
        stopped.start("api").unwrap();
        stopped.stop();
        assert!(stopped.retry("api").unwrap_err().to_string().contains("stopped"));
    }

    #[test]
    fn a_workflow_is_read_from_toml() {
        let workflow = Workflow::parse(SOURCE).unwrap();
        assert_eq!(workflow.name, "Add login");
        assert_eq!(workflow.tasks.len(), 3);
        assert_eq!(workflow.tasks[1].agent.as_deref(), Some("codex"));
        assert_eq!(workflow.tasks[2].depends_on, ["api", "ui"]);
        assert_eq!(workflow.tasks[0].retries, 1);
    }

    #[test]
    fn mistakes_in_a_workflow_are_named() {
        let error = |source: &str| Workflow::parse(source).unwrap_err().to_string();
        let task = |id: &str, depends: &str| {
            format!("[[task]]\nid = \"{id}\"\nprompt = \"p\"\ndepends_on = [{depends}]\n")
        };
        assert!(error("name = \"x\"").contains("no tasks"));
        assert!(error("not toml at all =").contains("not valid TOML"));
        assert!(
            error(&format!("name = \"x\"\n{}{}", task("a", ""), task("a", ""))).contains("twice")
        );
        assert!(
            error(&format!("name = \"x\"\n{}", task("a", "\"ghost\"")))
                .contains("`ghost`, which does not exist")
        );
        assert!(
            error(&format!("name = \"x\"\n{}", task("a", "\"a\""))).contains("depends on itself")
        );
        let looping = format!(
            "name = \"x\"\n{}{}{}",
            task("a", "\"c\""),
            task("b", "\"a\""),
            task("c", "\"b\"")
        );
        assert!(error(&looping).contains("a → c → b → a"));
        assert!(
            error("name = \"x\"\n[[task]]\nid = \"a\"\nprompt = \" \"").contains("empty prompt")
        );
    }

    #[test]
    fn tasks_start_when_what_they_wait_for_is_done() {
        let mut run = run();
        assert_eq!(ready_ids(&run), ["api"]);
        assert_eq!(run.status("ui"), Some(Status::Blocked));

        run.start("api").unwrap();
        assert!(run.ready().is_empty());
        run.finish("api").unwrap();
        assert_eq!(ready_ids(&run), ["ui"]);
        // `docs` still waits for `ui`.
        assert_eq!(run.status("docs"), Some(Status::Blocked));

        run.start("ui").unwrap();
        run.finish("ui").unwrap();
        run.start("docs").unwrap();
        run.finish("docs").unwrap();
        assert_eq!(run.progress(), (3, 3));
        assert!(run.is_finished());
    }

    #[test]
    fn tasks_are_layered_by_how_long_a_chain_they_wait_behind() {
        // api and lint wait for nothing; ui waits for api; docs waits for api and ui.
        let workflow = Workflow::parse(&format!(
            "{SOURCE}\n[[task]]\nid = \"lint\"\nprompt = \"p\"\n"
        ))
        .unwrap();
        assert_eq!(
            workflow.layers(),
            vec![vec!["api", "lint"], vec!["ui"], vec!["docs"]]
        );
    }

    fn spec(id: &str, depends_on: &[&str]) -> TaskSpec {
        TaskSpec {
            id: id.into(),
            agent: None,
            prompt: "p".into(),
            depends_on: depends_on.iter().map(|id| id.to_string()).collect(),
            after: Vec::new(),
            retries: 0,
            coordinator: false,
            integrator: false,
            settings: TaskSettings::default(),
            start: None,
            waits: BTreeMap::new(),
        }
    }

    /// `a`, then `b` after `a` whatever its outcome, then `c` only if `b` succeeds.
    fn after_run() -> Run {
        let mut b = spec("b", &[]);
        b.after = vec!["a".into()];
        Run::new(Workflow {
            name: "w".into(),
            tasks: vec![spec("a", &[]), b, spec("c", &["b"])],
            loops: Vec::new(),
        })
        .unwrap()
    }

    /// `plan` then `write` then `review`, then `ship`; `review` loops back to `write`.
    fn loop_run(rounds: u32, stop_when: &str) -> Run {
        Run::new(Workflow {
            name: "w".into(),
            tasks: vec![
                spec("plan", &[]),
                spec("write", &["plan"]),
                spec("review", &["write"]),
                spec("ship", &["review"]),
            ],
            loops: vec![Loop {
                from: "review".into(),
                to: "write".into(),
                rounds,
                stop_when: stop_when.into(),
            }],
        })
        .unwrap()
    }

    fn complete(run: &mut Run, id: &str, reply: &str) {
        run.start(id).unwrap();
        let stop = run
            .closing_round(id)
            .is_some_and(|(repeat, _)| repeat.says_stop(reply));
        run.set_result(
            id,
            TaskResult {
                commit: format!("{id}-commit"),
                summary: reply.into(),
                stop,
                ..Default::default()
            },
        )
        .unwrap();
        run.finish(id).unwrap();
    }

    #[test]
    fn a_loop_runs_its_tasks_again_until_its_rounds_are_used() {
        let mut run = loop_run(3, "");
        complete(&mut run, "plan", "planned");
        for round in 1..=3 {
            assert_eq!(ready_ids(&run), ["write"], "round {round}");
            if round > 1 {
                let (from, result, about_to_run) = run.loop_feedback("write").unwrap();
                assert_eq!((from, about_to_run), ("review", round));
                assert_eq!(result.summary, "needs work");
            } else {
                assert!(run.loop_feedback("write").is_none());
            }
            complete(&mut run, "write", "written");
            assert_eq!(run.closing_round("review").unwrap().1, round);
            complete(&mut run, "review", "needs work");
        }
        assert_eq!(ready_ids(&run), ["ship"], "the third round was the last");
        assert_eq!(run.status("plan"), Some(Status::Done), "outside the loop, runs once");
        complete(&mut run, "ship", "shipped");
        assert!(run.is_finished());
        assert_eq!(run.progress(), (4, 4));

        // Two rounds is one repeat; one round or none counts as two.
        for (asked, repeats) in [(2, 1), (1, 1), (0, 1), (99, 9)] {
            let mut run = loop_run(asked, "");
            complete(&mut run, "plan", "");
            let mut written = 0;
            while run.status("ship") != Some(Status::Ready) {
                complete(&mut run, "write", "");
                complete(&mut run, "review", "");
                written += 1;
            }
            assert_eq!(written, repeats + 1, "{asked} rounds asked");
        }
    }

    #[test]
    fn a_loop_ends_early_when_its_last_task_says_the_stop_words() {
        let mut run = loop_run(5, "LGTM");
        complete(&mut run, "plan", "");
        complete(&mut run, "write", "");
        complete(&mut run, "review", "please fix the tests");
        assert_eq!(ready_ids(&run), ["write"]);
        complete(&mut run, "write", "");
        complete(&mut run, "review", "All good now. lgtm!");
        assert_eq!(ready_ids(&run), ["ship"], "case does not matter");

        let mut run = loop_run(5, "LGTM");
        complete(&mut run, "plan", "");
        complete(&mut run, "write", "");
        complete(&mut run, "review", "LGTM");
        assert_eq!(ready_ids(&run), ["ship"], "stopping in round 1 means no repeat");
    }

    #[test]
    fn a_loop_inside_another_counts_afresh_each_outer_round() {
        // a → b → c → d; d loops back to a (2 rounds), c back to b (2 rounds).
        let mut run = Run::new(Workflow {
            name: "w".into(),
            tasks: vec![
                spec("a", &[]),
                spec("b", &["a"]),
                spec("c", &["b"]),
                spec("d", &["c"]),
            ],
            loops: vec![
                Loop { from: "d".into(), to: "a".into(), rounds: 2, stop_when: String::new() },
                Loop { from: "c".into(), to: "b".into(), rounds: 2, stop_when: String::new() },
            ],
        })
        .unwrap();
        let mut order = Vec::new();
        while let Some(id) = ready_ids(&run).first().map(|id| id.to_string()) {
            complete(&mut run, &id, "");
            order.push(id);
        }
        assert_eq!(
            order,
            ["a", "b", "c", "b", "c", "d", "a", "b", "c", "b", "c", "d"]
        );
        assert!(run.is_finished());
    }

    #[test]
    fn a_loop_must_go_back_along_the_arrows_once_per_task() {
        let check = |loops: Vec<Loop>| {
            Workflow {
                name: "w".into(),
                tasks: vec![spec("a", &[]), spec("b", &["a"]), spec("c", &[])],
                loops,
            }
            .validate()
        };
        let back = |from: &str, to: &str| Loop {
            from: from.into(),
            to: to.into(),
            rounds: 3,
            stop_when: String::new(),
        };
        assert!(check(vec![back("b", "a")]).is_ok());
        assert!(check(vec![back("a", "b")]).is_err(), "`a` does not run after `b`");
        assert!(check(vec![back("c", "a")]).is_err(), "`c` is not after `a`");
        assert!(check(vec![back("b", "b")]).is_err());
        assert!(check(vec![back("b", "ghost")]).is_err());
        assert!(check(vec![back("b", "a"), back("b", "a")]).is_err());

        // Files written before loops existed load, and save, as before.
        let run = after_run();
        let text = serde_json::to_string(&run).unwrap();
        assert!(!text.contains("loop") && !text.contains("stop"), "{text}");
        let toml = "name = \"w\"\n[[task]]\nid = \"a\"\nprompt = \"p\"\n[[task]]\nid = \"b\"\n\
                    prompt = \"p\"\ndepends_on = [\"a\"]\n[[loop]]\nfrom = \"b\"\nto = \"a\"\n";
        let workflow = Workflow::parse(toml).unwrap();
        assert_eq!(workflow.loops[0].rounds(), DEFAULT_LOOP_ROUNDS);
    }

    #[test]
    fn a_run_keeps_the_diagram_it_ran_and_older_runs_load_without_one() {
        let mut run = run();
        let older = serde_json::to_string(&run).unwrap();
        assert!(!older.contains("\"diagram\""), "{older}");
        assert_eq!(serde_json::from_str::<Run>(&older).unwrap().diagram, None);

        let mut diagram = Diagram::new("Release");
        diagram.add_node("Plan", 10., 20.);
        run.diagram = Some(diagram.clone());
        let text = serde_json::to_string(&run).unwrap();
        assert_eq!(serde_json::from_str::<Run>(&text).unwrap().diagram, Some(diagram));
    }

    #[test]
    fn a_task_after_another_starts_when_it_ends_even_failed() {
        let mut run = after_run();
        assert_eq!(ready_ids(&run), ["a"]);
        run.start("a").unwrap();
        run.fail("a", "broke").unwrap();
        assert_eq!(run.status("b"), Some(Status::Ready), "a failure frees it");
        assert!(run.stuck().is_empty());
        assert!(!run.is_finished());
        run.start("b").unwrap();
        run.finish("b").unwrap();
        assert_eq!(run.status("c"), Some(Status::Ready));

        // Ended well, it frees it too.
        let mut run = after_run();
        run.start("a").unwrap();
        run.finish("a").unwrap();
        assert_eq!(run.status("b"), Some(Status::Ready));

        // A retry is not an end: it waits.
        let mut retried = after_run();
        retried.workflow.tasks[0].retries = 1;
        retried.start("a").unwrap();
        retried.fail("a", "once").unwrap();
        assert_eq!(retried.status("b"), Some(Status::Blocked));
    }

    #[test]
    fn a_task_after_one_that_never_starts_never_starts_either() {
        // x fails; y waits for x to succeed, so it never starts; z runs after y ends.
        let mut y = spec("y", &["x"]);
        y.retries = 0;
        let mut z = spec("z", &[]);
        z.after = vec!["y".into()];
        let mut run = Run::new(Workflow {
            name: "w".into(),
            tasks: vec![spec("x", &[]), y, z],
            loops: Vec::new(),
        })
        .unwrap();
        run.start("x").unwrap();
        run.fail("x", "no").unwrap();
        assert_eq!(run.stuck(), ["y", "z"]);
        assert!(run.is_finished());
    }

    #[test]
    fn after_counts_for_loops_layers_and_unknown_tasks() {
        let mut a = spec("a", &[]);
        a.after = vec!["b".into()];
        let looped = Workflow {
            name: "w".into(),
            tasks: vec![a, spec("b", &["a"])],
            loops: Vec::new(),
        };
        assert!(looped.validate().is_err());

        let mut ghost = spec("a", &[]);
        ghost.after = vec!["ghost".into()];
        assert!(
            Workflow { name: "w".into(), tasks: vec![ghost], loops: Vec::new() }
                .validate()
                .is_err()
        );

        assert_eq!(after_run().workflow.layers(), vec![vec!["a"], vec!["b"], vec!["c"]]);
        // Written without `after`, a task saves as before.
        let text = toml::to_string(&spec("a", &[])).unwrap();
        assert!(!text.contains("after"), "{text}");
    }

    #[test]
    fn a_task_added_to_a_running_workflow_waits_like_any_other() {
        let mut run = run();
        // `api` is not done, so the new task waits for it.
        run.add_task(spec("review", &["api"])).unwrap();
        assert_eq!(run.status("review"), Some(Status::Blocked));
        // No dependencies: it may start at once.
        run.add_task(spec("lint", &[])).unwrap();
        assert_eq!(ready_ids(&run), ["api", "lint"]);
        run.start("api").unwrap();
        run.finish("api").unwrap();
        assert_eq!(run.status("review"), Some(Status::Ready));
        // After `api` is done, a task depending on it starts at once.
        run.add_task(spec("late", &["api"])).unwrap();
        assert_eq!(run.status("late"), Some(Status::Ready));

        // Refused tasks leave the run as it was.
        let before = run.clone();
        assert!(run.add_task(spec("lint", &[])).is_err());
        assert!(run.add_task(spec("x", &["ghost"])).is_err());
        assert!(run.add_task(spec("y", &["y"])).is_err());
        assert_eq!(run, before);
    }

    #[test]
    fn requests_are_left_for_the_app_in_order_and_answered() {
        let directory = tempfile::tempdir().unwrap();
        let requests = requests_directory(&directory.path().join("run.json"));
        assert!(take_requests(&requests).is_empty());

        let first = write_request(
            &requests,
            &Request::AddTask {
                task: spec("a", &[]),
                title: None,
            },
        )
        .unwrap();
        write_request(
            &requests,
            &Request::Message {
                to: "a".into(),
                text: "hello".into(),
                from: None,
            },
        )
        .unwrap();
        std::fs::write(requests.join("junk.json"), "{ not a request").unwrap();

        let taken = take_requests(&requests);
        assert_eq!(taken.len(), 3);
        assert!(matches!(
            taken[0].1.as_ref().unwrap(),
            Request::AddTask { task, .. } if task.id == "a"
        ));
        assert!(matches!(taken[1].1.as_ref(), Ok(Request::Message { to, .. }) if to == "a"));
        assert!(taken[2].1.is_err(), "a file that is not a request comes back as an error");
        assert!(take_requests(&requests).is_empty(), "taking removes the files");

        write_result(&first, &Err("no such task".into()));
        assert_eq!(
            std::fs::read_to_string(first.with_extension("result")).unwrap(),
            "error: no such task"
        );
        write_result(&first, &Ok(()));
        assert_eq!(
            std::fs::read_to_string(first.with_extension("result")).unwrap(),
            "ok"
        );
    }

    #[test]
    fn two_independent_tasks_are_ready_together() {
        let workflow = Workflow::parse(
            "name = \"x\"\n[[task]]\nid = \"a\"\nprompt = \"p\"\n[[task]]\nid = \"b\"\nprompt = \"p\"\n",
        )
        .unwrap();
        assert_eq!(ready_ids(&Run::new(workflow).unwrap()), ["a", "b"]);
    }

    #[test]
    fn a_failed_task_is_retried_then_blocks_what_depends_on_it() {
        let mut run = run();
        run.start("api").unwrap();
        run.fail("api", "tests did not pass").unwrap();
        // One retry was allowed.
        assert_eq!(run.status("api"), Some(Status::Ready));
        assert_eq!(run.states["api"].error.as_deref(), Some("tests did not pass"));

        run.start("api").unwrap();
        assert_eq!(run.states["api"].attempts, 2);
        run.fail("api", "again").unwrap();
        assert_eq!(run.status("api"), Some(Status::Failed));
        assert_eq!(run.stuck(), ["ui", "docs"]);
        assert!(run.is_finished());
        assert_eq!(run.progress(), (0, 3));
    }

    #[test]
    fn a_task_keeps_each_try_with_its_times_and_outcome() {
        let mut run = run();
        run.start("api").unwrap();
        run.set_chat("api", "chat-1").unwrap();
        run.set_prompt("api", "the whole prompt").unwrap();
        run.fail("api", "tests did not pass").unwrap();
        run.start("api").unwrap();
        run.set_chat("api", "chat-2").unwrap();
        assert!(run.states["api"].tries[1].ended_at.is_none(), "running");
        run.finish("api").unwrap();

        let tries = &run.states["api"].tries;
        assert_eq!(tries.len(), 2);
        assert_eq!(tries[0].outcome, Some(Status::Failed));
        assert_eq!(tries[0].error.as_deref(), Some("tests did not pass"));
        assert_eq!(tries[0].chat.as_deref(), Some("chat-1"));
        assert_eq!(tries[0].prompt.as_deref(), Some("the whole prompt"));
        assert_eq!(tries[1].outcome, Some(Status::Done));
        assert_eq!(tries[1].chat.as_deref(), Some("chat-2"));
        assert!(tries.iter().all(|t| t.ended_at.is_some_and(|end| end >= t.started_at)));
        assert!(run.ended_at.is_none(), "ui and docs still to go");

        run.start("ui").unwrap();
        run.finish("ui").unwrap();
        run.start("docs").unwrap();
        run.finish("docs").unwrap();
        assert!(run.ended_at.is_some());
        // Saved and read back.
        let read: Run = serde_json::from_str(&serde_json::to_string(&run).unwrap()).unwrap();
        assert_eq!(read, run);
    }

    #[test]
    fn a_stopped_run_fails_what_runs_and_starts_nothing_more() {
        let mut run = run();
        run.start("api").unwrap();
        run.stop();
        assert!(run.stopped);
        let latest = run.states["api"].tries.last().unwrap();
        assert_eq!(latest.outcome, Some(Status::Failed));
        assert_eq!(latest.error.as_deref(), Some(STOPPED_ERROR));
        assert!(run.ended_at.is_some());
        assert_eq!(run.status("api"), Some(Status::Failed));
        assert_eq!(run.states["api"].error.as_deref(), Some(STOPPED_ERROR));
        // Retries left do not bring it back, and what waits for it never starts.
        assert!(ready_ids(&run).is_empty());
        assert!(run.is_finished());
        assert!(run.fail("api", "late").is_err());
        assert!(run.finish("api").is_err());
        let late = run.workflow.tasks[0].clone();
        assert!(run.add_task(TaskSpec { id: "late".into(), ..late }).is_err());
        assert!(!run.states.contains_key("late"));
    }

    fn no_network() -> Pause {
        Pause {
            cause: PauseCause::Network,
            message: "no connection".into(),
            resume_at: Some(1_000),
            conflicted: vec!["a.rs".into()],
        }
    }

    #[test]
    fn a_paused_task_goes_on_in_its_chat_without_using_up_a_retry() {
        let mut run = run();
        run.start("api").unwrap();
        run.set_chat("api", "chat-1").unwrap();
        run.pause("api", no_network()).unwrap();
        assert_eq!(run.paused(), vec![("api", &no_network())]);
        assert!(!run.is_finished(), "it may go on");
        assert!(run.stuck().is_empty(), "what waits for it may still start");
        assert!(ready_ids(&run).is_empty());
        assert!(run.finish("api").is_err());

        // Saved and read back, as when Crab is closed meanwhile.
        let mut run: Run = serde_json::from_str(&serde_json::to_string(&run).unwrap()).unwrap();
        run.recover_after_restart();
        assert_eq!(run.status("api"), Some(Status::Paused));

        assert_eq!(run.resume("api").unwrap(), no_network());
        assert!(run.resume("api").is_err(), "it goes on already");
        assert!(run.paused().is_empty());
        let state = &run.states["api"];
        assert_eq!((state.attempts, state.pauses), (1, 1));
        assert_eq!(state.tries.len(), 1, "the same try");
        assert_eq!(state.chat.as_deref(), Some("chat-1"));
        run.finish("api").unwrap();
        assert_eq!(ready_ids(&run), ["ui"]);
    }

    #[test]
    fn a_run_stopped_while_a_task_is_paused_ends() {
        let mut run = run();
        run.start("api").unwrap();
        run.pause("api", no_network()).unwrap();
        run.stop();
        assert_eq!(run.status("api"), Some(Status::Failed));
        assert!(run.paused().is_empty());
        assert!(run.is_finished());
        assert!(run.states["api"].tries[0].ended_at.is_some());
        assert!(run.resume("api").is_err());
    }

    #[test]
    fn calls_in_the_wrong_order_are_refused() {
        let mut run = run();
        assert!(run.start("ui").is_err());
        assert!(run.finish("api").is_err());
        assert!(run.fail("api", "x").is_err());
        assert!(run.start("ghost").is_err());
        run.start("api").unwrap();
        assert!(run.start("api").is_err());
    }

    #[test]
    fn a_finished_task_hands_its_result_to_the_tasks_after_it() {
        let mut run = run();
        assert!(
            run.set_result(
                "api",
                TaskResult { commit: "c".into(), summary: "s".into(), ..Default::default() }
            )
            .is_err()
        );
        run.start("api").unwrap();
        run.set_chat("api", "chat-1").unwrap();
        run.set_result(
            "api",
            TaskResult {
                commit: "abc".into(),
                summary: "endpoint written".into(),
                ..Default::default()
            },
        )
        .unwrap();
        run.finish("api").unwrap();
        assert_eq!(run.states["api"].chat.as_deref(), Some("chat-1"));
        let results = run.dependency_results("ui");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0, "api");
        assert_eq!(results[0].1.commit, "abc");
        // `docs` waits for `ui` too, which has left nothing yet.
        assert_eq!(run.dependency_results("docs").len(), 1);
        assert!(run.dependency_results("api").is_empty());
    }

    #[test]
    fn the_latest_run_that_was_not_finished_is_found() {
        let directory = tempfile::tempdir().unwrap();
        assert!(Run::latest_unfinished(directory.path()).is_none());

        let mut finished = Run::new(
            Workflow::parse("name = \"done\"\n[[task]]\nid = \"a\"\nprompt = \"p\"\n").unwrap(),
        )
        .unwrap();
        finished.start("a").unwrap();
        finished.finish("a").unwrap();
        finished.save(&directory.path().join("finished.json")).unwrap();
        assert!(Run::latest_unfinished(directory.path()).is_none());

        std::thread::sleep(std::time::Duration::from_millis(20));
        let mut interrupted = run();
        interrupted.start("api").unwrap();
        interrupted.save(&directory.path().join("interrupted.json")).unwrap();
        let (path, found) = Run::latest_unfinished(directory.path()).unwrap();
        assert!(path.ends_with("interrupted.json"));
        assert_eq!(found, interrupted);
        std::fs::write(directory.path().join("junk.json"), "{").unwrap();
        assert!(Run::latest_unfinished(directory.path()).is_some());
    }

    #[test]
    fn an_old_run_file_without_source_still_loads() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("old.json");
        // Written before runs knew where they came from.
        std::fs::write(
            &path,
            r#"{"workflow":{"name":"w","task":[{"id":"a","prompt":"p"}]},
               "states":{"a":{"status":"ready","attempts":0}}}"#,
        )
        .unwrap();
        let old = Run::load(&path).unwrap();
        assert_eq!(old.source, None);
        assert_eq!(old.status("a"), Some(Status::Ready));

        // A run without a source is written as before, without the field.
        old.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("source"), "{text}");

        let mut tagged = old;
        tagged.source = Some(crate::diagram::run_source("abc123"));
        tagged.save(&path).unwrap();
        assert_eq!(
            Run::load(&path).unwrap().source.as_deref(),
            Some("diagram:abc123")
        );
    }

    #[test]
    fn the_latest_run_from_a_source_is_found() {
        let directory = tempfile::tempdir().unwrap();
        let path = |name: &str| directory.path().join(name);
        let one_source = "diagram:one";
        assert!(Run::latest_from(directory.path(), one_source).is_none());

        let tagged = |source: Option<&str>| {
            let mut run = run();
            run.source = source.map(str::to_string);
            run
        };
        let older = tagged(Some(one_source));
        older.save(&path("older.json")).unwrap();
        let mut newer = tagged(Some(one_source));
        newer.start("api").unwrap();
        newer.save(&path("newer.json")).unwrap();
        tagged(Some("diagram:two"))
            .save(&path("other.json"))
            .unwrap();
        tagged(None).save(&path("untagged.json")).unwrap();
        std::fs::write(path("junk.json"), "{").unwrap();
        // Oldest to newest: older, newer, then the runs of other sources.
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
                .unwrap()
                .set_modified(now - std::time::Duration::from_secs(age))
                .unwrap();
        }

        let (found_at, found) = Run::latest_from(directory.path(), one_source).unwrap();
        assert!(found_at.ends_with("newer.json"));
        assert_eq!(found, newer);
        assert!(Run::latest_from(directory.path(), "diagram:three").is_none());
    }

    /// `lead` coordinates, `build` waits for it, `solo` waits for nothing; `lead` is running.
    fn coordinated_run() -> Run {
        let mut lead = spec("lead", &[]);
        lead.coordinator = true;
        let mut run = Run::new(Workflow {
            name: "w".into(),
            tasks: vec![lead, spec("build", &["lead"]), spec("solo", &[])],
            loops: Vec::new(),
        })
        .unwrap();
        run.start("lead").unwrap();
        run
    }

    #[test]
    fn a_coordinator_cannot_add_a_task_that_waits_for_itself() {
        let mut run = coordinated_run();
        let count = run.states.len();
        let error = |run: &mut Run, task: TaskSpec| run.add_task_by("lead", task).unwrap_err().to_string();

        assert!(error(&mut run, spec("x", &["lead"])).contains("cannot wait for it"));
        assert!(error(&mut run, spec("x", &["build"])).contains("cannot wait for it"));
        assert_eq!(run.states.len(), count);
        assert!(run.added_by.is_empty());

        run.add_task_by("lead", spec("first", &["solo"])).unwrap();
        run.add_task_by("lead", spec("second", &["first"])).unwrap();
        assert_eq!(run.states.len(), count + 2);

        let mut another = spec("another", &[]);
        another.coordinator = true;
        assert!(run.add_task_by("lead", another).is_err());
        assert!(run.add_task_by("lead", spec("solo", &[])).is_err(), "the id is used");
        run.finish("lead").unwrap();
        assert!(error(&mut run, spec("late", &[])).contains("the coordinator is not running"));
    }

    #[test]
    fn added_tasks_are_remembered_with_their_coordinator() {
        let mut run = coordinated_run();
        run.add_task_by("lead", spec("extra", &[])).unwrap();
        assert_eq!(run.added_by["extra"], "lead");
        assert_eq!(run.status("extra"), Some(Status::Ready));
        assert!(!run.added_by.contains_key("solo"));
    }

    #[test]
    fn the_integrator_goes_on_without_what_a_failure_kept_from_running() {
        let mut run = Run::new(
            Workflow::parse(
                "name = \"w\"\n[[task]]\nid = \"a\"\nprompt = \"p\"\n\
                 [[task]]\nid = \"other\"\nprompt = \"p\"\n\
                 [[task]]\nid = \"b\"\nprompt = \"p\"\ndepends_on = [\"a\"]\n\
                 [[task]]\nid = \"c\"\nprompt = \"p\"\nafter = [\"b\"]\n\
                 [[task]]\nid = \"gather\"\nprompt = \"p\"\nintegrator = true\n\
                 after = [\"a\", \"other\", \"b\", \"c\"]\n",
            )
            .unwrap(),
        )
        .unwrap();
        run.start("a").unwrap();
        run.start("other").unwrap();
        run.fail("a", "broke").unwrap();
        assert_eq!(run.status("gather"), Some(Status::Blocked), "`other` still runs");
        run.finish("other").unwrap();
        assert_eq!(run.status("gather"), Some(Status::Ready));
        assert_eq!(run.stuck(), ["b", "c"]);
        assert_eq!(run.never_ran_before("gather"), ["b", "c"]);
        assert!(!run.is_finished());
    }

    #[test]
    fn a_coordinator_does_not_clash_with_the_work_it_was_given() {
        let mut run = coordinated_run();
        run.add_task_by("lead", spec("extra", &[])).unwrap();
        run.add_task_by("lead", spec("other", &[])).unwrap();
        let clashing = |id: &str| -> Vec<String> {
            run.file_clashes(id, |_| Some(vec!["shared.rs"]))
                .into_keys()
                .collect()
        };
        assert_eq!(clashing("lead"), ["solo"]);
        assert_eq!(clashing("build"), ["solo"], "it starts from what lead gathered");
        assert_eq!(clashing("extra"), ["other", "solo"], "added tasks run side by side");
    }

    #[test]
    fn the_coordinator_waits_while_a_task_it_added_is_not_over() {
        let mut run = coordinated_run();
        assert!(!run.waits_on_added("lead"));
        run.add_task_by("lead", spec("extra", &[])).unwrap();
        assert!(run.waits_on_added("lead"));
        run.start("extra").unwrap();
        assert!(run.waits_on_added("lead"));
        run.finish("extra").unwrap();
        assert!(!run.waits_on_added("lead"));
    }

    #[test]
    fn ending_the_coordinator_ends_what_it_added() {
        let mut run = coordinated_run();
        run.add_task_by("lead", spec("running", &[])).unwrap();
        run.add_task_by("lead", spec("waiting", &["running"])).unwrap();
        run.add_task_by("lead", spec("done", &[])).unwrap();
        run.start("done").unwrap();
        run.finish("done").unwrap();
        run.start("running").unwrap();

        let stopped = run.end_added_by("lead", "the coordinator ended");
        assert_eq!(stopped, ["running"]);
        for id in ["running", "waiting"] {
            assert_eq!(run.status(id), Some(Status::Failed), "{id}");
            assert_eq!(run.states[id].error.as_deref(), Some("the coordinator ended"));
        }
        assert_eq!(run.states["running"].tries[0].outcome, Some(Status::Failed));
        assert_eq!(run.status("done"), Some(Status::Done));
        assert_eq!(run.status("solo"), Some(Status::Ready), "not added by the coordinator");
        assert!(!run.waits_on_added("lead"));
    }

    #[test]
    fn who_added_what_survives_saving_and_old_runs_still_load() {
        let mut run = coordinated_run();
        run.add_task_by("lead", spec("extra", &[])).unwrap();
        run.reported.insert("extra".into());
        let text = serde_json::to_string(&run).unwrap();
        let back: Run = serde_json::from_str(&text).unwrap();
        assert_eq!(back, run);
        assert_eq!(back.added_by["extra"], "lead");
        assert!(back.reported.contains("extra"));

        let plain = serde_json::to_string(&self::run()).unwrap();
        assert!(!plain.contains("added_by") && !plain.contains("reported"), "{plain}");
        let old: Run = serde_json::from_str(&plain).unwrap();
        assert!(old.added_by.is_empty() && old.reported.is_empty());
    }

    fn waiting_run() -> Run {
        let source = SOURCE.replace(
            "prompt = \"Write the login form\"",
            "prompt = \"Write the login form\"\nretries = 1\nstart = { after_minutes = 10 }",
        );
        let mut run = Run::new(Workflow::parse(&source).unwrap()).unwrap();
        run.start("api").unwrap();
        run.finish("api").unwrap();
        run
    }

    #[test]
    fn a_task_with_a_start_time_waits_for_it_and_the_run_goes_on() {
        let mut run = waiting_run();
        let start = run.states["ui"].start_at.unwrap();
        assert!(start > now_ms() + 9 * 60_000);
        assert_eq!(ready_ids(&run), ["ui"]);
        assert!(run.due(start - 1).is_empty());
        assert_eq!(run.starts_later("ui", start - 1), Some(start));
        assert_eq!(run.due(start).len(), 1);
        assert!(!run.is_finished(), "a waiting task keeps the run going");

        // Saved while it waits, it still starts at the same time.
        let mut loaded: Run =
            serde_json::from_str(&serde_json::to_string(&run).unwrap()).unwrap();
        loaded.recover_after_restart();
        assert_eq!(loaded, run);

        // Tried again, it does not wait again.
        run.start("ui").unwrap();
        run.fail("ui", "no").unwrap();
        assert_eq!(run.states["ui"].start_at, Some(start));

        let mut stopped = waiting_run();
        stopped.stop();
        assert!(stopped.is_finished());
        assert_eq!(stopped.status("ui"), Some(Status::Failed));
    }

    #[test]
    fn a_wait_after_a_task_counts_from_when_that_task_ended() {
        let minute = schedule::MINUTE_MS;
        let run_with = |start: Option<TaskStart>| {
            let mut last = spec("last", &["first", "second"]);
            last.start = start;
            last.waits = [("first".to_string(), 60), ("second".to_string(), 1)].into();
            let mut run = Run::new(Workflow {
                name: "w".into(),
                tasks: vec![spec("first", &[]), spec("second", &[]), last],
                loops: Vec::new(),
            })
            .unwrap();
            run.start("first").unwrap();
            run.finish("first").unwrap();
            // As if it had ended a while before the second one.
            let ended = now_ms() - 20 * minute;
            run.states.get_mut("first").unwrap().tries[0].ended_at = Some(ended);
            assert_eq!(run.status("last"), Some(Status::Blocked));
            run.start("second").unwrap();
            run.finish("second").unwrap();
            assert_eq!(run.status("last"), Some(Status::Ready));
            (run.states["last"].start_at.unwrap(), ended)
        };
        let (starts, ended) = run_with(None);
        assert_eq!(starts, ended + 60 * minute, "the longest wait counts");
        let (starts, ended) = run_with(Some(TaskStart::AfterMinutes(5)));
        assert_eq!(starts, ended + 65 * minute, "its own wait comes after");
    }

    #[test]
    fn the_tasks_yet_to_start_on_a_timer_are_counted() {
        let mut soon = spec("soon", &["first"]);
        soon.waits = [("first".to_string(), 1)].into();
        let mut later = spec("later", &["soon"]);
        later.start = Some(TaskStart::AfterMinutes(5));
        let mut run = Run::new(Workflow {
            name: "w".into(),
            tasks: vec![spec("first", &[]), soon, later, spec("plain", &["first"])],
            loops: Vec::new(),
        })
        .unwrap();
        assert_eq!(run.timed_to_start(now_ms()), 2);
        run.start("first").unwrap();
        run.finish("first").unwrap();
        assert_eq!(run.timed_to_start(now_ms()), 2, "one waits, one will");
        run.start("soon").unwrap();
        assert_eq!(run.timed_to_start(now_ms()), 1);
        run.fail("soon", "no").unwrap();
        assert_eq!(run.timed_to_start(now_ms()), 0, "the last one never starts");
    }

    #[test]
    fn a_wait_is_read_from_a_file_and_only_after_a_task_it_depends_on() {
        let with = |waits: &str| {
            Workflow::parse(&SOURCE.replace(
                "depends_on = [\"api\"]",
                &format!("depends_on = [\"api\"]\nwaits = {waits}"),
            ))
        };
        let workflow = with("{ api = 60 }").unwrap();
        assert!(workflow.tasks.iter().any(|task| task.waits.get("api") == Some(&60)));
        assert!(with("{ ghost = 60 }").is_err());
        assert!(with("{ api = 10081 }").is_err());
    }

    #[test]
    fn a_waiting_task_of_a_loop_waits_again_each_round() {
        let mut run = loop_run(3, "");
        for task in &mut run.workflow.tasks {
            task.start = Some(TaskStart::AfterMinutes(10));
        }
        let ids: Vec<String> = run.workflow.tasks.iter().map(|task| task.id.clone()).collect();
        let mut rounds = 0;
        while !run.is_finished() && rounds < 30 {
            let ready = run.ready().first().map(|task| task.id.clone()).unwrap();
            if let Some(state) = run.states.get_mut(&ready) {
                // As if its time had come.
                state.start_at = state.start_at.map(|_| 1);
            }
            complete(&mut run, &ready, "more");
            for id in &ids {
                if run.status(id) == Some(Status::Ready) {
                    assert_ne!(run.states[id].start_at, Some(1), "{id} waits anew");
                }
            }
            rounds += 1;
        }
        assert!(run.is_finished());
    }

    #[test]
    fn a_task_cannot_wait_longer_than_a_week() {
        let source = SOURCE.replace("retries = 1", "start = { after_minutes = 10081 }");
        assert!(Workflow::parse(&source).is_err());
        let source = SOURCE.replace("retries = 1", "start = { at = \"25:00\" }");
        assert!(Workflow::parse(&source).is_err());
        let source = SOURCE.replace("retries = 1", "start = { at = \"09:30\" }");
        let workflow = Workflow::parse(&source).unwrap();
        assert_eq!(
            workflow.tasks[0].start,
            TimeOfDay::parse("09:30").map(TaskStart::At)
        );
    }

    #[test]
    fn a_run_survives_a_restart() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("runs/one.json");
        let mut run = run();
        run.start("api").unwrap();
        run.finish("api").unwrap();
        run.start("ui").unwrap();
        run.save(&path).unwrap();

        let mut loaded = Run::load(&path).unwrap();
        assert_eq!(loaded, run);
        // The agent that was running `ui` is gone.
        loaded.recover_after_restart();
        assert_eq!(ready_ids(&loaded), ["ui"]);
        assert_eq!(loaded.states["ui"].attempts, 0);

        std::fs::write(&path, "{ damaged").unwrap();
        assert!(Run::load(&path).is_err());
    }
}
