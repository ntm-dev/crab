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
mod node_task;

pub use diagram::{
    Diagram, DiagramError, DiagramSettings, Edge, MAX_NODE_HEIGHT, MAX_NODE_WIDTH, MIN_NODE_HEIGHT,
    MIN_NODE_WIDTH, Node, Side, Viewport, is_valid_color,
};
pub use diagram_store::{DiagramStore, DiagramSummary, LoadError, diagrams_directory};
pub use node_task::{NodeBrief, brief_for_node, explain_prompt, render_task};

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
    /// How many times a failed attempt is tried again.
    #[serde(default)]
    pub retries: u32,
    /// A coordinator is told how to add tasks and message other tasks while the workflow runs.
    #[serde(default)]
    pub coordinator: bool,
}

/// Something a running task asks of the workflow it belongs to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    /// Adds a task to the run.
    AddTask { task: TaskSpec },
    /// Sends a message to the chat of a task, which must be running.
    Message { to: String, text: String },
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
        }
        for task in &self.tasks {
            for dependency in &task.depends_on {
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
        if let Some(cycle) = self.find_cycle() {
            bail!("tasks wait for each other in a loop: {}", cycle.join(" → "));
        }
        Ok(())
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
            for dependency in &tasks[id].depends_on {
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
                    task.depends_on
                        .iter()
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
    Done,
    /// Out of attempts.
    Failed,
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
}

/// What a finished task left behind for the tasks after it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskResult {
    /// The code as the task left it, as a commit the caller can start from.
    pub commit: String,
    /// What the agent said at the end.
    pub summary: String,
}

/// A workflow being carried out.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run {
    pub workflow: Workflow,
    pub states: BTreeMap<String, TaskState>,
    /// Where the run was started from, such as [`diagram::run_source`] for a diagram. Runs saved
    /// before this field existed, and runs of a TOML file, have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

impl Run {
    pub fn new(workflow: Workflow) -> Result<Self> {
        workflow.validate()?;
        let states = workflow
            .tasks
            .iter()
            .map(|task| {
                let status = if task.depends_on.is_empty() {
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
                    },
                )
            })
            .collect();
        Ok(Self {
            workflow,
            states,
            source: None,
        })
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

    /// The tasks that may start now, in the order the workflow lists them.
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
        state.attempts += 1;
        Ok(())
    }

    /// Adds a task while the run is going. It waits for its dependencies like any other task and
    /// starts at once when they are all done. A task that is refused leaves the run unchanged.
    pub fn add_task(&mut self, task: TaskSpec) -> Result<()> {
        let mut workflow = self.workflow.clone();
        workflow.tasks.push(task.clone());
        workflow.validate()?;
        let ready = task
            .depends_on
            .iter()
            .all(|dependency| self.status(dependency) == Some(Status::Done));
        self.states.insert(
            task.id,
            TaskState {
                status: if ready { Status::Ready } else { Status::Blocked },
                attempts: 0,
                error: None,
                chat: None,
                result: None,
            },
        );
        self.workflow = workflow;
        Ok(())
    }

    /// Remembers which chat runs the task's current attempt.
    pub fn set_chat(&mut self, id: &str, chat: impl Into<String>) -> Result<()> {
        self.spec(id)?;
        self.states.get_mut(id).context("unknown task")?.chat = Some(chat.into());
        Ok(())
    }

    /// Stores what a running task left behind; call before `finish`.
    pub fn set_result(&mut self, id: &str, result: TaskResult) -> Result<()> {
        self.expect_running(id)?;
        self.states.get_mut(id).context("unknown task")?.result = Some(result);
        Ok(())
    }

    /// The results of the tasks `id` waits for, in the order it lists them. Tasks without a
    /// result (they left nothing, or are not done) are skipped.
    pub fn dependency_results(&self, id: &str) -> Vec<(&str, &TaskResult)> {
        let Ok(spec) = self.spec(id) else {
            return Vec::new();
        };
        spec.depends_on
            .iter()
            .filter_map(|dependency| {
                let result = self.states.get(dependency)?.result.as_ref()?;
                Some((dependency.as_str(), result))
            })
            .collect()
    }

    /// The most recent run saved in `directory`, if any; damaged files are skipped.
    pub fn latest(directory: &Path) -> Option<(std::path::PathBuf, Run)> {
        Self::saved_runs(directory).into_iter().next()
    }

    /// The most recent run in `directory` that is not finished, if any.
    pub fn latest_unfinished(directory: &Path) -> Option<(std::path::PathBuf, Run)> {
        Self::saved_runs(directory)
            .into_iter()
            .find(|(_, run)| !run.is_finished())
    }

    /// The most recent run in `directory` whose [`Run::source`] is `source`, if any.
    pub fn latest_from(directory: &Path, source: &str) -> Option<(std::path::PathBuf, Run)> {
        Self::saved_runs(directory)
            .into_iter()
            .find(|(_, run)| run.source.as_deref() == Some(source))
    }

    /// Every readable run in `directory`, newest first.
    fn saved_runs(directory: &Path) -> Vec<(std::path::PathBuf, Run)> {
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
            .filter_map(|(_, path)| Some((path.clone(), Run::load(&path).ok()?)))
            .collect()
    }

    /// Marks a running task as done and frees the tasks that were only waiting for it.
    pub fn finish(&mut self, id: &str) -> Result<()> {
        self.expect_running(id)?;
        let state = self.states.get_mut(id).context("unknown task")?;
        state.status = Status::Done;
        state.error = None;
        let freed: Vec<String> = self
            .workflow
            .tasks
            .iter()
            .filter(|task| self.status(&task.id) == Some(Status::Blocked))
            .filter(|task| {
                task.depends_on
                    .iter()
                    .all(|dependency| self.status(dependency) == Some(Status::Done))
            })
            .map(|task| task.id.clone())
            .collect();
        for id in freed {
            if let Some(state) = self.states.get_mut(&id) {
                state.status = Status::Ready;
            }
        }
        Ok(())
    }

    /// Records a failed attempt. The task becomes ready again while it has retries left,
    /// otherwise it is failed and what depends on it stays blocked.
    pub fn fail(&mut self, id: &str, error: impl Into<String>) -> Result<()> {
        self.expect_running(id)?;
        let retries = self.spec(id)?.retries;
        let state = self.states.get_mut(id).context("unknown task")?;
        state.error = Some(error.into());
        state.status = if state.attempts <= retries {
            Status::Ready
        } else {
            Status::Failed
        };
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

    /// Blocked tasks that can never start because something they need failed.
    pub fn stuck(&self) -> Vec<&str> {
        let failed: BTreeSet<&str> = self
            .states
            .iter()
            .filter(|(_, state)| state.status == Status::Failed)
            .map(|(id, _)| id.as_str())
            .collect();
        let mut doomed = failed.clone();
        loop {
            let before = doomed.len();
            for task in &self.workflow.tasks {
                if self.status(&task.id) == Some(Status::Blocked)
                    && task
                        .depends_on
                        .iter()
                        .any(|dependency| doomed.contains(dependency.as_str()))
                {
                    doomed.insert(task.id.as_str());
                }
            }
            if doomed.len() == before {
                break;
            }
        }
        self.workflow
            .tasks
            .iter()
            .map(|task| task.id.as_str())
            .filter(|id| doomed.contains(id) && !failed.contains(id))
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
            retries: 0,
            coordinator: false,
        }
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
            },
        )
        .unwrap();
        write_request(
            &requests,
            &Request::Message {
                to: "a".into(),
                text: "hello".into(),
            },
        )
        .unwrap();
        std::fs::write(requests.join("junk.json"), "{ not a request").unwrap();

        let taken = take_requests(&requests);
        assert_eq!(taken.len(), 3);
        assert!(matches!(
            taken[0].1.as_ref().unwrap(),
            Request::AddTask { task } if task.id == "a"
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
        assert!(run.set_result("api", TaskResult { commit: "c".into(), summary: "s".into() }).is_err());
        run.start("api").unwrap();
        run.set_chat("api", "chat-1").unwrap();
        run.set_result(
            "api",
            TaskResult {
                commit: "abc".into(),
                summary: "endpoint written".into(),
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
