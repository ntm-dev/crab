//! A small Model Context Protocol server for one run, on standard input and output, so an agent
//! that is not one of the run's own tasks can read the run and change it. It does what the
//! `crab-workflow` commands do: the run is read from its saved file, and the changes are left for
//! the app that carries the run out, which answers them (see [`send_request`]).
//!
//! Messages are JSON-RPC 2.0, one per line.

use crate::{Request, Run, TaskSpec, send_request};
use anyhow::{Context as _, Result, bail};
use serde_json::{Map, Value, json};
use std::{
    io::{BufRead, Write},
    path::Path,
};

const PROTOCOL_VERSION: &str = "2024-11-05";

const METHOD_NOT_FOUND: i64 = -32601;
const PARSE_ERROR: i64 = -32700;

/// Answers the messages read from `reader` until it ends, for the run saved at `run_file`.
pub fn serve_mcp(run_file: &Path, reader: impl BufRead, writer: impl Write) -> Result<()> {
    serve(run_file, reader, writer, &|request| send_request(run_file, request))
}

fn serve(
    run_file: &Path,
    reader: impl BufRead,
    mut writer: impl Write,
    send: &dyn Fn(&Request) -> Result<()>,
) -> Result<()> {
    for line in reader.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        if let Some(response) = respond(run_file, &line, send) {
            writeln!(writer, "{response}")?;
            writer.flush()?;
        }
    }
    Ok(())
}

fn respond(run_file: &Path, line: &str, send: &dyn Fn(&Request) -> Result<()>) -> Option<Value> {
    let message: Value = match serde_json::from_str(line) {
        Ok(message) => message,
        Err(error) => return Some(failure(Value::Null, PARSE_ERROR, &format!("{error}"))),
    };
    // A message without a method is an answer to something this server never asked, and one
    // without an id is a notification: neither is answered.
    let method = message.get("method").and_then(Value::as_str)?;
    let id = message.get("id").cloned()?;
    let params = message.get("params").cloned().unwrap_or(Value::Null);
    Some(match method {
        "initialize" => success(
            id,
            json!({
                "protocolVersion": params
                    .get("protocolVersion")
                    .and_then(Value::as_str)
                    .unwrap_or(PROTOCOL_VERSION),
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "crab-workflow", "version": env!("CARGO_PKG_VERSION") },
            }),
        ),
        "ping" => success(id, json!({})),
        "tools/list" => success(id, json!({ "tools": tools() })),
        "tools/call" => success(id, call_tool(run_file, &params, send)),
        other => failure(id, METHOD_NOT_FOUND, &format!("method not found: {other}")),
    })
}

fn success(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn failure(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn tools() -> Value {
    let task = json!({ "type": "string", "description": "The id of a task of the run." });
    json!([
        {
            "name": "workflow_status",
            "description": "The run's progress, and every task with its state, what it waits \
                            for, its error if it failed, and what it reported when it finished.",
            "inputSchema": { "type": "object", "properties": {} },
        },
        {
            "name": "add_task",
            "description": "Adds a task to the running workflow. It starts by itself once what \
                            it depends on is done, and shows up in the diagram.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "A new id, not used by another task." },
                    "prompt": { "type": "string", "description": "What to ask the agent." },
                    "depends_on": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Tasks that must be done first.",
                    },
                    "agent": { "type": "string", "description": "claude, codex or opencode." },
                    "title": { "type": "string", "description": "What the diagram shows on the node." },
                    "retries": { "type": "integer", "description": "How often a failed try is repeated." },
                },
                "required": ["id", "prompt"],
            },
        },
        {
            "name": "message_task",
            "description": "Sends a message to the chat of a task that is running. It reads the \
                            message in one more turn after the one it is in.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "task": task,
                    "text": { "type": "string", "description": "The message." },
                },
                "required": ["task", "text"],
            },
        },
        {
            "name": "rerun_task",
            "description": "Starts a failed task over. The tasks that waited for it start once \
                            it is done.",
            "inputSchema": {
                "type": "object",
                "properties": { "task": task },
                "required": ["task"],
            },
        },
    ])
}

fn call_tool(run_file: &Path, params: &Value, send: &dyn Fn(&Request) -> Result<()>) -> Value {
    let outcome = (|| {
        let name = params
            .get("name")
            .and_then(Value::as_str)
            .context("a tool call names the tool")?;
        let empty = Map::new();
        let arguments = Arguments(
            params
                .get("arguments")
                .and_then(Value::as_object)
                .unwrap_or(&empty),
        );
        match name {
            "workflow_status" => status(run_file),
            "add_task" => {
                let id = arguments.required("id")?;
                let task = TaskSpec {
                    id: id.clone(),
                    agent: arguments.get("agent"),
                    prompt: arguments.required("prompt")?,
                    depends_on: arguments.list("depends_on")?,
                    after: Vec::new(),
                    retries: arguments.number("retries")?,
                    coordinator: false,
                    integrator: false,
                    settings: Default::default(),
                    start: None,
                    waits: Default::default(),
                };
                send(&Request::AddTask {
                    task,
                    title: arguments.get("title"),
                })?;
                Ok(format!("Added task `{id}`."))
            }
            "message_task" => {
                let task = arguments.required("task")?;
                send(&Request::Message {
                    to: task.clone(),
                    text: arguments.required("text")?,
                    from: None,
                })?;
                Ok(format!("Left the message for task `{task}`."))
            }
            "rerun_task" => {
                let task = arguments.required("task")?;
                send(&Request::Rerun { task: task.clone() })?;
                Ok(format!("Started task `{task}` over."))
            }
            other => bail!("unknown tool `{other}`"),
        }
    })();
    let (text, is_error) = match outcome {
        Ok(text) => (text, false),
        Err(error) => (format!("{error:#}"), true),
    };
    json!({ "content": [{ "type": "text", "text": text }], "isError": is_error })
}

fn status(run_file: &Path) -> Result<String> {
    let run = Run::load(run_file)?;
    let (done, total) = run.progress();
    let now = crate::now_ms();
    let tasks: Vec<Value> = run
        .workflow
        .tasks
        .iter()
        .map(|task| {
            let state = run.states.get(&task.id);
            json!({
                "id": task.id,
                "status": state.map(|state| format!("{:?}", state.status).to_lowercase()),
                "depends_on": task.depends_on,
                "after": task.after,
                "starts_at": run
                    .starts_later(&task.id, now)
                    .map(|at| crate::schedule::clock_label(at, now)),
                "error": state.and_then(|state| state.error.clone()),
                "reported": state
                    .and_then(|state| state.result.as_ref())
                    .map(|result| result.summary.trim().to_string()),
            })
        })
        .collect();
    Ok(serde_json::to_string_pretty(&json!({
        "name": run.workflow.name,
        "done": done,
        "total": total,
        "finished": run.is_finished(),
        "stopped": run.stopped,
        "tasks": tasks,
    }))?)
}

struct Arguments<'a>(&'a Map<String, Value>);

impl Arguments<'_> {
    fn get(&self, name: &str) -> Option<String> {
        self.0.get(name)?.as_str().map(str::to_string)
    }

    fn required(&self, name: &str) -> Result<String> {
        self.get(name)
            .filter(|value| !value.trim().is_empty())
            .with_context(|| format!("`{name}` is required and must be text"))
    }

    fn list(&self, name: &str) -> Result<Vec<String>> {
        let Some(value) = self.0.get(name) else {
            return Ok(Vec::new());
        };
        value
            .as_array()
            .and_then(|items| {
                items
                    .iter()
                    .map(|item| item.as_str().map(str::to_string))
                    .collect()
            })
            .with_context(|| format!("`{name}` must be a list of text"))
    }

    fn number(&self, name: &str) -> Result<u32> {
        match self.0.get(name) {
            None => Ok(0),
            Some(value) => value
                .as_u64()
                .and_then(|number| u32::try_from(number).ok())
                .with_context(|| format!("`{name}` must be a whole number")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Workflow;
    use std::cell::RefCell;

    fn saved_run(directory: &Path) -> std::path::PathBuf {
        let workflow = Workflow::parse(
            "name = \"w\"\n[[task]]\nid = \"a\"\nprompt = \"one\"\n\
             [[task]]\nid = \"b\"\nprompt = \"two\"\ndepends_on = [\"a\"]\n",
        )
        .unwrap();
        let mut run = Run::new(workflow).unwrap();
        run.start("a").unwrap();
        run.fail("a", "broke").unwrap();
        let path = directory.join("run.json");
        run.save(&path).unwrap();
        path
    }

    /// What the server answers to `messages`, with what it left for the app, which `refuse`s
    /// the requests when it is given a reason.
    fn talk(messages: &[Value], refuse: Option<&str>) -> (Vec<Value>, Vec<Request>) {
        let directory = tempfile::tempdir().unwrap();
        let run_file = saved_run(directory.path());
        let input: String = messages.iter().map(|message| format!("{message}\n")).collect();
        let sent = RefCell::new(Vec::new());
        let mut output = Vec::new();
        serve(&run_file, input.as_bytes(), &mut output, &|request| {
            sent.borrow_mut().push(request.clone());
            match refuse {
                Some(reason) => bail!("{reason}"),
                None => Ok(()),
            }
        })
        .unwrap();
        let answers = String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        (answers, sent.into_inner())
    }

    fn call(id: u32, name: &str, arguments: Value) -> Value {
        json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call",
                "params": { "name": name, "arguments": arguments } })
    }

    fn text(answer: &Value) -> (&str, bool) {
        let result = &answer["result"];
        (
            result["content"][0]["text"].as_str().unwrap(),
            result["isError"].as_bool().unwrap(),
        )
    }

    #[test]
    fn it_says_what_it_is_lists_its_tools_and_ignores_notifications() {
        let (answers, sent) = talk(
            &[
                json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize",
                        "params": { "protocolVersion": "2025-03-26" } }),
                json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
                json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
                json!({ "jsonrpc": "2.0", "id": 3, "method": "ping" }),
                json!({ "jsonrpc": "2.0", "id": 4, "method": "nothing/here" }),
            ],
            None,
        );
        assert_eq!(answers.len(), 4, "the notification gets no answer");
        assert_eq!(answers[0]["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(answers[0]["result"]["serverInfo"]["name"], "crab-workflow");
        let names: Vec<&str> = answers[1]["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["workflow_status", "add_task", "message_task", "rerun_task"]);
        assert_eq!(answers[2]["result"], json!({}));
        assert_eq!(answers[3]["error"]["code"], METHOD_NOT_FOUND);
        assert!(sent.is_empty());
    }

    #[test]
    fn the_status_tool_reads_the_run() {
        let (answers, _) = talk(&[call(1, "workflow_status", json!({}))], None);
        let (text, is_error) = text(&answers[0]);
        assert!(!is_error);
        let status: Value = serde_json::from_str(text).unwrap();
        assert_eq!(status["name"], "w");
        assert_eq!(status["done"], 0);
        assert_eq!(status["total"], 2);
        assert_eq!(status["tasks"][0]["id"], "a");
        assert_eq!(status["tasks"][0]["status"], "failed");
        assert_eq!(status["tasks"][0]["error"], "broke");
        assert_eq!(status["tasks"][1]["depends_on"], json!(["a"]));
        assert_eq!(status["tasks"][1]["status"], "blocked");
    }

    #[test]
    fn the_tools_leave_requests_for_the_app() {
        let (answers, sent) = talk(
            &[
                call(
                    1,
                    "add_task",
                    json!({ "id": "c", "prompt": "three", "depends_on": ["a"], "title": "Three" }),
                ),
                call(2, "message_task", json!({ "task": "b", "text": "change course" })),
                call(3, "rerun_task", json!({ "task": "a" })),
            ],
            None,
        );
        assert!(answers.iter().all(|answer| !text(answer).1));
        assert_eq!(sent.len(), 3);
        let Request::AddTask { task, title } = &sent[0] else {
            panic!("{:?}", sent[0]);
        };
        assert_eq!((task.id.as_str(), task.prompt.as_str()), ("c", "three"));
        assert_eq!(task.depends_on, ["a"]);
        assert_eq!(title.as_deref(), Some("Three"));
        assert_eq!(
            sent[1],
            Request::Message { to: "b".into(), text: "change course".into(), from: None }
        );
        assert_eq!(sent[2], Request::Rerun { task: "a".into() });
    }

    #[test]
    fn a_refused_request_and_bad_arguments_are_errors_the_agent_can_read() {
        let (answers, sent) = talk(
            &[
                call(1, "rerun_task", json!({ "task": "b" })),
                call(2, "add_task", json!({ "id": "c" })),
                call(3, "add_task", json!({ "id": "c", "prompt": "p", "depends_on": "a" })),
                call(4, "no_such_tool", json!({})),
            ],
            Some("task `b` is Blocked, not failed"),
        );
        assert_eq!(text(&answers[0]), ("task `b` is Blocked, not failed", true));
        assert!(text(&answers[1]).0.contains("`prompt` is required"));
        assert!(text(&answers[2]).0.contains("`depends_on` must be a list"));
        assert!(text(&answers[3]).0.contains("unknown tool"));
        assert_eq!(sent.len(), 1, "bad arguments never reach the app");
    }

    #[test]
    fn text_that_is_not_json_gets_a_parse_error() {
        let directory = tempfile::tempdir().unwrap();
        let run_file = saved_run(directory.path());
        let mut output = Vec::new();
        serve(&run_file, "{nope\n\n".as_bytes(), &mut output, &|_| Ok(())).unwrap();
        let answer: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(answer["error"]["code"], PARSE_ERROR);
        assert_eq!(answer["id"], Value::Null);
    }
}
