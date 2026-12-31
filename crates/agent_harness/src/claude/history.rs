use std::collections::{HashMap, HashSet};
use std::io::{BufRead as _, Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::SystemTime;

use serde_json::Value;

use super::normalize::{decode_tool_use, handed_back, model_reported, plan_text};
use crate::{
    AgentEvent, DoneStatus, ExternalSession, HarnessError, RunningState, proto::tool_output_text,
};

const TITLE_LIMIT: usize = 120;

/// The CLI names each project folder after its path with every other character turned into `-`.
pub(crate) fn project_dir(config_dir: &Path, cwd: &Path) -> PathBuf {
    let encoded: String = cwd
        .to_string_lossy()
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character
            } else {
                '-'
            }
        })
        .collect();
    config_dir.join("projects").join(encoded)
}

fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '-')
}

fn records(path: &Path) -> std::io::Result<Vec<Value>> {
    let file = std::fs::File::open(path)?;
    let mut reader = std::io::BufReader::with_capacity(1 << 16, file);
    let mut records = Vec::new();
    let mut line = Vec::new();
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 {
            return Ok(records);
        }
        if let Ok(record) = serde_json::from_slice::<Value>(&line) {
            records.push(record);
        }
    }
}

fn tag_value<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = text.find(&open)? + open.len();
    let end = text[start..].find(&close)? + start;
    Some(text[start..end].trim())
}

/// What the user typed, or `None` for text the CLI added on its own.
fn typed_text(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(name) = tag_value(trimmed, "command-name") {
        let arguments = tag_value(trimmed, "command-args").unwrap_or_default();
        let command = if arguments.is_empty() {
            name.to_owned()
        } else {
            format!("{name} {arguments}")
        };
        return Some(command);
    }
    if let Some(command) = tag_value(trimmed, "bash-input") {
        return Some(format!("! {command}"));
    }
    if trimmed.starts_with('<') || trimmed.starts_with("[Request interrupted") {
        return None;
    }
    Some(trimmed.to_owned())
}

fn user_text(record: &Value) -> Option<String> {
    if record.get("isMeta").and_then(Value::as_bool) == Some(true)
        || record.get("isCompactSummary").and_then(Value::as_bool) == Some(true)
    {
        return None;
    }
    message_text(record.pointer("/message/content")?)
}

/// What the user said in the `content` of a message.
pub(crate) fn message_text(content: &Value) -> Option<String> {
    if let Some(text) = content.as_str() {
        return typed_text(text);
    }
    let texts: Vec<String> = content
        .as_array()?
        .iter()
        .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|block| block.get("text").and_then(Value::as_str))
        .filter_map(typed_text)
        .collect();
    (!texts.is_empty()).then(|| texts.join("\n\n"))
}

/// Whose conversation a record belongs to.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Speaker {
    Main,
    Subagent,
}

fn is_conversation(record: &Value, speaker: Speaker) -> bool {
    let of_subagent = record.get("isSidechain").and_then(Value::as_bool) == Some(true);
    matches!(
        record.get("type").and_then(Value::as_str),
        Some("user" | "assistant" | "system" | "attachment")
    ) && of_subagent == (speaker == Speaker::Subagent)
}

/// Rewinds leave old branches in the file, so follow the newest message back to the start.
fn active_branch(records: &[Value], speaker: Speaker) -> Vec<&Value> {
    let by_id: HashMap<&str, &Value> = records
        .iter()
        .filter(|record| is_conversation(record, speaker))
        .filter_map(|record| Some((record.get("uuid")?.as_str()?, record)))
        .collect();
    let Some(mut current) = records
        .iter()
        .rev()
        .find(|record| is_conversation(record, speaker) && record.get("uuid").is_some())
    else {
        return Vec::new();
    };
    let mut branch = Vec::new();
    let mut seen = HashSet::new();
    while let Some(id) = current.get("uuid").and_then(Value::as_str) {
        if !seen.insert(id) {
            break;
        }
        branch.push(current);
        let parent = current
            .get("parentUuid")
            .and_then(Value::as_str)
            .or_else(|| current.get("logicalParentUuid").and_then(Value::as_str));
        match parent.and_then(|parent| by_id.get(parent)) {
            Some(parent) => current = parent,
            None => break,
        }
    }
    branch.reverse();
    branch
}

fn tool_result_events(content: &Value) -> Vec<AgentEvent> {
    content
        .as_array()
        .into_iter()
        .flatten()
        .filter(|block| block.get("type").and_then(Value::as_str) == Some("tool_result"))
        .filter_map(|block| {
            Some(AgentEvent::ToolResult {
                id: block.get("tool_use_id")?.as_str()?.to_owned(),
                is_error: block.get("is_error").and_then(Value::as_bool) == Some(true),
                output: block.get("content").and_then(tool_output_text),
                diff: None,
            })
        })
        .collect()
}

fn assistant_events(content: &Value) -> Vec<AgentEvent> {
    let mut events = Vec::new();
    for block in content.as_array().into_iter().flatten() {
        let text_of = |key: &str| {
            block
                .get(key)
                .and_then(Value::as_str)
                .filter(|text| !text.trim().is_empty())
                .map(str::to_owned)
        };
        match block.get("type").and_then(Value::as_str) {
            Some("text") => {
                if let Some(text) = text_of("text") {
                    events.push(AgentEvent::TextDelta { text });
                    events.push(AgentEvent::AssistantMessageCompleted {
                        assistant_message_id: String::new(),
                    });
                }
            }
            Some("thinking") => {
                if let Some(text) = text_of("thinking") {
                    events.push(AgentEvent::ReasoningDelta { text });
                }
            }
            Some("tool_use") => {
                let name = block
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let input = block.get("input").unwrap_or(&Value::Null);
                if let Some(text) = handed_back(name, input) {
                    events.push(AgentEvent::TextDelta { text });
                    events.push(AgentEvent::AssistantMessageCompleted {
                        assistant_message_id: String::new(),
                    });
                } else if let Some(id) = block.get("id").and_then(Value::as_str) {
                    if let Some(text) = plan_text(name, input) {
                        events.push(AgentEvent::TextDelta { text });
                    }
                    events.push(AgentEvent::ToolCall {
                        id: id.to_owned(),
                        call: decode_tool_use(name, input),
                    });
                }
            }
            _ => {}
        }
    }
    events
}

fn written_at(record: &Value) -> Option<&str> {
    record.get("timestamp")?.as_str()
}

fn happened_at(timestamp: &str) -> Option<AgentEvent> {
    let time = chrono::DateTime::parse_from_rfc3339(timestamp).ok()?;
    let at_ms = u64::try_from(time.timestamp_millis()).ok()?;
    Some(AgentEvent::HappenedAt { at_ms })
}

const STANDARD_CONTEXT_WINDOW: u64 = 200_000;
const LARGE_CONTEXT_WINDOW: u64 = 1_000_000;

/// The file does not say how much the conversation may hold. Newer models hold more unless the
/// user chose otherwise, and one that holds more than the standard size has the larger one.
fn context_window(model: &str, tokens: u64) -> u64 {
    let mut parts = model.trim_start_matches("claude-").split('-');
    let family = parts.next().unwrap_or_default();
    let major = parts.next().and_then(|major| major.parse::<u32>().ok());
    let is_large = matches!(family, "fable" | "opus" | "sonnet")
        && major.is_some_and(|major| (5..100).contains(&major));
    if is_large || tokens > STANDARD_CONTEXT_WINDOW {
        LARGE_CONTEXT_WINDOW
    } else {
        STANDARD_CONTEXT_WINDOW
    }
}

/// How many tokens the conversation holds after `record`, what was read from the cache included.
fn context_usage(record: &Value) -> Option<AgentEvent> {
    let usage = record.pointer("/message/usage")?;
    let tokens: u64 = [
        "input_tokens",
        "cache_creation_input_tokens",
        "cache_read_input_tokens",
        "output_tokens",
    ]
    .iter()
    .filter_map(|key| usage.get(key).and_then(Value::as_u64))
    .sum();
    let model = record.pointer("/message/model").and_then(Value::as_str);
    // Messages the CLI makes up itself, such as for an error, count none.
    (tokens > 0).then(|| AgentEvent::ContextUsage {
        tokens: Some(tokens),
        window: model.map(|model| context_window(model, tokens)),
    })
}

/// Only ever grows at its end while the chat goes on, which tells what is new in it.
fn history_events(records: &[Value], speaker: Speaker) -> Vec<AgentEvent> {
    let mut events = Vec::new();
    let mut known_model = None;
    for record in active_branch(records, speaker) {
        let content = record.pointer("/message/content").unwrap_or(&Value::Null);
        let mut said = match record.get("type").and_then(Value::as_str) {
            Some("user") => {
                let mut said = tool_result_events(content);
                said.extend(user_text(record).map(|text| AgentEvent::UserMessage { text }));
                said
            }
            Some("assistant") => assistant_events(content),
            _ => continue,
        };
        said.extend(context_usage(record));
        let model = record
            .pointer("/message/model")
            .and_then(Value::as_str)
            .filter(|_| speaker == Speaker::Subagent)
            .and_then(model_reported);
        if model.is_some() && model != known_model {
            said.extend(model.clone());
            known_model = model;
        }
        if !said.is_empty() {
            events.extend(written_at(record).and_then(happened_at));
            events.append(&mut said);
        }
    }
    events
}

/// A subagent has a file of its own in a folder named after the chat, and another beside it that
/// says which tool call started it.
struct SavedSubagent {
    agent_id: String,
    spawn: String,
    finished: bool,
    records: Vec<Value>,
}

fn subagents_dir(session_file: &Path) -> PathBuf {
    session_file.with_extension("").join("subagents")
}

fn read_subagents(session_file: &Path) -> Vec<SavedSubagent> {
    let Ok(entries) = std::fs::read_dir(subagents_dir(session_file)) else {
        return Vec::new();
    };
    let mut subagents: Vec<SavedSubagent> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let name = path.file_name()?.to_str()?.strip_suffix(".meta.json")?;
            let about: Value = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
            Some(SavedSubagent {
                agent_id: name.strip_prefix("agent-")?.to_owned(),
                spawn: about.get("toolUseId")?.as_str()?.to_owned(),
                finished: about.get("finished").and_then(Value::as_bool) == Some(true),
                records: records(&path.with_file_name(format!("{name}.jsonl"))).ok()?,
            })
        })
        .collect();
    subagents.sort_by(|left, right| left.agent_id.cmp(&right.agent_id));
    subagents
}

/// How and when work ended, by the id of its tool call or of the subagent that did it.
#[derive(Default)]
struct Endings(HashMap<String, (String, DoneStatus)>);

impl Endings {
    fn add(&mut self, id: &str, at: &str, status: DoneStatus) {
        let is_newer = self
            .0
            .get(id)
            .is_none_or(|(known_at, _)| known_at.as_str() <= at);
        if is_newer {
            self.0.insert(id.to_owned(), (at.to_owned(), status));
        }
    }

    fn read(&mut self, records: &[Value]) {
        for record in records {
            let Some(at) = written_at(record) else {
                continue;
            };
            let content = record
                .pointer("/message/content")
                .or_else(|| record.get("content"))
                .unwrap_or(&Value::Null);
            // The result of a subagent sent to the background only says that it started.
            let started = record
                .pointer("/toolUseResult/isAsync")
                .and_then(Value::as_bool)
                == Some(true);
            for block in content.as_array().into_iter().flatten() {
                if let Some(id) = block.get("tool_use_id").and_then(Value::as_str)
                    && !started
                {
                    let failed = block.get("is_error").and_then(Value::as_bool) == Some(true);
                    let status = if failed {
                        DoneStatus::Errored
                    } else {
                        DoneStatus::Completed
                    };
                    self.add(id, at, status);
                }
                if let Some(text) = block.get("text").and_then(Value::as_str) {
                    self.read_notifications(text, at);
                }
            }
            if let Some(text) = content.as_str() {
                self.read_notifications(text, at);
            }
        }
    }

    fn read_notifications(&mut self, text: &str, at: &str) {
        for notification in text.split("<task-notification>").skip(1) {
            let status = match tag_value(notification, "status") {
                Some("completed") => DoneStatus::Completed,
                Some("failed") => DoneStatus::Errored,
                Some("killed" | "stopped") => DoneStatus::Interrupted,
                _ => continue,
            };
            if let Some(id) = tag_value(notification, "task-id") {
                self.add(id, at, status);
            }
        }
    }

    /// The end of `subagent`, unless it was sent on with more work since.
    fn of(&self, subagent: &SavedSubagent) -> Option<(String, DoneStatus)> {
        let last = subagent
            .records
            .iter()
            .filter(|record| is_conversation(record, Speaker::Subagent))
            .filter_map(written_at)
            .max()?;
        let known = [&subagent.agent_id, &subagent.spawn]
            .into_iter()
            .filter_map(|id| self.0.get(id))
            .max_by(|(left, _), (right, _)| left.cmp(right));
        match known {
            Some((at, status)) if at.as_str() >= last => Some((at.clone(), *status)),
            _ if subagent.finished => Some((last.to_owned(), DoneStatus::Completed)),
            _ => None,
        }
    }
}

fn subagent_events(records: &[Value], subagents: &[SavedSubagent]) -> Vec<AgentEvent> {
    if subagents.is_empty() {
        return Vec::new();
    }
    let mut endings = Endings::default();
    endings.read(records);
    for subagent in subagents {
        endings.read(&subagent.records);
    }
    let mut all = Vec::new();
    for subagent in subagents {
        let mut events = history_events(&subagent.records, Speaker::Subagent);
        if let Some((at, status)) = endings.of(subagent) {
            events.extend(happened_at(&at));
            events.push(AgentEvent::Done {
                status,
                result: None,
                error: None,
                session_id: None,
            });
        }
        all.extend(events.into_iter().map(|event| AgentEvent::Subagent {
            parent_tool_use_id: subagent.spawn.clone(),
            event: Box::new(event),
        }));
    }
    all
}

/// When the chat saved in `session_file` or one of its subagents last changed, and how long they
/// are together.
pub(crate) fn stamp(session_file: &Path) -> Option<(SystemTime, u64)> {
    let metadata = std::fs::metadata(session_file).ok()?;
    let mut stamp = (metadata.modified().ok()?, metadata.len());
    let subagents = std::fs::read_dir(subagents_dir(session_file))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.metadata().ok())
        .filter(|metadata| metadata.is_file());
    for metadata in subagents {
        stamp.0 = stamp.0.max(metadata.modified().ok()?);
        stamp.1 += metadata.len();
    }
    Some(stamp)
}

/// How much of a chat file is read for what it says at its start or its end.
const EDGE_BYTES: u64 = 1 << 18;

/// The chat that a process in chat `session_id` of `cwd` is in now, if it was cleared since
/// `since`: that begins a new chat, which says what it came from.
pub(crate) fn cleared_into(
    config_dir: &Path,
    cwd: &Path,
    session_id: &str,
    since: SystemTime,
) -> String {
    let mut came_from: Vec<(SystemTime, String, Vec<String>)> =
        std::fs::read_dir(project_dir(config_dir, cwd))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let path = entry.path();
                let modified = entry.metadata().ok()?.modified().ok()?;
                if modified < since || path.extension()? != "jsonl" {
                    return None;
                }
                let id = path.file_stem()?.to_str()?.to_owned();
                Some((modified, id, cleared_from(&path)))
            })
            .collect();
    came_from.sort_by_key(|(modified, ..)| std::cmp::Reverse(*modified));
    let mut current = session_id.to_owned();
    let mut seen = HashSet::from([current.clone()]);
    while let Some((_, next, _)) = came_from
        .iter()
        .find(|(_, _, sources)| sources.contains(&current))
    {
        if !seen.insert(next.clone()) {
            break;
        }
        current = next.clone();
    }
    current
}

fn cleared_from(path: &Path) -> Vec<String> {
    let Ok(file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    std::io::BufReader::new(file.take(EDGE_BYTES))
        .split(b'\n')
        .map_while(Result::ok)
        .filter_map(|line| serde_json::from_slice::<Value>(&line).ok())
        .take_while(|record| !is_conversation(record, Speaker::Main))
        .find(|record| record.get("type").and_then(Value::as_str) == Some("derived-from"))
        .and_then(|record| {
            let sources = record.get("sessions")?.as_array()?;
            Some(
                sources
                    .iter()
                    .filter(|source| source.get("via").and_then(Value::as_str) == Some("clear"))
                    .filter_map(|source| source.get("id")?.as_str().map(str::to_owned))
                    .collect(),
            )
        })
        .unwrap_or_default()
}

/// What the chat saved in `path` was doing when it was last written, or `None` when that was before
/// `since`. In doubt it is at work, as ending it would then cut something off.
pub(crate) fn state_since(path: &Path, since: SystemTime) -> Option<RunningState> {
    let mut file = std::fs::File::open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if metadata.modified().ok()? <= since {
        return None;
    }
    file.seek(SeekFrom::Start(metadata.len().saturating_sub(EDGE_BYTES)))
        .ok()?;
    let mut tail = Vec::new();
    file.read_to_end(&mut tail).ok()?;
    let is_idle = tail
        .rsplit(|byte| *byte == b'\n')
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
        .filter(|record| is_conversation(record, Speaker::Main))
        .find_map(|record| ended_turn(&record));
    Some(if is_idle == Some(true) {
        RunningState::Idle
    } else {
        RunningState::Working
    })
}

/// Whether nothing goes on after `record`; `None` when it does not tell.
fn ended_turn(record: &Value) -> Option<bool> {
    let field = |pointer: &str| record.pointer(pointer).and_then(Value::as_str);
    match field("/type")? {
        "system" => {
            matches!(field("/subtype")?, "turn_duration" | "local_command").then_some(true)
        }
        "assistant" => Some(field("/message/stop_reason") == Some("end_turn")),
        "user" if record.get("isMeta").and_then(Value::as_bool) != Some(true) => {
            let content = record.pointer("/message/content")?;
            let texts = content.as_str().into_iter().chain(
                content
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|block| block.get("text")?.as_str()),
            );
            Some(
                texts
                    .into_iter()
                    .any(|text| text.starts_with("[Request interrupted")),
            )
        }
        _ => None,
    }
}

fn clip_title(text: &str) -> String {
    let line = text
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or_default()
        .trim();
    if line.chars().count() > TITLE_LIMIT {
        format!("{}…", line.chars().take(TITLE_LIMIT).collect::<String>())
    } else {
        line.to_owned()
    }
}

/// Only parses the lines that can hold a title, since chat files can be many megabytes.
fn title_records(path: &Path) -> std::io::Result<Vec<Value>> {
    let file = std::fs::File::open(path)?;
    let mut reader = std::io::BufReader::with_capacity(1 << 16, file);
    let mut records = Vec::new();
    let mut found_message = false;
    let mut line = Vec::new();
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 {
            return Ok(records);
        }
        let Ok(text) = std::str::from_utf8(&line) else {
            continue;
        };
        let is_title = ["\"custom-title\"", "\"ai-title\"", "\"summary\""]
            .iter()
            .any(|kind| text.contains(&format!("\"type\":{kind}")));
        let is_message = !found_message && text.contains("\"type\":\"user\"");
        if !is_title && !is_message {
            continue;
        }
        if let Ok(record) = serde_json::from_str::<Value>(text) {
            if is_message && user_text(&record).is_some() {
                found_message = true;
            }
            records.push(record);
        }
    }
}

/// The user's own name wins over the CLI's generated one, which wins over the first message.
fn session_title(records: &[Value]) -> Option<String> {
    let last_string = |kind: &str, key: &str| {
        records
            .iter()
            .rev()
            .filter(|record| record.get("type").and_then(Value::as_str) == Some(kind))
            .find_map(|record| record.get(key).and_then(Value::as_str))
            .filter(|title| !title.trim().is_empty())
            .map(clip_title)
    };
    let first_message = || {
        records
            .iter()
            .filter(|record| {
                record.get("type").and_then(Value::as_str) == Some("user")
                    && record.get("isSidechain").and_then(Value::as_bool) != Some(true)
            })
            .find_map(user_text)
            .map(|text| clip_title(&text))
    };
    let has_message = first_message();
    has_message.as_ref()?;
    last_string("custom-title", "customTitle")
        .or_else(|| last_string("ai-title", "aiTitle"))
        .or_else(|| last_string("summary", "summary"))
        .or(has_message)
}

fn modified_at(path: &Path) -> i64 {
    std::fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |duration| duration.as_secs() as i64)
}

#[derive(Default)]
pub(crate) struct TitleCache(Mutex<HashMap<PathBuf, (SystemTime, u64, Option<String>)>>);

impl TitleCache {
    pub(crate) fn title(&self, path: &Path) -> Option<String> {
        let metadata = std::fs::metadata(path).ok()?;
        let stamp = (metadata.modified().ok()?, metadata.len());
        let mut cache = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((modified, length, title)) = cache.get(path)
            && (*modified, *length) == stamp
        {
            return title.clone();
        }
        let title = title_records(path)
            .ok()
            .and_then(|records| session_title(&records));
        cache.insert(path.to_owned(), (stamp.0, stamp.1, title.clone()));
        title
    }
}

pub(crate) fn list_sessions(
    config_dir: &Path,
    cwd: &Path,
    titles: &TitleCache,
) -> Vec<ExternalSession> {
    let Ok(entries) = std::fs::read_dir(project_dir(config_dir, cwd)) else {
        return Vec::new();
    };
    let mut sessions: Vec<ExternalSession> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path
                .extension()
                .is_none_or(|extension| extension != "jsonl")
            {
                return None;
            }
            let id = path.file_stem()?.to_str()?.to_owned();
            if !valid_session_id(&id) {
                return None;
            }
            Some(ExternalSession {
                title: titles.title(&path)?,
                updated_at: modified_at(&path),
                id,
            })
        })
        .collect();
    sessions.sort_by_key(|session| std::cmp::Reverse(session.updated_at));
    sessions
}

pub(crate) enum ResumePoint {
    At(String),
    /// The prompt opened the chat, so nothing is kept.
    Empty,
    NotFound,
}

pub(crate) fn resume_point(config_dir: &Path, session_id: &str, prompt: &str) -> ResumePoint {
    if !valid_session_id(session_id) {
        return ResumePoint::NotFound;
    }
    // Scan every project dir instead of re-deriving the CLI's cwd encoding.
    let Some(records) = std::fs::read_dir(config_dir.join("projects"))
        .into_iter()
        .flatten()
        .flatten()
        .find_map(|project| records(&project.path().join(format!("{session_id}.jsonl"))).ok())
    else {
        return ResumePoint::NotFound;
    };
    let by_id: HashMap<&str, &Value> = records
        .iter()
        .filter(|record| is_conversation(record, Speaker::Main))
        .filter_map(|record| Some((record.get("uuid")?.as_str()?, record)))
        .collect();
    let parent_of = |record: &Value| {
        record
            .get("parentUuid")
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    let Some(mut parent) = by_id.get(prompt).map(|record| parent_of(record)) else {
        return ResumePoint::NotFound;
    };
    for _ in 0..by_id.len() {
        let Some(id) = parent else {
            return ResumePoint::Empty;
        };
        let Some(record) = by_id.get(id.as_str()) else {
            return ResumePoint::NotFound;
        };
        // The CLI can only resume at a message it loads back.
        if matches!(
            record.get("type").and_then(Value::as_str),
            Some("user" | "assistant")
        ) {
            return ResumePoint::At(id);
        }
        parent = parent_of(record);
    }
    ResumePoint::NotFound
}

/// Where the CLI saves chat `session_id` of `cwd`.
pub(crate) fn session_file(config_dir: &Path, cwd: &Path, session_id: &str) -> Option<PathBuf> {
    valid_session_id(session_id)
        .then(|| project_dir(config_dir, cwd).join(format!("{session_id}.jsonl")))
}

pub(crate) fn read_history(
    config_dir: &Path,
    cwd: &Path,
    session_id: &str,
) -> Result<Vec<AgentEvent>, HarnessError> {
    let path = session_file(config_dir, cwd, session_id).ok_or_else(|| {
        HarnessError::Protocol(format!("not a Claude Code chat id: {session_id}"))
    })?;
    let records = records(&path)?;
    let mut events = history_events(&records, Speaker::Main);
    events.extend(subagent_events(&records, &read_subagents(&path)));
    Ok(events)
}

/// Deletes the chat `session_id` the CLI saved: its file, and the folder of the same name with
/// what its subagents and long outputs left. Every project folder is looked in, as the CLI
/// resolves links in the folder it names them after.
pub(crate) fn delete_session(config_dir: &Path, session_id: &str) -> Result<(), HarnessError> {
    if !valid_session_id(session_id) {
        return Err(HarnessError::Protocol(format!(
            "not a Claude Code chat id: {session_id}"
        )));
    }
    let ignore_missing = |result: std::io::Result<()>| match result {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => result,
    };
    let projects = match std::fs::read_dir(config_dir.join("projects")) {
        Ok(projects) => projects,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    for project in projects {
        let project = project?.path();
        let file = project.join(format!("{session_id}.jsonl"));
        if file.is_file() {
            ignore_missing(std::fs::remove_file(&file))?;
            ignore_missing(std::fs::remove_dir_all(project.join(session_id)))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn deleting_a_chat_removes_its_file_and_folder_only() {
        let config = tempfile::tempdir().unwrap();
        let project = config.path().join("projects/-tmp-app");
        std::fs::create_dir_all(project.join("one/subagents")).unwrap();
        std::fs::create_dir_all(project.join("two")).unwrap();
        for name in ["one.jsonl", "one/subagents/a.jsonl", "two.jsonl", "two/b", "one-more.jsonl"] {
            std::fs::write(project.join(name), "{}").unwrap();
        }
        delete_session(config.path(), "one").unwrap();
        assert!(!project.join("one.jsonl").exists() && !project.join("one").exists());
        for kept in ["two.jsonl", "two/b", "one-more.jsonl"] {
            assert!(project.join(kept).exists(), "{kept}");
        }
        delete_session(config.path(), "one").expect("already gone");
        for id in ["", "../two", "*", "."] {
            assert!(delete_session(config.path(), id).is_err(), "{id}");
        }
        assert!(project.join("two.jsonl").exists());
    }

    fn write_session(config: &Path, cwd: &Path, id: &str, records: &[Value]) {
        let dir = project_dir(config, cwd);
        std::fs::create_dir_all(&dir).expect("project folder");
        let body: String = records.iter().map(|record| format!("{record}\n")).collect();
        std::fs::write(dir.join(format!("{id}.jsonl")), body).expect("session file");
    }

    fn user(uuid: &str, parent: Option<&str>, content: Value) -> Value {
        json!({"type": "user", "uuid": uuid, "parentUuid": parent, "message": {"role": "user", "content": content}})
    }

    fn assistant(uuid: &str, parent: &str, content: Value) -> Value {
        json!({"type": "assistant", "uuid": uuid, "parentUuid": parent, "message": {"role": "assistant", "content": content}})
    }

    #[test]
    fn a_cleared_chat_is_followed_to_the_last_one() {
        let config = tempfile::tempdir().unwrap();
        let cwd = Path::new("/app");
        let from = |id: &str, via: &str| json!({"type": "derived-from", "sessions": [{"id": id, "via": via}]});
        write_session(config.path(), cwd, "one", &[user("a", None, json!("Hi"))]);
        write_session(config.path(), cwd, "two", &[json!({"type": "mode"}), from("one", "clear")]);
        write_session(config.path(), cwd, "three", &[from("two", "clear")]);
        write_session(config.path(), cwd, "fork", &[from("three", "fork")]);
        let into = |id, since| cleared_into(config.path(), cwd, id, since);
        assert_eq!(into("one", SystemTime::UNIX_EPOCH), "three");
        assert_eq!(into("other", SystemTime::UNIX_EPOCH), "other");
        let later = SystemTime::now() + std::time::Duration::from_secs(60);
        assert_eq!(into("one", later), "one");
    }

    #[test]
    fn the_end_of_a_chat_tells_whether_it_is_at_work() {
        let config = tempfile::tempdir().unwrap();
        let cwd = Path::new("/app");
        let path = session_file(config.path(), cwd, "one").unwrap();
        let state = |records: &[Value]| {
            write_session(config.path(), cwd, "one", records);
            state_since(&path, SystemTime::UNIX_EPOCH).unwrap()
        };
        let asked = user("a", None, json!("Hi"));
        let ended = json!({"type": "system", "subtype": "turn_duration"});
        let summary = json!({"type": "system", "subtype": "away_summary"});
        let interrupted =
            json!([{"type": "text", "text": "[Request interrupted by user for tool use]"}]);
        assert_eq!(state(std::slice::from_ref(&asked)), RunningState::Working);
        assert_eq!(
            state(&[asked.clone(), assistant("b", "a", json!([]))]),
            RunningState::Working
        );
        assert_eq!(
            state(&[asked.clone(), ended, summary, json!({"type": "mode"})]),
            RunningState::Idle
        );
        assert_eq!(
            state(&[asked, user("c", Some("a"), interrupted)]),
            RunningState::Idle
        );
        let later = SystemTime::now() + std::time::Duration::from_secs(60);
        assert_eq!(state_since(&path, later), None);
    }

    #[test]
    fn project_folders_use_the_cli_naming() {
        assert_eq!(
            project_dir(Path::new("/c"), Path::new("/Volumes/Main/dev/lab/crab")),
            Path::new("/c/projects/-Volumes-Main-dev-lab-crab")
        );
        assert_eq!(
            project_dir(Path::new("/c"), Path::new("/a/my.app_v2")),
            Path::new("/c/projects/-a-my-app-v2")
        );
    }

    #[test]
    fn history_follows_the_newest_branch_across_compaction() {
        let records = vec![
            user("u1", None, json!("Fix the login bug")),
            assistant(
                "a1",
                "u1",
                json!([{"type": "thinking", "thinking": "Look at auth"}, {"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "ls"}}]),
            ),
            user(
                "r1",
                Some("a1"),
                json!([{"type": "tool_result", "tool_use_id": "t1", "content": "src"}]),
            ),
            assistant(
                "old",
                "r1",
                json!([{"type": "text", "text": "Abandoned branch"}]),
            ),
            json!({"type": "system", "subtype": "compact_boundary", "uuid": "c1", "parentUuid": null, "logicalParentUuid": "r1"}),
            user("s1", Some("c1"), json!("Summary of the earlier chat"))
                .as_object()
                .map(|object| {
                    let mut object = object.clone();
                    object.insert("isCompactSummary".into(), json!(true));
                    Value::Object(object)
                })
                .expect("object"),
            assistant("a2", "s1", json!([{"type": "text", "text": "Fixed it."}])),
            user(
                "u2",
                Some("a2"),
                json!("<command-name>/model</command-name>\n<command-args>sonnet</command-args>"),
            ),
            user(
                "meta",
                Some("u2"),
                json!("<local-command-stdout>Set model</local-command-stdout>"),
            ),
            json!({"type": "user", "uuid": "side", "parentUuid": "meta", "isSidechain": true, "message": {"content": "subagent prompt"}}),
        ];
        let events = history_events(&records, Speaker::Main);
        let summary: Vec<String> = events
            .iter()
            .map(|event| match event {
                AgentEvent::UserMessage { text } => format!("user:{text}"),
                AgentEvent::TextDelta { text } => format!("text:{text}"),
                AgentEvent::ReasoningDelta { text } => format!("thinking:{text}"),
                AgentEvent::ToolCall { id, .. } => format!("call:{id}"),
                AgentEvent::ToolResult { id, .. } => format!("result:{id}"),
                AgentEvent::AssistantMessageCompleted { .. } => "end".into(),
                other => format!("{other:?}"),
            })
            .collect();
        assert_eq!(
            summary,
            [
                "user:Fix the login bug",
                "thinking:Look at auth",
                "call:t1",
                "result:t1",
                "text:Fixed it.",
                "end",
                "user:/model sonnet",
            ]
        );
    }

    #[test]
    fn a_saved_chat_says_how_full_its_context_is() {
        let mut reply = assistant("a1", "u1", json!([{"type": "text", "text": "Hi"}]));
        reply["message"]["model"] = json!("claude-opus-5-6");
        reply["message"]["usage"] = json!({"input_tokens": 1_000, "cache_read_input_tokens": 9_000, "output_tokens": 500});
        let events = history_events(&[user("u1", None, json!("Hi")), reply], Speaker::Main);
        assert_eq!(
            events.last(),
            Some(&AgentEvent::ContextUsage {
                tokens: Some(10_500),
                window: Some(LARGE_CONTEXT_WINDOW),
            })
        );
        assert_eq!(context_window("claude-haiku-5-5", 10), STANDARD_CONTEXT_WINDOW);
        assert_eq!(context_window("claude-opus-4-8", 10), STANDARD_CONTEXT_WINDOW);
        assert_eq!(context_window("claude-3-5-sonnet-20241022", 10), STANDARD_CONTEXT_WINDOW);
        assert_eq!(context_window("claude-opus-4-8", 250_000), LARGE_CONTEXT_WINDOW);
    }

    #[test]
    fn what_a_subagent_handed_back_is_text() {
        let content = json!([{"type": "tool_use", "id": "t1", "name": "SubagentHandback",
            "input": {"message": "4 entries"}}]);
        let events = assistant_events(&content);
        assert_eq!(
            events.first(),
            Some(&AgentEvent::TextDelta {
                text: "4 entries".into()
            })
        );
        assert_eq!(events.len(), 2);
    }

    #[test]
    fn a_chat_is_read_with_its_subagents() {
        let config = tempfile::tempdir().expect("config folder");
        let cwd = Path::new("/work/app");
        let id = "66666666-ffff";
        let at = |mut record: Value, second: u32| {
            record["timestamp"] = json!(format!("2026-12-29T01:23:{second:02}.000Z"));
            record
        };
        let aside = |mut record: Value, second: u32| {
            record["isSidechain"] = json!(true);
            at(record, second)
        };
        let spawn = |id: &str| json!([{"type": "tool_use", "id": id, "name": "Agent", "input": {"description": "Scan"}}]);
        let launched = |uuid: &str, parent: &str, tool: &str| {
            let mut record = user(
                uuid,
                Some(parent),
                json!([{"type": "tool_result", "tool_use_id": tool, "content": "launched"}]),
            );
            record["toolUseResult"] = json!({"isAsync": true, "status": "async_launched"});
            record
        };
        let notice = "<task-notification>\n<task-id>done</task-id>\n<status>killed</status>\n</task-notification>";
        write_session(
            config.path(),
            cwd,
            id,
            &[
                at(user("u1", None, json!("Scan the gaps")), 1),
                at(assistant("a1", "u1", spawn("spawn-done")), 2),
                at(launched("r1", "a1", "spawn-done"), 3),
                at(assistant("a2", "r1", spawn("spawn-live")), 4),
                at(launched("r2", "a2", "spawn-live"), 5),
                at(json!({"type": "queue-operation", "content": notice}), 20),
            ],
        );
        let session = session_file(config.path(), cwd, id).unwrap();
        let dir = subagents_dir(&session);
        std::fs::create_dir_all(&dir).unwrap();
        let before = stamp(&session).unwrap();
        for name in ["done", "live"] {
            let mut reply = assistant("s2", "s1", json!([{"type": "text", "text": name}]));
            reply["message"]["usage"] = json!({"input_tokens": 2, "cache_read_input_tokens": 40});
            reply["message"]["model"] = json!("claude-haiku-5-5");
            let records = [
                aside(user("s1", None, json!("Look")), 6),
                aside(reply, 7),
            ];
            let body: String = records.iter().map(|record| format!("{record}\n")).collect();
            std::fs::write(dir.join(format!("agent-{name}.jsonl")), body).unwrap();
            let about = json!({"toolUseId": format!("spawn-{name}")});
            std::fs::write(dir.join(format!("agent-{name}.meta.json")), about.to_string()).unwrap();
        }
        assert_ne!(stamp(&session).unwrap(), before);

        let of = |spawn: &str| -> Vec<AgentEvent> {
            read_history(config.path(), cwd, id)
                .unwrap()
                .into_iter()
                .filter_map(|event| match event {
                    AgentEvent::Subagent {
                        parent_tool_use_id,
                        event,
                    } if parent_tool_use_id == spawn => Some(*event),
                    _ => None,
                })
                .collect()
        };
        let live = of("spawn-live");
        assert_eq!(live[0], AgentEvent::HappenedAt { at_ms: 1_798_507_386_000 });
        assert_eq!(live[1], AgentEvent::UserMessage { text: "Look".into() });
        assert!(live.contains(&AgentEvent::TextDelta { text: "live".into() }));
        assert!(live.contains(&AgentEvent::ContextUsage {
            tokens: Some(42),
            window: Some(STANDARD_CONTEXT_WINDOW)
        }));
        assert!(live.contains(&AgentEvent::ModelReported {
            model: "claude-haiku-5-5".into()
        }));
        let ending = |events: &[AgentEvent]| {
            events.iter().find_map(|event| match event {
                AgentEvent::Done { status, .. } => Some(*status),
                _ => None,
            })
        };
        assert_eq!(ending(&live), None, "it was only launched");
        assert_eq!(ending(&of("spawn-done")), Some(DoneStatus::Interrupted));

        let about = json!({"toolUseId": "spawn-live", "finished": true});
        std::fs::write(dir.join("agent-live.meta.json"), about.to_string()).unwrap();
        let finished = of("spawn-live");
        assert!(finished.starts_with(&live), "what was read stays as it was");
        assert_eq!(ending(&finished), Some(DoneStatus::Completed));
    }

    #[test]
    fn sessions_are_listed_newest_first_with_the_best_title() {
        let config = tempfile::tempdir().expect("config folder");
        let cwd = Path::new("/work/app");
        write_session(
            config.path(),
            cwd,
            "11111111-aaaa",
            &[
                user("u1", None, json!("First question\nwith detail")),
                json!({"type": "ai-title", "aiTitle": "Old title"}),
                json!({"type": "ai-title", "aiTitle": "Generated title"}),
            ],
        );
        write_session(
            config.path(),
            cwd,
            "22222222-bbbb",
            &[
                user("u1", None, json!("Rename me")),
                json!({"type": "ai-title", "aiTitle": "Generated title"}),
                json!({"type": "custom-title", "customTitle": "My name"}),
            ],
        );
        write_session(
            config.path(),
            cwd,
            "33333333-cccc",
            &[user("u1", None, json!("Just the first line\nand more"))],
        );
        write_session(
            config.path(),
            cwd,
            "44444444-dddd",
            &[user(
                "u1",
                None,
                json!("<local-command-stdout>only</local-command-stdout>"),
            )],
        );
        write_session(
            config.path(),
            Path::new("/work/other"),
            "55555555-eeee",
            &[user("u1", None, json!("Other project"))],
        );

        let mut sessions = list_sessions(config.path(), cwd, &TitleCache::default());
        sessions.sort_by(|left, right| left.id.cmp(&right.id));
        let titles: Vec<(&str, &str)> = sessions
            .iter()
            .map(|session| (session.id.as_str(), session.title.as_str()))
            .collect();
        assert_eq!(
            titles,
            [
                ("11111111-aaaa", "Generated title"),
                ("22222222-bbbb", "My name"),
                ("33333333-cccc", "Just the first line"),
            ]
        );
        assert!(read_history(config.path(), cwd, "../escape").is_err());
        assert_eq!(
            read_history(config.path(), cwd, "33333333-cccc")
                .expect("history")
                .len(),
            1
        );
    }
}
