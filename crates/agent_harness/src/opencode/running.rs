//! The chats that go on right now in OpenCode 2.x outside Crab. Its windows all share one
//! background service, which says in a file where it listens. 1.x has no such service, so its
//! chats can't be found.

use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::Deserialize;
use serde_json::Value;

use super::server::Server;
use super::{discovery::unwrap_data, feed, v2};
use crate::{
    AgentEvent, HarnessError, HarnessId, RunningSession, RunningState, SessionProcess,
};

const ANSWER_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a chat that was told to stop gets to do so.
const END_TIMEOUT: Duration = Duration::from_secs(15);
const END_INTERVAL: Duration = Duration::from_millis(300);
/// A subagent that ends wakes the chat that started it, so one look is not enough.
const QUIET_LOOKS: usize = 2;
/// How many parents of a subagent are followed, in case they form a circle.
const MAX_DEPTH: usize = 16;

/// The folder OpenCode keeps its state in.
pub(super) fn state_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_STATE_HOME")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| Some(crate::executable::home_dir()?.join(".local").join("state")))
        .map(|state| state.join("opencode"))
}

#[derive(Deserialize)]
struct Registration {
    url: String,
    pid: u64,
    password: Option<String>,
}

/// The service of `registration`; `None` when it runs no more, as its file can outlive it.
async fn connect(registration: Registration) -> Result<Option<Server>, HarnessError> {
    let server = Server::service(registration.url, registration.password.as_deref())?;
    let response = match server
        .request(reqwest::Method::GET, "/api/info")
        .timeout(ANSWER_TIMEOUT)
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) if error.is_connect() => return Ok(None),
        Err(error) => {
            return Err(HarnessError::Protocol(format!("OpenCode service: {error}")));
        }
    };
    if !response.status().is_success() {
        return Err(HarnessError::Protocol(format!(
            "OpenCode service: /api/info answered {}",
            response.status()
        )));
    }
    let info = response
        .bytes()
        .await
        .map_err(|error| HarnessError::Protocol(format!("OpenCode service: {error}")))?;
    let info: Value = serde_json::from_slice(&info)
        .map_err(|error| HarnessError::Protocol(format!("OpenCode service: {error}")))?;
    let same = info.get("pid").and_then(Value::as_u64) == Some(registration.pid);
    Ok(same.then_some(server))
}

struct Services {
    running: Vec<Server>,
    /// Why one that is there could not be asked.
    unreachable: Option<HarnessError>,
}

/// The services registered in `state_dir`: one for each release channel that is in use.
async fn services(state_dir: &Path) -> Services {
    let mut found = Services {
        running: Vec::new(),
        unreachable: None,
    };
    let Ok(mut files) = tokio::fs::read_dir(state_dir).await else {
        return found;
    };
    let mut processes = Vec::new();
    while let Ok(Some(file)) = files.next_entry().await {
        let name = file.file_name();
        let name = name.to_string_lossy();
        if !(name == "service.json" || name.starts_with("service-") && name.ends_with(".json")) {
            continue;
        }
        let Ok(text) = tokio::fs::read(file.path()).await else {
            continue;
        };
        let Ok(registration) = serde_json::from_slice::<Registration>(&text) else {
            continue;
        };
        // An older name of the same file may still be there.
        if processes.contains(&registration.pid) {
            continue;
        }
        processes.push(registration.pid);
        match connect(registration).await {
            Ok(server) => found.running.extend(server),
            Err(error) => found.unreachable = Some(error),
        }
    }
    found
}

/// A chat that goes on, itself or through the subagents it started.
struct Active {
    info: Value,
    /// The sessions of it that run right now.
    sessions: Vec<String>,
}

async fn session(server: &Server, id: &str) -> Result<Value, HarnessError> {
    let info = server.get_json(&format!("/api/session/{id}"), None).await?;
    Ok(unwrap_data(info))
}

/// What goes on in `server`, by the id of the chat.
async fn active(server: &Server) -> Result<BTreeMap<String, Active>, HarnessError> {
    let running = unwrap_data(server.get_json("/api/session/active", None).await?);
    let mut chats: BTreeMap<String, Active> = BTreeMap::new();
    for id in running.as_object().into_iter().flat_map(|running| running.keys()) {
        let mut info = session(server, id).await?;
        for _ in 0..MAX_DEPTH {
            let Some(parent) = info.get("parentID").and_then(Value::as_str) else {
                break;
            };
            info = session(server, parent).await?;
        }
        let Some(chat) = info.get("id").and_then(Value::as_str) else {
            continue;
        };
        chats
            .entry(chat.to_owned())
            .or_insert_with(|| Active {
                info: info.clone(),
                sessions: Vec::new(),
            })
            .sessions
            .push(id.to_owned());
    }
    Ok(chats)
}

async fn waits_for_user(server: &Server, chat: &Active) -> bool {
    for id in &chat.sessions {
        for kind in ["permission", "form"] {
            let asked = server
                .get_json(&format!("/api/session/{id}/{kind}"), None)
                .await
                .map(unwrap_data);
            if asked.is_ok_and(|asked| asked.as_array().is_some_and(|asked| !asked.is_empty())) {
                return true;
            }
        }
    }
    false
}

pub(super) async fn list(state_dir: &Path) -> Result<Vec<RunningSession>, HarnessError> {
    let found = services(state_dir).await;
    let mut sessions = Vec::new();
    let mut failure = found.unreachable;
    for server in &found.running {
        let chats = match active(server).await {
            Ok(chats) => chats,
            Err(error) => {
                failure = Some(error);
                continue;
            }
        };
        for (id, chat) in chats {
            let Some(cwd) = chat.info.pointer("/location/directory").and_then(Value::as_str)
            else {
                continue;
            };
            let state = if waits_for_user(server, &chat).await {
                RunningState::Waiting { on: None }
            } else {
                RunningState::Working
            };
            let number = |path: &str| chat.info.pointer(path).and_then(Value::as_i64);
            sessions.push(RunningSession {
                id,
                agent: HarnessId::Opencode,
                title: chat
                    .info
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                cwd: cwd.into(),
                state,
                process: SessionProcess::Service,
                started_at: number("/time/created").unwrap_or_default() / 1_000,
                web_id: None,
            });
        }
    }
    match failure {
        Some(error) if sessions.is_empty() => Err(error),
        _ => Ok(sessions),
    }
}

/// Stops chat `id` and returns once nothing of it runs. An error when that is not certain: two
/// servers writing one chat would spoil it.
pub(super) async fn end(state_dir: &Path, id: &str) -> Result<(), HarnessError> {
    end_within(END_TIMEOUT, state_dir, id).await
}

async fn end_within(timeout: Duration, state_dir: &Path, id: &str) -> Result<(), HarnessError> {
    let found = services(state_dir).await;
    if let Some(error) = found.unreachable {
        return Err(error);
    }
    let deadline = tokio::time::Instant::now() + timeout;
    for server in &found.running {
        let mut quiet = 0;
        loop {
            match active(server).await?.remove(id) {
                None => {
                    quiet += 1;
                    if quiet == QUIET_LOOKS {
                        break;
                    }
                }
                Some(chat) => {
                    quiet = 0;
                    if tokio::time::Instant::now() >= deadline {
                        return Err(HarnessError::Protocol(
                            "the chat did not stop; stop it in OpenCode and try again".into(),
                        ));
                    }
                    for session in &chat.sessions {
                        server.abort_session(session, None).await?;
                    }
                }
            }
            tokio::time::sleep(END_INTERVAL).await;
        }
    }
    Ok(())
}

/// What was said in chat `id`; `None` when no service runs that knows it.
pub(super) async fn history(state_dir: &Path, id: &str) -> Option<Vec<AgentEvent>> {
    for server in &services(state_dir).await.running {
        match server.saved_messages(id, None).await {
            Ok(Some(messages)) => return Some(feed::history_events(&messages)),
            Ok(None) => {}
            Err(error) => log::debug!("OpenCode chat {id}: {error}"),
        }
    }
    None
}

/// Changes with what [`history`] says of the last message, which is all that changes in a chat.
pub(super) async fn stamp(state_dir: &Path, id: &str) -> Option<(SystemTime, u64)> {
    for server in &services(state_dir).await.running {
        let path = format!("/api/session/{id}/message?order=desc&limit=1");
        let Ok(page) = server.get_json(&path, None).await else {
            continue;
        };
        let page = unwrap_data(page);
        let last = page.get(0)?;
        let created = last.pointer("/time/created").and_then(Value::as_u64)?;
        let mut hasher = DefaultHasher::new();
        last.get("id").and_then(Value::as_str).hash(&mut hasher);
        if let Some(message) = v2::saved_message(id, last) {
            message.to_string().hash(&mut hasher);
        }
        return Some((
            SystemTime::UNIX_EPOCH + Duration::from_millis(created),
            hasher.finish(),
        ));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ToolCall;
    use serde_json::json;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    /// A stand-in for the service: chat `one` runs a command through its subagent `child`, and
    /// `asks` waits for its user.
    #[derive(Default)]
    struct Service {
        active: Vec<&'static str>,
        /// Whether `child` wakes `one` when it ends, as a background subagent does.
        wakes: bool,
        deaf: bool,
        interrupted: Vec<String>,
    }

    impl Service {
        fn answer(&mut self, request: &str) -> Option<Value> {
            let (method, path) = request.split_once(' ')?;
            let path = path.strip_prefix("/api/")?;
            if let Some(id) = path
                .strip_prefix("session/")
                .and_then(|path| path.strip_suffix("/interrupt"))
            {
                assert_eq!(method, "POST");
                self.interrupted.push(id.into());
                if !self.deaf {
                    self.active.retain(|active| *active != id);
                    if id == "child" && std::mem::take(&mut self.wakes) {
                        self.active.push("one");
                    }
                }
                return Some(json!({"interrupted": true}));
            }
            let session = |id: &str, parent: Value| {
                json!({"data": {"id": id, "parentID": parent, "title": "Fix it",
                    "location": {"directory": "/app"}, "time": {"created": 1_798_550_596_971_i64}}})
            };
            Some(match path {
                "info" => json!({"version": "2.7.0", "pid": 7}),
                "session/active" => {
                    let active: serde_json::Map<String, Value> = self
                        .active
                        .iter()
                        .map(|id| (id.to_string(), json!({"type": "running"})))
                        .collect();
                    json!({"data": active})
                }
                "session/one" => session("one", Value::Null),
                "session/asks" => session("asks", Value::Null),
                "session/child" => session("child", json!("one")),
                "session/asks/permission" => json!({"data": [{"id": "per_1"}]}),
                path if path.ends_with("/permission") || path.ends_with("/form") => {
                    json!({"data": []})
                }
                "session/one/message?order=asc&limit=100" => json!({
                    "data": [{"id": "m1", "type": "user", "text": "Hi", "time": {"created": 1}}],
                    "cursor": {"next": "more"},
                }),
                "session/one/message?cursor=more&limit=100" => json!({
                    "data": [running_step(), {"id": "m3", "type": "idle"}], "cursor": {},
                }),
                "session/one/message?order=desc&limit=1" => json!({"data": [running_step()]}),
                _ => return None,
            })
        }
    }

    fn running_step() -> Value {
        json!({"id": "m2", "type": "assistant", "time": {"created": 2}, "content": [
            {"type": "text", "text": "Running it."},
            {"type": "tool", "id": "call", "name": "shell",
             "state": {"status": "running", "input": {"command": "cargo test"}, "metadata": {}}},
            {"type": "text", "text": "Half a sen"},
        ]})
    }

    async fn serve(service: Service) -> (tempfile::TempDir, Arc<Mutex<Service>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let directory = tempfile::tempdir().unwrap();
        register(directory.path(), &url, 7);
        let service = Arc::new(Mutex::new(service));
        let answering = service.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut request = Vec::new();
                while !request.windows(4).any(|end| end == b"\r\n\r\n") {
                    let mut buffer = [0; 1024];
                    match stream.read(&mut buffer).await {
                        Ok(read) if read > 0 => request.extend_from_slice(&buffer[..read]),
                        _ => break,
                    }
                }
                let request = String::from_utf8_lossy(&request).into_owned();
                let line = request.lines().next().unwrap_or_default();
                let line = line.trim_end_matches(" HTTP/1.1");
                // "opencode:secret"
                let (status, body) = if !request.contains("Basic b3BlbmNvZGU6c2VjcmV0") {
                    ("401 Unauthorized", String::new())
                } else {
                    match answering.lock().unwrap().answer(line) {
                        Some(answer) => ("200 OK", answer.to_string()),
                        None => ("404 Not Found", "{}".into()),
                    }
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            }
        });
        (directory, service)
    }

    fn register(directory: &Path, url: &str, pid: u32) {
        let registration = json!({"url": url, "pid": pid, "password": "secret", "version": "2.7.0"});
        std::fs::write(directory.join("service.json"), registration.to_string()).unwrap();
    }

    #[tokio::test]
    async fn chats_that_go_on_are_listed_with_their_subagents_as_one() {
        let (directory, _service) = serve(Service {
            active: vec!["child", "asks"],
            ..Service::default()
        })
        .await;
        let sessions = list(directory.path()).await.unwrap();
        let read: Vec<_> = sessions
            .iter()
            .map(|session| (session.id.as_str(), &session.state))
            .collect();
        assert_eq!(
            read,
            [
                ("asks", &RunningState::Waiting { on: None }),
                ("one", &RunningState::Working),
            ]
        );
        assert_eq!(sessions[1].cwd, Path::new("/app"));
        assert_eq!(sessions[1].started_at, 1_798_550_596);
    }

    #[tokio::test]
    async fn a_service_that_is_gone_has_no_chats() {
        let directory = tempfile::tempdir().unwrap();
        assert!(list(&directory.path().join("missing")).await.unwrap().is_empty());
        let port = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port()
        };
        register(directory.path(), &format!("http://127.0.0.1:{port}"), 7);
        assert!(list(directory.path()).await.unwrap().is_empty());
        end(directory.path(), "one").await.unwrap();
    }

    #[tokio::test]
    async fn another_program_at_its_address_is_not_the_service() {
        let (directory, service) = serve(Service {
            active: vec!["one"],
            ..Service::default()
        })
        .await;
        let file = directory.path().join("service.json");
        let mut registration: Value =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        registration["pid"] = json!(8);
        std::fs::write(&file, registration.to_string()).unwrap();
        assert!(list(directory.path()).await.unwrap().is_empty());
        end(directory.path(), "one").await.unwrap();
        assert!(service.lock().unwrap().interrupted.is_empty());
    }

    #[tokio::test]
    async fn ending_a_chat_stops_its_subagents_and_what_they_wake() {
        let (directory, service) = serve(Service {
            active: vec!["child", "asks"],
            wakes: true,
            ..Service::default()
        })
        .await;
        end(directory.path(), "one").await.unwrap();
        let service = service.lock().unwrap();
        assert_eq!(service.interrupted, ["child", "one"]);
        assert_eq!(service.active, ["asks"], "only the chat asked for is stopped");
    }

    #[tokio::test]
    async fn a_chat_that_may_still_run_is_an_error() {
        let (directory, _service) = serve(Service {
            active: vec!["one"],
            deaf: true,
            ..Service::default()
        })
        .await;
        let error = end_within(Duration::from_secs(1), directory.path(), "one")
            .await
            .unwrap_err();
        assert!(error.to_string().contains("did not stop"), "{error}");

        let file = directory.path().join("service.json");
        let text = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, text.replace("secret", "wrong")).unwrap();
        let error = end(directory.path(), "one").await.unwrap_err();
        assert!(error.to_string().contains("401"), "{error}");
    }

    #[tokio::test]
    async fn a_chat_is_read_to_its_end_without_half_a_sentence() {
        let (directory, _service) = serve(Service::default()).await;
        let events = history(directory.path(), "one").await.unwrap();
        assert_eq!(
            events[0],
            AgentEvent::UserMessage { text: "Hi".into() }
        );
        assert!(events.iter().any(|event| matches!(
            event,
            AgentEvent::TextDelta { text } if text == "Running it."
        )));
        assert!(events.iter().any(|event| matches!(
            event,
            AgentEvent::ToolCall { call: ToolCall::Exec { command }, .. } if command == "cargo test"
        )));
        assert!(!format!("{events:?}").contains("Half"), "{events:?}");
        assert!(!format!("{events:?}").contains("ToolResult"), "{events:?}");
        assert!(stamp(directory.path(), "one").await.is_some());
        assert!(history(directory.path(), "unknown").await.is_none());
        assert!(stamp(directory.path(), "unknown").await.is_none());
    }
}
