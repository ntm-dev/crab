//! The command a coordinator agent runs to look at and change the workflow it belongs to.
//!
//!     crab-workflow status  <run.json>
//!     crab-workflow add-task <run.json> --id ID --prompt TEXT [--depends-on a,b] [--agent claude] [--title TEXT]
//!     crab-workflow message <run.json> --to TASK --text TEXT
//!     crab-workflow rerun <run.json> --task TASK
//!     crab-workflow mcp <run.json>
//!
//! `mcp` serves the same over the Model Context Protocol on standard input and output, for an
//! agent that is not one of the run's own to read the run and add tasks to it.
//!
//! `status` reads the saved run. The others leave a request for Crab, which answers within a
//! few seconds; the command prints the answer and fails if the request was refused.

use anyhow::{Context as _, Result, bail};
use orchestrator::{Request, Run, TaskSpec, send_request, serve_mcp};
use std::path::{Path, PathBuf};

fn main() {
    if let Err(error) = run(std::env::args().skip(1).collect()) {
        eprintln!("error: {error:#}");
        std::process::exit(1);
    }
}

fn run(arguments: Vec<String>) -> Result<()> {
    let [command, run_file, rest @ ..] = arguments.as_slice() else {
        bail!("usage: crab-workflow <status|add-task|message|rerun|mcp> <run.json> [options]");
    };
    let run_file = PathBuf::from(run_file);
    match command.as_str() {
        "status" => status(&run_file),
        "add-task" => {
            let options = Options::parse(rest)?;
            let task = TaskSpec {
                id: options.required("id")?,
                agent: options.get("agent"),
                prompt: options.required("prompt")?,
                depends_on: options
                    .get("depends-on")
                    .map(|list| {
                        list.split(',')
                            .map(|id| id.trim().to_string())
                            .filter(|id| !id.is_empty())
                            .collect()
                    })
                    .unwrap_or_default(),
                retries: options
                    .get("retries")
                    .map(|count| count.parse().context("--retries is a number"))
                    .transpose()?
                    .unwrap_or(0),
                after: Vec::new(),
                coordinator: false,
                integrator: false,
                settings: Default::default(),
                start: None,
                waits: Default::default(),
            };
            let title = options.get("title");
            send(&run_file, &Request::AddTask { task, title })
        }
        "message" => {
            let options = Options::parse(rest)?;
            send(
                &run_file,
                &Request::Message {
                    to: options.required("to")?,
                    text: options.required("text")?,
                    from: options.get("from"),
                },
            )
        }
        "rerun" => {
            let options = Options::parse(rest)?;
            send(&run_file, &Request::Rerun { task: options.required("task")? })
        }
        "mcp" => serve_mcp(&run_file, std::io::stdin().lock(), std::io::stdout().lock()),
        other => bail!("unknown command `{other}`"),
    }
}

fn status(run_file: &Path) -> Result<()> {
    let run = Run::load(run_file)?;
    let (done, total) = run.progress();
    println!("workflow \"{}\": {done} of {total} tasks done", run.workflow.name);
    for task in &run.workflow.tasks {
        let state = &run.states[&task.id];
        let mut waits = String::new();
        if !task.depends_on.is_empty() {
            waits.push_str(&format!(" (waits for {})", task.depends_on.join(", ")));
        }
        if !task.after.is_empty() {
            waits.push_str(&format!(" (runs after {}, even failed)", task.after.join(", ")));
        }
        let error = state
            .error
            .as_ref()
            .map(|error| format!(" - {error}"))
            .unwrap_or_default();
        println!("- {}: {:?}{waits}{error}", task.id, state.status);
        if let Some(result) = &state.result {
            println!("    reported: {}", result.summary.trim().replace('\n', "\n    "));
        }
    }
    Ok(())
}

fn send(run_file: &Path, request: &Request) -> Result<()> {
    send_request(run_file, request)?;
    println!("ok");
    Ok(())
}

struct Options(Vec<(String, String)>);

impl Options {
    fn parse(arguments: &[String]) -> Result<Self> {
        let mut options = Vec::new();
        let mut arguments = arguments.iter();
        while let Some(flag) = arguments.next() {
            let name = flag
                .strip_prefix("--")
                .with_context(|| format!("unexpected argument `{flag}`"))?;
            let value = arguments
                .next()
                .with_context(|| format!("--{name} needs a value"))?;
            options.push((name.to_string(), value.clone()));
        }
        Ok(Self(options))
    }

    fn get(&self, name: &str) -> Option<String> {
        self.0
            .iter()
            .find(|(option, _)| option == name)
            .map(|(_, value)| value.clone())
    }

    fn required(&self, name: &str) -> Result<String> {
        self.get(name)
            .with_context(|| format!("--{name} is required"))
    }
}
