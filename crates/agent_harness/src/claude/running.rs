//! The Claude Code sessions that go on right now, in a terminal or in the background, as
//! `claude agents` lists them.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::{Deserialize, de::DeserializeOwned};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

use super::history;
use crate::process::Command;
use crate::{HarnessError, HarnessId, RunningSession, RunningState, SessionProcess};

const LIST_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a session that was told to end gets to do so.
const END_TIMEOUT: Duration = Duration::from_secs(15);
const END_INTERVAL: Duration = Duration::from_millis(300);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Listed {
    session_id: Option<String>,
    cwd: Option<PathBuf>,
    kind: Option<String>,
    id: Option<String>,
    pid: Option<u32>,
    name: Option<String>,
    status: Option<String>,
    state: Option<String>,
    waiting_for: Option<String>,
    /// Milliseconds since the Unix epoch.
    started_at: Option<i64>,
}

impl Listed {
    fn state(&self) -> RunningState {
        match self.status.as_deref().or(self.state.as_deref()) {
            Some("busy" | "working") => RunningState::Working,
            Some("waiting" | "blocked") => RunningState::Waiting {
                on: self.waiting_for.clone(),
            },
            _ => RunningState::Idle,
        }
    }

    /// `None` for one that lacks what it takes to read it and to end it.
    fn into_running(self) -> Option<RunningSession> {
        let state = self.state();
        let process = match (self.kind.as_deref(), self.id, self.pid) {
            // Without a process it only waits to be resumed, or was resumed in a terminal.
            (Some("background"), Some(id), Some(_)) => SessionProcess::Background(id),
            (_, _, Some(pid)) => SessionProcess::Foreground(pid),
            _ => return None,
        };
        Some(RunningSession {
            id: self.session_id?,
            agent: HarnessId::ClaudeCode,
            title: self.name.unwrap_or_default(),
            cwd: self.cwd?,
            state,
            process,
            started_at: self.started_at.unwrap_or_default() / 1_000,
            web_id: None,
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Registered {
    session_id: String,
    bridge_session_id: Option<String>,
}

/// The files in which each process notes the session it runs.
fn registry(config_dir: &Path) -> Vec<PathBuf> {
    let Ok(files) = std::fs::read_dir(config_dir.join("sessions")) else {
        return Vec::new();
    };
    files
        .flatten()
        .map(|file| file.path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "json"))
        .collect()
}

/// The file is written in place: what an earlier, longer version left may follow.
fn first_value<T: DeserializeOwned>(written: &[u8]) -> Option<T> {
    serde_json::Deserializer::from_slice(written)
        .into_iter()
        .next()?
        .ok()
}

/// The sessions that have Remote Control on, each with the id of its page on the web. `claude
/// agents` does not say so, but each process notes it in a file of its own.
pub(crate) fn web_ids(config_dir: &Path) -> HashMap<String, String> {
    registry(config_dir)
        .into_iter()
        .filter_map(|path| {
            let registered: Registered = first_value(&std::fs::read(path).ok()?)?;
            Some((registered.session_id, registered.bridge_session_id?))
        })
        .filter(|(_, web_id)| super::cloud::web_url(web_id).is_some())
        .collect()
}

/// Whether process `pid` was there at `time`, in seconds since the Unix epoch. One that got the
/// number of a process that ended began later.
fn ran_at(pid: u32, time: i64) -> bool {
    let pid = Pid::from_u32(pid);
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        true,
        ProcessRefreshKind::nothing(),
    );
    system
        .process(pid)
        .and_then(|process| i64::try_from(process.start_time()).ok())
        .is_some_and(|began| began <= time)
}

/// The sessions in a terminal that `claude agents` leaves out because something follows the note
/// of their process. Their process cannot read that note either, so it no longer updates it: which
/// chat it is in and what it does is taken from the chats.
fn unlisted(config_dir: &Path, listed: &[RunningSession]) -> Vec<RunningSession> {
    let mut found: Vec<RunningSession> = Vec::new();
    for path in registry(config_dir) {
        let Ok(written) = std::fs::read(&path) else {
            continue;
        };
        if serde_json::from_slice::<serde_json::Value>(&written).is_ok() {
            continue;
        }
        let Some(session) = first_value::<Listed>(&written)
            .filter(|session| session.kind.as_deref() == Some("interactive"))
            .and_then(Listed::into_running)
        else {
            continue;
        };
        let SessionProcess::Foreground(pid) = session.process else {
            continue;
        };
        if listed.iter().any(|other| other.process == session.process)
            || !ran_at(pid, session.started_at)
        {
            continue;
        }
        let Ok(noted_at) = std::fs::metadata(&path).and_then(|metadata| metadata.modified()) else {
            continue;
        };
        let id = history::cleared_into(config_dir, &session.cwd, &session.id, noted_at);
        if listed.iter().chain(&found).any(|other| other.id == id) {
            continue;
        }
        let state = history::session_file(config_dir, &session.cwd, &id)
            .and_then(|file| history::state_since(&file, noted_at))
            .unwrap_or(session.state);
        let web_id = first_value::<Registered>(&written)
            .and_then(|registered| registered.bridge_session_id)
            .filter(|web_id| super::cloud::web_url(web_id).is_some());
        found.push(RunningSession {
            id,
            state,
            web_id,
            ..session
        });
    }
    found
}

fn parse(output: &[u8]) -> Result<Vec<RunningSession>, HarnessError> {
    let listed: Vec<serde_json::Value> = serde_json::from_slice(output)
        .map_err(|error| HarnessError::Protocol(format!("`claude agents`: {error}")))?;
    Ok(listed
        .into_iter()
        .filter_map(|entry| serde_json::from_value::<Listed>(entry).ok()?.into_running())
        .collect())
}

async fn output(executable: &Path, arguments: &[&str]) -> Result<Vec<u8>, HarnessError> {
    let mut command = Command::new(executable);
    crate::compose_child_path(&mut command, executable);
    command
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    let output = tokio::time::timeout(LIST_TIMEOUT, command.output())
        .await
        .map_err(|_| {
            HarnessError::Protocol(format!("`claude {}` did not answer", arguments.join(" ")))
        })??;
    if !output.status.success() {
        return Err(HarnessError::Protocol(format!(
            "`claude {}` failed: {}",
            arguments.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(output.stdout)
}

pub(crate) async fn list(
    executable: &Path,
    config_dir: &Path,
) -> Result<Vec<RunningSession>, HarnessError> {
    let mut sessions = parse(&output(executable, &["agents", "--json"]).await?)?;
    let config_dir = config_dir.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let unlisted = unlisted(&config_dir, &sessions);
        sessions.extend(unlisted);
        sessions
    })
    .await
    .map_err(|error| HarnessError::Protocol(error.to_string()))
}

#[cfg(unix)]
async fn end_process(pid: u32) -> Result<(), HarnessError> {
    let pid = i32::try_from(pid)
        .ok()
        .filter(|pid| *pid > 1)
        .ok_or_else(|| HarnessError::Protocol(format!("not a process: {pid}")))?;
    crate::send_signal(&pid, crate::Signal::Term);
    Ok(())
}

#[cfg(not(unix))]
async fn end_process(pid: u32) -> Result<(), HarnessError> {
    let mut command = Command::new("taskkill");
    command
        .args(["/F", "/T", "/PID", &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    let status = command.status().await?;
    if !status.success() {
        return Err(HarnessError::Protocol(format!("couldn't end process {pid}")));
    }
    Ok(())
}

/// Ends session `session_id` and returns once it is gone: two processes writing one chat would
/// spoil it. Its process is looked up right before, as another one may have its number by now.
pub(crate) async fn end(
    executable: &Path,
    config_dir: &Path,
    session_id: &str,
) -> Result<(), HarnessError> {
    let find = || async {
        let sessions = list(executable, config_dir).await?;
        Ok::<_, HarnessError>(
            sessions
                .into_iter()
                .find(|session| session.id == session_id),
        )
    };
    let Some(session) = find().await? else {
        return Ok(());
    };
    match &session.process {
        SessionProcess::Background(id) => {
            output(executable, &["stop", id]).await?;
        }
        SessionProcess::Foreground(pid) => end_process(*pid).await?,
        SessionProcess::Service => {
            return Err(HarnessError::Protocol(
                "Claude Code has no service that runs its chats".into(),
            ));
        }
    }
    let deadline = tokio::time::Instant::now() + END_TIMEOUT;
    while find().await?.is_some() {
        if tokio::time::Instant::now() >= deadline {
            return Err(HarnessError::Protocol(
                "the session did not end; close it yourself and try again".into(),
            ));
        }
        tokio::time::sleep(END_INTERVAL).await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LISTING: &str = r#"[
        {"pid":84481,"id":"8390cf37","cwd":"/app","kind":"background","startedAt":1798545195438,
         "sessionId":"one","name":"probe","status":"busy","state":"working"},
        {"pid":89697,"id":"1fe98d62","cwd":"/app","kind":"background","startedAt":1798545304493,
         "sessionId":"two","name":"asks","status":"waiting","waitingFor":"input needed","state":"blocked"},
        {"pid":77,"cwd":"/app/web","kind":"interactive","startedAt":1798545304493,
         "sessionId":"three","name":"web","status":"idle"},
        {"cwd":"/app","kind":"interactive","sessionId":"no process"},
        {"id":"9de8d1a3","cwd":"/app","kind":"background","startedAt":1798545304493,
         "sessionId":"resumed elsewhere","name":"stale","state":"blocked"},
        {"pid":"not a number"},
        "nonsense"
    ]"#;

    #[test]
    fn the_listed_sessions_are_read_with_what_they_do() {
        let sessions = parse(LISTING.as_bytes()).unwrap();
        let read: Vec<_> = sessions
            .iter()
            .map(|session| (session.id.as_str(), &session.state, &session.process))
            .collect();
        let on = Some("input needed".to_string());
        assert_eq!(
            read,
            [
                (
                    "one",
                    &RunningState::Working,
                    &SessionProcess::Background("8390cf37".into())
                ),
                (
                    "two",
                    &RunningState::Waiting { on },
                    &SessionProcess::Background("1fe98d62".into())
                ),
                ("three", &RunningState::Idle, &SessionProcess::Foreground(77)),
            ]
        );
        assert_eq!(sessions[0].started_at, 1_798_545_195);
        assert!(parse(b"Usage: claude agents").is_err());
    }

    #[test]
    fn sessions_with_remote_control_have_their_page() {
        let directory = tempfile::tempdir().unwrap();
        assert!(web_ids(directory.path()).is_empty());
        let sessions = directory.path().join("sessions");
        std::fs::create_dir(&sessions).unwrap();
        for (file, text) in [
            ("1.json", r#"{"pid":1,"sessionId":"one","bridgeSessionId":"session_1a"} "}"#),
            ("2.json", r#"{"pid":2,"sessionId":"two"}"#),
            ("3.json", r#"{"pid":3,"sessionId":"three","bridgeSessionId":"../x"}"#),
            ("4.json", "nonsense"),
            ("5.key", r#"{"sessionId":"five","bridgeSessionId":"session_5"}"#),
        ] {
            std::fs::write(sessions.join(file), text).unwrap();
        }
        assert_eq!(
            web_ids(directory.path()),
            HashMap::from([("one".to_string(), "session_1a".to_string())])
        );
    }

    /// A stand-in for the CLI in `directory`, with one background session that is listed for as
    /// long as the file `running` is there. `stop` is what stopping it does.
    #[cfg(unix)]
    fn cli(directory: &Path, stop: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        let running = directory.join("running");
        std::fs::write(&running, "").unwrap();
        let path = directory.join("claude");
        let script = format!(
            "#!/bin/sh\ncase \"$1 $2\" in\n\
             'agents --json') [ -e '{running}' ] && echo '[{{\"pid\":1,\"id\":\"b1\",\"kind\":\"background\",\
             \"cwd\":\"/app\",\"sessionId\":\"one\",\"status\":\"busy\"}}]' || echo '[]' ;;\n\
             'stop b1') {stop} ;;\n*) exit 2 ;;\nesac\n",
            running = running.display(),
        );
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn ending_a_session_waits_until_it_is_gone() {
        let directory = tempfile::tempdir().unwrap();
        let running = directory.path().join("running");
        let slow = format!("(sleep 1; rm '{}') >/dev/null 2>&1 &", running.display());
        let executable = cli(directory.path(), &slow);
        let config = directory.path();
        end(&executable, config, "another").await.unwrap();
        assert!(running.exists(), "only the session asked for is ended");
        end(&executable, config, "one").await.unwrap();
        assert!(!running.exists());
        end(&executable, config, "one").await.expect("already gone");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_session_whose_note_is_spoiled_is_found_and_ended() {
        let directory = tempfile::tempdir().unwrap();
        let config = directory.path();
        let executable = cli(config, "exit 1");
        std::fs::remove_file(config.join("running")).unwrap();
        std::fs::create_dir(config.join("sessions")).unwrap();
        let project = history::project_dir(config, Path::new("/app"));
        std::fs::create_dir_all(&project).unwrap();

        let mut child = Command::new("sleep")
            .arg("60")
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let pid = child.id().unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let note = config.join("sessions/1.json");
        let write_note = |started_at: u128, rest: &str| {
            let text = format!(
                r#"{{"pid":{pid},"sessionId":"old","cwd":"/app","startedAt":{started_at},"kind":"interactive","name":"web","status":"idle","bridgeSessionId":"session_1a"}}{rest}"#
            );
            std::fs::write(&note, text).unwrap();
        };

        write_note(now + 1_000, "");
        assert!(list(&executable, config).await.unwrap().is_empty());
        write_note(now - 3_600_000, "}");
        assert!(
            list(&executable, config).await.unwrap().is_empty(),
            "the process began after the session"
        );

        write_note(now + 1_000, "}");
        let sessions = list(&executable, config).await.unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, "old");
        assert_eq!(sessions[0].state, RunningState::Idle);
        assert_eq!(sessions[0].process, SessionProcess::Foreground(pid));

        std::fs::File::options()
            .write(true)
            .open(&note)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(60))
            .unwrap();
        std::fs::write(
            project.join("new.jsonl"),
            concat!(
                r#"{"type":"derived-from","sessions":[{"id":"old","via":"clear"}]}"#,
                "\n",
                r#"{"type":"user","message":{"content":"Go on"}}"#,
                "\n"
            ),
        )
        .unwrap();
        let sessions = list(&executable, config).await.unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, "new");
        assert_eq!(sessions[0].state, RunningState::Working);
        assert_eq!(sessions[0].web_id.as_deref(), Some("session_1a"));

        let (ended, status) = tokio::join!(end(&executable, config, "new"), child.wait());
        ended.unwrap();
        assert!(!status.unwrap().success());
        assert!(list(&executable, config).await.unwrap().is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_session_that_does_not_end_is_an_error() {
        let directory = tempfile::tempdir().unwrap();
        let refusing = cli(directory.path(), "exit 1");
        let config = directory.path();
        assert!(end(&refusing, config, "one").await.is_err());
        let deaf = cli(directory.path(), "true");
        let error = end(&deaf, config, "one").await.unwrap_err();
        assert!(error.to_string().contains("did not end"), "{error}");
    }
}
