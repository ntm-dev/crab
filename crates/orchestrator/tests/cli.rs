//! Runs the real `crab-workflow` command against a run saved on disk, with a thread standing in
//! for the app that answers its requests.

use orchestrator::{Request, Run, Workflow, requests_directory, take_requests, write_result};
use std::{
    io::{BufRead as _, BufReader, Write as _},
    path::Path,
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

// A test blocks on the binary on purpose; there is no async executor here to hand a smol command to.
#[allow(clippy::disallowed_methods)]
fn command(arguments: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_crab-workflow"))
        .args(arguments)
        .output()
        .expect("the command runs")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).to_string()
}

/// Answers requests the way the app does: adds tasks to `run`, refuses what the run refuses.
fn pretend_to_be_the_app(run_file: &Path, run: Run, stop: Arc<AtomicBool>) -> thread::JoinHandle<Run> {
    let directory = requests_directory(run_file);
    thread::spawn(move || {
        let mut run = run;
        while !stop.load(Ordering::Relaxed) {
            for (path, request) in take_requests(&directory) {
                let outcome = match request {
                    Ok(Request::AddTask { task, .. }) => {
                        run.add_task(task).map_err(|error| format!("{error:#}"))
                    }
                    Ok(Request::Message { to, .. }) => Err(format!("task `{to}` is not running")),
                    Ok(Request::Rerun { task }) => {
                        run.retry(&task).map_err(|error| format!("{error:#}"))
                    }
                    Err(error) => Err(format!("{error:#}")),
                };
                write_result(&path, &outcome);
            }
            thread::sleep(Duration::from_millis(50));
        }
        run
    })
}

#[test]
fn a_coordinator_can_read_the_status_and_add_tasks() {
    let directory = tempfile::tempdir().unwrap();
    let run_file = directory.path().join("run.json");
    let run = Run::new(
        Workflow::parse("name = \"w\"\n[[task]]\nid = \"api\"\nprompt = \"p\"\n").unwrap(),
    )
    .unwrap();
    run.save(&run_file).unwrap();
    let run_path = run_file.to_string_lossy().to_string();

    let output = command(&["status", &run_path]);
    assert!(output.status.success());
    let status = text(&output.stdout);
    assert!(status.contains("workflow \"w\": 0 of 1 tasks done"), "{status}");
    assert!(status.contains("- api: Ready"), "{status}");

    let stop = Arc::new(AtomicBool::new(false));
    let app = pretend_to_be_the_app(&run_file, run, stop.clone());

    let added = command(&[
        "add-task", &run_path, "--id", "review", "--prompt", "review it", "--depends-on", "api",
    ]);
    assert!(added.status.success(), "{}", text(&added.stderr));
    assert_eq!(text(&added.stdout).trim(), "ok");

    let refused = command(&[
        "add-task", &run_path, "--id", "x", "--prompt", "p", "--depends-on", "ghost",
    ]);
    assert!(!refused.status.success());
    assert!(text(&refused.stderr).contains("`ghost`, which does not exist"), "{}", text(&refused.stderr));

    let to_nobody = command(&["message", &run_path, "--to", "api", "--text", "hi"]);
    assert!(!to_nobody.status.success());
    assert!(text(&to_nobody.stderr).contains("is not running"));

    stop.store(true, Ordering::Relaxed);
    let run = app.join().unwrap();
    assert_eq!(run.workflow.tasks.len(), 2);
    assert_eq!(run.workflow.tasks[1].depends_on, ["api"]);
}

#[test]
fn add_task_takes_a_title() {
    let directory = tempfile::tempdir().unwrap();
    let run_file = directory.path().join("run.json");
    let run_path = run_file.to_string_lossy().to_string();
    let requests = requests_directory(&run_file);

    let waiting = thread::spawn(move || {
        command(&[
            "add-task", &run_path, "--id", "docs", "--prompt", "write docs", "--title", "Write docs",
        ])
    });
    let mut taken = Vec::new();
    // Starting the command takes many seconds on a busy computer.
    for _ in 0..600 {
        taken = take_requests(&requests);
        if !taken.is_empty() {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    let (path, request) = taken.pop().expect("the command left a request");
    assert!(matches!(
        request.as_ref().unwrap(),
        Request::AddTask { task, title } if task.id == "docs" && title.as_deref() == Some("Write docs")
    ));
    assert!(serde_json::to_string(&request.unwrap()).unwrap().contains("\"title\":\"Write docs\""));
    write_result(&path, &Ok(()));
    assert!(waiting.join().unwrap().status.success());
}

#[test]
fn mistakes_in_the_command_line_are_explained() {
    let missing_id = command(&["add-task", "/nowhere/run.json", "--prompt", "p"]);
    assert!(!missing_id.status.success());
    assert!(text(&missing_id.stderr).contains("--id is required"));

    let no_run = command(&["status", "/nowhere/run.json"]);
    assert!(!no_run.status.success());

    let unknown = command(&["frobnicate", "/nowhere/run.json"]);
    assert!(text(&unknown.stderr).contains("unknown command `frobnicate`"));

    let usage = command(&[]);
    assert!(text(&usage.stderr).contains("usage:"));
}

/// An agent outside the run reads its state and adds a task through `crab-workflow mcp`, and the
/// run the app keeps has the task afterwards.
#[test]
#[allow(clippy::disallowed_methods)]
fn an_outside_agent_reads_the_run_and_adds_a_task_over_mcp() {
    let directory = tempfile::tempdir().unwrap();
    let run_file = directory.path().join("run.json");
    let run = Run::new(
        Workflow::parse("name = \"w\"\n[[task]]\nid = \"api\"\nprompt = \"p\"\n").unwrap(),
    )
    .unwrap();
    run.save(&run_file).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let app = pretend_to_be_the_app(&run_file, run, stop.clone());

    let mut server = Command::new(env!("CARGO_BIN_EXE_crab-workflow"))
        .args(["mcp", &run_file.to_string_lossy()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("the server starts");
    let mut input = server.stdin.take().unwrap();
    let mut output = BufReader::new(server.stdout.take().unwrap());
    let mut ask = |message: serde_json::Value| -> serde_json::Value {
        writeln!(input, "{message}").unwrap();
        input.flush().unwrap();
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };
    let call = |id: u32, name: &str, arguments: serde_json::Value| {
        serde_json::json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call",
                            "params": { "name": name, "arguments": arguments } })
    };

    let hello = ask(serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }));
    assert_eq!(hello["result"]["serverInfo"]["name"], "crab-workflow");

    let status = ask(call(2, "workflow_status", serde_json::json!({})));
    let status = status["result"]["content"][0]["text"].as_str().unwrap();
    assert!(status.contains("\"total\": 1"), "{status}");
    assert!(status.contains("\"id\": \"api\""), "{status}");

    let added = ask(call(
        3,
        "add_task",
        serde_json::json!({ "id": "review", "prompt": "review it", "depends_on": ["api"] }),
    ));
    assert_eq!(added["result"]["isError"], false, "{added}");

    let refused = ask(call(
        4,
        "add_task",
        serde_json::json!({ "id": "x", "prompt": "p", "depends_on": ["ghost"] }),
    ));
    assert_eq!(refused["result"]["isError"], true);
    assert!(
        refused["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("`ghost`, which does not exist")
    );

    drop(input);
    assert!(server.wait().unwrap().success(), "it ends when its input does");
    stop.store(true, Ordering::Relaxed);
    let run = app.join().unwrap();
    assert_eq!(run.workflow.tasks.len(), 2);
    assert_eq!(run.workflow.tasks[1].id, "review");
    assert_eq!(run.workflow.tasks[1].depends_on, ["api"]);
}
