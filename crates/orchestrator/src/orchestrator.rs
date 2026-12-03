//! A workflow is a set of tasks for agents, some of which wait for others. A run walks the
//! workflow: it says which tasks may start, and records how each one ended. Nothing here starts an
//! agent or touches the UI; the caller does that and reports back.

use anyhow::{Context as _, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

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
}

/// A workflow being carried out.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run {
    pub workflow: Workflow,
    pub states: BTreeMap<String, TaskState>,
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
                    },
                )
            })
            .collect();
        Ok(Self { workflow, states })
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
