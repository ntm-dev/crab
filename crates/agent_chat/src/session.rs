use agent_harness::{
    AgentEvent, CancellationToken, ClaudeHarness, CloudSession, CodexHarness, ContextBreakdown,
    DoneStatus,
    ExternalSession,
    Harness, HarnessId, Interruption, Model, OpencodeHarness, PermissionMode, ReasoningLevel,
    RemoteControl, RemoteControlState, RunControls, RunRequest, RunningSession, RunningState, SkillRef, SlashCommand, SteerMessage,
    TOOL_OUTPUT_MAX_CHARS, ToolCall, UserInputAnswer, UserInputQuestion, usage::PlanUsage,
};
use anyhow::{Context as _, Result};
use collections::{HashMap, HashSet};
use futures::{
    FutureExt as _, StreamExt as _,
    future::{BoxFuture, Shared},
};
use gpui::{
    App, AppContext as _, Context, Entity, EntityId, EventEmitter, Global, SharedString, Task,
    TaskExt as _, WeakEntity,
};
use i18n::{n, t};
use language::LanguageRegistry;
use markdown::Markdown;
use orchestrator::Spent;
use serde::{Deserialize, Serialize};
use settings::Settings as _;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    sync::Arc,
    time::{Duration, Instant},
};
use util::ResultExt as _;

use crate::{AgentChatSettings, AgentKind, turn_history};

/// Where the runs of workflows are saved, inside the directory of the saved chats.
pub(crate) const WORKFLOW_RUNS_DIRECTORY: &str = "workflow_runs";
/// Long enough for a wide sidebar: whoever shows a title cuts it to the room there is.
const TITLE_CHARS: usize = 120;
/// How much of the first message earlier versions kept as the title.
const EARLIER_TITLE_CHARS: usize = 20;
const SAVE_DEBOUNCE: Duration = Duration::from_millis(500);
const SAVE_AT_LATEST: Duration = Duration::from_secs(10);
const USAGE_REFRESH_INTERVAL: Duration = Duration::from_secs(5 * 60);
const USAGE_FORCED_MIN_INTERVAL: Duration = Duration::from_secs(30);
const CATALOG_REFRESH_INTERVAL: Duration = Duration::from_secs(60);
const NEW_CHAT_TITLE: &str = n!("New chat");
const FORKED_NOTICE: &str = n!("Forked from \"{title}\"");
const SIDE_CHAT_NOTICE: &str = n!("Side chat of \"{title}\"");
const CONTINUED_NOTICE: &str = n!("Continued from a saved {source} chat");
const TAKEN_OVER_NOTICE: &str =
    n!("This chat ran outside Crab until here. That session was ended, and it goes on in Crab.");
const TERMINAL_NOTICE: &str = n!("This chat went on in a terminal until here.");
const KEEPS_LIMITS_NOTICE: &str =
    n!("{agent} keeps its current limits until this turn ends, then uses the new permission mode.");

pub(crate) fn display_title(title: &str) -> SharedString {
    if title.is_empty() {
        i18n::translate(NEW_CHAT_TITLE)
    } else if title == agent_harness::opencode::UNTITLED_CHAT {
        i18n::translate(agent_harness::opencode::UNTITLED_CHAT)
    } else {
        SharedString::from(title.to_owned())
    }
}

pub(crate) fn translated_notice(text: &SharedString) -> SharedString {
    if let Some(translation) = i18n::lookup(text) {
        return translation;
    }
    for template in [FORKED_NOTICE, SIDE_CHAT_NOTICE] {
        for default_title in [NEW_CHAT_TITLE, agent_harness::opencode::UNTITLED_CHAT] {
            let filled = i18n::format(
                SharedString::new_static(template),
                &[("title", &default_title)],
            );
            if filled == *text {
                return i18n::format(
                    i18n::translate(template),
                    &[("title", &i18n::translate(default_title))],
                );
            }
        }
    }
    i18n::translate_filled(
        text,
        &[
            FORKED_NOTICE,
            SIDE_CHAT_NOTICE,
            CONTINUED_NOTICE,
            KEEPS_LIMITS_NOTICE,
        ],
    )
    .unwrap_or_else(|| text.clone())
}

fn metadata_path(directory: &Path, id: &str) -> PathBuf {
    directory.join(format!("{id}.meta.json"))
}

fn entries_path(directory: &Path, id: &str) -> PathBuf {
    directory.join(format!("{id}.entries.json"))
}

fn now() -> i64 {
    time::OffsetDateTime::now_utc().unix_timestamp()
}

static FILE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn write_atomically(path: &Path, contents: &[u8]) -> Result<()> {
    let _guard = FILE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let directory = path
        .parent()
        .context("session file has no parent directory")?;
    std::fs::create_dir_all(directory)?;
    let temporary = path.with_extension("tmp");
    std::fs::write(&temporary, contents)?;
    std::fs::rename(&temporary, path)?;
    Ok(())
}

pub(crate) fn diff_for_call(call: &ToolCall) -> Option<agent_harness::ToolDiff> {
    match call {
        ToolCall::EditFile {
            path,
            old_string,
            new_string: Some(new_string),
        } => Some(agent_harness::ToolDiff {
            path: path.clone(),
            old_text: Some(old_string.clone().unwrap_or_default()),
            new_text: new_string.clone(),
        }),
        ToolCall::WriteFile {
            path,
            content: Some(content),
        } => Some(agent_harness::ToolDiff {
            path: path.clone(),
            old_text: None,
            new_text: content.clone(),
        }),
        _ => None,
    }
}

fn attachment_paths(attachments: &[PathBuf]) -> Vec<String> {
    attachments
        .iter()
        .map(|path| path.to_string_lossy().into_owned())
        .collect()
}

fn title_from(text: &str) -> String {
    shortened_title(text, TITLE_CHARS)
}

fn shortened_title(text: &str, max_chars: usize) -> String {
    let line = agent_harness::view::single_line(text);
    if line.chars().count() <= max_chars {
        return line;
    }
    let mut title: String = line.chars().take(max_chars - 1).collect();
    title.push('…');
    title
}

impl AgentKind {
    pub(crate) fn harness_id(self) -> HarnessId {
        match self {
            AgentKind::Claude => HarnessId::ClaudeCode,
            AgentKind::Codex => HarnessId::Codex,
            AgentKind::Opencode => HarnessId::Opencode,
        }
    }

    pub(crate) fn of(harness: HarnessId) -> Self {
        match harness {
            HarnessId::ClaudeCode => AgentKind::Claude,
            HarnessId::Codex => AgentKind::Codex,
            HarnessId::Opencode => AgentKind::Opencode,
        }
    }

    fn new_harness(self) -> Arc<dyn Harness> {
        match self {
            AgentKind::Claude => Arc::new(ClaudeHarness::new()),
            AgentKind::Codex => Arc::new(CodexHarness::new()),
            AgentKind::Opencode => Arc::new(OpencodeHarness::new()),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RunSettings {
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub reasoning: Option<ReasoningLevel>,
    #[serde(default)]
    pub options: serde_json::Map<String, serde_json::Value>,
    #[serde(default)]
    pub permission: PermissionMode,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextSnapshot {
    pub tokens: Option<u64>,
    pub window: Option<u64>,
}

impl ContextSnapshot {
    pub fn fraction(self) -> Option<f64> {
        Some(self.tokens? as f64 / self.window.filter(|window| *window > 0)? as f64)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionMetadata {
    pub id: String,
    pub kind: AgentKind,
    pub title: String,
    pub cwd: PathBuf,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub native_session_id: Option<String>,
    #[serde(default)]
    pub settings: RunSettings,
    #[serde(default)]
    pub context: Option<ContextSnapshot>,
    #[serde(default)]
    pub spent: Spent,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub side_chat: bool,
    #[serde(default)]
    pub fork_context: Option<String>,
    /// The parent's agent session, copied by the agent itself on the fork's first run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork_source: Option<String>,
    #[serde(default)]
    pub outcome: Option<ChatOutcome>,
    #[serde(default)]
    pub unseen: bool,
    #[serde(default)]
    pub project_root: Option<PathBuf>,
    #[serde(default)]
    pub branch: Option<String>,
    /// The commit the chat's worktree branched from; turn diffs are measured against it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_commit: Option<String>,
    /// The agent's id for a message taken back to edit, forgotten by the agent on the next run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dropped_prompt: Option<String>,
    /// Claude Code only plans until the user approves its plan, whatever else it may do.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub planning: bool,
    /// Made to carry out a workflow's task: opened from its diagram, not listed among the chats.
    #[serde(default)]
    pub workflow: bool,
    /// The run of that workflow was started by its schedule. Such chats can be listed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub scheduled: bool,
    /// The git directory to make the chat's worktree from again: Crab removed it once its task
    /// was over (see [`crate::workflow_worktrees`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removed_worktree: Option<PathBuf>,
    /// The removed worktree held more than its task left there, which only the chat's hidden ref
    /// has since: deleting the workflow must not delete the chat.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub holds_later_work: bool,
    /// The agent's own session of the chat was removed (see [`crate::workflow_sessions`]): the
    /// next message is sent with the conversation as Crab saved it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub agent_session_removed: bool,
    /// When the user archived the chat. Not `archived`, which an earlier version wrote and whose
    /// chats are listed again since.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<i64>,
}

impl SessionMetadata {
    pub(crate) fn new(kind: AgentKind, cwd: PathBuf, settings: RunSettings) -> Self {
        let created_at = now();
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            kind,
            title: String::new(),
            cwd,
            created_at,
            updated_at: created_at,
            native_session_id: None,
            settings,
            context: None,
            spent: Spent::default(),
            pinned: false,
            parent_id: None,
            side_chat: false,
            fork_context: None,
            fork_source: None,
            outcome: None,
            unseen: false,
            project_root: None,
            branch: None,
            base_commit: None,
            dropped_prompt: None,
            planning: false,
            workflow: false,
            scheduled: false,
            removed_worktree: None,
            holds_later_work: false,
            agent_session_removed: false,
            archived_at: None,
        }
    }

    pub fn project_root(&self) -> &Path {
        self.project_root.as_deref().unwrap_or(&self.cwd)
    }

    fn is_in(&self, roots: &[PathBuf]) -> bool {
        roots.iter().any(|root| root == self.project_root())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatOutcome {
    Completed,
    Errored,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Prompt {
    pub text: String,
    pub attachments: Vec<PathBuf>,
    pub skills: Vec<SkillRef>,
}

impl Prompt {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            ..Default::default()
        }
    }

    fn is_empty(&self) -> bool {
        self.text.trim().is_empty() && self.attachments.is_empty()
    }

    pub fn merge(&mut self, other: Prompt) {
        if !other.text.trim().is_empty() {
            if !self.text.trim().is_empty() {
                self.text.push_str("\n\n");
            }
            self.text.push_str(&other.text);
        }
        self.attachments.extend(other.attachments);
        self.skills.extend(other.skills);
    }
}

impl From<String> for Prompt {
    fn from(text: String) -> Self {
        Self::text(text)
    }
}

impl From<&str> for Prompt {
    fn from(text: &str) -> Self {
        Self::text(text)
    }
}

pub struct QueuedMessage {
    pub id: u64,
    pub prompt: Prompt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    Running,
    Completed,
    Failed,
    Canceled,
}

pub struct ToolEntry {
    pub id: String,
    pub call: ToolCall,
    pub status: ToolStatus,
    pub output: Option<SharedString>,
    pub diff: Option<agent_harness::ToolDiff>,
    /// When it started and ended, in milliseconds since the Unix epoch. Unknown for a chat saved
    /// before Crab kept them.
    pub started_at: Option<u64>,
    pub ended_at: Option<u64>,
}

pub enum Entry {
    User {
        text: SharedString,
        at: i64,
        attachments: Vec<PathBuf>,
        skills: Vec<SkillRef>,
        undelivered: bool,
        /// What the agent saved it under, when Crab chose that. Messages sent as one share it.
        prompt_id: Option<String>,
    },
    Assistant { markdown: Entity<Markdown>, at: i64 },
    Thinking(Entity<Markdown>),
    Tool(ToolEntry),
    Notice { text: SharedString, is_error: bool },
    Image { path: PathBuf },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum SerializedEntry {
    User {
        text: String,
        #[serde(default)]
        at: i64,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<PathBuf>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        skills: Vec<SkillRef>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        undelivered: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt_id: Option<String>,
    },
    Assistant {
        text: String,
        #[serde(default)]
        at: i64,
    },
    Thinking {
        text: String,
    },
    Tool {
        id: String,
        call: ToolCall,
        status: ToolStatus,
        #[serde(default)]
        output: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        diff: Option<agent_harness::ToolDiff>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        started_at: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ended_at: Option<u64>,
    },
    Notice {
        text: String,
        is_error: bool,
    },
    Image {
        path: PathBuf,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum SavedTranscript {
    EntriesOnly(Vec<SerializedEntry>),
    Current {
        entries: Vec<SerializedEntry>,
        #[serde(default)]
        subagents: Vec<SavedSubagent>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        queue: Vec<SavedPrompt>,
    },
}

/// The transcript saved of chat `id`, empty if there is none.
pub(crate) fn read_transcript(directory: &Path, id: &str) -> Result<SavedTranscript> {
    match std::fs::read(entries_path(directory, id)) {
        Ok(json) => serde_json::from_slice::<SavedTranscript>(&json)
            .context("failed to parse the chat transcript"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(SavedTranscript::EntriesOnly(Vec::new()))
        }
        Err(error) => Err(error).context("failed to read the chat transcript"),
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct SavedPrompt {
    text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    attachments: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    skills: Vec<SkillRef>,
}

impl From<SavedPrompt> for Prompt {
    fn from(saved: SavedPrompt) -> Self {
        Self {
            text: saved.text,
            attachments: saved.attachments,
            skills: saved.skills,
        }
    }
}

impl From<&Prompt> for SavedPrompt {
    fn from(prompt: &Prompt) -> Self {
        Self {
            text: prompt.text.clone(),
            attachments: prompt.attachments.clone(),
            skills: prompt.skills.clone(),
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct SavedSubagent {
    /// The id of the tool call that started it, in the transcript of the agent it works for.
    pub(crate) id: String,
    pub(crate) entries: Vec<SerializedEntry>,
    #[serde(default)]
    pub(crate) status: Option<DoneStatus>,
    /// When it ended, in milliseconds since the Unix epoch. One in the background ends long
    /// after the call that started it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) ended_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) model: Option<String>,
}

/// When what is added to a transcript happened.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Clock {
    #[default]
    Now,
    /// It is read from the agent's own files, which do not say when.
    Unknown,
    /// In milliseconds since the Unix epoch.
    At(u64),
}

impl Clock {
    /// `0` when unknown.
    fn seconds(self) -> i64 {
        match self {
            Self::Now => now(),
            Self::Unknown => 0,
            Self::At(at_ms) => i64::try_from(at_ms / 1_000).unwrap_or_default(),
        }
    }

    fn millis(self) -> Option<u64> {
        match self {
            Self::Now => Some(orchestrator::now_ms()),
            Self::Unknown => None,
            Self::At(at_ms) => Some(at_ms),
        }
    }
}

#[derive(Default)]
struct Transcript {
    entries: Vec<Entry>,
    text_block_open: bool,
    clock: Clock,
}

impl Transcript {
    fn load(entries: Vec<SerializedEntry>, languages: &Arc<LanguageRegistry>, cx: &mut App) -> Self {
        Self {
            entries: entries
                .into_iter()
                .filter(|entry| {
                    !matches!(entry, SerializedEntry::Thinking { text } if text.trim().is_empty())
                })
                .map(|entry| deserialize_entry(entry, languages, cx))
                .collect(),
            text_block_open: false,
            clock: Clock::Now,
        }
    }

    /// What is added from here on is replayed, until the clock is set back to [`Clock::Now`].
    fn stop_clock(&mut self) {
        if self.clock == Clock::Now {
            self.clock = Clock::Unknown;
        }
    }

    fn append_text(
        &mut self,
        text: &str,
        thinking: bool,
        languages: &Arc<LanguageRegistry>,
        cx: &mut App,
    ) {
        if text.is_empty() {
            return;
        }
        let extends_last = self.text_block_open
            && matches!(
                (self.entries.last(), thinking),
                (Some(Entry::Assistant { .. }), false) | (Some(Entry::Thinking(_)), true)
            );
        let happened_at = self.clock.seconds();
        if extends_last {
            match self.entries.last_mut() {
                Some(Entry::Assistant { markdown, at }) => {
                    *at = happened_at;
                    markdown.update(cx, |markdown, cx| markdown.append(text, cx));
                }
                Some(Entry::Thinking(markdown)) => {
                    markdown.update(cx, |markdown, cx| markdown.append(text, cx));
                }
                _ => {}
            }
        } else {
            let markdown = new_markdown(text.to_string(), languages, cx);
            self.entries.push(if thinking {
                Entry::Thinking(markdown)
            } else {
                Entry::Assistant {
                    markdown,
                    at: happened_at,
                }
            });
            self.text_block_open = true;
        }
    }

    fn push_user(&mut self, text: String, attachments: Vec<PathBuf>, skills: Vec<SkillRef>) {
        self.text_block_open = false;
        self.entries.push(Entry::User {
            text: text.into(),
            at: self.clock.seconds(),
            attachments,
            skills,
            undelivered: false,
            prompt_id: None,
        });
    }

    fn push_notice(&mut self, text: String, is_error: bool) {
        self.text_block_open = false;
        self.entries.push(Entry::Notice {
            text: text.into(),
            is_error,
        });
    }

    fn tool_mut(&mut self, id: &str) -> Option<&mut ToolEntry> {
        self.entries.iter_mut().rev().find_map(|entry| match entry {
            Entry::Tool(tool) if tool.id == id => Some(tool),
            _ => None,
        })
    }

    fn tool(&self, id: &str) -> Option<&ToolEntry> {
        self.entries.iter().rev().find_map(|entry| match entry {
            Entry::Tool(tool) if tool.id == id => Some(tool),
            _ => None,
        })
    }

    fn start_tool(&mut self, id: String, call: ToolCall) {
        self.text_block_open = false;
        let diff = diff_for_call(&call);
        if let Some(tool) = self.tool_mut(&id) {
            tool.call = call;
            if diff.is_some() {
                tool.diff = diff;
            }
        } else {
            self.entries.push(Entry::Tool(ToolEntry {
                id,
                call,
                status: ToolStatus::Running,
                output: None,
                diff,
                started_at: self.clock.millis(),
                ended_at: None,
            }));
        }
    }

    fn finish_tool(
        &mut self,
        id: &str,
        is_error: bool,
        output: Option<String>,
        diff: Option<agent_harness::ToolDiff>,
    ) {
        let happened_at = self.clock.millis();
        if let Some(tool) = self.tool_mut(id) {
            tool.status = if is_error {
                ToolStatus::Failed
            } else {
                ToolStatus::Completed
            };
            tool.output = output
                .map(|output| agent_harness::clip_text(output, TOOL_OUTPUT_MAX_CHARS).into());
            tool.ended_at = happened_at;
            if diff.is_some() {
                tool.diff = diff;
            }
        }
    }

    fn cancel_running_tools(&mut self) {
        let happened_at = self.clock.millis();
        for entry in &mut self.entries {
            if let Entry::Tool(tool) = entry
                && tool.status == ToolStatus::Running
            {
                tool.status = ToolStatus::Canceled;
                tool.ended_at = happened_at;
            }
        }
    }

    fn serialize(&self, cx: &App) -> Vec<SerializedEntry> {
        self.entries
            .iter()
            .map(|entry| match entry {
                Entry::User {
                    text,
                    at,
                    attachments,
                    skills,
                    undelivered,
                    prompt_id,
                } => SerializedEntry::User {
                    text: text.to_string(),
                    at: *at,
                    attachments: attachments.clone(),
                    skills: skills.clone(),
                    undelivered: *undelivered,
                    prompt_id: prompt_id.clone(),
                },
                Entry::Assistant { markdown, at } => SerializedEntry::Assistant {
                    text: markdown.read(cx).source().to_string(),
                    at: *at,
                },
                Entry::Thinking(markdown) => SerializedEntry::Thinking {
                    text: markdown.read(cx).source().to_string(),
                },
                Entry::Tool(tool) => SerializedEntry::Tool {
                    id: tool.id.clone(),
                    call: tool.call.clone(),
                    status: tool.status,
                    output: tool.output.as_ref().map(|output| output.to_string()),
                    diff: tool.diff.clone(),
                    started_at: tool.started_at,
                    ended_at: tool.ended_at,
                },
                Entry::Notice { text, is_error } => SerializedEntry::Notice {
                    text: text.to_string(),
                    is_error: *is_error,
                },
                Entry::Image { path } => SerializedEntry::Image { path: path.clone() },
            })
            .collect()
    }
}

fn changes_nothing(call: &ToolCall) -> bool {
    matches!(
        call,
        ToolCall::ReadFile { .. }
            | ToolCall::Search { .. }
            | ToolCall::Glob { .. }
            | ToolCall::WebFetch { .. }
            | ToolCall::WebSearch { .. }
            | ToolCall::Todo { .. }
    )
}

fn new_markdown(text: String, languages: &Arc<LanguageRegistry>, cx: &mut App) -> Entity<Markdown> {
    let languages = languages.clone();
    cx.new(|cx| Markdown::new(text.into(), Some(languages), None, cx))
}

fn deserialize_entry(
    entry: SerializedEntry,
    languages: &Arc<LanguageRegistry>,
    cx: &mut App,
) -> Entry {
    match entry {
        SerializedEntry::User {
            text,
            at,
            attachments,
            skills,
            undelivered,
            prompt_id,
        } => Entry::User {
            text: text.into(),
            at,
            attachments,
            skills,
            undelivered,
            prompt_id,
        },
        SerializedEntry::Assistant { text, at } => Entry::Assistant {
            markdown: new_markdown(text, languages, cx),
            at,
        },
        SerializedEntry::Thinking { text } => Entry::Thinking(new_markdown(text, languages, cx)),
        SerializedEntry::Tool {
            id,
            call,
            status,
            output,
            diff,
            started_at,
            ended_at,
        } => Entry::Tool(ToolEntry {
            started_at,
            ended_at,
            diff: diff.or_else(|| diff_for_call(&call)),
            id,
            call,
            status: if status == ToolStatus::Running {
                ToolStatus::Canceled
            } else {
                status
            },
            output: output.map(Into::into),
        }),
        SerializedEntry::Notice { text, is_error } => Entry::Notice {
            text: text.into(),
            is_error,
        },
        SerializedEntry::Image { path } => Entry::Image { path },
    }
}

pub struct Subagent {
    transcript: Transcript,
    status: Option<DoneStatus>,
    started_at: Instant,
    ended_at: Option<u64>,
    /// How many tokens its conversation holds, what it read from the cache included.
    tokens: Option<u64>,
    /// The id of the model it last answered with, when its agent says.
    model: Option<String>,
}

impl Subagent {
    fn new() -> Self {
        Self {
            transcript: Transcript::default(),
            status: None,
            started_at: Instant::now(),
            ended_at: None,
            tokens: None,
            model: None,
        }
    }

    pub(crate) fn tokens(&self) -> Option<u64> {
        self.tokens
    }

    pub(crate) fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }

    fn end(&mut self, status: DoneStatus) {
        self.status = Some(status);
        self.ended_at = self.transcript.clock.millis();
    }

    /// When it ended, in milliseconds since the Unix epoch.
    pub(crate) fn ended_at(&self) -> Option<u64> {
        self.ended_at
    }

    pub fn entries(&self) -> &[Entry] {
        &self.transcript.entries
    }

    pub fn status(&self) -> Option<DoneStatus> {
        self.status
    }

    pub fn started_at(&self) -> Instant {
        self.started_at
    }
}

#[derive(Clone)]
pub struct BackgroundTask {
    pub task_id: String,
    pub tool_use_id: Option<String>,
    pub kind: agent_harness::BackgroundTaskKind,
    pub description: String,
    pub started_at: Instant,
}

/// What became of the subagents an agent started in the background since a workflow last asked
/// (see [`AgentSession::take_subagent_watch`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SubagentWatch {
    /// There were some. One that ended may still owe the agent a turn to hear of it.
    pub(crate) started: bool,
    /// The agent's process ended while some were at work, so their work is not whole.
    pub(crate) cut_off: bool,
}

pub struct PendingQuestion {
    pub questions: Vec<UserInputQuestion>,
    responder: Option<tokio::sync::oneshot::Sender<Vec<UserInputAnswer>>>,
}

impl PendingQuestion {
    pub fn id(&self) -> &str {
        self.questions
            .first()
            .map(|question| question.id.as_str())
            .unwrap_or_default()
    }

    /// A tool permission request from the harness, not an agent question that happens to look like one.
    fn is_tool_permission(&self) -> bool {
        self.is_permission()
            && self.questions.iter().all(|question| {
                question.options
                    == [
                        agent_harness::claude::PERMISSION_ALLOW,
                        agent_harness::claude::PERMISSION_DENY,
                    ]
            })
    }

    pub fn is_permission(&self) -> bool {
        !self.questions.is_empty()
            && self
                .questions
                .iter()
            .all(|question| question.header == agent_harness::claude::PERMISSION_HEADER)
    }
}

enum RunInput {
    Event(Result<AgentEvent, agent_harness::HarnessError>),
    Question {
        questions: Vec<UserInputQuestion>,
        responder: tokio::sync::oneshot::Sender<Vec<UserInputAnswer>>,
    },
    Ended,
}

struct ActiveRun {
    steering: tokio::sync::mpsc::Sender<SteerMessage>,
    interrupt: CancellationToken,
    permission: tokio::sync::watch::Sender<PermissionMode>,
    /// The name Remote Control is on under, or `None` while it is off.
    remote_control: Arc<tokio::sync::watch::Sender<Option<String>>>,
    _events: Task<()>,
}

pub enum SessionEvent {
    MetadataChanged,
    SettingsChanged,
    Finished { errored: bool },
    /// The user stopped the running turn.
    Stopped,
    NeedsInput,
}

/// See [`crate::outside_sessions`].
struct Outside {
    running: RunningSession,
    ended: bool,
    /// What the transcript was made from, to add only what is new.
    events: Vec<AgentEvent>,
    /// The same for each subagent, by the tool call that started it: they go on side by side.
    subagent_events: BTreeMap<String, Vec<AgentEvent>>,
    _following: Task<()>,
}

pub struct AgentSession {
    directory: Arc<Path>,
    working_since: Option<Instant>,
    run_failed: bool,
    /// Why the latest turn was cut off, when the chat can carry on from there.
    interruption: Option<Interruption>,
    /// Set for a chat that goes on outside Crab and is only read along in: nothing of it is
    /// saved, and nothing can be sent to it.
    outside: Option<Outside>,
    /// The chat goes on in a terminal for now (see [`crate::terminal_chats`]).
    in_terminal: bool,
    harness: Arc<dyn Harness>,
    restart_on_next_send: bool,
    native_fork_prompt: Option<Prompt>,
    native_fork_failed: bool,
    /// The last running cost the agent reported, to add only what it grew by.
    last_cost_total: Option<u64>,
    native_fork_errors: Vec<String>,
    metadata: SessionMetadata,
    transcript: Transcript,
    subagents: HashMap<String, Subagent>,
    working: bool,
    compacting: bool,
    background_tasks: Vec<BackgroundTask>,
    known_tasks: HashMap<String, BackgroundTask>,
    subagent_watch: SubagentWatch,
    run: Option<ActiveRun>,
    prompt_after_stop: Option<Prompt>,
    user_stopped: bool,
    turn_prompts: usize,
    turn_prompt_id: Option<String>,
    editable_prompt: Option<String>,
    queue: Vec<QueuedMessage>,
    next_queue_id: u64,
    editing_queued: Option<u64>,
    deleted: bool,
    pending_questions: Vec<PendingQuestion>,
    noticed_auto_unavailable: bool,
    languages: Arc<LanguageRegistry>,
    save_metadata_task: Task<()>,
    /// The worktree as it was when the running turn began; `None` for chats without their own worktree.
    turn_snapshot: Option<(i64, Shared<Task<Option<String>>>)>,
    turn_history_task: Task<()>,
    turn_edits: Vec<turn_history::TurnRecord>,
    save_entries_task: Task<()>,
    entries_unsaved_since: Option<Instant>,
    side_questions: Vec<SideQuestion>,
    next_side_question_id: usize,
    remote_control: RemoteControl,
    /// The name to have Remote Control on under, also in the agent's next process.
    remote_control_name: Option<String>,
    /// The process before had Remote Control on. claude.ai ends the chat's page for good when
    /// another one takes it over before that has ended.
    remote_control_before: Option<Arc<tokio::sync::watch::Sender<Option<String>>>>,
    /// The user stopped the agent, whose process ends with that.
    stops_process: bool,
    turning_on_remote_control: Task<()>,
    context_asked: Option<ContextAsked>,
}

/// How long what the agent said fills the context is taken to be so while the chat stays as it
/// is: its instructions, skills and MCP servers can change without Crab knowing.
const CONTEXT_KEPT_FOR: Duration = Duration::from_secs(5 * 60);

pub(crate) type ContextAnswer = Shared<Task<Result<Option<ContextBreakdown>, SharedString>>>;

/// The last time the agent was asked what fills the context, and how the chat was then.
struct ContextAsked {
    request: RunRequest,
    context: Option<ContextSnapshot>,
    entries: usize,
    at: Instant,
    answer: ContextAnswer,
    /// What it said the time before.
    before: Option<ContextBreakdown>,
    /// Sees the asking through: the answer is only there to read once something awaited it.
    _awaiting: Task<()>,
}

/// A question asked beside the chat. It is no part of the chat, and is not saved.
pub(crate) struct SideQuestion {
    pub id: usize,
    pub question: SharedString,
    pub answer: SideAnswer,
    _asking: Task<()>,
}

pub(crate) enum SideAnswer {
    Awaited,
    Given(Entity<Markdown>),
    Failed(SharedString),
}

impl EventEmitter<SessionEvent> for AgentSession {}

impl AgentSession {
    fn new(
        directory: Arc<Path>,
        harness: Arc<dyn Harness>,
        metadata: SessionMetadata,
        saved: SavedTranscript,
        languages: Arc<LanguageRegistry>,
        cx: &mut Context<Self>,
    ) -> Self {
        let (entries, saved_subagents, saved_queue) = match saved {
            SavedTranscript::Current {
                entries,
                subagents,
                queue,
            } => (entries, subagents, queue),
            SavedTranscript::EntriesOnly(entries) => (entries, Vec::new(), Vec::new()),
        };
        let transcript = Transcript::load(entries, &languages, cx);
        let subagents = saved_subagents
            .into_iter()
            .map(|saved| {
                let subagent = Subagent {
                    transcript: Transcript::load(saved.entries, &languages, cx),
                    status: Some(saved.status.unwrap_or(DoneStatus::Interrupted)),
                    started_at: Instant::now(),
                    ended_at: saved.ended_at,
                    tokens: saved.tokens,
                    model: saved.model,
                };
                (saved.id, subagent)
            })
            .collect();
        let mut session = Self {
            directory,
            working_since: None,
            run_failed: false,
            interruption: None,
            outside: None,
            in_terminal: false,
            harness,
            context_asked: None,
            restart_on_next_send: false,
            native_fork_prompt: None,
            native_fork_failed: false,
            last_cost_total: None,
            native_fork_errors: Vec::new(),
            metadata,
            transcript,
            subagents,
            working: false,
            compacting: false,
            background_tasks: Vec::new(),
            known_tasks: HashMap::default(),
            subagent_watch: SubagentWatch::default(),
            run: None,
            prompt_after_stop: None,
            user_stopped: false,
            turn_prompts: 0,
            turn_prompt_id: None,
            editable_prompt: None,
            queue: saved_queue
                .into_iter()
                .enumerate()
                .map(|(index, prompt)| QueuedMessage {
                    id: index as u64,
                    prompt: prompt.into(),
                })
                .collect(),
            next_queue_id: u64::MAX / 2,
            editing_queued: None,
            deleted: false,
            pending_questions: Vec::new(),
            noticed_auto_unavailable: false,
            languages,
            save_metadata_task: Task::ready(()),
            turn_snapshot: None,
            turn_history_task: Task::ready(()),
            turn_edits: Vec::new(),
            save_entries_task: Task::ready(()),
            entries_unsaved_since: None,
            side_questions: Vec::new(),
            next_side_question_id: 0,
            remote_control: RemoteControl::default(),
            remote_control_name: None,
            remote_control_before: None,
            stops_process: false,
            turning_on_remote_control: Task::ready(()),
        };
        session.reload_turn_edits(cx);
        session
    }

    /// What each agent turn changed in this chat's worktree, oldest first.
    pub(crate) fn turn_edits(&self) -> &[turn_history::TurnRecord] {
        &self.turn_edits
    }

    #[cfg(test)]
    pub(crate) fn take_turn_history_task(&mut self) -> Task<()> {
        std::mem::replace(&mut self.turn_history_task, Task::ready(()))
    }

    pub(crate) fn reload_turn_edits(&mut self, cx: &mut Context<Self>) {
        let directory = self.directory.clone();
        let id = self.metadata.id.clone();
        cx.spawn(async move |this, cx| {
            let turns = cx
                .background_spawn(async move { turn_history::load_turns(&directory, &id).log_err() })
                .await;
            if let Some(turns) = turns {
                this.update(cx, |this, cx| {
                    if this.turn_edits != turns {
                        this.turn_edits = turns;
                        cx.notify();
                    }
                })
                .ok();
            }
        })
        .detach();
    }

    pub fn metadata(&self) -> &SessionMetadata {
        &self.metadata
    }

    pub fn kind(&self) -> AgentKind {
        self.metadata.kind
    }

    pub fn entries(&self) -> &[Entry] {
        &self.transcript.entries
    }

    /// The transcript as it is saved, for a thread bundle.
    pub(crate) fn serialized_entries(&self, cx: &App) -> Vec<SerializedEntry> {
        self.transcript.serialize(cx)
    }

    /// What the agent last said, as markdown source.
    pub(crate) fn last_reply(&self, cx: &App) -> Option<String> {
        self.transcript.entries.iter().rev().find_map(|entry| match entry {
            Entry::Assistant { markdown, .. } => Some(markdown.read(cx).source().to_string()),
            _ => None,
        })
    }

    pub fn subagent(&self, id: &str) -> Option<&Subagent> {
        self.subagents.get(id)
    }

    /// Every subagent with a transcript, each with the id of the tool call that started it.
    pub(crate) fn subagents(&self) -> impl Iterator<Item = (&str, &Subagent)> {
        self.subagents.iter().map(|(id, subagent)| (id.as_str(), subagent))
    }

    /// The subagents at work, each with the tool call that started it, oldest first.
    pub(crate) fn running_subagents(&self) -> Vec<(&ToolEntry, &Subagent)> {
        let mut running: Vec<_> = self
            .subagents
            .iter()
            .filter(|(id, _)| self.subagent_running(id))
            .filter_map(|(id, subagent)| Some((self.tool_entry(id)?, subagent)))
            .collect();
        running.sort_by(|(left, _), (right, _)| {
            (left.started_at, &left.id).cmp(&(right.started_at, &right.id))
        });
        running
    }

    pub fn subagent_running(&self, id: &str) -> bool {
        let Some(subagent) = self.subagents.get(id) else {
            return false;
        };
        if let Some(outside) = &self.outside {
            return subagent.status.is_none()
                && !outside.ended
                && outside.running.state != RunningState::Idle;
        }
        let spawn_running = std::iter::once(&self.transcript)
            .chain(self.subagents.values().map(|subagent| &subagent.transcript))
            .find_map(|transcript| transcript.tool(id))
            .is_some_and(|tool| tool.status == ToolStatus::Running);
        let backgrounded = self
            .background_tasks
            .iter()
            .chain(self.known_tasks.values())
            .any(|task| task.tool_use_id.as_deref() == Some(id));
        subagent.status.is_none()
            && self.run.is_some()
            && (spawn_running || backgrounded || self.working)
    }

    pub fn mark_seen(&mut self, cx: &mut Context<Self>) {
        if self.metadata.unseen {
            self.metadata.unseen = false;
            self.save_metadata(cx);
            cx.dismiss_system_notification(&self.metadata.id);
        }
    }

    pub fn update_metadata(&mut self, change: impl FnOnce(&mut SessionMetadata), cx: &mut Context<Self>) {
        change(&mut self.metadata);
        self.save_metadata(cx);
        cx.notify();
    }

    pub fn is_deleted(&self) -> bool {
        self.deleted
    }

    pub fn is_working(&self) -> bool {
        self.working
    }

    /// Whether subagents the agent started in the background are still at work. Other background
    /// tasks do not count: a server the agent started goes on for as long as the agent lives.
    pub(crate) fn has_background_subagents(&self) -> bool {
        self.background_tasks
            .iter()
            .any(|task| task.kind == agent_harness::BackgroundTaskKind::Agent)
    }

    pub(crate) fn subagent_watch(&self) -> SubagentWatch {
        self.subagent_watch
    }

    /// The session running outside Crab that this chat only shows, as it was last seen.
    pub(crate) fn outside(&self) -> Option<&RunningSession> {
        self.outside.as_ref().map(|outside| &outside.running)
    }

    pub(crate) fn outside_ended(&self) -> bool {
        self.outside.as_ref().is_some_and(|outside| outside.ended)
    }

    pub(crate) fn keep_following(&mut self, following: Task<()>) {
        if let Some(outside) = &mut self.outside {
            outside._following = following;
        }
    }

    pub(crate) fn running_tools(&self) -> impl Iterator<Item = &ToolCall> {
        self.transcript.entries.iter().filter_map(|entry| match entry {
            Entry::Tool(tool) if tool.status == ToolStatus::Running => Some(&tool.call),
            _ => None,
        })
    }

    /// Shows the whole of `events`, the chat outside as it is now.
    pub(crate) fn show_outside(&mut self, events: Vec<AgentEvent>, cx: &mut Context<Self>) {
        let Some(outside) = &mut self.outside else {
            return;
        };
        let mut own = Vec::new();
        let mut of_subagents: BTreeMap<String, Vec<AgentEvent>> = BTreeMap::new();
        for event in events {
            match event {
                AgentEvent::Subagent {
                    parent_tool_use_id,
                    event,
                } => of_subagents
                    .entry(parent_tool_use_id)
                    .or_default()
                    .push(*event),
                event => own.push(event),
            }
        }
        let known = std::mem::replace(&mut outside.events, own.clone());
        let known_of_subagents =
            std::mem::replace(&mut outside.subagent_events, of_subagents.clone());
        // A rewind there leaves another conversation behind than the one shown.
        if own.starts_with(&known) {
            self.replay(own.into_iter().skip(known.len()).collect(), cx);
            for (id, events) in of_subagents {
                // One that ended goes on when it is sent more work.
                let known = known_of_subagents
                    .get(&id)
                    .filter(|known| events.starts_with(known))
                    .map_or(0, Vec::len);
                if known == 0 {
                    self.subagents.remove(&id);
                }
                self.replay_subagent(&id, events.into_iter().skip(known).collect(), cx);
            }
        } else {
            self.replay_outside_anew(cx);
        }
        self.settle_outside();
        self.end_replay();
        cx.notify();
    }

    fn replay_outside_anew(&mut self, cx: &mut Context<Self>) {
        let Some(outside) = &self.outside else {
            return;
        };
        let events = outside.events.clone();
        let of_subagents = outside.subagent_events.clone();
        self.transcript.entries.clear();
        self.transcript.text_block_open = false;
        self.subagents.clear();
        self.replay(events, cx);
        for (id, events) in of_subagents {
            self.replay_subagent(&id, events, cx);
        }
    }

    fn replay_subagent(&mut self, id: &str, events: Vec<AgentEvent>, cx: &mut Context<Self>) {
        let events = events.into_iter().map(|event| AgentEvent::Subagent {
            parent_tool_use_id: id.to_string(),
            event: Box::new(event),
        });
        self.replay(events.collect(), cx);
    }

    /// Takes in how the session outside was last seen; `None` when it is there no more.
    fn see_outside(&mut self, running: Option<&RunningSession>, cx: &mut Context<Self>) {
        let Some(outside) = &mut self.outside else {
            return;
        };
        let ended = running.is_none();
        if outside.ended == ended && running.is_none_or(|running| *running == outside.running) {
            return;
        }
        let was_idle = outside.ended || outside.running.state == RunningState::Idle;
        outside.ended = ended;
        if let Some(running) = running {
            outside.running = running.clone();
        }
        // The chat is read more often than the sessions are listed: a tool that began since the
        // last listing was taken for one that was cut off.
        if was_idle && !ended && outside.running.state != RunningState::Idle {
            self.replay_outside_anew(cx);
        }
        self.settle_outside();
        self.end_replay();
        cx.notify();
    }

    fn settle_outside(&mut self) {
        let Some(outside) = &self.outside else {
            return;
        };
        let working = !outside.ended && outside.running.state == RunningState::Working;
        let idle = outside.ended || outside.running.state == RunningState::Idle;
        if working && !self.working {
            self.working_since = Some(Instant::now());
        }
        self.working = working;
        // A tool that turns out to have ended after all is still marked so once that is read.
        if idle {
            self.cancel_running_tools();
            for subagent in self.subagents.values_mut() {
                subagent.transcript.cancel_running_tools();
            }
        }
    }

    pub(crate) fn interruption(&self) -> Option<Interruption> {
        self.interruption
    }

    /// Has the agent go on with a turn that was cut off, ahead of what the user queued.
    pub(crate) fn carry_on(&mut self, prompt: String, cx: &mut Context<Self>) {
        // A process that was started signed out does not notice that the user signed in since.
        self.restart_on_next_send |= self.run.is_some();
        self.deliver(prompt.into(), cx);
    }

    /// Whether queued messages must wait: a workflow goes on with the turn that was cut off
    /// first, and would take the end of another turn for the end of the task.
    fn queue_waits(&self) -> bool {
        self.metadata.workflow && self.interruption.is_some()
    }

    /// [`Self::subagent_watch`], which starts afresh.
    pub(crate) fn take_subagent_watch(&mut self) -> SubagentWatch {
        std::mem::take(&mut self.subagent_watch)
    }

    /// Whether the agent does something in its folder, or is about to.
    pub(crate) fn is_busy(&self) -> bool {
        self.working
            || !self.background_tasks.is_empty()
            || !self.queue.is_empty()
            || self.prompt_after_stop.is_some()
    }

    /// Ends the agent's process, which waits for the next message; that one starts it again. The
    /// task is over once the last turn's changes are recorded.
    pub(crate) fn end_idle_agent(&mut self) -> Task<()> {
        self.forget_remote_control();
        self.run = None;
        self.restart_on_next_send = false;
        std::mem::replace(&mut self.turn_history_task, Task::ready(()))
    }

    /// Whether the agent's process is there, at work or waiting for the next message.
    pub(crate) fn has_agent(&self) -> bool {
        self.run.is_some()
    }

    /// Ends the agent's process with all it does, its background tasks too. The chat stays, and
    /// its next message starts the agent again.
    pub(crate) fn end_agent(&mut self, cx: &mut Context<Self>) {
        let was_working = self.working;
        self.forget_remote_control();
        self.user_stopped = true;
        self.prompt_after_stop = None;
        self.native_fork_failed = false;
        self.restart_on_next_send = false;
        self.run_ended(cx);
        if was_working {
            cx.emit(SessionEvent::Stopped);
        }
    }

    pub(crate) fn is_in_terminal(&self) -> bool {
        self.in_terminal
    }

    /// Ends the agent's process so that a terminal can go on with the chat, and sends nothing
    /// until [`Self::return_from_terminal`]. `None` while the agent is at work.
    pub(crate) fn leave_for_terminal(&mut self, cx: &mut Context<Self>) -> Option<Task<()>> {
        if self.in_terminal || self.is_busy() || self.deleted || self.outside.is_some() {
            return None;
        }
        self.in_terminal = true;
        cx.notify();
        Some(self.end_idle_agent())
    }

    /// Adds what was `said` in the terminal, which was closed.
    pub(crate) fn return_from_terminal(&mut self, said: Vec<AgentEvent>, cx: &mut Context<Self>) {
        self.in_terminal = false;
        if !said.is_empty() && !self.deleted {
            self.metadata.updated_at = now();
            // The saved chat only lets one guess its size, which the agent itself told before.
            let window = self.metadata.context.and_then(|context| context.window);
            self.load_history(said, SharedString::new_static(TERMINAL_NOTICE), cx);
            if let (Some(context), Some(_)) = (&mut self.metadata.context, window) {
                context.window = window;
                self.save_metadata(cx);
            }
        }
        cx.notify();
    }

    fn agent_activity(&self) -> Option<workspace::AgentActivity> {
        if self.deleted {
            None
        } else if !self.pending_questions.is_empty() {
            Some(workspace::AgentActivity::NeedsInput)
        } else if self.working {
            Some(workspace::AgentActivity::Working)
        } else {
            None
        }
    }

    fn auto_compact_tokens(&self, cx: &App) -> Option<u64> {
        let limit = AgentChatSettings::get_global(cx).auto_compact_tokens?;
        let window = self.metadata.context.and_then(|context| context.window);
        Some(match (self.metadata.kind, window) {
            // Codex may not cap the limit at its context window, and would then never compact.
            (AgentKind::Codex, Some(window)) if window > 0 => limit.min(window * 9 / 10),
            _ => limit,
        })
    }

    /// How the agent would go on with this chat, to ask it what is in its context; `None` while
    /// the agent has nothing saved of it.
    pub(crate) fn context_request(&self, cx: &App) -> Option<RunRequest> {
        let id = self.saved_by_agent_as()?;
        Some(self.request_beside(Some(id), None, cx))
    }

    /// What the agent says fills the context. Asking starts a process that reads the whole chat,
    /// so it is only done again once the chat changed or the answer is old. It goes on when nobody
    /// waits for it any more.
    pub(crate) fn ask_context(
        &mut self,
        request: RunRequest,
        ask: impl FnOnce(RunRequest, &mut App) -> Task<Result<Option<ContextBreakdown>>>,
        cx: &mut Context<Self>,
    ) -> ContextAnswer {
        let context = self.context();
        let entries = self.entries().len();
        if let Some(asked) = &self.context_asked
            && asked.request == request
            && asked.context == context
            && asked.entries == entries
            && asked.at.elapsed() < CONTEXT_KEPT_FOR
            && !matches!(asked.answer.peek(), Some(Err(_)))
        {
            return asked.answer.clone();
        }
        let before = self.known_context();
        let asking = ask(request.clone(), cx);
        let answer = cx
            .background_spawn(async move {
                asking
                    .await
                    .map_err(|error| SharedString::from(error.to_string()))
            })
            .shared();
        let awaiting = answer.clone();
        self.context_asked = Some(ContextAsked {
            request,
            context,
            entries,
            at: Instant::now(),
            answer: answer.clone(),
            before,
            _awaiting: cx.background_spawn(async move {
                awaiting.await.ok();
            }),
        });
        answer
    }

    /// What the agent last said fills the context, which may have changed since.
    pub(crate) fn known_context(&self) -> Option<ContextBreakdown> {
        let asked = self.context_asked.as_ref()?;
        match asked.answer.peek() {
            Some(Ok(breakdown)) => breakdown.clone(),
            Some(Err(_)) | None => asked.before.clone(),
        }
    }

    fn saved_by_agent_as(&self) -> Option<String> {
        self.metadata
            .native_session_id
            .clone()
            .or_else(|| self.outside().map(|running| running.id.clone()))
    }

    pub(crate) fn side_questions(&self) -> &[SideQuestion] {
        &self.side_questions
    }

    pub(crate) fn close_side_questions(&mut self, cx: &mut Context<Self>) {
        self.side_questions.clear();
        cx.notify();
    }

    /// Asks the agent something beside the chat. The questions answered before go along, so one
    /// can be about them.
    pub(crate) fn ask_beside(&mut self, question: String, cx: &mut Context<Self>) {
        let resume = self.saved_by_agent_as();
        let fork = resume
            .is_none()
            .then(|| self.metadata.fork_source.clone())
            .flatten();
        let knows_the_chat = resume.is_some() || fork.is_some() || self.entries().is_empty();
        let id = self.next_side_question_id;
        self.next_side_question_id += 1;
        let (answer, asking) = if knows_the_chat {
            let history = self
                .side_questions
                .iter()
                .filter_map(|asked| match &asked.answer {
                    SideAnswer::Given(answer) => Some(agent_harness::SideExchange {
                        question: asked.question.to_string(),
                        response: answer.read(cx).source().to_string(),
                    }),
                    SideAnswer::Awaited | SideAnswer::Failed(_) => None,
                })
                .collect();
            let request = self.request_beside(resume, fork, cx);
            let harness = self.harness.clone();
            let asking = gpui_tokio::Tokio::spawn(cx, {
                let question = question.clone();
                async move { harness.side_question(request, question, history).await }
            });
            let asking = cx.spawn(async move |this, cx| {
                let answer = asking
                    .await
                    .map_err(anyhow::Error::from)
                    .and_then(|answer| answer.map_err(anyhow::Error::from));
                this.update(cx, |this, cx| {
                    let answer = match answer {
                        Ok(answer) => {
                            SideAnswer::Given(new_markdown(answer, &this.languages, cx))
                        }
                        Err(error) => SideAnswer::Failed(error.to_string().into()),
                    };
                    if let Some(asked) = this.side_questions.iter_mut().find(|asked| asked.id == id)
                    {
                        asked.answer = answer;
                        cx.notify();
                    }
                })
                .log_err();
            });
            (SideAnswer::Awaited, asking)
        } else {
            let reason = t!(
                "The agent has not saved anything of this chat yet. Ask again once it has begun to answer."
            );
            (SideAnswer::Failed(reason), Task::ready(()))
        };
        self.side_questions.push(SideQuestion {
            id,
            question: question.into(),
            answer,
            _asking: asking,
        });
        cx.notify();
    }

    /// A request to go on with a chat the agent saved, for something that must not become a part
    /// of it.
    fn request_beside(
        &self,
        resume: Option<String>,
        fork: Option<String>,
        cx: &App,
    ) -> RunRequest {
        let outside = self.outside();
        // The settings here are those for new messages; a session outside Crab has its own.
        let settings = if outside.is_some() {
            RunSettings::default()
        } else {
            self.metadata.settings.clone()
        };
        RunRequest {
            prompt: String::new(),
            attachments: Vec::new(),
            skills: Vec::new(),
            model: settings.model,
            reasoning: settings.reasoning,
            model_options: settings.options,
            cwd: self.metadata.cwd.to_string_lossy().into_owned(),
            permission: if outside.is_some() {
                settings.permission
            } else {
                self.permission()
            },
            resume,
            fork,
            auto_compact_tokens: outside
                .is_none()
                .then(|| self.auto_compact_tokens(cx))
                .flatten(),
            chrome: outside.is_none() && AgentChatSettings::get_global(cx).claude_in_chrome,
            drop_prompt: None,
            ephemeral: true,
            prompt_id: None,
        }
    }

    pub(crate) fn remote_control(&self) -> &RemoteControl {
        &self.remote_control
    }

    /// Lets the user go on with the chat on claude.ai and in the Claude app too, where it is
    /// called `name`. That needs the agent's process, so one is started for it. Says why not when
    /// it can't be.
    pub(crate) fn turn_on_remote_control(
        &mut self,
        name: Option<String>,
        cx: &mut Context<Self>,
    ) -> Result<(), SharedString> {
        if self.kind() != AgentKind::Claude {
            return Err(t!("Remote Control is only for Claude Code chats."));
        }
        if self.deleted || self.in_terminal || self.outside.is_some() {
            return Err(t!("This chat does not go on in Crab."));
        }
        let begins_as_copy = self.metadata.fork_context.is_some()
            || (self.metadata.native_session_id.is_none() && self.metadata.fork_source.is_some());
        if self.run.is_none() && begins_as_copy {
            return Err(t!("Send a message first: this copy of a chat begins with it."));
        }
        let name = name.unwrap_or_else(|| display_title(&self.metadata.title).to_string());
        self.remote_control_name = Some(name);
        self.metadata.archived_at = None;
        if self.run.is_some() {
            self.apply_remote_control(cx);
        } else {
            self.start_idle_agent(cx);
        }
        cx.notify();
        Ok(())
    }

    pub(crate) fn turn_off_remote_control(&mut self, cx: &mut Context<Self>) {
        self.remote_control_name = None;
        self.turning_on_remote_control = Task::ready(());
        match &self.run {
            Some(run) if run.remote_control.borrow().is_some() => {
                run.remote_control.send_replace(None);
            }
            _ => self.remote_control = RemoteControl::default(),
        }
        cx.notify();
    }

    /// Forgets that Remote Control was on, as the agent's process ends for good.
    fn forget_remote_control(&mut self) {
        self.remote_control_name = None;
        self.turning_on_remote_control = Task::ready(());
        self.remote_control = RemoteControl::default();
        self.keep_remote_control_of_run();
    }

    fn keep_remote_control_of_run(&mut self) {
        if let Some(run) = &self.run
            && run.remote_control.borrow().is_some()
        {
            self.remote_control_before = Some(run.remote_control.clone());
        }
    }

    /// Ends the agent's process so that the next one takes its place.
    fn leave_run(&mut self) {
        self.keep_remote_control_of_run();
        self.run = None;
    }

    /// Turns Remote Control on in the agent's process, once the one before has ended.
    fn apply_remote_control(&mut self, cx: &mut Context<Self>) {
        let Some(name) = self.remote_control_name.clone() else {
            return;
        };
        self.remote_control.state = RemoteControlState::Connecting;
        self.remote_control.problem = None;
        let before = self.remote_control_before.clone();
        self.turning_on_remote_control = cx.spawn(async move |this, cx| {
            if let Some(before) = before {
                before.closed().await;
            }
            this.update(cx, |this, _| {
                this.remote_control_before = None;
                if let Some(run) = &this.run {
                    run.remote_control.send_replace(Some(name));
                }
            })
            .log_err();
        });
    }

    /// Starts the agent with nothing to do yet.
    fn start_idle_agent(&mut self, cx: &mut Context<Self>) {
        let resume = self.metadata.native_session_id.clone();
        let mut request = self.request_beside(resume, None, cx);
        request.ephemeral = false;
        // Still to be dropped after this: the agent only saves that with the next message.
        request.drop_prompt = self.metadata.dropped_prompt.clone();
        self.restart_on_next_send = false;
        self.launch(request, cx);
    }

    /// After a message was taken back: what is written elsewhere must go to the chat as it is now.
    fn take_back_elsewhere(&mut self, cx: &mut Context<Self>) {
        if self.remote_control_name.is_some() {
            self.leave_run();
            self.start_idle_agent(cx);
        }
    }

    /// Adds a message the user wrote on claude.ai or in the Claude app. The agent has it already.
    fn hear_from_elsewhere(&mut self, text: String, cx: &mut Context<Self>) {
        if self.metadata.title.is_empty() {
            self.metadata.title = title_from(&text);
        }
        if !self.working {
            self.turn_prompts = 0;
            self.turn_prompt_id = None;
            self.begin_turn_snapshot(cx);
        }
        self.resume_working();
        // It can't be taken back here: it is no message of Crab's.
        self.turn_prompts += 1;
        self.editable_prompt = None;
        self.user_stopped = false;
        self.run_failed = false;
        self.metadata.outcome = None;
        self.metadata.dropped_prompt = None;
        self.transcript.push_user(text, Vec::new(), Vec::new());
        self.touch(cx);
        self.save_entries(cx);
    }

    pub(crate) fn is_planning(&self) -> bool {
        self.metadata.planning
    }

    /// Has Claude Code only plan, or go to work again with the mode chosen for the chat.
    pub(crate) fn set_planning(&mut self, planning: bool, cx: &mut Context<Self>) {
        if self.kind() != AgentKind::Claude || self.metadata.planning == planning {
            return;
        }
        self.metadata.planning = planning;
        self.apply_permission_now(self.permission(), cx);
        self.save_metadata(cx);
        cx.notify();
    }

    /// What the agent may do now.
    fn permission(&self) -> PermissionMode {
        if self.metadata.planning {
            PermissionMode::Plan
        } else {
            self.metadata.settings.permission
        }
    }

    /// The messages the chat can be taken back to before, newest first, with their indexes.
    pub(crate) fn rewind_points(&self) -> Vec<(usize, SharedString)> {
        if self.kind() != AgentKind::Claude || self.saved_by_agent_as().is_none() {
            return Vec::new();
        }
        self.transcript
            .entries
            .iter()
            .enumerate()
            .rev()
            .filter_map(|(index, entry)| match entry {
                Entry::User {
                    text,
                    prompt_id: Some(_),
                    undelivered: false,
                    ..
                } => Some((index, text.clone())),
                _ => None,
            })
            .collect()
    }

    /// Puts the files Claude edited since the message at `index` back, or with `dry_run` only
    /// says which those are.
    pub(crate) fn rewind_files(
        &self,
        index: usize,
        dry_run: bool,
        cx: &mut Context<Self>,
    ) -> Task<Result<Vec<String>>> {
        let (Some(Entry::User { prompt_id: Some(prompt_id), .. }), Some(resume)) =
            (self.transcript.entries.get(index), self.saved_by_agent_as())
        else {
            return Task::ready(Err(anyhow::anyhow!(t!("Claude Code does not know this message."))));
        };
        let request = self.request_beside(Some(resume), None, cx);
        let harness = self.harness.clone();
        let prompt_id = prompt_id.clone();
        let rewinding = gpui_tokio::Tokio::spawn(cx, async move {
            harness.rewind_files(request, prompt_id, dry_run).await
        });
        cx.background_spawn(async move { Ok(rewinding.await??) })
    }

    /// Takes the chat back to before the message at `index`, which is returned to be sent again.
    pub(crate) fn rewind_chat(&mut self, index: usize, cx: &mut Context<Self>) -> Option<Prompt> {
        if self.is_busy() {
            return None;
        }
        let Some(Entry::User {
            prompt_id: Some(prompt_id),
            ..
        }) = self.transcript.entries.get(index)
        else {
            return None;
        };
        // Messages that went to the agent as one can only be taken back together.
        let mut sent_as_one = self
            .transcript
            .entries
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| match entry {
                Entry::User {
                    text,
                    attachments,
                    skills,
                    prompt_id: Some(id),
                    ..
                } if id == prompt_id => Some((
                    index,
                    Prompt {
                        text: text.to_string(),
                        attachments: attachments.clone(),
                        skills: skills.clone(),
                    },
                )),
                _ => None,
            });
        let (first, mut prompt) = sent_as_one.next()?;
        for (_, more) in sent_as_one {
            prompt.merge(more);
        }
        self.metadata.dropped_prompt = Some(prompt_id.clone());
        self.transcript.entries.truncate(first);
        self.transcript.text_block_open = false;
        if self.last_user_index().is_none() && self.metadata.title == title_from(&prompt.text) {
            self.metadata.title.clear();
        }
        self.editable_prompt = None;
        self.interruption = None;
        self.run_failed = false;
        self.metadata.outcome = None;
        self.metadata.context = None;
        self.save_metadata(cx);
        self.save_entries(cx);
        self.take_back_elsewhere(cx);
        cx.notify();
        Some(prompt)
    }

    pub fn background_tasks(&self) -> &[BackgroundTask] {
        &self.background_tasks
    }

    pub fn tool_entry(&self, id: &str) -> Option<&ToolEntry> {
        std::iter::once(&self.transcript)
            .chain(self.subagents.values().map(|subagent| &subagent.transcript))
            .find_map(|transcript| transcript.tool(id))
    }

    pub fn is_compacting(&self) -> bool {
        self.working && self.compacting
    }

    pub fn can_steer(&self, prompt: &Prompt) -> bool {
        // Claude reads a slash command sent into a running turn as plain text.
        self.working
            && !(self.metadata.kind == AgentKind::Claude
                && agent_harness::leading_command(&prompt.text).is_some())
    }

    pub fn working_since(&self) -> Option<Instant> {
        self.working.then_some(self.working_since).flatten()
    }

    pub fn run_failed(&self) -> bool {
        self.run_failed
    }

    pub fn pending_questions(&self) -> &[PendingQuestion] {
        &self.pending_questions
    }

    pub fn settings(&self) -> &RunSettings {
        &self.metadata.settings
    }

    pub fn context(&self) -> Option<ContextSnapshot> {
        self.metadata.context
    }

    /// Model and effort are launch flags: a change takes effect by resuming in a new process.
    pub fn update_settings(
        &mut self,
        change: impl FnOnce(&mut RunSettings),
        cx: &mut Context<Self>,
    ) {
        if self.change_settings(change, cx) {
            cx.emit(SessionEvent::SettingsChanged);
        }
    }

    /// Like `update_settings`, but not remembered as the default for new chats.
    pub fn pin_settings(&mut self, change: impl FnOnce(&mut RunSettings), cx: &mut Context<Self>) {
        let restart_on_next_send = self.restart_on_next_send;
        self.change_settings(change, cx);
        self.restart_on_next_send = restart_on_next_send;
    }

    fn change_settings(
        &mut self,
        change: impl FnOnce(&mut RunSettings),
        cx: &mut Context<Self>,
    ) -> bool {
        let before = self.metadata.settings.clone();
        change(&mut self.metadata.settings);
        if self.metadata.settings == before {
            return false;
        }
        if self.metadata.settings.permission != before.permission {
            self.apply_permission_now(self.permission(), cx);
        }
        self.restart_on_next_send = self.run.is_some();
        self.save_metadata(cx);
        cx.notify();
        true
    }

    pub fn queue(&self) -> &[QueuedMessage] {
        &self.queue
    }

    pub fn send_message(&mut self, prompt: impl Into<Prompt>, cx: &mut Context<Self>) {
        let mut prompt = prompt.into();
        prompt.text = prompt.text.trim().to_string();
        if prompt.is_empty() || self.deleted || self.outside.is_some() || self.in_terminal {
            return;
        }
        self.metadata.archived_at = None;
        let stopping = self
            .run
            .as_ref()
            .is_some_and(|run| run.interrupt.is_cancelled());
        if self.working && self.run.is_some() && !stopping {
            if AgentChatSettings::get_global(cx).steer_while_working {
                self.deliver(prompt, cx);
            } else {
                self.enqueue(prompt, cx);
            }
            return;
        }
        if !stopping && self.has_sendable_queued() {
            self.enqueue(prompt, cx);
            if let Some(next) = self.take_next_queued() {
                self.deliver(next.prompt, cx);
            }
            return;
        }
        self.deliver(prompt, cx);
    }

    fn has_sendable_queued(&self) -> bool {
        self.queue
            .iter()
            .any(|queued| Some(queued.id) != self.editing_queued)
    }

    fn take_next_queued(&mut self) -> Option<QueuedMessage> {
        let index = self
            .queue
            .iter()
            .position(|queued| Some(queued.id) != self.editing_queued)?;
        Some(self.queue.remove(index))
    }

    fn enqueue(&mut self, prompt: Prompt, cx: &mut Context<Self>) {
        self.next_queue_id += 1;
        self.queue.push(QueuedMessage {
            id: self.next_queue_id,
            prompt,
        });
        self.save_entries(cx);
        cx.notify();
    }

    fn take_queued(&mut self, id: u64) -> Option<(usize, Prompt)> {
        let index = self.queue.iter().position(|queued| queued.id == id)?;
        if self.editing_queued == Some(id) {
            self.editing_queued = None;
        }
        Some((index, self.queue.remove(index).prompt))
    }

    pub fn steer_queued(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some((_, prompt)) = self.take_queued(id) {
            self.deliver(prompt, cx);
        }
    }

    pub fn send_queued_now(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some((_, prompt)) = self.take_queued(id) else {
            return;
        };
        if self.working
            && let Some(run) = &self.run
        {
            run.interrupt.cancel();
        }
        self.deliver(prompt, cx);
    }

    pub fn remove_queued(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.take_queued(id).is_some() {
            self.save_entries(cx);
            cx.notify();
        }
    }

    pub fn move_queued(&mut self, id: u64, to_index: usize, cx: &mut Context<Self>) {
        let Some(from) = self.queue.iter().position(|queued| queued.id == id) else {
            return;
        };
        let queued = self.queue.remove(from);
        let to_index = to_index.min(self.queue.len());
        self.queue.insert(to_index, queued);
        self.save_entries(cx);
        cx.notify();
    }

    pub fn editing_queued(&self) -> Option<u64> {
        self.editing_queued
    }

    pub fn begin_queued_edit(&mut self, id: u64, cx: &mut Context<Self>) -> Option<Prompt> {
        let queued = self.queue.iter().find(|queued| queued.id == id)?;
        let prompt = queued.prompt.clone();
        self.editing_queued = Some(id);
        cx.notify();
        Some(prompt)
    }

    pub fn finish_queued_edit(
        &mut self,
        id: u64,
        edited: Option<Prompt>,
        cx: &mut Context<Self>,
    ) {
        if self.editing_queued == Some(id) {
            self.editing_queued = None;
        }
        if let Some(prompt) = edited.filter(|prompt| !prompt.is_empty()) {
            match self.queue.iter_mut().find(|queued| queued.id == id) {
                Some(queued) => queued.prompt = prompt,
                None => self.enqueue(prompt, cx),
            }
            self.save_entries(cx);
        }
        cx.notify();
    }

    /// The last message, once the user stops its turn before the agent changed anything.
    pub fn editable_message(&self) -> Option<usize> {
        if self.editable_prompt.is_none() || self.working {
            return None;
        }
        let index = self.last_user_index()?;
        self.transcript.entries[index + 1..]
            .iter()
            .all(|entry| match entry {
                Entry::Tool(tool) => changes_nothing(&tool.call),
                _ => true,
            })
            .then_some(index)
    }

    pub fn edit_last_message(&mut self, cx: &mut Context<Self>) -> Option<Prompt> {
        let index = self.editable_message()?;
        let Some(Entry::User {
            text,
            attachments,
            skills,
            ..
        }) = self.transcript.entries.get(index)
        else {
            return None;
        };
        let prompt = Prompt {
            text: text.to_string(),
            attachments: attachments.clone(),
            skills: skills.clone(),
        };
        self.transcript.entries.truncate(index);
        self.transcript.text_block_open = false;
        self.metadata.dropped_prompt = self.editable_prompt.take();
        if self.last_user_index().is_none() && self.metadata.title == title_from(&prompt.text) {
            self.metadata.title.clear();
        }
        self.save_metadata(cx);
        self.save_entries(cx);
        self.take_back_elsewhere(cx);
        cx.notify();
        Some(prompt)
    }

    fn last_user_index(&self) -> Option<usize> {
        self.transcript
            .entries
            .iter()
            .rposition(|entry| matches!(entry, Entry::User { .. }))
    }

    pub fn retry_undelivered(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(Entry::User {
            text,
            attachments,
            skills,
            undelivered: true,
            ..
        }) = self.transcript.entries.get(index)
        else {
            return;
        };
        let prompt = Prompt {
            text: text.to_string(),
            attachments: attachments.clone(),
            skills: skills.clone(),
        };
        let notices = self.transcript.entries[index + 1..]
            .iter()
            .take_while(|entry| matches!(entry, Entry::Notice { is_error: true, .. }))
            .count();
        self.transcript.entries.drain(index..=index + notices);
        self.send_message(prompt, cx);
    }

    fn deliver(&mut self, prompt: Prompt, cx: &mut Context<Self>) {
        let stopping = self
            .run
            .as_ref()
            .is_some_and(|run| run.interrupt.is_cancelled());
        let is_command = |prompt: &Prompt| agent_harness::leading_command(&prompt.text).is_some();
        let steering_command = self.run.is_some() && !stopping && !self.can_steer(&prompt);
        // Merging would turn the other message into the command's arguments.
        let merging_command = stopping
            && self
                .prompt_after_stop
                .as_ref()
                .is_some_and(|pending| is_command(pending) || is_command(&prompt));
        if self.working && (steering_command || merging_command) {
            self.next_queue_id += 1;
            self.queue.insert(
                0,
                QueuedMessage {
                    id: self.next_queue_id,
                    prompt,
                },
            );
            self.save_entries(cx);
            cx.notify();
            return;
        }
        self.user_stopped = false;
        self.editable_prompt = None;
        let new_turn = !self.working;
        if (self.restart_on_next_send || self.metadata.dropped_prompt.is_some()) && !self.working {
            self.leave_run();
            self.restart_on_next_send = false;
        }
        if self.metadata.title.is_empty() {
            self.metadata.title = title_from(&prompt.text);
        }
        // What was written since the agent was stopped goes to it as one message.
        let prompt_id = (self.kind() == AgentKind::Claude).then(|| {
            self.prompt_after_stop
                .as_ref()
                .and_then(|_| self.last_prompt_id())
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string())
        });
        self.transcript.push_user(
            prompt.text.clone(),
            prompt.attachments.clone(),
            prompt.skills.clone(),
        );
        if let Some(Entry::User { prompt_id: saved_as, .. }) = self.transcript.entries.last_mut() {
            *saved_as = prompt_id.clone();
        }
        if !self.working {
            self.working_since = Some(Instant::now());
        }
        self.working = true;
        self.run_failed = false;
        self.interruption = None;
        self.metadata.outcome = None;
        self.touch(cx);

        if let Some(run) = &self.run {
            if run.interrupt.is_cancelled() {
                match &mut self.prompt_after_stop {
                    Some(pending) => pending.merge(prompt),
                    None => self.prompt_after_stop = Some(prompt),
                }
                cx.notify();
                return;
            }
            let steer = SteerMessage {
                prompt: prompt.text.clone(),
                message_id: prompt_id,
                attachments: attachment_paths(&prompt.attachments),
                skills: prompt.skills.clone(),
            };
            if run.steering.try_send(steer).is_ok() {
                if new_turn {
                    self.turn_prompts = 1;
                    self.turn_prompt_id = None;
                } else {
                    self.turn_prompts += 1;
                }
                cx.notify();
                return;
            }
            self.leave_run();
        }
        self.start_run(prompt, cx);
    }

    /// The agent begins a chat of its own from here, which knows none of the messages before this
    /// one by their ids.
    fn forget_earlier_prompt_ids(&mut self) {
        let last = self.last_prompt_id();
        for entry in &mut self.transcript.entries {
            if let Entry::User { prompt_id, .. } = entry
                && *prompt_id != last
            {
                *prompt_id = None;
            }
        }
    }

    fn last_prompt_id(&self) -> Option<String> {
        self.transcript
            .entries
            .iter()
            .rev()
            .find_map(|entry| match entry {
                Entry::User { prompt_id, .. } => Some(prompt_id.clone()),
                _ => None,
            })
            .flatten()
    }

    pub fn stop(&mut self, cx: &mut Context<Self>) {
        if self.outside.is_some() {
            return;
        }
        self.prompt_after_stop = None;
        self.user_stopped = true;
        self.stops_process = self.run.is_some();
        match &self.run {
            Some(run) => run.interrupt.cancel(),
            None => {
                self.working = false;
                cx.notify();
            }
        }
    }

    pub fn answer(&mut self, id: &str, answers: Vec<UserInputAnswer>, cx: &mut Context<Self>) {
        let Some(index) = self
            .pending_questions
            .iter()
            .position(|pending| pending.id() == id)
        else {
            return;
        };
        let mut pending = self.pending_questions.remove(index);
        cx.dismiss_system_notification(&self.metadata.id);
        if let Some(responder) = pending.responder.take()
            && responder.send(answers).is_err()
        {
            log::debug!("agent stopped waiting for an answer");
        }
        cx.notify();
    }

    fn apply_permission_now(&mut self, permission: PermissionMode, cx: &mut Context<Self>) {
        if let Some(run) = &self.run {
            run.permission.send_replace(permission);
        }
        if self.skips_prompts() {
            let waiting: Vec<String> = self
                .pending_questions
                .iter()
                .filter(|pending| pending.is_tool_permission())
                .map(|pending| pending.id().to_string())
                .collect();
            for id in waiting {
                self.answer_permission(&id, true, cx);
            }
        } else if self.working && self.kind() != AgentKind::Claude {
            let notice = i18n::format(
                SharedString::new_static(KEEPS_LIMITS_NOTICE),
                &[("agent", &self.kind().label())],
            );
            self.push_notice(notice.to_string(), false, cx);
        }
    }

    fn skips_prompts(&self) -> bool {
        self.permission()
            .for_harness(self.kind().harness_id())
            .skips_prompts()
    }

    pub fn answer_permission(&mut self, id: &str, allow: bool, cx: &mut Context<Self>) {
        let Some(pending) = self
            .pending_questions
            .iter()
            .find(|pending| pending.id() == id)
        else {
            return;
        };
        let label = if allow {
            agent_harness::claude::PERMISSION_ALLOW
        } else {
            agent_harness::claude::PERMISSION_DENY
        };
        let answers = pending
            .questions
            .iter()
            .map(|question| UserInputAnswer {
                question_id: question.id.clone(),
                labels: vec![label.to_string()],
            })
            .collect();
        self.answer(id, answers, cx);
    }

    /// Only chats with their own worktree are recorded: elsewhere the changes could be the user's.
    fn begin_turn_snapshot(&mut self, cx: &mut Context<Self>) {
        if self.turn_snapshot.is_some() || self.metadata.cwd == self.metadata.project_root() {
            return;
        }
        let worktree = self.metadata.cwd.clone();
        let id = self.metadata.id.clone();
        let chat_base_commit = self.metadata.base_commit.clone();
        let started_at = now();
        let snapshot = cx
            .background_spawn(async move {
                turn_history::begin_turn(&worktree, &id, chat_base_commit.as_deref(), started_at)
                    .await
                    .log_err()
            })
            .shared();
        self.turn_snapshot = Some((started_at, snapshot));
    }

    fn end_turn_snapshot(&mut self, cx: &mut Context<Self>) {
        let Some((started_at, base)) = self.turn_snapshot.take() else {
            return;
        };
        if self.deleted {
            return;
        }
        let worktree = self.metadata.cwd.clone();
        let directory = self.directory.clone();
        let id = self.metadata.id.clone();
        let previous = std::mem::replace(&mut self.turn_history_task, Task::ready(()));
        self.turn_history_task = cx.spawn(async move |this, cx| {
            let recorded = cx
                .background_spawn(async move {
                    previous.await;
                    let base_commit = base.await?;
                    turn_history::record_turn(&directory, &id, &worktree, started_at, base_commit)
                        .await
                        .log_err()
                })
                .await;
            if recorded.is_some() {
                this.update(cx, |this, cx| this.reload_turn_edits(cx)).ok();
            }
        });
    }

    fn start_run(&mut self, prompt: Prompt, cx: &mut Context<Self>) {
        self.begin_turn_snapshot(cx);
        self.restart_on_next_send = false;
        self.turn_prompts = 1;
        self.turn_prompt_id = None;
        let drop_prompt = self.metadata.dropped_prompt.take();
        if drop_prompt.is_some() {
            self.save_metadata(cx);
        }
        if self.metadata.native_session_id.is_none() {
            self.metadata.context = None;
        }
        let fork = self
            .metadata
            .native_session_id
            .is_none()
            .then(|| self.metadata.fork_source.clone())
            .flatten();
        self.native_fork_prompt = fork.is_some().then(|| prompt.clone());
        self.native_fork_errors.clear();
        if fork.is_some() || self.metadata.fork_context.is_some() {
            self.forget_earlier_prompt_ids();
        }
        let text = match self.metadata.fork_context.take() {
            context if fork.is_some() => {
                self.metadata.fork_context = context;
                prompt.text.clone()
            }
            Some(context) if agent_harness::leading_command(&prompt.text).is_none() => {
                self.save_metadata(cx);
                format!(
                    "Continue this conversation using the following prior conversation as context.\n<conversation>\n{context}\n</conversation>\n\n{}",
                    prompt.text
                )
            }
            context => {
                self.metadata.fork_context = context;
                prompt.text.clone()
            }
        };
        let settings = self.metadata.settings.clone();
        let request = RunRequest {
            prompt: text,
            attachments: attachment_paths(&prompt.attachments),
            skills: prompt.skills.clone(),
            model: settings.model,
            reasoning: settings.reasoning,
            model_options: settings.options,
            cwd: self.metadata.cwd.to_string_lossy().into_owned(),
            permission: self.permission(),
            resume: self.metadata.native_session_id.clone(),
            fork,
            auto_compact_tokens: self.auto_compact_tokens(cx),
            chrome: AgentChatSettings::get_global(cx).claude_in_chrome,
            drop_prompt,
            ephemeral: false,
            prompt_id: self.last_prompt_id(),
        };
        self.launch(request, cx);
    }

    fn launch(&mut self, request: RunRequest, cx: &mut Context<Self>) {
        let harness = self.harness.clone();
        let (steering_tx, steering_rx) = tokio::sync::mpsc::channel(32);
        let interrupt = CancellationToken::new();
        let (permission_tx, permission_rx) = tokio::sync::watch::channel(request.permission);
        let (remote_control_tx, remote_control_rx) = tokio::sync::watch::channel(None);
        let (question_tx, question_rx) = futures::channel::mpsc::unbounded::<(
            Vec<UserInputQuestion>,
            tokio::sync::oneshot::Sender<Vec<UserInputAnswer>>,
        )>();
        let controls = RunControls {
            request_input: Box::new(move |questions| {
                let (answer_tx, answer_rx) = tokio::sync::oneshot::channel();
                if question_tx.unbounded_send((questions, answer_tx)).is_err() {
                    log::debug!("agent asked a question after its chat closed");
                }
                answer_rx
            }),
            steering: steering_rx,
            interrupt: interrupt.clone(),
            permission: permission_rx,
            remote_control: remote_control_rx,
        };

        let run = spawn_agent_work(cx, async move { harness.run(request, controls).await });
        let events = cx.spawn(async move |this, cx| {
            let stream = match run.await {
                Ok(Ok(stream)) => stream,
                Ok(Err(error)) => {
                    this.update(cx, |this, cx| this.fail_run(error.to_string(), cx))
                        .log_err();
                    return;
                }
                Err(error) => {
                    this.update(cx, |this, cx| this.fail_run(error.to_string(), cx))
                        .log_err();
                    return;
                }
            };
            let events = stream
                .map(RunInput::Event)
                .chain(futures::stream::iter([RunInput::Ended]));
            let questions = question_rx.map(|(questions, responder)| RunInput::Question {
                questions,
                responder,
            });
            let mut inputs = futures::stream::select(events, questions);
            while let Some(input) = inputs.next().await {
                let update = match input {
                    RunInput::Event(Ok(event)) => {
                        this.update(cx, |this, cx| this.apply_event(event, cx))
                    }
                    RunInput::Event(Err(error)) => {
                        this.update(cx, |this, cx| this.push_notice(error.to_string(), true, cx))
                    }
                    RunInput::Question {
                        questions,
                        responder,
                    } => this.update(cx, |this, cx| this.push_question(questions, responder, cx)),
                    RunInput::Ended => break,
                };
                if update.is_err() {
                    return;
                }
            }
            this.update(cx, |this, cx| this.run_ended(cx)).log_err();
        });
        self.run = Some(ActiveRun {
            steering: steering_tx,
            interrupt,
            permission: permission_tx,
            remote_control: Arc::new(remote_control_tx),
            _events: events,
        });
        self.stops_process = false;
        self.apply_remote_control(cx);
        cx.notify();
    }

    fn fail_run(&mut self, message: String, cx: &mut Context<Self>) {
        if self.native_fork_pending() {
            log::warn!(
                "native fork failed, sending the conversation as context instead: {message}"
            );
            self.native_fork_failed = true;
            self.run_ended(cx);
            return;
        }
        if !self.working && self.remote_control_name.is_some() {
            // It was only started for Remote Control: no message is lost, and no turn ends.
            self.forget_remote_control();
            self.push_notice(message, true, cx);
            self.run_ended(cx);
            return;
        }
        self.run_failed = true;
        if let Some(Entry::User { undelivered, .. }) = self.transcript.entries.last_mut() {
            *undelivered = true;
        }
        self.push_notice(message, true, cx);
        self.run_ended(cx);
        // The agent never ran (it is not installed, say): whoever waits on the turn, a workflow
        // task among them, learns it ended with an error rather than waiting for ever.
        self.metadata.outcome = Some(ChatOutcome::Errored);
        cx.emit(SessionEvent::Finished { errored: true });
    }

    /// The text of the latest error shown in the chat, if any.
    pub(crate) fn last_error(&self) -> Option<String> {
        self.transcript.entries.iter().rev().find_map(|entry| match entry {
            Entry::Notice {
                text,
                is_error: true,
            } => Some(text.to_string()),
            _ => None,
        })
    }

    fn native_fork_pending(&self) -> bool {
        self.native_fork_prompt.is_some() && self.metadata.native_session_id.is_none()
    }

    fn run_ended(&mut self, cx: &mut Context<Self>) {
        self.end_turn_snapshot(cx);
        self.leave_run();
        let was_stopped = std::mem::take(&mut self.stops_process);
        self.subagent_watch.cut_off |= self.has_background_subagents();
        self.background_tasks.clear();
        self.known_tasks.clear();
        self.pending_questions.clear();
        self.cancel_running_tools();
        for subagent in self.subagents.values_mut() {
            subagent.transcript.cancel_running_tools();
            if subagent.status.is_none() {
                subagent.end(DoneStatus::Interrupted);
            }
        }
        self.save_entries(cx);
        if std::mem::take(&mut self.native_fork_failed)
            && let Some(prompt) = self.native_fork_prompt.take()
            && !self.deleted
        {
            self.native_fork_errors.clear();
            self.metadata.fork_source = None;
            self.save_metadata(cx);
            self.working = true;
            self.start_run(prompt, cx);
            cx.notify();
            return;
        }
        match self.prompt_after_stop.take() {
            Some(prompt) if !self.deleted => {
                self.working = true;
                self.working_since = Some(Instant::now());
                self.start_run(prompt, cx);
            }
            _ => {
                self.working = false;
                if !self.user_stopped {
                    self.send_next_queued(cx);
                }
            }
        }
        if self.run.is_none() && self.remote_control_name.is_some() && !self.deleted {
            if was_stopped {
                self.start_idle_agent(cx);
            } else {
                // Not again by itself: it could end the same way for ever.
                self.forget_remote_control();
                self.push_notice(
                    n!("Claude Code ended, and Remote Control with it.").into(),
                    true,
                    cx,
                );
            }
        }
        cx.notify();
    }

    fn send_next_queued(&mut self, cx: &mut Context<Self>) {
        if self.working || self.deleted || self.queue_waits() {
            return;
        }
        if let Some(next) = self.take_next_queued() {
            self.deliver(next.prompt, cx);
        }
    }

    fn close_for_deletion(&mut self, cx: &mut Context<Self>) -> Vec<Task<()>> {
        self.deleted = true;
        self.forget_remote_control();
        self.run = None;
        self.prompt_after_stop = None;
        self.pending_questions.clear();
        self.working = false;
        cx.notify();
        vec![
            std::mem::replace(&mut self.save_metadata_task, Task::ready(())),
            std::mem::replace(&mut self.save_entries_task, Task::ready(())),
        ]
    }

    fn push_question(
        &mut self,
        questions: Vec<UserInputQuestion>,
        responder: tokio::sync::oneshot::Sender<Vec<UserInputAnswer>>,
        cx: &mut Context<Self>,
    ) {
        if questions.is_empty() {
            if responder.send(Vec::new()).is_err() {
                log::debug!("agent stopped waiting for an answer");
            }
            return;
        }
        // Answered elsewhere already: word of that can overtake the question.
        if responder.is_closed() {
            return;
        }
        let pending = PendingQuestion {
            questions,
            responder: Some(responder),
        };
        // The harness may have asked just before the switch to a mode that skips prompts.
        let approve = pending.is_tool_permission() && self.skips_prompts();
        let id = pending.id().to_string();
        self.pending_questions.push(pending);
        if approve {
            self.answer_permission(&id, true, cx);
            return;
        }
        cx.emit(SessionEvent::NeedsInput);
        cx.notify();
    }

    fn apply_event(&mut self, event: AgentEvent, cx: &mut Context<Self>) {
        match event {
            AgentEvent::SessionStarted { session_id, .. } => {
                if !session_id.is_empty() {
                    self.set_native_session_id(session_id, cx);
                }
            }
            AgentEvent::PermissionModeReported { mode } => {
                let asked_for_auto = self.metadata.kind == AgentKind::Claude
                    && self.permission() == PermissionMode::Auto;
                if asked_for_auto && mode != "auto" && !self.noticed_auto_unavailable {
                    self.noticed_auto_unavailable = true;
                    self.push_notice(
                        n!(
                            "Auto mode isn't available here, so Claude will ask before acting. It's off with fast mode, and on some plans and models."
                        )
                        .into(),
                        false,
                        cx,
                    );
                }
            }
            AgentEvent::TextDelta { text } => {
                self.resume_working();
                self.append_text(&text, false, cx)
            }
            AgentEvent::ReasoningDelta { text } => {
                self.resume_working();
                self.append_text(&text, true, cx)
            }
            AgentEvent::AssistantMessageCompleted { .. } => self.transcript.text_block_open = false,
            AgentEvent::Steered { .. } => {
                self.transcript.text_block_open = false;
                self.resume_working();
            }
            AgentEvent::ToolCall { id, call } => {
                self.resume_working();
                if call.is_subagent_spawn() {
                    self.subagents.entry(id.clone()).or_insert_with(Subagent::new);
                }
                self.transcript.start_tool(id, call);
                self.save_entries(cx);
            }
            AgentEvent::ToolResult {
                id,
                is_error,
                output,
                diff,
            } => {
                self.transcript.finish_tool(&id, is_error, output, diff);
                self.save_entries(cx);
                if !is_error {
                    self.follow_plan_mode(&id, cx);
                }
            }
            AgentEvent::RemoteControlChanged(now) => {
                // Until it is off, an answer to an earlier request may still come.
                if self.remote_control_name.is_some() || now.state != RemoteControlState::Connecting {
                    self.remote_control = now;
                }
                if self.remote_control.state == RemoteControlState::Failed {
                    self.remote_control_name = None;
                }
            }
            AgentEvent::UserMessage { text } => self.hear_from_elsewhere(text, cx),
            AgentEvent::InputResolved { .. } => self.pending_questions.retain(|pending| {
                pending
                    .responder
                    .as_ref()
                    .is_some_and(|responder| !responder.is_closed())
            }),
            AgentEvent::Error { message } if self.native_fork_pending() => {
                self.native_fork_errors.push(message);
            }
            AgentEvent::Error { message } => self.push_notice(message, true, cx),
            AgentEvent::Interruption(interruption) => self.interruption = Some(interruption),
            AgentEvent::Done {
                status: DoneStatus::Errored,
                error,
                ..
            } if self.native_fork_pending() => {
                log::warn!(
                    "native fork failed, sending the conversation as context instead: {error:?} {:?}",
                    self.native_fork_errors
                );
                self.native_fork_failed = true;
            }
            AgentEvent::Done {
                status,
                error,
                session_id,
                ..
            } => {
                if let Some(session_id) = session_id.filter(|id| !id.is_empty()) {
                    self.set_native_session_id(session_id, cx);
                }
                self.working = self.prompt_after_stop.is_some();
                self.compacting = false;
                self.transcript.text_block_open = false;
                self.cancel_running_tools();
                match status {
                    DoneStatus::Completed => {
                        self.metadata.outcome = Some(ChatOutcome::Completed);
                        self.metadata.unseen = true;
                        cx.emit(SessionEvent::Finished { errored: false });
                    }
                    DoneStatus::Interrupted => {
                        if self.user_stopped {
                            cx.emit(SessionEvent::Stopped);
                        }
                        if self.user_stopped && self.turn_prompts == 1 {
                            self.editable_prompt = self.turn_prompt_id.clone();
                        }
                    }
                    DoneStatus::Errored => {
                        self.run_failed = true;
                        self.metadata.outcome = Some(ChatOutcome::Errored);
                        self.metadata.unseen = true;
                        // The error first, so those told of the end can read it.
                        self.push_notice(
                            error.unwrap_or_else(|| n!("The agent stopped with an error.").into()),
                            true,
                            cx,
                        );
                        cx.emit(SessionEvent::Finished { errored: true });
                    }
                }
                self.touch(cx);
                if status != DoneStatus::Interrupted {
                    self.send_next_queued(cx);
                }
            }
            AgentEvent::PromptRecorded { id } => {
                self.turn_prompt_id.get_or_insert(id);
            }
            AgentEvent::TitleChanged { title } => self.adopt_agent_title(&title, cx),
            AgentEvent::GeneratedImage { path, .. } => {
                self.transcript.text_block_open = false;
                self.transcript.entries.push(Entry::Image { path: path.into() });
                self.save_entries(cx);
            }
            AgentEvent::Compacting { active } => {
                if active {
                    self.resume_working();
                }
                self.compacting = active;
            }
            AgentEvent::TaskStarted {
                task_id,
                tool_use_id,
                kind,
                description,
            } => {
                let started_at = self
                    .known_tasks
                    .get(&task_id)
                    .or_else(|| {
                        self.background_tasks
                            .iter()
                            .find(|task| task.task_id == task_id)
                    })
                    .map_or_else(Instant::now, |task| task.started_at);
                if let Some(live) = self
                    .background_tasks
                    .iter_mut()
                    .find(|task| task.task_id == task_id)
                {
                    if live.tool_use_id.is_none() {
                        live.tool_use_id = tool_use_id.clone();
                    }
                    if live.description.trim().is_empty() {
                        live.description = description.clone();
                    }
                }
                self.known_tasks.insert(
                    task_id.clone(),
                    BackgroundTask {
                        task_id,
                        tool_use_id,
                        kind,
                        description,
                        started_at,
                    },
                );
            }
            AgentEvent::TaskFinished { task_id, .. } => {
                self.known_tasks.remove(&task_id);
                self.background_tasks.retain(|task| task.task_id != task_id);
            }
            AgentEvent::BackgroundTasksChanged { tasks } => {
                let previous = std::mem::take(&mut self.background_tasks);
                self.background_tasks = tasks
                    .into_iter()
                    .map(|info| {
                        let known = self
                            .known_tasks
                            .get(&info.task_id)
                            .or_else(|| previous.iter().find(|task| task.task_id == info.task_id));
                        BackgroundTask {
                            tool_use_id: known.and_then(|task| task.tool_use_id.clone()),
                            started_at: known.map_or_else(Instant::now, |task| task.started_at),
                            description: if info.description.trim().is_empty() {
                                known.map(|task| task.description.clone()).unwrap_or_default()
                            } else {
                                info.description
                            },
                            kind: info.kind,
                            task_id: info.task_id,
                        }
                    })
                    .collect();
                self.subagent_watch.started |= self.has_background_subagents();
            }
            AgentEvent::Compacted { tokens, manual } => {
                self.compacting = false;
                // After /compact the Claude process keeps the old history in memory; a resume loads the new one.
                if manual && self.metadata.kind == AgentKind::Claude {
                    self.restart_on_next_send = true;
                    self.last_cost_total = None;
                }
                let mut context = self.metadata.context.unwrap_or_default();
                if context.tokens != tokens {
                    context.tokens = tokens;
                    self.metadata.context = Some(context);
                    self.save_metadata(cx);
                }
                self.push_notice(n!("Context compacted.").into(), false, cx);
            }
            AgentEvent::ContextUsage { tokens, window } => {
                let mut context = self.metadata.context.unwrap_or_default();
                if tokens.is_some() {
                    context.tokens = tokens;
                }
                if let Some(window) = window.filter(|window| *window > 0) {
                    context.window = Some(window);
                }
                if self.metadata.context != Some(context) {
                    self.metadata.context = Some(context);
                    self.save_metadata(cx);
                }
            }
            AgentEvent::Usage {
                input_tokens,
                output_tokens,
            } => {
                self.metadata.spent.input_tokens += input_tokens;
                self.metadata.spent.output_tokens += output_tokens;
                self.save_metadata(cx);
            }
            AgentEvent::Cost { total_micro_usd } => {
                let growth = match self.last_cost_total {
                    Some(last) if total_micro_usd >= last => total_micro_usd - last,
                    _ => total_micro_usd,
                };
                self.last_cost_total = Some(total_micro_usd);
                if growth > 0 {
                    self.metadata.spent.micro_usd += growth;
                    self.save_metadata(cx);
                }
            }
            AgentEvent::AvailableCommands { .. }
            | AgentEvent::InputRequested { .. }
            | AgentEvent::HappenedAt { .. }
            | AgentEvent::ModelReported { .. } => {}
            AgentEvent::Subagent {
                parent_tool_use_id,
                event,
            } => self.apply_subagent_event(parent_tool_use_id, *event, cx),
        }
        cx.notify();
    }

    /// Planning ends with the approval of a plan, wherever the user gave it, and Claude can begin
    /// to plan by itself.
    fn follow_plan_mode(&mut self, tool_id: &str, cx: &mut Context<Self>) {
        let Some(ToolCall::Unknown { name, .. }) = self.tool_entry(tool_id).map(|tool| &tool.call)
        else {
            return;
        };
        let planning = match name.as_str() {
            agent_harness::claude::ENTER_PLAN_TOOL => true,
            agent_harness::claude::PLAN_TOOL => false,
            _ => return,
        };
        self.metadata.planning = planning;
        // Claude Code goes back to a mode of its own choice after a plan.
        self.apply_permission_now(self.permission(), cx);
        self.save_metadata(cx);
    }

    /// The agent can start a turn on its own after a background command or subagent finishes.
    fn resume_working(&mut self) {
        if !self.working {
            self.interruption = None;
            self.editable_prompt = None;
            self.working = true;
            self.working_since = Some(Instant::now());
        }
    }

    fn apply_subagent_event(&mut self, parent: String, event: AgentEvent, cx: &mut Context<Self>) {
        let languages = self.languages.clone();
        let subagent = self.subagents.entry(parent).or_insert_with(Subagent::new);
        let transcript = &mut subagent.transcript;
        match event {
            AgentEvent::HappenedAt { at_ms } => transcript.clock = Clock::At(at_ms),
            AgentEvent::UserMessage { text } => {
                // Claude Code may say the prompt it was started with again.
                let is_opening = matches!(
                    transcript.entries.as_slice(),
                    [Entry::User { text: opening, .. }] if opening.trim() == text.trim()
                );
                if is_opening {
                    return;
                }
                transcript.push_user(text, Vec::new(), Vec::new())
            }
            AgentEvent::TextDelta { text } => transcript.append_text(&text, false, &languages, cx),
            AgentEvent::ReasoningDelta { text } => {
                transcript.append_text(&text, true, &languages, cx)
            }
            AgentEvent::AssistantMessageCompleted { .. } | AgentEvent::Steered { .. } => {
                transcript.text_block_open = false
            }
            AgentEvent::ToolCall { id, call } => transcript.start_tool(id, call),
            AgentEvent::ToolResult {
                id,
                is_error,
                output,
                diff,
            } => transcript.finish_tool(&id, is_error, output, diff),
            AgentEvent::Error { message } => transcript.push_notice(message, true),
            AgentEvent::ContextUsage {
                tokens: Some(tokens),
                ..
            } => subagent.tokens = Some(tokens),
            AgentEvent::ModelReported { model } => {
                if subagent.model.as_ref() == Some(&model) {
                    return;
                }
                subagent.model = Some(model);
            }
            AgentEvent::Done { status, error, .. } => {
                transcript.cancel_running_tools();
                transcript.text_block_open = false;
                if let Some(error) = error.filter(|_| status == DoneStatus::Errored) {
                    transcript.push_notice(error, true);
                }
                subagent.end(status);
            }
            AgentEvent::Subagent {
                parent_tool_use_id,
                event,
            } => return self.apply_subagent_event(parent_tool_use_id, *event, cx),
            _ => return,
        }
        self.save_entries(cx);
    }

    fn load_external_history(
        &mut self,
        events: Vec<AgentEvent>,
        source: String,
        cx: &mut Context<Self>,
    ) {
        let notice = i18n::format(
            SharedString::new_static(CONTINUED_NOTICE),
            &[("source", &source)],
        );
        self.load_history(events, notice, cx);
        self.metadata.fork_context = fork_context(&self.transcript.serialize(cx));
        self.save_metadata(cx);
    }

    /// Fills the chat with what was said before Crab had it, and says so with `notice`.
    fn load_history(
        &mut self,
        events: Vec<AgentEvent>,
        notice: SharedString,
        cx: &mut Context<Self>,
    ) {
        self.replay(events, cx);
        self.cancel_running_tools();
        for subagent in self.subagents.values_mut() {
            subagent.transcript.cancel_running_tools();
            subagent.status.get_or_insert(DoneStatus::Completed);
        }
        self.end_replay();
        self.transcript.push_notice(notice.to_string(), false);
        self.save_metadata(cx);
        self.save_entries(cx);
        cx.notify();
    }

    /// Adds what the agent's own files say. [`Self::end_replay`] must follow before anything
    /// that happens now is added.
    fn replay(&mut self, events: Vec<AgentEvent>, cx: &mut Context<Self>) {
        let languages = self.languages.clone();
        self.transcript.stop_clock();
        for event in events {
            let transcript = &mut self.transcript;
            match event {
                AgentEvent::HappenedAt { at_ms } => transcript.clock = Clock::At(at_ms),
                AgentEvent::ContextUsage { tokens, window } => {
                    let known = self.metadata.context.unwrap_or_default();
                    self.metadata.context = Some(ContextSnapshot {
                        tokens: tokens.or(known.tokens),
                        window: window.or(known.window),
                    });
                }
                AgentEvent::UserMessage { text } => {
                    transcript.push_user(text, Vec::new(), Vec::new())
                }
                AgentEvent::TextDelta { text } => {
                    transcript.append_text(&text, false, &languages, cx)
                }
                AgentEvent::ReasoningDelta { text } => {
                    transcript.append_text(&text, true, &languages, cx)
                }
                AgentEvent::AssistantMessageCompleted { .. } => transcript.text_block_open = false,
                AgentEvent::ToolCall { id, call } => transcript.start_tool(id, call),
                AgentEvent::ToolResult {
                    id,
                    is_error,
                    output,
                    diff,
                } => transcript.finish_tool(&id, is_error, output, diff),
                AgentEvent::Error { message } => transcript.push_notice(message, true),
                AgentEvent::Subagent {
                    mut parent_tool_use_id,
                    mut event,
                } => {
                    while let AgentEvent::Subagent {
                        parent_tool_use_id: nested_id,
                        event: nested,
                    } = *event
                    {
                        parent_tool_use_id = nested_id;
                        event = nested;
                    }
                    self.subagents
                        .entry(parent_tool_use_id.clone())
                        .or_insert_with(Subagent::new)
                        .transcript
                        .stop_clock();
                    self.apply_subagent_event(parent_tool_use_id, *event, cx)
                }
                _ => {}
            }
        }
    }

    fn end_replay(&mut self) {
        self.transcript.clock = Clock::Now;
        for subagent in self.subagents.values_mut() {
            subagent.transcript.clock = Clock::Now;
        }
    }

    fn append_text(&mut self, text: &str, thinking: bool, cx: &mut Context<Self>) {
        let languages = self.languages.clone();
        self.transcript.append_text(text, thinking, &languages, cx);
        self.save_entries(cx);
    }

    fn push_notice(&mut self, text: String, is_error: bool, cx: &mut Context<Self>) {
        self.transcript.push_notice(text, is_error);
        self.save_entries(cx);
        cx.notify();
    }

    fn cancel_running_tools(&mut self) {
        self.transcript.cancel_running_tools();
    }

    /// Replaces the title taken from the first message, but never one the user typed.
    fn adopt_agent_title(&mut self, title: &str, cx: &mut Context<Self>) {
        let first_prompt = self
            .transcript
            .entries
            .iter()
            .find_map(|entry| match entry {
                Entry::User { text, .. } => Some(text),
                _ => None,
            });
        if !first_prompt.is_some_and(|text| self.metadata.title == title_from(text)) {
            return;
        }
        let title = title_from(title);
        if title.is_empty() || title == self.metadata.title {
            return;
        }
        self.metadata.title = title;
        self.save_metadata(cx);
    }

    fn set_native_session_id(&mut self, session_id: String, cx: &mut Context<Self>) {
        if self.metadata.native_session_id.as_deref() != Some(session_id.as_str()) {
            self.metadata.native_session_id = Some(session_id);
            self.metadata.agent_session_removed = false;
            if self.native_fork_prompt.take().is_some() {
                self.metadata.fork_source = None;
                self.metadata.fork_context = None;
                for message in std::mem::take(&mut self.native_fork_errors) {
                    self.push_notice(message, true, cx);
                }
            }
            self.save_metadata(cx);
        }
    }

    pub(crate) fn touch(&mut self, cx: &mut Context<Self>) {
        self.metadata.updated_at = now();
        self.save_metadata(cx);
        self.save_entries(cx);
    }

    fn saved_transcript(&self, cx: &App) -> SavedTranscript {
        let mut subagents: Vec<SavedSubagent> = self
            .subagents
            .iter()
            .map(|(id, subagent)| SavedSubagent {
                id: id.clone(),
                entries: subagent.transcript.serialize(cx),
                status: subagent.status,
                ended_at: subagent.ended_at,
                tokens: subagent.tokens,
                model: subagent.model.clone(),
            })
            .collect();
        subagents.sort_by(|left, right| left.id.cmp(&right.id));
        SavedTranscript::Current {
            entries: self.transcript.serialize(cx),
            subagents,
            queue: self.queue.iter().map(|queued| (&queued.prompt).into()).collect(),
        }
    }

    fn save_metadata(&mut self, cx: &mut Context<Self>) {
        if self.deleted || self.outside.is_some() {
            return;
        }
        cx.emit(SessionEvent::MetadataChanged);
        let metadata = self.metadata.clone();
        let directory = self.directory.clone();
        let previous_save = std::mem::replace(&mut self.save_metadata_task, Task::ready(()));
        self.save_metadata_task = cx.background_spawn(async move {
            previous_save.await;
            let path = metadata_path(&directory, &metadata.id);
            serde_json::to_vec_pretty(&metadata)
                .map_err(anyhow::Error::from)
                .and_then(|json| write_atomically(&path, &json))
                .log_err();
        });
    }

    fn save_entries(&mut self, cx: &mut Context<Self>) {
        if self.deleted || self.outside.is_some() {
            return;
        }
        let now = cx.background_executor().now();
        let unsaved_since = *self.entries_unsaved_since.get_or_insert(now);
        // An agent that keeps writing would otherwise put this off for as long as it runs.
        let delay =
            SAVE_DEBOUNCE.min(SAVE_AT_LATEST.saturating_sub(now.duration_since(unsaved_since)));
        self.save_entries_task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let Some(unsaved) = this
                .update(cx, |this, cx| this.take_unsaved_entries(cx))
                .log_err()
                .flatten()
            else {
                return;
            };
            cx.background_spawn(async move { unsaved.save().log_err() })
                .await;
        });
    }

    fn take_unsaved_entries(&mut self, cx: &App) -> Option<UnsavedEntries> {
        self.entries_unsaved_since.take()?;
        (!self.deleted).then(|| UnsavedEntries {
            path: entries_path(&self.directory, &self.metadata.id),
            transcript: self.saved_transcript(cx),
        })
    }
}

struct UnsavedEntries {
    path: PathBuf,
    transcript: SavedTranscript,
}

impl UnsavedEntries {
    fn save(&self) -> Result<()> {
        write_atomically(&self.path, &serde_json::to_vec(&self.transcript)?)
    }
}

#[derive(Clone)]
pub struct SessionSummary {
    pub id: String,
    pub kind: AgentKind,
    pub title: SharedString,
    pub created_at: i64,
    pub updated_at: i64,
    pub working: bool,
    pub needs_input: bool,
    pub pinned: bool,
    pub parent_id: Option<String>,
    pub side_chat: bool,
    pub outcome: Option<ChatOutcome>,
    pub unseen: bool,
    pub project_root: PathBuf,
    pub branch: Option<String>,
    /// The chat's own worktree, when it runs outside its project root.
    pub worktree: Option<PathBuf>,
    pub native_session_id: Option<String>,
    pub workflow: bool,
    pub scheduled: bool,
    pub archived: bool,
    /// The agent does something, or is about to.
    pub busy: bool,
    /// The agent's process is there, at work or waiting for the next message.
    pub has_agent: bool,
    pub in_terminal: bool,
    /// The chat's id on the web while Remote Control is on for it, here or in a terminal.
    pub web_id: Option<String>,
}

/// Where a forked chat runs when it does not share its parent's directory.
pub struct ForkWorktree {
    pub path: PathBuf,
    pub branch: String,
    pub base_commit: Option<String>,
    /// Keep only this many entries of the parent's transcript: forking from an earlier turn.
    pub keep_entries: Option<usize>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatSort {
    #[default]
    Updated,
    Created,
    Name,
}

/// What the chats of one group in the list have in common.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatGrouping {
    #[default]
    None,
    Date,
    Status,
    Folder,
    Environment,
}

/// How long ago something may have happened last in the chats that are listed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatActivity {
    OneDay,
    TwoDays,
    ThreeDays,
    SevenDays,
    ThirtyDays,
    #[default]
    All,
}

impl ChatActivity {
    pub(crate) fn days(self) -> Option<i64> {
        match self {
            Self::OneDay => Some(1),
            Self::TwoDays => Some(2),
            Self::ThreeDays => Some(3),
            Self::SevenDays => Some(7),
            Self::ThirtyDays => Some(30),
            Self::All => None,
        }
    }
}

/// Which chats the list shows, by what they do.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatStatusFilter {
    /// All but the archived ones.
    #[default]
    All,
    Working,
    NeedsInput,
    Archived,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChatListPrefs {
    pub all_projects: bool,
    pub group_by: ChatGrouping,
    /// Written before chats could be grouped by more than their project.
    #[serde(rename = "group_by_project", skip_serializing)]
    pub(crate) legacy_group_by_project: bool,
    pub sort: ChatSort,
    pub ascending: bool,
    pub last_activity: ChatActivity,
    /// Rows have no line for the branch or the place, and no word for what the chat does.
    pub compact_rows: bool,
    /// The chats of workflows started by their schedule are listed too.
    pub show_scheduled: bool,
    pub show_empty_groups: bool,
    /// Long groups show only their first chats until the user asks for the others.
    pub shorten_lists: bool,
    pub collapsed_sections: Vec<String>,
    pub favorite_models: Vec<String>,
    pub status_filter: ChatStatusFilter,
    /// Only the chats of this agent are listed.
    pub agent_filter: Option<AgentKind>,
    pub dictation_device: Option<String>,
    /// 1.1.11 kept saved messages here; they now live in their own file.
    #[serde(rename = "saved_messages", skip_serializing)]
    pub(crate) legacy_saved_messages: Vec<SavedMessage>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedMessage {
    pub chat_id: String,
    /// Where the message was in its chat; checked against `text` because chats can drop messages.
    pub entry: usize,
    pub text: String,
    pub from_agent: bool,
    pub saved_at: i64,
}

impl ChatListPrefs {
    /// Whether some chats are left out because of a filter.
    pub(crate) fn is_filtering(&self) -> bool {
        self.is_picking() || self.last_activity != ChatActivity::All
    }

    /// Whether the user looks for chats of one status or agent, which opens collapsed groups.
    pub(crate) fn is_picking(&self) -> bool {
        self.status_filter != ChatStatusFilter::All || self.agent_filter.is_some()
    }

    pub(crate) fn clear_filters(&mut self) {
        self.status_filter = ChatStatusFilter::All;
        self.agent_filter = None;
        self.last_activity = ChatActivity::All;
    }

    /// These settings as they are now called.
    fn upgraded(mut self) -> Self {
        if std::mem::take(&mut self.legacy_group_by_project) && self.group_by == ChatGrouping::None
        {
            self.group_by = ChatGrouping::Folder;
        }
        self
    }

    pub(crate) fn admits(
        &self,
        kind: AgentKind,
        working: bool,
        needs_input: bool,
        archived: bool,
    ) -> bool {
        self.agent_filter.is_none_or(|filter| filter == kind)
            && match self.status_filter {
                ChatStatusFilter::All => !archived,
                ChatStatusFilter::Working => !archived && working && !needs_input,
                ChatStatusFilter::NeedsInput => !archived && needs_input,
                ChatStatusFilter::Archived => archived,
            }
    }

    pub fn favorite_key(kind: AgentKind, model_id: &str) -> String {
        format!("{}:{model_id}", kind.label())
    }

    pub fn is_favorite(&self, kind: AgentKind, model_id: &str) -> bool {
        self.favorite_models
            .contains(&Self::favorite_key(kind, model_id))
    }
}

pub enum StoreEvent {
    SessionFinished { id: String, errored: bool },
    SessionNeedsInput { id: String },
}

fn chat_list_path(directory: &Path) -> PathBuf {
    directory.join("chat_list.json")
}

fn saved_messages_path(directory: &Path) -> PathBuf {
    directory.join("saved_messages.json")
}

fn fork_title(parent_title: &str, sessions: &[SessionMetadata]) -> String {
    if parent_title.is_empty() {
        return String::new();
    }
    let base = parent_title
        .strip_suffix(')')
        .and_then(|rest| rest.rsplit_once(" ("))
        .filter(|(_, number)| number.parse::<u32>().is_ok_and(|number| number >= 2))
        .map_or(parent_title, |(base, _)| base);
    (2..)
        .map(|number| format!("{base} ({number})"))
        .find(|title| !sessions.iter().any(|session| session.title == *title))
        .unwrap_or_default()
}

/// How much of what one tool gave back is sent again with a conversation, and of all of them
/// together, the latest first: files and command output can be far longer than what was said.
const CONTEXT_OUTPUT_MAX_CHARS: usize = 2_000;
const CONTEXT_OUTPUTS_MAX_CHARS: usize = 60_000;

pub(crate) fn fork_context(entries: &[SerializedEntry]) -> Option<String> {
    let mut room = CONTEXT_OUTPUTS_MAX_CHARS;
    let mut outputs: Vec<String> = entries
        .iter()
        .rev()
        .map(|entry| match entry {
            SerializedEntry::Tool {
                output: Some(output),
                ..
            } if room > 0 => {
                let kept = agent_harness::clip_text(
                    output.clone(),
                    CONTEXT_OUTPUT_MAX_CHARS.min(room),
                );
                room = room.saturating_sub(kept.chars().count());
                kept
            }
            _ => String::new(),
        })
        .collect();
    outputs.reverse();
    let history: Vec<serde_json::Value> = entries
        .iter()
        .zip(outputs)
        .filter_map(|(entry, output)| match entry {
            SerializedEntry::User { text, .. } => Some(("user", text.clone())),
            SerializedEntry::Assistant { text, .. } => Some(("assistant", text.clone())),
            SerializedEntry::Tool { call, .. } => Some((
                "assistant",
                format!(
                    "Tool: {}\n{output}",
                    serde_json::to_string(call).unwrap_or_default(),
                ),
            )),
            SerializedEntry::Thinking { .. }
            | SerializedEntry::Notice { .. }
            | SerializedEntry::Image { .. } => None,
        })
        .filter(|(_, text)| !text.trim().is_empty())
        .map(|(role, text)| serde_json::json!({ "role": role, "text": text }))
        .collect();
    (!history.is_empty()).then(|| serde_json::Value::Array(history).to_string())
}

pub(crate) struct ShellEnvLoaded(
    pub futures::future::Shared<futures::channel::oneshot::Receiver<()>>,
);

impl Global for ShellEnvLoaded {}

pub(crate) fn shell_env_loaded(cx: &App) -> impl std::future::Future<Output = ()> + Send + 'static {
    let loaded = cx.try_global::<ShellEnvLoaded>().map(|loaded| loaded.0.clone());
    async move {
        if let Some(loaded) = loaded {
            loaded.await.ok();
        }
    }
}

/// Agent CLIs and their config folders come from the login shell's environment, which loads after startup.
fn spawn_agent_work<T: 'static, F, R>(
    cx: &Context<T>,
    work: F,
) -> Task<std::result::Result<R, gpui_tokio::JoinError>>
where
    F: std::future::Future<Output = R> + Send + 'static,
    R: Send + 'static,
{
    let env_loaded = shell_env_loaded(cx);
    gpui_tokio::Tokio::spawn(cx, async move {
        env_loaded.await;
        work.await
    })
}

fn shell_env_is_loaded(cx: &App) -> bool {
    cx.try_global::<ShellEnvLoaded>()
        .is_none_or(|loaded| loaded.0.peek().is_some())
}

/// How long a chat counts as being opened once it is there: whoever asked for it has yet to show
/// it or to send it something.
pub(crate) const OPENING_GRACE: Duration = Duration::from_secs(2);

fn keep_opening(opening: Rc<()>, cx: &App) {
    cx.spawn(async move |cx| {
        cx.background_executor().timer(OPENING_GRACE).await;
        drop(opening);
    })
    .detach();
}

struct GlobalAgentStore(Entity<AgentStore>);

impl Global for GlobalAgentStore {}

impl EventEmitter<StoreEvent> for AgentStore {}

/// Owns every live chat, so an agent keeps running after its tab is closed.
pub struct AgentStore {
    directory: Arc<Path>,
    sessions: Vec<SessionMetadata>,
    live: HashMap<String, Entity<AgentSession>>,
    /// The worktrees being made again, by chat, each ending in why it could not be (see
    /// [`Self::restore_worktree`]).
    restoring: HashMap<String, Shared<Task<Option<SharedString>>>>,
    /// The worktrees being removed, by chat, each until it is gone.
    removing: HashMap<String, Shared<BoxFuture<'static, ()>>>,
    /// The chats being opened. Whoever opens one holds on to it until the chat is there.
    opening: HashMap<String, Weak<()>>,
    languages: Arc<LanguageRegistry>,
    harnesses: HashMap<AgentKind, Arc<dyn Harness>>,
    catalogs: HashMap<AgentKind, ModelCatalog>,
    unlisted_models: HashMap<AgentKind, Vec<String>>,
    defaults: HashMap<AgentKind, RunSettings>,
    plan_usage: HashMap<AgentKind, PlanUsageState>,
    commands: HashMap<(AgentKind, PathBuf), CommandCatalog>,
    skills: HashMap<(AgentKind, PathBuf), SkillCatalog>,
    accounts: HashMap<AgentKind, AccountsState>,
    list_prefs: ChatListPrefs,
    save_list_prefs_task: Task<()>,
    saved_messages: Vec<SavedMessage>,
    save_saved_messages_task: Task<()>,
    metadata_writes: HashMap<String, Task<()>>,
    save_defaults_task: Task<()>,
    load_task: Option<Shared<Task<()>>>,
    loading_failed: bool,
    is_loading_chats: bool,
    /// What the user waits for, and the workspace that is so in unless it is in all of them (see
    /// [`Self::show_waiting`]). The task holds the other end.
    waiting: Vec<(Option<EntityId>, Weak<()>)>,
    clean_up_turn: Arc<futures::lock::Mutex<()>>,
    agent_updates: HashMap<AgentKind, AgentUpdate>,
    idle_sleep_guard: Option<Task<()>>,
    /// The sessions agents run right now, as last listed (see [`crate::outside_sessions`]).
    running: Vec<RunningSession>,
    /// The sessions on the web, as last listed (see [`crate::cloud_sessions`]).
    cloud_sessions: Vec<CloudSession>,
    /// The chats that show one of [`Self::running`].
    reading_along: Vec<WeakEntity<AgentSession>>,
}

#[derive(Clone)]
pub enum AgentUpdateStatus {
    Updating,
    Finished(SharedString),
    Failed {
        message: SharedString,
        reason: SharedString,
    },
}

struct AgentUpdate {
    status: Option<AgentUpdateStatus>,
    checked_at: Instant,
    _task: Task<()>,
}

#[derive(Default)]
struct ModelCatalog {
    models: Vec<Model>,
    fallback: Vec<Model>,
    loaded: bool,
    _task: Option<Task<()>>,
}

#[derive(Default)]
pub struct AccountsState {
    pub accounts: Vec<agent_harness::accounts::Account>,
    pub usage: HashMap<String, std::result::Result<PlanUsage, String>>,
    pub error: Option<SharedString>,
    pub loading: bool,
    pub switching: Option<String>,
    _listing: Option<Task<()>>,
    _activation: Option<Task<()>>,
}

fn accounts_dir() -> PathBuf {
    paths::data_dir().clone()
}

#[derive(Default)]
pub struct SkillCatalog {
    pub skills: Vec<agent_harness::Skill>,
    pub loaded: bool,
    fetched_at: Option<Instant>,
    _task: Option<Task<()>>,
}

#[derive(Default)]
pub struct CommandCatalog {
    pub commands: Vec<SlashCommand>,
    pub loaded: bool,
    pub error: Option<SharedString>,
    fetched_at: Option<Instant>,
    _task: Option<Task<()>>,
}

impl CommandCatalog {
    pub fn is_loading(&self) -> bool {
        self._task.is_some()
    }
}

#[derive(Default)]
pub struct PlanUsageState {
    pub usage: Option<PlanUsage>,
    pub error: Option<SharedString>,
    pub loading: bool,
    fetched_at: Option<Instant>,
    _task: Option<Task<()>>,
}

fn defaults_path(directory: &Path) -> PathBuf {
    directory.join("defaults.json")
}

const AGENT_UPDATE_INTERVAL: Duration = Duration::from_secs(12 * 60 * 60);
const AGENT_UPDATE_STATUS_SHOWN_FOR: Duration = Duration::from_secs(10);

fn agent_updates_path(directory: &Path) -> PathBuf {
    directory.join("agent_updates.json")
}

/// Recorded before updating, so an update that never finishes isn't retried on every new chat.
fn claim_update_attempt(path: &Path, kind: AgentKind) -> bool {
    static ATTEMPTS_FILE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _locked = ATTEMPTS_FILE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let mut attempts: HashMap<AgentKind, u64> = std::fs::read(path)
        .ok()
        .and_then(|json| serde_json::from_slice(&json).log_err())
        .unwrap_or_default();
    if attempts
        .get(&kind)
        .is_some_and(|last| now.saturating_sub(*last) < AGENT_UPDATE_INTERVAL.as_secs())
    {
        return false;
    }
    attempts.insert(kind, now);
    let saved = serde_json::to_vec(&attempts)
        .map_err(anyhow::Error::from)
        .and_then(|json| {
            if let Some(directory) = path.parent() {
                std::fs::create_dir_all(directory)?;
            }
            Ok(std::fs::write(path, json)?)
        });
    if let Err(error) = saved {
        log::warn!("couldn't record the agent update attempt: {error}");
    }
    true
}

/// The effort to switch to when the model doesn't offer the chat's, so what's sent matches the picker.
pub(crate) fn reasoning_for_model(
    settings: &RunSettings,
    models: &[Model],
) -> Option<Option<ReasoningLevel>> {
    let level = settings.reasoning?;
    let model = agent_harness::view::selected_catalog_model(models, settings.model.as_deref())?;
    if model.reasoning_levels.contains(&level) {
        return None;
    }
    Some(agent_harness::view::clamp_reasoning(
        Some(level),
        &model.reasoning_levels,
    ))
}

/// The store of every chat, once agent chat has made it.
pub(crate) fn global_store(cx: &App) -> Option<Entity<AgentStore>> {
    cx.try_global::<GlobalAgentStore>()
        .map(|store| store.0.clone())
}

pub(crate) fn working_agent_count(cx: &App) -> usize {
    cx.try_global::<GlobalAgentStore>()
        .map_or(0, |store| store.0.read(cx).working_count(cx))
}

pub(crate) fn load_saved_chats(cx: &mut App) {
    if let Some(store) = cx
        .try_global::<GlobalAgentStore>()
        .map(|store| store.0.clone())
    {
        store.update(cx, |store, cx| store.load_saved_chats(cx));
    }
}

pub(crate) fn stop_all_agents(cx: &mut App) {
    let Some(store) = cx
        .try_global::<GlobalAgentStore>()
        .map(|store| store.0.clone())
    else {
        return;
    };
    let sessions: Vec<Entity<AgentSession>> = store.read(cx).live.values().cloned().collect();
    for session in sessions {
        session.update(cx, |session, cx| {
            if session.is_working() {
                session.stop(cx);
            }
        });
    }
}

fn announce_activity_changes(store: &Entity<AgentStore>, cx: &mut App) {
    let Some(changes) = workspace::agent_activity_changes(cx) else {
        return;
    };
    let mut last_seen = Vec::new();
    cx.observe(store, move |store, cx| {
        let activities = store.read(cx).agent_activities(cx);
        if activities != last_seen {
            last_seen = activities;
            changes.update(cx, |_, cx| cx.notify());
        }
    })
    .detach();
}

pub(crate) fn project_agent_activity(
    roots: &[PathBuf],
    cx: &App,
) -> Option<workspace::AgentActivity> {
    cx.try_global::<GlobalAgentStore>()?
        .0
        .read(cx)
        .agent_activity_in(roots, cx)
}

pub(crate) fn quit_warning(cx: &App) -> Option<String> {
    let settings = AgentChatSettings::get_global(cx);
    if !settings.enabled || !settings.confirm_quit_while_working {
        return None;
    }
    match working_agent_count(cx) {
        0 => None,
        1 => Some(t!("An agent is still working.").to_string()),
        count => Some(t!("{count} agents are still working.", count = count).to_string()),
    }
}

impl AgentStore {
    fn agent_activity_in(&self, roots: &[PathBuf], cx: &App) -> Option<workspace::AgentActivity> {
        self.live
            .values()
            .map(|session| session.read(cx))
            .filter(|session| session.metadata.is_in(roots))
            .filter_map(|session| session.agent_activity())
            .max_by_key(|activity| *activity == workspace::AgentActivity::NeedsInput)
    }

    fn agent_activities(&self, cx: &App) -> Vec<(String, workspace::AgentActivity)> {
        let mut activities: Vec<_> = self
            .live
            .iter()
            .filter_map(|(id, session)| Some((id.clone(), session.read(cx).agent_activity()?)))
            .collect();
        activities.sort_by(|a, b| a.0.cmp(&b.0));
        activities
    }

    fn working_count(&self, cx: &App) -> usize {
        self.live
            .values()
            .filter(|session| {
                let session = session.read(cx);
                session.is_working() && !session.is_deleted()
            })
            .count()
    }

    pub fn global(languages: Arc<LanguageRegistry>, cx: &mut App) -> Entity<Self> {
        if let Some(store) = cx.try_global::<GlobalAgentStore>() {
            return store.0.clone();
        }
        let directory = paths::data_dir().join("agent_sessions");
        let store = cx.new(|cx| Self::new(directory.into(), languages, cx));
        cx.set_global(GlobalAgentStore(store.clone()));
        crate::notifications::watch(&store, cx);
        crate::workflow_sessions::watch(&store, cx);
        crate::outside_sessions::watch(&store, cx);
        crate::cloud_sessions::watch(&store, cx);
        announce_activity_changes(&store, cx);
        store
    }

    fn new(directory: Arc<Path>, languages: Arc<LanguageRegistry>, cx: &mut Context<Self>) -> Self {
        let mut store = Self {
            directory,
            sessions: Vec::new(),
            live: HashMap::default(),
            restoring: HashMap::default(),
            removing: HashMap::default(),
            opening: HashMap::default(),
            languages,
            harnesses: HashMap::default(),
            catalogs: HashMap::default(),
            unlisted_models: HashMap::default(),
            defaults: HashMap::default(),
            plan_usage: HashMap::default(),
            commands: HashMap::default(),
            skills: HashMap::default(),
            accounts: HashMap::default(),
            list_prefs: ChatListPrefs::default(),
            save_list_prefs_task: Task::ready(()),
            saved_messages: Vec::new(),
            save_saved_messages_task: Task::ready(()),
            metadata_writes: HashMap::default(),
            save_defaults_task: Task::ready(()),
            load_task: None,
            loading_failed: false,
            is_loading_chats: false,
            waiting: Vec::new(),
            clean_up_turn: Arc::default(),
            agent_updates: HashMap::default(),
            idle_sleep_guard: None,
            running: Vec::new(),
            cloud_sessions: Vec::new(),
            reading_along: Vec::new(),
        };
        cx.observe_self(|store, cx| store.update_idle_sleep_guard(cx)).detach();
        cx.observe_global::<settings::SettingsStore>(|store, cx| {
            store.update_idle_sleep_guard(cx)
        })
        .detach();
        cx.on_app_quit(|store, cx| store.save_before_quit(cx)).detach();
        if AgentChatSettings::get_global(cx).enabled {
            store.load_saved_chats(cx);
        }
        store
    }

    /// Saves what the chats still hold back to save it together with what comes next.
    fn save_before_quit(&mut self, cx: &mut Context<Self>) -> Task<()> {
        let sessions: Vec<_> = self.live.values().cloned().collect();
        let unsaved: Vec<_> = sessions
            .into_iter()
            .filter_map(|session| {
                session.update(cx, |session, cx| session.take_unsaved_entries(cx))
            })
            .collect();
        cx.background_spawn(async move {
            for entries in unsaved {
                entries.save().log_err();
            }
        })
    }

    fn has_agent_working_unattended(&self, cx: &App) -> bool {
        self.live.values().any(|session| {
            session.read(cx).agent_activity() == Some(workspace::AgentActivity::Working)
        })
    }

    fn update_idle_sleep_guard(&mut self, cx: &mut Context<Self>) {
        let keep_awake = AgentChatSettings::get_global(cx).prevent_idle_sleep
            && self.has_agent_working_unattended(cx);
        if keep_awake == self.idle_sleep_guard.is_some() {
            return;
        }
        self.idle_sleep_guard = keep_awake.then(|| {
            let guard = cx.prevent_idle_sleep(&t!("An agent is working"));
            cx.spawn(async move |_, _| match guard.await {
                Ok(_guard) => futures::future::pending::<()>().await,
                Err(error) => log::warn!("Failed to keep the computer awake: {error:#}"),
            })
        });
    }

    pub(crate) fn is_loading_chats(&self) -> bool {
        self.is_loading_chats
    }

    /// Whether the chat list of `workspace` shows that something is being waited for.
    pub(crate) fn is_waiting(&self, workspace: EntityId) -> bool {
        self.is_loading_chats
            || self.waiting.iter().any(|(shown_in, task)| {
                task.strong_count() > 0 && shown_in.is_none_or(|shown_in| shown_in == workspace)
            })
    }

    /// Has the chat list show that something is being waited for until `task` ends or is dropped,
    /// in every workspace unless one is given.
    pub(crate) fn show_waiting<T: 'static>(
        &mut self,
        task: Task<T>,
        workspace: Option<EntityId>,
        cx: &mut Context<Self>,
    ) -> Task<T> {
        let waiting = Rc::new(());
        self.waiting.retain(|(_, task)| task.strong_count() > 0);
        self.waiting.push((workspace, Rc::downgrade(&waiting)));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = task.await;
            drop(waiting);
            this.update(cx, |_, cx| cx.notify()).ok();
            result
        })
    }

    fn load_saved_chats(&mut self, cx: &mut Context<Self>) {
        if self.load_task.is_some() {
            return;
        }
        self.is_loading_chats = true;
        let load = cx.spawn({
            let directory = self.directory.clone();
            async move |this, cx| {
                let defaults_file = defaults_path(&directory);
                let list_file = chat_list_path(&directory);
                let saved_file = saved_messages_path(&directory);
                let (sessions, defaults, list_prefs, saved_messages) = cx
                    .background_spawn(async move {
                        let defaults = std::fs::read(&defaults_file).ok().and_then(|json| {
                            serde_json::from_slice::<HashMap<AgentKind, RunSettings>>(&json)
                                .log_err()
                        });
                        let list_prefs = std::fs::read(&list_file).ok().and_then(|json| {
                            serde_json::from_slice::<ChatListPrefs>(&json).log_err()
                        });
                        let saved_messages = std::fs::read(&saved_file).ok().and_then(|json| {
                            serde_json::from_slice::<Vec<SavedMessage>>(&json).log_err()
                        });
                        (
                            load_all_metadata(&directory),
                            defaults,
                            list_prefs,
                            saved_messages,
                        )
                    })
                    .await;
                let sessions = sessions.log_err();
                this.update(cx, |this, cx| {
                    this.is_loading_chats = false;
                    this.loading_failed = sessions.is_none();
                    let sessions = sessions.unwrap_or_default();
                    if let Some(defaults) = defaults {
                        this.defaults = defaults;
                    }
                    if let Some(mut list_prefs) = list_prefs {
                        let legacy = std::mem::take(&mut list_prefs.legacy_saved_messages);
                        this.list_prefs = list_prefs.upgraded();
                        if saved_messages.is_none() && !legacy.is_empty() {
                            this.update_saved_messages(|saved| *saved = legacy, cx);
                            this.update_list_prefs(|_| {}, cx);
                        }
                    }
                    if let Some(saved_messages) = saved_messages {
                        this.saved_messages = saved_messages;
                    }
                    for metadata in sessions {
                        if !this.sessions.iter().any(|known| known.id == metadata.id) {
                            this.sessions.push(metadata);
                        }
                    }
                    this.sort();
                    this.restore_cut_titles(cx);
                    cx.notify();
                })
                .log_err();
            }
        });
        self.load_task = Some(load.shared());
    }

    /// Gives the chats an earlier version named after the first few words of their first message
    /// the longer title they would get now.
    fn restore_cut_titles(&mut self, cx: &mut Context<Self>) {
        let cut_titles: Vec<(String, String)> = self
            .sessions
            .iter()
            .filter(|metadata| {
                metadata.title.ends_with('…')
                    && metadata.title.chars().count() == EARLIER_TITLE_CHARS
            })
            .map(|metadata| (metadata.id.clone(), metadata.title.clone()))
            .collect();
        if cut_titles.is_empty() {
            return;
        }
        let directory = self.directory.clone();
        cx.spawn(async move |this, cx| {
            let titles = cx
                .background_spawn(async move {
                    cut_titles
                        .into_iter()
                        .filter_map(|(id, cut_title)| {
                            let entries = match read_transcript(&directory, &id).log_err()? {
                                SavedTranscript::EntriesOnly(entries)
                                | SavedTranscript::Current { entries, .. } => entries,
                            };
                            let first_message = entries.iter().find_map(|entry| match entry {
                                SerializedEntry::User { text, .. } => Some(text),
                                _ => None,
                            })?;
                            (shortened_title(first_message, EARLIER_TITLE_CHARS) == cut_title)
                                .then(|| (id, cut_title, title_from(first_message)))
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            this.update(cx, |this, cx| {
                for (id, cut_title, title) in titles {
                    this.update_session_metadata(
                        &id,
                        |metadata| {
                            if metadata.title == cut_title {
                                metadata.title = title;
                            }
                        },
                        cx,
                    );
                }
            })
            .log_err();
        })
        .detach();
    }

    /// Waits until the saved chats are known, for what must not take one for gone that was not read
    /// yet. Fails when they could not be read.
    pub(crate) fn saved_chats_loaded(&mut self, cx: &mut Context<Self>) -> Task<Result<()>> {
        self.load_saved_chats(cx);
        let loaded = self.load_task.clone();
        cx.spawn(async move |this, cx| {
            if let Some(loaded) = loaded {
                loaded.await;
            }
            let failed = this.read_with(cx, |this, _| this.loading_failed)?;
            anyhow::ensure!(!failed, "{}", t!("the saved chats couldn't be read"));
            Ok(())
        })
    }

    /// Waits for the saved chat list, which may still be loading at startup.
    pub fn open_saved_session(
        &mut self,
        id: SharedString,
        cx: &mut Context<Self>,
    ) -> Task<Result<Entity<AgentSession>>> {
        let loaded = self.load_task.clone();
        cx.spawn(async move |this, cx| {
            if let Some(loaded) = loaded {
                loaded.await;
            }
            this.update(cx, |this, cx| this.open_session(&id, cx))?
                .await
        })
    }

    /// Has OpenCode find no running service, rather than the one of whoever runs the tests.
    #[cfg(test)]
    pub(crate) fn without_opencode_service(&mut self, directory: &Path) {
        let harness = OpencodeHarness::new().with_state_dir(directory.join("no-service"));
        self.harnesses.insert(AgentKind::Opencode, Arc::new(harness));
    }

    pub(crate) fn harness(&mut self, kind: AgentKind) -> Arc<dyn Harness> {
        self.harnesses
            .entry(kind)
            .or_insert_with(|| kind.new_harness())
            .clone()
    }

    pub fn languages(&self) -> &Arc<LanguageRegistry> {
        &self.languages
    }

    pub fn models(&self, kind: AgentKind) -> &[Model] {
        match self.catalogs.get(&kind) {
            Some(catalog) if !catalog.models.is_empty() => &catalog.models,
            Some(catalog) => &catalog.fallback,
            None => &[],
        }
    }

    /// The catalog plus models chats used that it doesn't list, so a switch away can be undone.
    pub fn picker_models(&self, kind: AgentKind, selected: Option<&str>) -> Vec<Model> {
        let mut models = self.models(kind).to_vec();
        let remembered = self.unlisted_models.get(&kind).into_iter().flatten();
        for id in selected.into_iter().chain(remembered.map(String::as_str)) {
            if agent_harness::view::selected_catalog_model(&models, Some(id)).is_none() {
                models.push(Model {
                    id: id.to_owned(),
                    label: id.to_owned(),
                    description: None,
                    reasoning_levels: Vec::new(),
                    options: Vec::new(),
                });
            }
        }
        models
    }

    pub fn remember_unlisted_model(&mut self, kind: AgentKind, id: &str) {
        if agent_harness::view::selected_catalog_model(self.models(kind), Some(id)).is_some() {
            return;
        }
        let remembered = self.unlisted_models.entry(kind).or_default();
        if !remembered.iter().any(|remembered| remembered == id) {
            remembered.push(id.to_owned());
        }
    }

    pub(crate) fn discovered_models(&self, kind: AgentKind) -> Option<&[Model]> {
        self.catalogs
            .get(&kind)
            .filter(|catalog| catalog.loaded)
            .map(|catalog| catalog.models.as_slice())
    }

    pub fn ensure_models(&mut self, kind: AgentKind, cx: &mut Context<Self>) {
        let harness = self.harness(kind);
        let env_loaded = shell_env_is_loaded(cx);
        let catalog = self.catalogs.entry(kind).or_default();
        if catalog.fallback.is_empty() && env_loaded {
            catalog.fallback = harness.fallback_models();
        }
        if catalog.loaded || catalog._task.is_some() {
            return;
        }
        let discovery = spawn_agent_work(cx, async move { harness.models().await });
        let task = cx.spawn(async move |this, cx| {
            let models = match discovery.await {
                Ok(Ok(models)) => {
                    log::info!(
                        "{} model discovery found {} models, starting with {:?}",
                        kind.label(),
                        models.len(),
                        models.first().map(|model| &model.id)
                    );
                    models
                }
                Ok(Err(error)) => {
                    log::info!("{} model discovery failed: {error}", kind.label());
                    Vec::new()
                }
                Err(error) => {
                    log::error!("{} model discovery stopped: {error}", kind.label());
                    Vec::new()
                }
            };
            this.update(cx, |this, cx| {
                let fallback = this.harness(kind).fallback_models();
                let catalog = this.catalogs.entry(kind).or_default();
                catalog.fallback = fallback;
                catalog.loaded = !models.is_empty();
                catalog.models = models;
                catalog._task = None;
                cx.notify();
            })
            .log_err();
        });
        if let Some(catalog) = self.catalogs.get_mut(&kind) {
            catalog._task = Some(task);
        }
    }

    pub fn skills(&self, kind: AgentKind, cwd: &Path) -> Option<&SkillCatalog> {
        self.skills.get(&(kind, cwd.to_path_buf()))
    }

    pub fn refresh_skills(&mut self, kind: AgentKind, cwd: PathBuf, cx: &mut Context<Self>) {
        let key = (kind, cwd.clone());
        if self.skills.get(&key).is_some_and(|catalog| {
            catalog._task.is_some()
                || catalog
                    .fetched_at
                    .is_some_and(|fetched_at| fetched_at.elapsed() < CATALOG_REFRESH_INTERVAL)
        }) {
            return;
        }
        let harness = self.harness(kind);
        let discovery = spawn_agent_work(cx, async move { harness.skills(&cwd).await });
        let task = cx.spawn({
            let key = key.clone();
            async move |this, cx| {
                let skills = match discovery.await {
                    Ok(Ok(skills)) => skills,
                    Ok(Err(error)) => {
                        log::info!("{} skill discovery failed: {error}", kind.label());
                        Vec::new()
                    }
                    Err(error) => {
                        log::error!("{} skill discovery stopped: {error}", kind.label());
                        Vec::new()
                    }
                };
                this.update(cx, |this, cx| {
                    let catalog = this.skills.entry(key).or_default();
                    catalog._task = None;
                    catalog.loaded = true;
                    catalog.fetched_at = Some(Instant::now());
                    catalog.skills = skills;
                    cx.notify();
                })
                .log_err();
            }
        });
        self.skills.entry(key).or_default()._task = Some(task);
    }

    pub fn commands(&self, kind: AgentKind, cwd: &Path) -> Option<&CommandCatalog> {
        self.commands.get(&(kind, cwd.to_path_buf()))
    }

    pub fn refresh_commands(&mut self, kind: AgentKind, cwd: PathBuf, cx: &mut Context<Self>) {
        let key = (kind, cwd.clone());
        if self.commands.get(&key).is_some_and(|catalog| {
            catalog.is_loading()
                || catalog
                    .fetched_at
                    .is_some_and(|fetched_at| fetched_at.elapsed() < CATALOG_REFRESH_INTERVAL)
        }) {
            return;
        }
        let harness = self.harness(kind);
        let discovery = spawn_agent_work(cx, async move { harness.commands(&cwd).await });
        let task = cx.spawn({
            let key = key.clone();
            async move |this, cx| {
                let result = match discovery.await {
                    Ok(result) => result.map_err(|error| error.to_string()),
                    Err(error) => Err(error.to_string()),
                };
                this.update(cx, |this, cx| {
                    let catalog = this.commands.entry(key).or_default();
                    catalog._task = None;
                    catalog.loaded = true;
                    catalog.fetched_at = Some(Instant::now());
                    match result {
                        Ok(commands) => {
                            catalog.commands = commands;
                            catalog.error = None;
                        }
                        Err(error) => {
                            log::info!("{} command discovery failed: {error}", kind.label());
                            catalog.error = Some(error.into());
                        }
                    }
                    cx.notify();
                })
                .log_err();
            }
        });
        self.commands.entry(key).or_default()._task = Some(task);
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn skip_plan_usage(&mut self) {
        for kind in AgentKind::ALL {
            self.plan_usage.entry(kind).or_default().loading = true;
        }
    }

    pub fn accounts(&self, kind: AgentKind) -> Option<&AccountsState> {
        self.accounts.get(&kind)
    }

    pub fn refresh_accounts(&mut self, kind: AgentKind, cx: &mut Context<Self>) {
        if !kind.has_plan_usage() {
            return;
        }
        let state = self.accounts.entry(kind).or_default();
        if state.loading {
            return;
        }
        state.loading = true;
        let harness_id = kind.harness_id();
        let listing = spawn_agent_work(cx, async move {
            agent_harness::accounts::list(harness_id, &accounts_dir()).await
        });
        let http = cx.http_client();
        let task = cx.spawn(async move |this, cx| {
            let accounts = match listing.await {
                Ok(result) => result,
                Err(error) => Err(error.to_string()),
            };
            let others: Vec<String> = accounts
                .as_ref()
                .map(|accounts| {
                    accounts
                        .iter()
                        .filter(|account| !account.active)
                        .map(|account| account.id.clone())
                        .collect()
                })
                .unwrap_or_default();
            this.update(cx, |this, cx| {
                let state = this.accounts.entry(kind).or_default();
                state.loading = false;
                match accounts {
                    Ok(accounts) => {
                        state.accounts = accounts;
                        state.error = None;
                    }
                    Err(error) => state.error = Some(error.into()),
                }
                cx.notify();
            })
            .log_err();
            for account_id in others {
                let request = {
                    let account_id = account_id.clone();
                    let Ok(request) = this.update(cx, |_, cx| {
                        spawn_agent_work(cx, async move {
                            agent_harness::accounts::usage_request(
                                harness_id,
                                &account_id,
                                &accounts_dir(),
                            )
                            .await
                        })
                    }) else {
                        return;
                    };
                    request
                };
                let usage = fetch_plan_usage(harness_id, request, http.clone()).await;
                this.update(cx, |this, cx| {
                    this.accounts
                        .entry(kind)
                        .or_default()
                        .usage
                        .insert(account_id, usage);
                    cx.notify();
                })
                .log_err();
            }
        });
        if let Some(state) = self.accounts.get_mut(&kind) {
            state._listing = Some(task);
        }
        cx.notify();
    }

    pub fn activate_account(&mut self, kind: AgentKind, account_id: String, cx: &mut Context<Self>) {
        let state = self.accounts.entry(kind).or_default();
        if state.switching.is_some() {
            return;
        }
        state.switching = Some(account_id.clone());
        let harness_id = kind.harness_id();
        let activation = spawn_agent_work(cx, async move {
            agent_harness::accounts::activate(harness_id, &account_id, &accounts_dir()).await
        });
        let task = cx.spawn(async move |this, cx| {
            let result = match activation.await {
                Ok(result) => result,
                Err(error) => Err(error.to_string()),
            };
            this.update(cx, |this, cx| {
                let state = this.accounts.entry(kind).or_default();
                state.switching = None;
                // One going on may have started before the switch and say what no longer holds.
                state._listing = None;
                state.loading = false;
                if let Err(error) = result {
                    // Listing the accounts now would clear this before anyone reads it.
                    state.error = Some(error.into());
                    cx.notify();
                    return;
                }
                // The usage known, or being asked for, is that of the other account.
                this.plan_usage.remove(&kind);
                if let Some(catalog) = this.catalogs.get_mut(&kind) {
                    catalog.loaded = false;
                }
                this.refresh_plan_usage(kind, true, cx);
                this.ensure_models(kind, cx);
                this.refresh_accounts(kind, cx);
            })
            .log_err();
        });
        if let Some(state) = self.accounts.get_mut(&kind) {
            state._activation = Some(task);
        }
        cx.notify();
    }

    pub fn agent_update(&self, kind: AgentKind) -> Option<&AgentUpdateStatus> {
        self.agent_updates.get(&kind)?.status.as_ref()
    }

    pub fn update_agent_if_due(&mut self, kind: AgentKind, cx: &mut Context<Self>) {
        if self
            .agent_updates
            .get(&kind)
            .is_some_and(|update| update.checked_at.elapsed() < AGENT_UPDATE_INTERVAL)
        {
            return;
        }
        let harness = self.harness(kind);
        let attempts = agent_updates_path(&self.directory);
        let claim = spawn_agent_work(cx, {
            let harness = harness.clone();
            async move {
                let args = harness.update_args();
                let executable = harness.executable_path().filter(|_| !args.is_empty())?;
                claim_update_attempt(&attempts, kind).then_some((executable, args))
            }
        });
        let task = cx.spawn(async move |this, cx| {
            let Ok(Some((executable, args))) = claim.await else {
                return;
            };
            let Some(run) = this
                .update(cx, |this, cx| {
                    this.set_agent_update(kind, Some(AgentUpdateStatus::Updating), cx);
                    spawn_agent_work(
                        cx,
                        agent_harness::update::update_cli(executable, args, move || {
                            harness.executable_path()
                        }),
                    )
                })
                .log_err()
            else {
                return;
            };
            let label = kind.label();
            let failed = |reason: String| AgentUpdateStatus::Failed {
                message: t!("Couldn't update {agent}", agent = label),
                reason: reason.into(),
            };
            let status = match run.await {
                Ok(Ok(agent_harness::update::UpdateOutcome::Updated(Some(version)))) => {
                    AgentUpdateStatus::Finished(t!(
                        "{agent} updated to {version}",
                        agent = label,
                        version = version
                    ))
                }
                Ok(Ok(agent_harness::update::UpdateOutcome::Updated(None))) => {
                    AgentUpdateStatus::Finished(t!("{agent} updated", agent = label))
                }
                Ok(Ok(agent_harness::update::UpdateOutcome::UpToDate)) => {
                    AgentUpdateStatus::Finished(t!("{agent} is up to date", agent = label))
                }
                Ok(Err(error)) => failed(error.0),
                Err(error) => failed(error.to_string()),
            };
            this.update(cx, |this, cx| this.set_agent_update(kind, Some(status), cx))
                .log_err();
            cx.background_executor()
                .timer(AGENT_UPDATE_STATUS_SHOWN_FOR)
                .await;
            this.update(cx, |this, cx| this.set_agent_update(kind, None, cx))
                .log_err();
        });
        self.agent_updates.insert(
            kind,
            AgentUpdate {
                status: None,
                checked_at: Instant::now(),
                _task: task,
            },
        );
    }

    fn set_agent_update(
        &mut self,
        kind: AgentKind,
        status: Option<AgentUpdateStatus>,
        cx: &mut Context<Self>,
    ) {
        if let Some(update) = self.agent_updates.get_mut(&kind) {
            update.status = status;
            cx.notify();
        }
    }

    pub fn plan_usage(&self, kind: AgentKind) -> Option<&PlanUsageState> {
        self.plan_usage.get(&kind)
    }

    pub fn refresh_plan_usage(&mut self, kind: AgentKind, force: bool, cx: &mut Context<Self>) {
        if !kind.has_plan_usage() {
            return;
        }
        let state = self.plan_usage.entry(kind).or_default();
        let min_age = if force {
            USAGE_FORCED_MIN_INTERVAL
        } else {
            USAGE_REFRESH_INTERVAL
        };
        if state.loading
            || state
                .fetched_at
                .is_some_and(|fetched_at| fetched_at.elapsed() < min_age)
        {
            return;
        }
        state.loading = true;
        let harness_id = kind.harness_id();
        let request = spawn_agent_work(cx, async move {
            agent_harness::usage::usage_request(harness_id).await
        });
        let http = cx.http_client();
        let task = cx.spawn(async move |this, cx| {
            let result = fetch_plan_usage(harness_id, request, http).await;
            this.update(cx, |this, cx| {
                let state = this.plan_usage.entry(kind).or_default();
                state.loading = false;
                state.fetched_at = Some(Instant::now());
                state._task = None;
                match result {
                    Ok(usage) => {
                        state.usage = Some(usage);
                        state.error = None;
                    }
                    Err(error) => state.error = Some(error.into()),
                }
                cx.notify();
            })
            .log_err();
        });
        if let Some(state) = self.plan_usage.get_mut(&kind) {
            state._task = Some(task);
        }
    }

    fn new_chat_settings(&self, kind: AgentKind, cx: &App) -> RunSettings {
        let mut settings = self.defaults.get(&kind).cloned().unwrap_or_default();
        let chat_settings = AgentChatSettings::get_global(cx);
        if let Some(effort) = chat_settings.default_effort {
            settings.reasoning = Some(effort);
            if let Some(reasoning) = self
                .models_discovered(kind)
                .and_then(|models| reasoning_for_model(&settings, models))
            {
                settings.reasoning = reasoning;
            }
        }
        settings.permission = chat_settings.default_permission(kind);
        settings
    }

    fn remember_settings(
        &mut self,
        kind: AgentKind,
        settings: RunSettings,
        cx: &mut Context<Self>,
    ) {
        if self.defaults.get(&kind) == Some(&settings) {
            return;
        }
        self.defaults.insert(kind, settings);
        let defaults = self.defaults.clone();
        let path = defaults_path(&self.directory);
        let previous_save = std::mem::replace(&mut self.save_defaults_task, Task::ready(()));
        self.save_defaults_task = cx.background_spawn(async move {
            previous_save.await;
            serde_json::to_vec_pretty(&defaults)
                .map_err(anyhow::Error::from)
                .and_then(|json| write_atomically(&path, &json))
                .log_err();
        });
    }

    pub fn sessions_in(&self, roots: &[PathBuf], cx: &App) -> Vec<SessionSummary> {
        let all_projects = self.list_prefs.all_projects;
        self.sessions
            .iter()
            .filter(|metadata| all_projects || metadata.is_in(roots))
            .map(|metadata| {
                let live = self.live.get(&metadata.id).map(|session| session.read(cx));
                SessionSummary {
                    id: metadata.id.clone(),
                    kind: metadata.kind,
                    title: display_title(&metadata.title),
                    created_at: metadata.created_at,
                    updated_at: metadata.updated_at,
                    working: live.is_some_and(|session| session.is_working()),
                    needs_input: live.is_some_and(|session| !session.pending_questions.is_empty()),
                    pinned: metadata.pinned,
                    parent_id: metadata.parent_id.clone(),
                    side_chat: metadata.side_chat,
                    outcome: metadata.outcome,
                    unseen: metadata.unseen,
                    project_root: metadata.project_root().to_path_buf(),
                    branch: metadata.branch.clone(),
                    worktree: (metadata.cwd != metadata.project_root())
                        .then(|| metadata.cwd.clone()),
                    native_session_id: metadata.native_session_id.clone(),
                    workflow: metadata.workflow,
                    scheduled: metadata.scheduled,
                    archived: metadata.archived_at.is_some(),
                    busy: live.is_some_and(|session| session.is_busy()),
                    has_agent: live.is_some_and(|session| session.has_agent()),
                    in_terminal: live.is_some_and(|session| session.is_in_terminal()),
                    web_id: self
                        .running_outside(cx)
                        .iter()
                        .find(|running| metadata.native_session_id.as_ref() == Some(&running.id))
                        .and_then(|running| running.web_id.clone())
                        .or_else(|| {
                            live.and_then(|session| session.remote_control.web_id())
                                .map(str::to_owned)
                        }),
                }
            })
            .collect()
    }

    /// [`Self::sessions_in`] without the chats that carry out workflow tasks, except those of
    /// scheduled workflows if the user wants to see them.
    pub fn listed_sessions_in(&self, roots: &[PathBuf], cx: &App) -> Vec<SessionSummary> {
        let shows_scheduled = self.list_prefs.show_scheduled;
        let mut summaries = self.sessions_in(roots, cx);
        summaries.retain(|summary| !summary.workflow || (shows_scheduled && summary.scheduled));
        summaries
    }

    pub fn sessions_metadata(&self) -> impl Iterator<Item = &SessionMetadata> + Clone {
        self.sessions.iter()
    }

    pub(crate) fn directory(&self) -> Arc<Path> {
        self.directory.clone()
    }

    pub fn list_prefs(&self) -> &ChatListPrefs {
        &self.list_prefs
    }

    pub fn update_list_prefs(&mut self, change: impl FnOnce(&mut ChatListPrefs), cx: &mut Context<Self>) {
        change(&mut self.list_prefs);
        let prefs = self.list_prefs.clone();
        let path = chat_list_path(&self.directory);
        let previous_save = std::mem::replace(&mut self.save_list_prefs_task, Task::ready(()));
        self.save_list_prefs_task = cx.background_spawn(async move {
            previous_save.await;
            serde_json::to_vec_pretty(&prefs)
                .map_err(anyhow::Error::from)
                .and_then(|json| write_atomically(&path, &json))
                .log_err();
        });
        cx.notify();
    }

    pub fn saved_messages(&self) -> &[SavedMessage] {
        &self.saved_messages
    }

    pub fn saved_text(&self, chat_id: &str, entry: usize) -> Option<&str> {
        self.saved_messages
            .iter()
            .find(|saved| saved.chat_id == chat_id && saved.entry == entry)
            .map(|saved| saved.text.as_str())
    }

    fn update_saved_messages(
        &mut self,
        change: impl FnOnce(&mut Vec<SavedMessage>),
        cx: &mut Context<Self>,
    ) {
        change(&mut self.saved_messages);
        let saved = self.saved_messages.clone();
        let path = saved_messages_path(&self.directory);
        let previous_save = std::mem::replace(&mut self.save_saved_messages_task, Task::ready(()));
        self.save_saved_messages_task = cx.background_spawn(async move {
            previous_save.await;
            serde_json::to_vec_pretty(&saved)
                .map_err(anyhow::Error::from)
                .and_then(|json| write_atomically(&path, &json))
                .log_err();
        });
        cx.notify();
    }

    pub fn toggle_saved_message(
        &mut self,
        chat_id: &str,
        entry: usize,
        text: String,
        from_agent: bool,
        cx: &mut Context<Self>,
    ) {
        let saved = self.saved_text(chat_id, entry) == Some(text.as_str());
        self.update_saved_messages(
            |saved_messages| {
                saved_messages
                    .retain(|message| !(message.chat_id == chat_id && message.entry == entry));
                if !saved {
                    saved_messages.push(SavedMessage {
                        chat_id: chat_id.to_string(),
                        entry,
                        text,
                        from_agent,
                        saved_at: now(),
                    });
                }
            },
            cx,
        );
    }

    pub fn update_session_metadata(
        &mut self,
        id: &str,
        change: impl FnOnce(&mut SessionMetadata),
        cx: &mut Context<Self>,
    ) {
        if let Some(session) = self.live.get(id).cloned() {
            session.update(cx, |session, cx| session.update_metadata(change, cx));
            return;
        }
        let Some(metadata) = self.sessions.iter_mut().find(|metadata| metadata.id == id) else {
            return;
        };
        change(metadata);
        let metadata = metadata.clone();
        let path = metadata_path(&self.directory, &metadata.id);
        let previous_write = self
            .metadata_writes
            .remove(&metadata.id)
            .unwrap_or_else(|| Task::ready(()));
        let write = cx.background_spawn(async move {
            previous_write.await;
            serde_json::to_vec_pretty(&metadata)
                .map_err(anyhow::Error::from)
                .and_then(|json| write_atomically(&path, &json))
                .log_err();
        });
        self.metadata_writes.insert(id.to_string(), write);
        self.sort();
        cx.notify();
    }

    pub fn rename_session(&mut self, id: &str, title: String, cx: &mut Context<Self>) {
        let title = title.trim().to_string();
        if title.is_empty() {
            return;
        }
        self.update_session_metadata(id, |metadata| metadata.title = title, cx);
    }

    pub fn set_pinned(&mut self, id: &str, pinned: bool, cx: &mut Context<Self>) {
        self.update_session_metadata(id, |metadata| metadata.pinned = pinned, cx);
    }

    /// Archives a chat, which ends its waiting agent, or takes it out of the archive.
    pub(crate) fn set_archived(&mut self, id: &str, archived: bool, cx: &mut Context<Self>) {
        let live = self.live.get(id).filter(|_| archived).cloned();
        if let Some(session) = live.filter(|session| !session.read(cx).is_busy()) {
            session
                .update(cx, |session, _| session.end_idle_agent())
                .detach();
        }
        let archived_at = archived.then(now);
        self.update_session_metadata(id, |metadata| metadata.archived_at = archived_at, cx);
    }

    pub fn fork_session(
        &mut self,
        id: &str,
        side_chat: bool,
        cx: &mut Context<Self>,
    ) -> Task<Result<Entity<AgentSession>>> {
        self.fork_session_in(id, side_chat, None, cx)
    }

    /// Forks a chat; with a `worktree` the fork runs there instead of sharing the parent's directory.
    pub fn fork_session_in(
        &mut self,
        id: &str,
        side_chat: bool,
        worktree: Option<ForkWorktree>,
        cx: &mut Context<Self>,
    ) -> Task<Result<Entity<AgentSession>>> {
        let opening = self.open_session(id, cx);
        cx.spawn(async move |this, cx| {
            let parent = opening.await?;
            this.update(cx, |this, cx| {
                let (parent_metadata, mut entries, parent_working) =
                    parent.read_with(cx, |parent, cx| {
                        let mut entries = parent.transcript.serialize(cx);
                        if parent.is_working()
                            && let Some(last_user) = entries
                                .iter()
                                .rposition(|entry| matches!(entry, SerializedEntry::User { .. }))
                        {
                            entries.truncate(last_user);
                        }
                        (parent.metadata.clone(), entries, parent.is_working())
                    });
                if let Some(keep) = worktree.as_ref().and_then(|worktree| worktree.keep_entries) {
                    entries.truncate(keep);
                }
                let mut metadata = SessionMetadata::new(
                    parent_metadata.kind,
                    parent_metadata.cwd.clone(),
                    parent_metadata.settings.clone(),
                );
                metadata.parent_id = Some(parent_metadata.id.clone());
                metadata.settings.permission = parent_metadata.settings.permission;
                metadata.side_chat = side_chat;
                metadata.project_root = parent_metadata.project_root.clone();
                metadata.branch = parent_metadata.branch.clone();
                metadata.base_commit = parent_metadata.base_commit.clone();
                metadata.fork_context = fork_context(&entries);
                // The agent keeps its saved chats per directory, so a fork in another directory
                // cannot copy the parent natively: it continues from the transcript instead. So does
                // one of a chat whose agent still knows messages that were taken back.
                if !parent_working && worktree.is_none() && parent_metadata.dropped_prompt.is_none()
                {
                    metadata.fork_source = parent_metadata.native_session_id.clone();
                }
                if let Some(worktree) = worktree {
                    metadata.project_root = Some(parent_metadata.project_root().to_path_buf());
                    metadata.cwd = worktree.path;
                    metadata.branch = Some(worktree.branch);
                    metadata.base_commit = worktree.base_commit;
                }
                let parent_title = if parent_metadata.title.is_empty() {
                    NEW_CHAT_TITLE.to_string()
                } else {
                    parent_metadata.title.clone()
                };
                let template = if side_chat {
                    entries.clear();
                    SIDE_CHAT_NOTICE
                } else {
                    metadata.title = fork_title(&parent_metadata.title, &this.sessions);
                    FORKED_NOTICE
                };
                let notice = i18n::format(
                    SharedString::new_static(template),
                    &[("title", &parent_title)],
                );
                entries.push(SerializedEntry::Notice {
                    text: notice.to_string(),
                    is_error: false,
                });
                Ok(this.insert_session(metadata, SavedTranscript::EntriesOnly(entries), cx))
            })?
        })
    }

    fn insert_session(
        &mut self,
        metadata: SessionMetadata,
        saved: SavedTranscript,
        cx: &mut Context<Self>,
    ) -> Entity<AgentSession> {
        let languages = self.languages.clone();
        let directory = self.directory.clone();
        let harness = self.harness(metadata.kind);
        let session = cx.new(|cx| {
            let mut session =
                AgentSession::new(directory, harness, metadata.clone(), saved, languages, cx);
            session.touch(cx);
            session
        });
        self.sessions.push(metadata);
        self.sort();
        self.track(session.clone(), cx);
        session
    }

    /// Chats the agent's own app saved for `cwd`, minus the ones Crab runs itself.
    pub fn external_sessions(
        &mut self,
        kind: AgentKind,
        cwd: PathBuf,
        cx: &mut Context<Self>,
    ) -> Task<Result<Vec<ExternalSession>>> {
        let harness = self.harness(kind);
        let listing = spawn_agent_work(cx, async move { harness.external_sessions(&cwd).await });
        cx.spawn(async move |this, cx| {
            let sessions = listing.await??;
            this.read_with(cx, |this, _| {
                let own: HashSet<&str> = this
                    .sessions
                    .iter()
                    .filter_map(|metadata| metadata.native_session_id.as_deref())
                    .collect();
                sessions
                    .into_iter()
                    .filter(|session| !own.contains(session.id.as_str()))
                    .collect()
            })
        })
    }

    /// The sessions an agent runs right now, Crab's own included.
    pub(crate) fn list_running(
        &mut self,
        kind: AgentKind,
        cx: &mut Context<Self>,
    ) -> Task<Result<Vec<RunningSession>>> {
        let harness = self.harness(kind);
        let listing = spawn_agent_work(cx, async move { harness.running_sessions().await });
        cx.spawn(async move |_, _| Ok(listing.await??))
    }

    /// Takes in which sessions `kind` runs, and nothing about those of other agents.
    pub(crate) fn set_running(
        &mut self,
        kind: AgentKind,
        mut running: Vec<RunningSession>,
        cx: &mut Context<Self>,
    ) {
        self.reading_along.retain(|session| {
            session
                .update(cx, |session, cx| {
                    if session.kind() != kind {
                        return;
                    }
                    let id = session.outside().map(|outside| outside.id.clone());
                    let now = running.iter().find(|running| Some(&running.id) == id.as_ref());
                    session.see_outside(now, cx);
                })
                .is_ok()
        });
        let others = self.running.iter();
        running.extend(others.filter(|other| other.agent != kind.harness_id()).cloned());
        // Whichever agent was asked last, so that the same sessions compare as equal.
        running.sort_by_key(|session| session.agent as u8);
        if self.running != running {
            self.running = running;
            cx.notify();
        }
    }

    /// What runs on this computer outside Crab, in any folder; empty when the user does not want
    /// to see it, as it is not kept up to date then.
    pub(crate) fn running_outside(&self, cx: &App) -> &[RunningSession] {
        if AgentChatSettings::get_global(cx).show_outside_sessions {
            &self.running
        } else {
            &[]
        }
    }

    /// The ids on the web of what is listed as a chat on this computer, in Crab or outside it.
    pub(crate) fn web_ids_here<'a>(&'a self, cx: &'a App) -> HashSet<&'a str> {
        let outside = self.running_outside(cx).iter();
        let own = self.live.values();
        outside
            .filter_map(|running| running.web_id.as_deref())
            .chain(own.filter_map(|session| session.read(cx).remote_control.web_id()))
            .collect()
    }

    pub(crate) fn cloud_sessions(&self) -> &[CloudSession] {
        &self.cloud_sessions
    }

    pub(crate) fn set_cloud_sessions(
        &mut self,
        sessions: Vec<CloudSession>,
        cx: &mut Context<Self>,
    ) {
        if self.cloud_sessions != sessions {
            self.cloud_sessions = sessions;
            cx.notify();
        }
    }

    pub(crate) fn reads_along(&self) -> bool {
        self.reading_along
            .iter()
            .any(|session| session.upgrade().is_some())
    }

    /// The sessions running outside Crab in or under `roots`, newest first, if the user wants to
    /// see them.
    pub(crate) fn outside_sessions_in(&self, roots: &[PathBuf], cx: &App) -> Vec<RunningSession> {
        let settings = AgentChatSettings::get_global(cx);
        if !settings.show_outside_sessions {
            return Vec::new();
        }
        let own: HashSet<&str> = self
            .sessions
            .iter()
            .filter_map(|metadata| metadata.native_session_id.as_deref())
            .collect();
        let mut sessions: Vec<RunningSession> = self
            .running
            .iter()
            .filter(|session| !own.contains(session.id.as_str()))
            .filter(|session| settings.agents().contains(&AgentKind::of(session.agent)))
            .filter(|session| {
                self.list_prefs.admits(
                    AgentKind::of(session.agent),
                    session.state == RunningState::Working,
                    matches!(session.state, RunningState::Waiting { .. }),
                    false,
                )
            })
            .filter(|session| {
                self.list_prefs.all_projects
                    || crate::outside_sessions::root_of(session, roots).is_some()
            })
            .cloned()
            .collect();
        sessions.sort_by_key(|session| std::cmp::Reverse(session.started_at));
        sessions
    }

    /// What was said so far in `running`.
    pub(crate) fn read_running(
        &mut self,
        kind: AgentKind,
        running: &RunningSession,
        cx: &mut Context<Self>,
    ) -> Task<Result<Vec<AgentEvent>>> {
        let harness = self.harness(kind);
        let (cwd, id) = (running.cwd.clone(), running.id.clone());
        let reading =
            spawn_agent_work(cx, async move { harness.external_history(&cwd, &id).await });
        cx.spawn(async move |_, _| Ok(reading.await??))
    }

    /// A chat that shows `running`, which said `events` so far. The store does not list it.
    pub(crate) fn add_outside(
        &mut self,
        kind: AgentKind,
        running: RunningSession,
        events: Vec<AgentEvent>,
        cx: &mut Context<Self>,
    ) -> Entity<AgentSession> {
        let mut metadata =
            SessionMetadata::new(kind, running.cwd.clone(), self.new_chat_settings(kind, cx));
        metadata.title = title_from(&running.title);
        let harness = self.harness(kind);
        let (directory, languages) = (self.directory.clone(), self.languages.clone());
        let session = cx.new(|cx| {
            let saved = SavedTranscript::EntriesOnly(Vec::new());
            let mut session =
                AgentSession::new(directory, harness, metadata, saved, languages, cx);
            session.outside = Some(Outside {
                running,
                ended: false,
                events: Vec::new(),
                subagent_events: BTreeMap::new(),
                _following: Task::ready(()),
            });
            session.show_outside(events, cx);
            session
        });
        self.reading_along.push(session.downgrade());
        session
    }

    /// Ends the session `shown` shows and goes on with the same chat in Crab. Nothing is made
    /// here unless that session is known to be gone: two agents must not write one chat.
    pub(crate) fn take_over(
        &mut self,
        shown: &Entity<AgentSession>,
        project_root: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) -> Task<Result<Entity<AgentSession>>> {
        let session = shown.read(cx);
        let Some(running) = session.outside().cloned() else {
            return Task::ready(Err(anyhow::anyhow!("the chat does not run outside Crab")));
        };
        let (kind, settings) = (session.kind(), session.settings().clone());
        let harness = self.harness(kind);
        let taking = spawn_agent_work(cx, {
            let running = running.clone();
            async move {
                harness.end_running_session(&running.id).await?;
                harness.external_history(&running.cwd, &running.id).await
            }
        });
        cx.spawn(async move |this, cx| {
            let events = taking.await??;
            this.update(cx, |this, cx| {
                this.running.retain(|other| other.id != running.id);
                let mut metadata = SessionMetadata::new(kind, running.cwd, settings);
                metadata.title = title_from(&running.title);
                metadata.project_root = project_root.filter(|root| *root != metadata.cwd);
                metadata.native_session_id = Some(running.id);
                // Ending a session that had nothing left to do cut nothing off.
                metadata.outcome =
                    (running.state == RunningState::Idle).then_some(ChatOutcome::Completed);
                let session =
                    this.insert_session(metadata, SavedTranscript::EntriesOnly(Vec::new()), cx);
                session.update(cx, |session, cx| {
                    session.load_history(events, SharedString::new_static(TAKEN_OVER_NOTICE), cx)
                });
                session
            })
        })
    }

    /// The agent copies the saved chat on the first message, so the original stays as it was.
    pub fn continue_external(
        &mut self,
        kind: AgentKind,
        cwd: PathBuf,
        project_root: Option<PathBuf>,
        external: ExternalSession,
        cx: &mut Context<Self>,
    ) -> Task<Result<Entity<AgentSession>>> {
        let harness = self.harness(kind);
        let history = spawn_agent_work(cx, {
            let cwd = cwd.clone();
            let id = external.id.clone();
            async move { harness.external_history(&cwd, &id).await }
        });
        cx.spawn(async move |this, cx| {
            let events = history.await??;
            this.update(cx, |this, cx| {
                let mut metadata =
                    SessionMetadata::new(kind, cwd, this.new_chat_settings(kind, cx));
                metadata.title = title_from(&external.title);
                metadata.project_root = project_root.filter(|root| *root != metadata.cwd);
                metadata.fork_source = Some(external.id);
                let session =
                    this.insert_session(metadata, SavedTranscript::EntriesOnly(Vec::new()), cx);
                session.update(cx, |session, cx| {
                    session.load_external_history(events, kind.label().to_owned(), cx)
                });
                session
            })
        })
    }

    pub fn create_session(
        &mut self,
        kind: AgentKind,
        cwd: PathBuf,
        cx: &mut Context<Self>,
    ) -> Entity<AgentSession> {
        self.create_session_in(kind, cwd, None, None, None, cx)
    }

    pub fn create_session_in(
        &mut self,
        kind: AgentKind,
        cwd: PathBuf,
        project_root: Option<PathBuf>,
        branch: Option<String>,
        base_commit: Option<String>,
        cx: &mut Context<Self>,
    ) -> Entity<AgentSession> {
        let mut metadata = SessionMetadata::new(kind, cwd, self.new_chat_settings(kind, cx));
        metadata.project_root = project_root.filter(|root| *root != metadata.cwd);
        metadata.branch = branch;
        metadata.base_commit = base_commit;
        let languages = self.languages.clone();
        let directory = self.directory.clone();
        let harness = self.harness(kind);
        let session = cx.new(|cx| {
            AgentSession::new(
                directory,
                harness,
                metadata.clone(),
                SavedTranscript::EntriesOnly(Vec::new()),
                languages,
                cx,
            )
        });
        self.sessions.push(metadata);
        self.sort();
        self.track(session.clone(), cx);
        session
    }

    /// A chat made from a thread bundle: the transcript is kept as it was, and the agent
    /// continues from it as from a fork, since it has no saved chat of its own here.
    pub(crate) fn import_session(
        &mut self,
        kind: AgentKind,
        cwd: PathBuf,
        project_root: Option<PathBuf>,
        branch: Option<String>,
        base_commit: Option<String>,
        title: String,
        mut entries: Vec<SerializedEntry>,
        cx: &mut Context<Self>,
    ) -> Entity<AgentSession> {
        let mut metadata = SessionMetadata::new(kind, cwd, self.new_chat_settings(kind, cx));
        metadata.project_root = project_root.filter(|root| *root != metadata.cwd);
        metadata.branch = branch;
        metadata.base_commit = base_commit;
        metadata.title = title;
        metadata.fork_context = fork_context(&entries);
        entries.push(SerializedEntry::Notice {
            text: n!("Imported from a thread bundle.").to_string(),
            is_error: false,
        });
        self.insert_session(metadata, SavedTranscript::EntriesOnly(entries), cx)
    }

    /// Opens a saved chat, after making its worktree again if Crab removed it. One that cannot be
    /// made again does not keep the chat from being read: the chat says so.
    pub fn open_session(
        &mut self,
        id: &str,
        cx: &mut Context<Self>,
    ) -> Task<Result<Entity<AgentSession>>> {
        let opening = self
            .opening
            .get(id)
            .and_then(Weak::upgrade)
            .unwrap_or_default();
        self.opening.retain(|_, opening| opening.strong_count() > 0);
        self.opening.insert(id.to_string(), Rc::downgrade(&opening));
        let removing = self.removing.get(id).cloned();
        if removing.is_none()
            && let Some(session) = self.live.get(id).cloned()
            && !self.restoring.contains_key(id)
            && session.read(cx).metadata.cwd.is_dir()
        {
            keep_opening(opening, cx);
            return Task::ready(Ok(session));
        }
        let id = id.to_string();
        cx.spawn(async move |this, cx| {
            // A folder that is being removed still looks as if it were there.
            if let Some(removing) = removing {
                removing.await;
            }
            let restoring = this.update(cx, |this, cx| this.restore_worktree(&id, cx))?;
            let failure = match restoring {
                Some(restoring) => restoring.await,
                None => None,
            };
            let session = this
                .update(cx, |this, cx| this.load_session(&id, cx))?
                .await?;
            if let Some(error) = failure {
                session.update(cx, |session, cx| {
                    let text = t!(
                        "The folder this chat worked in couldn't be made again: {error}",
                        error = error
                    );
                    session.push_notice(text.to_string(), true, cx)
                });
            }
            cx.update(|cx| keep_opening(opening, cx));
            Ok(session)
        })
    }

    pub(crate) fn is_opening(&self, id: &str) -> bool {
        self.opening
            .get(id)
            .is_some_and(|opening| opening.strong_count() > 0)
    }

    /// Has whoever opens the chat wait for `until_over`, the end of its worktree's removal.
    pub(crate) fn started_removing(
        &mut self,
        id: String,
        until_over: Shared<BoxFuture<'static, ()>>,
    ) {
        self.removing.insert(id, until_over);
    }

    /// Held while a worktree is looked at and removed.
    pub(crate) fn clean_up_turn(&self) -> Arc<futures::lock::Mutex<()>> {
        self.clean_up_turn.clone()
    }

    /// The end of the removal of the chat's worktree, while one is going on.
    pub(crate) fn removal(&self, id: &str) -> Option<Shared<BoxFuture<'static, ()>>> {
        self.removing.get(id).cloned()
    }

    pub(crate) fn stopped_removing(&mut self, id: &str) {
        self.removing.remove(id);
    }

    /// `None` when the chat's folder is there, or was not removed by Crab.
    fn restore_worktree(
        &mut self,
        id: &str,
        cx: &mut Context<Self>,
    ) -> Option<Shared<Task<Option<SharedString>>>> {
        if let Some(restoring) = self.restoring.get(id) {
            return Some(restoring.clone());
        }
        let metadata = self.sessions.iter().find(|metadata| metadata.id == id)?;
        let repository = metadata.removed_worktree.clone()?;
        let branch = metadata.branch.clone()?;
        let path = metadata.cwd.clone();
        if path.is_dir() {
            return None;
        }
        let id = id.to_string();
        let restoring = cx
            .spawn({
                let id = id.clone();
                async move |this, cx| {
                    let restored = cx
                        .background_spawn({
                            let (id, path) = (id.clone(), path.clone());
                            async move {
                                crate::workflow_worktrees::restore(&repository, &path, &branch, &id)
                                    .await
                            }
                        })
                        .await
                        .with_context(|| format!("making {} again", path.display()));
                    if let Ok(created_at) = restored
                        && !crate::scratch_repo::is_scratch_path(&path)
                    {
                        cx.update(|cx| {
                            git_ui_core::created_worktrees::record_created_worktree(
                                &path, None, created_at, cx,
                            )
                        })
                        .await
                        .log_err();
                    }
                    this.update(cx, |this, cx| {
                        this.restoring.remove(&id);
                        if restored.is_ok() {
                            this.update_session_metadata(
                                &id,
                                |metadata| metadata.removed_worktree = None,
                                cx,
                            );
                        }
                    })
                    .ok();
                    restored.err().map(|error| {
                        log::error!("{error:#}");
                        format!("{error:#}").into()
                    })
                }
            })
            .shared();
        self.restoring.insert(id, restoring.clone());
        Some(restoring)
    }

    pub(crate) fn live_session(&self, id: &str) -> Option<Entity<AgentSession>> {
        self.live.get(id).cloned()
    }

    /// The chat `id` that only shows a session running outside Crab, while something shows it.
    pub(crate) fn outside_session(&self, id: &str, cx: &App) -> Option<Entity<AgentSession>> {
        self.find_outside(|session| session.metadata().id == id, cx)
    }

    /// The chat that shows the session `running` outside Crab, while something shows it.
    pub(crate) fn chat_showing(&self, running: &str, cx: &App) -> Option<Entity<AgentSession>> {
        self.find_outside(
            |session| session.outside().is_some_and(|shown| shown.id == running),
            cx,
        )
    }

    fn find_outside(
        &self,
        is_wanted: impl Fn(&AgentSession) -> bool,
        cx: &App,
    ) -> Option<Entity<AgentSession>> {
        self.reading_along
            .iter()
            .filter_map(|session| session.upgrade())
            .find(|session| is_wanted(session.read(cx)))
    }

    /// The branches of saved chats. A worktree that was removed may be made again under its old
    /// name, so no new one may take it.
    pub(crate) fn branches_of_chats(cx: &App) -> Vec<String> {
        cx.try_global::<GlobalAgentStore>()
            .map(|store| {
                store
                    .0
                    .read(cx)
                    .sessions
                    .iter()
                    .filter_map(|metadata| metadata.branch.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    fn load_session(
        &mut self,
        id: &str,
        cx: &mut Context<Self>,
    ) -> Task<Result<Entity<AgentSession>>> {
        if let Some(session) = self.live.get(id) {
            return Task::ready(Ok(session.clone()));
        }
        let Some(metadata) = self
            .sessions
            .iter()
            .find(|metadata| metadata.id == id)
            .cloned()
        else {
            return Task::ready(Err(anyhow::anyhow!("chat {id} not found")));
        };
        let directory = self.directory.clone();
        cx.spawn(async move |this, cx| {
            let id = metadata.id.clone();
            let entries = cx
                .background_spawn({
                    let directory = directory.clone();
                    async move { read_transcript(&directory, &id) }
                })
                .await?;
            this.update(cx, |this, cx| {
                if let Some(session) = this.live.get(&metadata.id) {
                    return Ok(session.clone());
                }
                if !this.sessions.iter().any(|known| known.id == metadata.id) {
                    anyhow::bail!("chat {} was deleted", metadata.id);
                }
                let languages = this.languages.clone();
                let harness = this.harness(metadata.kind);
                let pending_write = this.metadata_writes.remove(&metadata.id);
                let session = cx.new(|cx| {
                    let mut session =
                        AgentSession::new(directory, harness, metadata, entries, languages, cx);
                    if let Some(pending_write) = pending_write {
                        session.save_metadata_task = pending_write;
                    }
                    if session.metadata.agent_session_removed
                        && session.metadata.native_session_id.is_none()
                    {
                        session.metadata.fork_context =
                            fork_context(&session.transcript.serialize(cx));
                    }
                    session
                });
                this.track(session.clone(), cx);
                Ok(session)
            })?
        })
    }

    /// Removes the session the agent of chat `id` keeps of it, so that the chat goes on from
    /// Crab's own copy. Leaves it alone while the chat is open, when Crab has no conversation to
    /// go on from, and when the agent cannot remove one. Returns whether it was removed.
    pub(crate) fn remove_agent_session(
        &mut self,
        id: &str,
        cx: &mut Context<Self>,
    ) -> Task<Result<bool>> {
        let Some(metadata) = self
            .sessions
            .iter()
            .find(|metadata| metadata.id == id)
            .cloned()
        else {
            return Task::ready(Ok(false));
        };
        let Some(session) = metadata.native_session_id.clone() else {
            return Task::ready(Ok(false));
        };
        if !self.harness(metadata.kind).deletes_saved_sessions() {
            return Task::ready(Ok(false));
        }
        let id = id.to_string();
        let directory = self.directory.clone();
        cx.spawn(async move |this, cx| {
            let has_copy = cx
                .background_spawn({
                    let (directory, id) = (directory.clone(), id.clone());
                    async move {
                        let entries = match read_transcript(&directory, &id)? {
                            SavedTranscript::EntriesOnly(entries)
                            | SavedTranscript::Current { entries, .. } => entries,
                        };
                        anyhow::Ok(fork_context(&entries).is_some())
                    }
                })
                .await?;
            // Whoever opens the chat meanwhile must find either the session or the mark that it
            // is gone, after a crash too: the mark is saved before anything is removed.
            let marked = this.update(cx, |this, cx| {
                let is_open = this.live.contains_key(&id) || this.is_opening(&id);
                let is_same = this
                    .sessions
                    .iter()
                    .any(|known| known.id == id && known.native_session_id == Some(session.clone()));
                if !has_copy || is_open || !is_same {
                    return None;
                }
                this.update_session_metadata(
                    &id,
                    |metadata| {
                        metadata.native_session_id = None;
                        metadata.agent_session_removed = true;
                    },
                    cx,
                );
                let write = this.metadata_writes.remove(&id)?;
                let (written, saved) = futures::channel::oneshot::channel();
                let write = cx.background_spawn(async move {
                    write.await;
                    if written.send(()).is_err() {
                        log::debug!("nobody waits for the chat to be saved any more");
                    }
                });
                this.metadata_writes.insert(id.clone(), write);
                Some(saved)
            })?;
            let Some(saved) = marked else {
                return Ok(false);
            };
            let removed = async {
                saved.await?;
                let path = metadata_path(&directory, &id);
                cx.background_spawn(async move {
                    let saved: SessionMetadata = serde_json::from_slice(&std::fs::read(path)?)?;
                    anyhow::ensure!(saved.agent_session_removed, "the chat was not saved");
                    anyhow::Ok(())
                })
                .await?;
                this.update(cx, |this, cx| {
                    this.delete_agent_session(&metadata, session.clone(), cx)
                })?
                .await
            }
            .await;
            if let Err(error) = removed {
                this.update(cx, |this, cx| {
                    this.update_session_metadata(
                        &id,
                        |metadata| {
                            if metadata.agent_session_removed {
                                metadata.agent_session_removed = false;
                                metadata.fork_context = None;
                                metadata.native_session_id = Some(session);
                            }
                        },
                        cx,
                    )
                })?;
                return Err(error);
            }
            Ok(true)
        })
    }

    /// Has the agent of a chat with `metadata` remove its `session`, whatever the chat says.
    fn delete_agent_session(
        &mut self,
        metadata: &SessionMetadata,
        session: String,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        let harness = self.harness(metadata.kind);
        // Its worktree may be gone; the agent then finds the session from the project.
        let folder = if metadata.cwd.is_dir() {
            metadata.cwd.clone()
        } else {
            metadata.project_root().to_path_buf()
        };
        let deleting = spawn_agent_work(cx, async move {
            harness.delete_saved_session(&folder, &session).await
        });
        cx.spawn(async move |_, _| {
            deleting.await??;
            Ok(())
        })
    }

    /// Removes the agent's own sessions of `chats`, which are about to be deleted. One that
    /// another chat is still to copy stays.
    pub(crate) fn delete_agent_sessions_of(&mut self, chats: &[String], cx: &mut Context<Self>) {
        let doomed: Vec<(SessionMetadata, String)> = self
            .sessions
            .iter()
            .filter(|metadata| metadata.workflow && chats.contains(&metadata.id))
            .filter_map(|metadata| Some((metadata.clone(), metadata.native_session_id.clone()?)))
            .filter(|(_, session)| {
                !self.sessions.iter().any(|other| {
                    !chats.contains(&other.id)
                        && (other.fork_source.as_ref() == Some(session)
                            || other.native_session_id.as_ref() == Some(session))
                })
            })
            .collect();
        for (metadata, session) in doomed {
            if self.harness(metadata.kind).deletes_saved_sessions() {
                self.delete_agent_session(&metadata, session, cx)
                    .detach_and_log_err(cx);
            }
        }
    }

    pub fn delete_session(&mut self, id: &str, cx: &mut Context<Self>) {
        let mut pending_writes = self
            .live
            .remove(id)
            .map(|session| session.update(cx, |session, cx| session.close_for_deletion(cx)))
            .unwrap_or_default();
        pending_writes.extend(self.metadata_writes.remove(id));
        // The history ref lives in the shared repository, so the project root reaches it even
        // after the chat's own worktree is gone.
        let history_repository = self
            .sessions
            .iter()
            .find(|metadata| metadata.id == id)
            .filter(|metadata| metadata.cwd != metadata.project_root())
            .map(|metadata| metadata.project_root().to_path_buf());
        self.sessions.retain(|metadata| metadata.id != id);
        if self
            .saved_messages
            .iter()
            .any(|message| message.chat_id == id)
        {
            self.update_saved_messages(|saved| saved.retain(|message| message.chat_id != id), cx);
        }
        let id = id.to_string();
        let directory = self.directory.clone();
        cx.background_spawn(async move {
            // Independent of the pending writes, which can wait for the agent process to exit.
            if let Some(repository) = history_repository
                && repository.is_dir()
            {
                turn_history::delete_history_ref(&repository, &id)
                    .await
                    .log_err();
            }
            futures::future::join_all(pending_writes).await;
            let _guard = FILE_LOCK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for path in [
                metadata_path(&directory, &id),
                entries_path(&directory, &id),
                turn_history::turn_history_path(&directory, &id),
            ] {
                match std::fs::remove_file(&path) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => log::error!("failed to delete {}: {error}", path.display()),
                }
            }
        })
        .detach();
        cx.notify();
    }

    pub fn models_discovered(&self, kind: AgentKind) -> Option<&[Model]> {
        self.catalogs
            .get(&kind)
            .filter(|catalog| catalog.loaded && !catalog.models.is_empty())
            .map(|catalog| catalog.models.as_slice())
    }

    fn track(&mut self, session: Entity<AgentSession>, cx: &mut Context<Self>) {
        let id = session.read(cx).metadata.id.clone();
        cx.observe(&session, |_, _, cx| cx.notify()).detach();
        cx.subscribe(&session, |this, session, event, cx| match event {
            SessionEvent::MetadataChanged => {
                let metadata = session.read(cx).metadata.clone();
                // A native fork copies the parent as it is at the fork's first run, so it must not have moved on.
                let stale_forks: Vec<String> = this
                    .sessions
                    .iter()
                    .filter(|fork| {
                        fork.parent_id.as_deref() == Some(metadata.id.as_str())
                            && fork.fork_source.is_some()
                            && fork.native_session_id.is_none()
                            && metadata.updated_at >= fork.created_at
                    })
                    .map(|fork| fork.id.clone())
                    .collect();
                if let Some(known) = this
                    .sessions
                    .iter_mut()
                    .find(|known| known.id == metadata.id)
                {
                    *known = metadata;
                }
                for fork in stale_forks {
                    this.update_session_metadata(&fork, |fork| fork.fork_source = None, cx);
                }
                this.sort();
                cx.notify();
            }
            SessionEvent::SettingsChanged => {
                let session = session.read(cx);
                let (kind, settings) = (session.kind(), session.settings().clone());
                this.remember_settings(kind, settings, cx);
            }
            SessionEvent::Finished { errored } => {
                let id = session.read(cx).metadata.id.clone();
                cx.emit(StoreEvent::SessionFinished {
                    id,
                    errored: *errored,
                });
            }
            SessionEvent::Stopped => {}
            SessionEvent::NeedsInput => {
                let id = session.read(cx).metadata.id.clone();
                cx.emit(StoreEvent::SessionNeedsInput { id });
            }
        })
        .detach();
        self.live.insert(id, session);
        cx.notify();
    }

    fn sort(&mut self) {
        self.sessions
            .sort_by_key(|metadata| std::cmp::Reverse(metadata.updated_at));
    }
}

async fn fetch_plan_usage(
    harness_id: HarnessId,
    request: Task<
        std::result::Result<
            std::result::Result<agent_harness::usage::UsageRequest, String>,
            gpui_tokio::JoinError,
        >,
    >,
    http: Arc<dyn http_client::HttpClient>,
) -> std::result::Result<PlanUsage, String> {
    use futures::AsyncReadExt as _;
    let request = request.await.map_err(|error| error.to_string())??;
    let mut builder = http_client::Request::builder()
        .method(http_client::Method::GET)
        .uri(request.url);
    for (name, value) in &request.headers {
        builder = builder.header(*name, value);
    }
    let unavailable =
        |error: anyhow::Error| t!("Usage unavailable: {error}", error = error).to_string();
    let http_request = builder
        .body(http_client::AsyncBody::empty())
        .map_err(|error| unavailable(error.into()))?;
    let mut response = http.send(http_request).await.map_err(unavailable)?;
    if !response.status().is_success() {
        return Err(agent_harness::usage::status_message(
            response.status().as_u16(),
        ));
    }
    let mut body = Vec::new();
    response
        .body_mut()
        .read_to_end(&mut body)
        .await
        .map_err(|error| unavailable(error.into()))?;
    let json: serde_json::Value =
        serde_json::from_slice(&body).map_err(|error| unavailable(error.into()))?;
    request
        .parse(harness_id, &json)
        .ok_or_else(|| t!("Usage unavailable: unexpected response").to_string())
}

fn metadata_files(directory: &Path) -> Result<Vec<PathBuf>> {
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).context("failed to list saved chats"),
    };
    let mut files = Vec::new();
    for entry in entries {
        let path = entry?.path();
        let is_metadata = path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with(".meta.json"));
        if is_metadata {
            files.push(path);
        }
    }
    Ok(files)
}

fn read_metadata(path: &Path) -> Result<SessionMetadata> {
    std::fs::read(path)
        .map_err(anyhow::Error::from)
        .and_then(|json| Ok(serde_json::from_slice::<SessionMetadata>(&json)?))
        .with_context(|| format!("failed to load {}", path.display()))
}

/// The files of the chats in `directory` that are left out of the list, as they can't be read.
pub(crate) fn unreadable_chats(directory: &Path) -> Result<Vec<PathBuf>> {
    let mut files = metadata_files(directory)?;
    // One deleted since it was listed is not unreadable.
    files.retain(|path| read_metadata(path).is_err() && path.exists());
    Ok(files)
}

fn load_all_metadata(directory: &Path) -> Result<Vec<SessionMetadata>> {
    let mut sessions: Vec<SessionMetadata> = metadata_files(directory)?
        .iter()
        .filter_map(|path| read_metadata(path).log_err())
        .collect();
    // Chats saved before they were marked as a workflow's are known from the runs that made them.
    if sessions.iter().any(|metadata| !metadata.workflow) {
        let workflow_chats = workflow_chats(&directory.join(WORKFLOW_RUNS_DIRECTORY));
        for metadata in &mut sessions {
            metadata.workflow |= workflow_chats.contains(&metadata.id);
        }
    }
    Ok(sessions)
}

/// The ids of the chats that carried out the tasks of the runs saved in `directory`.
fn workflow_chats(directory: &Path) -> HashSet<String> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return HashSet::default();
    };
    entries
        .filter_map(|entry| Some(entry.log_err()?.path()))
        .filter(|path| path.extension().is_some_and(|extension| extension == "json"))
        .filter_map(|path| {
            let json = std::fs::read(&path).log_err()?;
            serde_json::from_slice::<orchestrator::Run>(&json)
                .with_context(|| format!("failed to load {}", path.display()))
                .log_err()
        })
        .flat_map(|run| run.states.into_values())
        .flat_map(|state| {
            let tries = state.tries.into_iter().filter_map(|attempt| attempt.chat);
            state.chat.into_iter().chain(tries)
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use gpui::TestAppContext;

    fn fake_claude() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../agent_harness/tests/fixtures/fake-claude.sh")
    }

    pub(crate) fn new_store(directory: &Path, cx: &mut TestAppContext) -> Entity<AgentStore> {
        cx.executor().allow_parking();
        // SAFETY: tests in this crate only ever set these variables to the same fixtures.
        unsafe {
            std::env::set_var("CLAUDE_CODE_EXECUTABLE", fake_claude());
            std::env::set_var(
                "CLAUDE_CONFIG_DIR",
                fake_claude().with_file_name("claude-config"),
            );
        }
        cx.update(|cx| {
            gpui_tokio::init(cx);
            if !cx.has_global::<settings::SettingsStore>() {
                let settings = settings::SettingsStore::test(cx);
                cx.set_global(settings);
            }
            // Tests share one database otherwise, and the worktrees of two of them can have the
            // same path: one test then forgets the other's.
            if !cx.has_global::<db::AppDatabase>() {
                cx.set_global(db::AppDatabase::test_new());
            }
        });
        let languages = Arc::new(LanguageRegistry::test(cx.background_executor.clone()));
        cx.new(|cx| AgentStore::new(directory.into(), languages, cx))
    }

    /// A store in `directory` that [`AgentStore::global`] returns, so code that reaches the app's
    /// store never touches the real data directory.
    pub(crate) fn new_global_store(
        directory: &Path,
        cx: &mut TestAppContext,
    ) -> Entity<AgentStore> {
        let store = new_store(directory, cx);
        store.update(cx, |store, _| store.skip_plan_usage());
        cx.update(|cx| cx.set_global(GlobalAgentStore(store.clone())));
        store
    }

    pub(crate) fn run_until(
        cx: &mut TestAppContext,
        mut done: impl FnMut(&mut TestAppContext) -> bool,
    ) {
        for _ in 0..500 {
            cx.run_until_parked();
            if done(cx) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the agent never reached the expected state");
    }

    #[gpui::test]
    async fn remote_control_shows_what_is_said_elsewhere_and_outlives_a_stop(
        cx: &mut TestAppContext,
    ) {
        let directory = tempfile::tempdir().expect("temporary directory");
        std::fs::write(directory.path().join(".remote-control-fixture"), "").expect("a fixture");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        let is_on = |session: &AgentSession| {
            session.remote_control().state == RemoteControlState::Connected
        };
        session
            .update(cx, |session, cx| session.turn_on_remote_control(None, cx))
            .expect("turned on");
        run_until(cx, |cx| {
            session.read_with(cx, |session, _| {
                is_on(session)
                    && !session.is_working()
                    && session.metadata().native_session_id.is_some()
            })
        });
        session.read_with(cx, |session, _| {
            assert_eq!(session.remote_control().web_id(), Some("session_fake"));
            let said: Vec<&str> = session
                .entries()
                .iter()
                .filter_map(|entry| match entry {
                    Entry::User { text, .. } => Some(text.as_ref()),
                    _ => None,
                })
                .collect();
            assert_eq!(said, ["from my phone"]);
            assert_eq!(session.metadata().title, "from my phone");
            assert!(session.pending_questions().is_empty(), "answered elsewhere");
            assert!(session.rewind_points().is_empty(), "not a message of Crab's");
        });

        cx.update(|cx| {
            let mut settings = AgentChatSettings::get_global(cx).clone();
            settings.show_cloud_sessions = true;
            settings.show_outside_sessions = false;
            AgentChatSettings::override_global(settings, cx);
        });
        let on_the_web = |id: &str| CloudSession {
            id: id.into(),
            title: id.into(),
            state: RunningState::Idle,
            is_remote_control: true,
            is_connected: true,
            repository: None,
            branch: None,
            detail: None,
            archived: false,
            updated_at: 1,
        };
        store.update(cx, |store, cx| {
            store.update_list_prefs(|prefs| prefs.all_projects = true, cx);
            store.set_cloud_sessions(
                vec![on_the_web("session_fake"), on_the_web("session_other")],
                cx,
            );
            let listed: Vec<String> = crate::cloud_sessions::listed(store, &[], cx)
                .into_iter()
                .map(|session| session.id)
                .collect();
            assert_eq!(listed, ["session_other"], "Crab's own chat is listed already");
        });

        session.update(cx, |session, cx| session.stop(cx));
        run_until(cx, |cx| session.read_with(cx, |session, _| !is_on(session)));
        run_until(cx, |cx| session.read_with(cx, |session, _| is_on(session)));

        session.update(cx, |session, cx| session.turn_off_remote_control(cx));
        run_until(cx, |cx| {
            session.read_with(cx, |session, _| {
                session.remote_control().state == RemoteControlState::Off
            })
        });
        session.update(cx, |session, cx| {
            assert!(session.run.is_some(), "the agent goes on");
            session.end_agent(cx);
            assert!(session.run.is_none());
        });
        cx.run_until_parked();
        session.read_with(cx, |session, _| assert!(session.run.is_none()));
    }

    #[gpui::test]
    async fn an_approved_plan_gives_the_chosen_mode_back(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        for (answer, still_plans) in [
            (agent_harness::claude::PLAN_KEEP, true),
            (agent_harness::claude::PLAN_APPROVE, false),
        ] {
            session.update(cx, |session, cx| {
                session.update_settings(
                    |settings| settings.permission = PermissionMode::FullAccess,
                    cx,
                );
                session.set_planning(true, cx);
                assert!(!session.skips_prompts());
                session.send_message("scenario:plan".to_string(), cx);
            });
            run_until(cx, |cx| {
                session.read_with(cx, |session, _| !session.pending_questions().is_empty())
            });
            session.update(cx, |session, cx| {
                let question = session.pending_questions()[0].questions[0].clone();
                session.answer(
                    &question.id,
                    vec![UserInputAnswer {
                        question_id: question.id.clone(),
                        labels: vec![answer.to_string()],
                    }],
                    cx,
                );
            });
            run_until(cx, |cx| session.read_with(cx, |session, _| !session.is_working()));
            session.read_with(cx, |session, cx| {
                assert_eq!(session.is_planning(), still_plans, "{answer}");
                assert_eq!(session.permission() == PermissionMode::Plan, still_plans);
                assert!(!still_plans == session.skips_prompts());
                let shows_plan = session.entries().iter().any(|entry| {
                    matches!(entry, Entry::Assistant { markdown, .. }
                        if markdown.read(cx).source().contains("The plan"))
                });
                assert!(shows_plan);
            });
        }
    }

    #[gpui::test]
    async fn a_chat_goes_back_to_before_a_message(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        for _ in 0..2 {
            session.update(cx, |session, cx| {
                session.send_message("scenario:happy".to_string(), cx)
            });
            run_until(cx, |cx| {
                session.read_with(cx, |session, cx| {
                    !session.is_working() && session.last_reply(cx).is_some()
                })
            });
        }
        let points = session.read_with(cx, |session, _| session.rewind_points());
        assert_eq!(points.len(), 2);
        let (second, _) = points[0].clone();
        assert!(second > points[1].0, "the newest comes first");

        for dry_run in [true, false] {
            let rewinding =
                session.update(cx, |session, cx| session.rewind_files(second, dry_run, cx));
            let files = rewinding.await.expect("the files go back");
            assert_eq!(files.is_empty(), !dry_run);
        }
        session.update(cx, |session, cx| {
            let Some(Entry::User { prompt_id, .. }) = session.entries().get(second) else {
                panic!("a message");
            };
            let prompt_id = prompt_id.clone();
            let prompt = session.rewind_chat(second, cx).expect("it goes back");
            assert_eq!(prompt.text, "scenario:happy");
            assert_eq!(session.entries().len(), second);
            assert_eq!(session.metadata().dropped_prompt, prompt_id);
            assert_eq!(session.rewind_points().len(), 1);
            assert!(session.rewind_chat(second, cx).is_none(), "it is gone");
        });

        let id = session.read_with(cx, |session, _| session.metadata().id.clone());
        let forking = store.update(cx, |store, cx| store.fork_session(&id, false, cx));
        let fork = forking.await.expect("a fork");
        fork.update(cx, |fork, cx| {
            assert!(fork.metadata().fork_source.is_none(), "the agent still knows more");
            assert!(fork.rewind_points().is_empty(), "its agent knows no message yet");
            assert!(fork.turn_on_remote_control(None, cx).is_err());
            fork.send_message("scenario:happy".to_string(), cx);
        });
        run_until(cx, |cx| {
            fork.read_with(cx, |fork, _| {
                !fork.is_working() && fork.metadata().native_session_id.is_some()
            })
        });
        let points = fork.read_with(cx, |fork, _| fork.rewind_points());
        assert_eq!(points.len(), 1, "only the message sent to its own agent");

        // An agent that only waits for Remote Control saves nothing of what was taken back.
        session.update(cx, |session, cx| {
            let dropped = session.metadata().dropped_prompt.clone();
            assert!(dropped.is_some());
            session.turn_on_remote_control(None, cx).expect("turned on");
            assert_eq!(session.metadata().dropped_prompt, dropped);
            session.hear_from_elsewhere("from my phone".into(), cx);
            assert_eq!(session.metadata().dropped_prompt, None);
            session.end_agent(cx);
        });
    }

    #[gpui::test]
    async fn says_once_when_claude_did_not_start_in_auto(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        let notices = |cx: &mut TestAppContext| {
            session.read_with(cx, |session, cx| {
                summarize(session.entries(), cx)
                    .into_iter()
                    .filter(|entry| entry.starts_with("notice: Auto mode isn't available"))
                    .count()
            })
        };
        let reported = |mode: &str| {
            vec![AgentEvent::PermissionModeReported {
                mode: mode.to_string(),
            }]
        };
        feed_events(&session, reported("auto"), cx);
        assert_eq!(notices(cx), 0);
        feed_events(&session, reported("default"), cx);
        feed_events(&session, reported("default"), cx);
        assert_eq!(notices(cx), 1);
    }

    #[gpui::test]
    async fn saved_chats_load_only_while_agent_chat_is_on(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        session.update(cx, |session, cx| {
            session.update_settings(|settings| settings.model = Some("opus".into()), cx)
        });
        cx.run_until_parked();

        update_chat_settings(cx, |content| content.enabled = Some(false));
        let reopened = new_store(directory.path(), cx);
        cx.run_until_parked();
        let saved = |cx: &mut TestAppContext| {
            reopened.read_with(cx, |store, _| store.sessions_metadata().count())
        };
        assert_eq!(saved(cx), 0);

        reopened.update(cx, |store, cx| store.load_saved_chats(cx));
        cx.run_until_parked();
        assert_eq!(saved(cx), 1);
    }

    #[test]
    fn each_agent_is_updated_at_most_once_per_interval() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let attempts = agent_updates_path(&directory.path().join("missing"));
        assert!(claim_update_attempt(&attempts, AgentKind::Claude));
        assert!(!claim_update_attempt(&attempts, AgentKind::Claude));
        assert!(claim_update_attempt(&attempts, AgentKind::Codex));

        let interval_old = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after 1970")
            .as_secs()
            - AGENT_UPDATE_INTERVAL.as_secs();
        std::fs::write(&attempts, format!(r#"{{"claude":{interval_old}}}"#))
            .expect("write attempts");
        assert!(claim_update_attempt(&attempts, AgentKind::Claude));
        assert!(!claim_update_attempt(&attempts, AgentKind::Claude));
    }

    #[gpui::test]
    async fn saved_chats_open_before_the_chat_list_finishes_loading(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        session.update(cx, |session, cx| {
            session.update_settings(
                |settings| settings.permission = PermissionMode::FullAccess,
                cx,
            )
        });
        let id = session_id(&session, cx);
        cx.run_until_parked();

        let reopened_store = new_store(directory.path(), cx);
        let reopened = reopened_store
            .update(cx, |store, cx| {
                store.open_saved_session(id.clone().into(), cx)
            })
            .await
            .expect("chat reopens");
        assert_eq!(session_id(&reopened, cx), id);
    }

    #[gpui::test]
    async fn a_chosen_permission_mode_stays_with_its_chat(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        assert_eq!(
            session.read_with(cx, |session, _| session.settings().permission),
            PermissionMode::Auto
        );
        session.update(cx, |session, cx| {
            session.update_settings(
                |settings| settings.permission = PermissionMode::FullAccess,
                cx,
            )
        });
        let id = session_id(&session, cx);
        cx.run_until_parked();

        let reopened_store = new_store(directory.path(), cx);
        cx.run_until_parked();
        let reopened = reopened_store
            .update(cx, |store, cx| store.open_session(&id, cx))
            .await
            .expect("chat reopens");
        assert_eq!(
            reopened.read_with(cx, |session, _| session.settings().permission),
            PermissionMode::FullAccess
        );
        let fresh = reopened_store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        assert_eq!(
            fresh.read_with(cx, |session, _| session.settings().permission),
            PermissionMode::Auto,
            "new chats always start in auto"
        );
    }

    #[gpui::test]
    async fn claude_reply_streams_into_the_transcript_and_is_saved(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        session.update(cx, |session, cx| {
            session.send_message("scenario:happy", cx)
        });
        run_until(cx, |cx| {
            session.read_with(cx, |session, _| !session.is_working())
        });

        session.read_with(cx, |session, cx| {
            assert_eq!(session.metadata().title, "scenario:happy");
            assert_eq!(
                session.metadata().native_session_id.as_deref(),
                Some("sess-1")
            );
            let summary: Vec<String> = session
                .entries()
                .iter()
                .map(|entry| match entry {
                    Entry::User { text, .. } => format!("user: {text}"),
                    Entry::Assistant { markdown, .. } => {
                        format!("assistant: {}", markdown.read(cx).source())
                    }
                    Entry::Thinking(markdown) => {
                        format!("thinking: {}", markdown.read(cx).source())
                    }
                    Entry::Tool(tool) => format!("tool {}: {:?}", tool.id, tool.status),
                    Entry::Notice { text, .. } => format!("notice: {text}"),
                    Entry::Image { path } => format!("image: {}", path.display()),
                })
                .collect();
            assert_eq!(
                summary,
                [
                    "user: scenario:happy",
                    "thinking: pondering",
                    "assistant: Hello",
                    "tool tool-1: Completed",
                    "tool tool-2: Failed",
                ]
            );
        });

        cx.executor().advance_clock(SAVE_DEBOUNCE * 2);
        let saved_entries = entries_path(directory.path(), &session_id(&session, cx));
        run_until(cx, |_| saved_entries.exists());
        let summaries = store.read_with(cx, |store, cx| {
            store.sessions_in(&[directory.path().to_path_buf()], cx)
        });
        assert_eq!(summaries.len(), 1);
        assert!(!summaries[0].working);
    }

    #[gpui::test]
    async fn permissions_and_questions_wait_for_the_user(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        session.update(cx, |session, cx| {
            session.send_message("scenario:askuser", cx)
        });

        run_until(cx, |cx| {
            session.read_with(cx, |session, _| !session.pending_questions().is_empty())
        });
        let permission_id = session.read_with(cx, |session, _| {
            let pending = &session.pending_questions()[0];
            assert!(pending.is_permission());
            assert_eq!(pending.questions[0].question, "Run `ls`?");
            pending.id().to_string()
        });
        session.update(cx, |session, cx| {
            session.answer_permission(&permission_id, true, cx)
        });

        run_until(cx, |cx| {
            session.read_with(cx, |session, _| {
                session
                    .pending_questions()
                    .first()
                    .is_some_and(|pending| !pending.is_permission())
            })
        });
        let (question_id, answers) = session.read_with(cx, |session, _| {
            let pending = &session.pending_questions()[0];
            let answers = pending
                .questions
                .iter()
                .map(|question| UserInputAnswer {
                    question_id: question.id.clone(),
                    labels: vec!["B".into()],
                })
                .collect::<Vec<_>>();
            (pending.id().to_string(), answers)
        });
        session.update(cx, |session, cx| session.answer(&question_id, answers, cx));

        run_until(cx, |cx| {
            session.read_with(cx, |session, _| !session.is_working())
        });
        session.read_with(cx, |session, _| {
            assert!(session.pending_questions().is_empty());
            assert!(
                !session
                    .entries()
                    .iter()
                    .any(|entry| matches!(entry, Entry::Notice { is_error: true, .. })),
                "the fixture reports an error unless both answers arrive"
            );
        });
    }

    #[test]
    fn only_allow_or_deny_permission_requests_count_as_tool_permissions() {
        let question = |options: &[&str]| PendingQuestion {
            questions: vec![UserInputQuestion {
                id: "q".into(),
                header: agent_harness::claude::PERMISSION_HEADER.into(),
                question: "Proceed?".into(),
                options: options.iter().map(|option| option.to_string()).collect(),
                multi_select: false,
                prefill: None,
                multiline: false,
                accepts_typed_answer: false,
            }],
            responder: None,
        };
        assert!(question(&["Allow", "Deny"]).is_tool_permission());
        assert!(!question(&["Yes", "No"]).is_tool_permission());
    }

    #[gpui::test]
    async fn agent_activity_is_reported_per_project(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let working_root = directory.path().join("working");
        let waiting_root = directory.path().join("waiting");
        let idle_root = directory.path().join("idle");
        let working = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, working_root.clone(), cx)
        });
        let waiting = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, waiting_root.clone(), cx)
        });
        store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, idle_root.clone(), cx)
        });
        working.update(cx, |session, _| session.working = true);
        waiting.update(cx, |session, _| {
            session.working = true;
            session.pending_questions.push(PendingQuestion {
                questions: Vec::new(),
                responder: None,
            });
        });

        store.read_with(cx, |store, cx| {
            let activity = |roots: &[PathBuf]| store.agent_activity_in(roots, cx);
            assert_eq!(
                activity(std::slice::from_ref(&working_root)),
                Some(workspace::AgentActivity::Working)
            );
            assert_eq!(
                activity(std::slice::from_ref(&waiting_root)),
                Some(workspace::AgentActivity::NeedsInput)
            );
            assert_eq!(
                activity(&[working_root.clone(), waiting_root.clone()]),
                Some(workspace::AgentActivity::NeedsInput)
            );
            assert_eq!(activity(std::slice::from_ref(&idle_root)), None);
            assert_eq!(activity(&[directory.path().to_path_buf()]), None);
        });
    }

    #[gpui::test]
    async fn agent_activity_changes_are_announced_only_when_they_change(cx: &mut TestAppContext) {
        use std::{cell::Cell, rc::Rc};

        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let changes = cx.update(|cx| {
            let changes = cx.new(|_| workspace::AgentActivityChanges);
            cx.set_global(workspace::ProjectAgentActivity {
                activity: project_agent_activity,
                changes: changes.clone(),
            });
            announce_activity_changes(&store, cx);
            changes
        });
        let announcements = Rc::new(Cell::new(0));
        let _subscription = cx.update(|cx| {
            let announcements = announcements.clone();
            cx.observe(&changes, move |_, _| {
                announcements.set(announcements.get() + 1)
            })
        });
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        cx.run_until_parked();
        assert_eq!(announcements.get(), 0, "a new idle chat changes nothing");

        session.update(cx, |session, cx| {
            session.working = true;
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(announcements.get(), 1);

        session.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        assert_eq!(
            announcements.get(),
            1,
            "streaming updates alone are not announced"
        );

        session.update(cx, |session, cx| {
            session.pending_questions.push(PendingQuestion {
                questions: Vec::new(),
                responder: None,
            });
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(announcements.get(), 2);
    }

    #[gpui::test]
    async fn switching_to_full_access_approves_a_waiting_permission(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        session.update(cx, |session, cx| {
            session.send_message("scenario:askuser", cx)
        });
        run_until(cx, |cx| {
            session.read_with(cx, |session, _| !session.pending_questions().is_empty())
        });

        session.update(cx, |session, cx| {
            session.update_settings(
                |settings| settings.permission = PermissionMode::FullAccess,
                cx,
            )
        });

        run_until(cx, |cx| {
            session.read_with(cx, |session, _| {
                session
                    .pending_questions()
                    .first()
                    .is_some_and(|pending| !pending.is_permission())
            })
        });
    }

    #[gpui::test]
    async fn picked_settings_become_the_default_for_new_chats(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let first = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Codex, directory.path().to_path_buf(), cx)
        });
        first.update(cx, |session, cx| {
            session.update_settings(
                |settings| {
                    settings.model = Some("gpt-5.6-sol".into());
                    settings.reasoning = Some(ReasoningLevel::High);
                },
                cx,
            )
        });
        cx.run_until_parked();
        let second = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Codex, directory.path().to_path_buf(), cx)
        });
        second.read_with(cx, |session, _| {
            assert_eq!(session.settings().model.as_deref(), Some("gpt-5.6-sol"));
            assert_eq!(session.settings().reasoning, Some(ReasoningLevel::High));
        });
        let claude = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        claude.read_with(cx, |session, _| {
            assert_eq!(session.settings(), &RunSettings::default())
        });
    }

    #[gpui::test]
    async fn context_usage_keeps_known_fields_across_partial_reports(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        session.update(cx, |session, cx| {
            session.apply_event(
                AgentEvent::ContextUsage {
                    tokens: Some(20_000),
                    window: None,
                },
                cx,
            );
            session.apply_event(
                AgentEvent::ContextUsage {
                    tokens: None,
                    window: Some(200_000),
                },
                cx,
            );
            session.apply_event(
                AgentEvent::ContextUsage {
                    tokens: Some(50_000),
                    window: Some(0),
                },
                cx,
            );
        });
        session.read_with(cx, |session, _| {
            let context = session.context().expect("context measured");
            assert_eq!(context.tokens, Some(50_000));
            assert_eq!(context.window, Some(200_000));
            assert_eq!(context.fraction(), Some(0.25));
        });
    }

    #[gpui::test]
    async fn the_context_is_only_asked_for_again_once_the_chat_changed(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        let times_asked = Rc::new(std::cell::Cell::new(0));
        let ask = |fails: bool, cx: &mut TestAppContext| {
            let times_asked = times_asked.clone();
            session.update(cx, |session, cx| {
                let request = session.request_beside(Some("saved".into()), None, cx);
                let answer = move |_, _: &mut App| {
                    times_asked.set(times_asked.get() + 1);
                    Task::ready(if fails {
                        Err(anyhow::anyhow!("no answer"))
                    } else {
                        Ok(Some(ContextBreakdown {
                            tokens: times_asked.get(),
                            ..Default::default()
                        }))
                    })
                };
                session.ask_context(request, answer, cx)
            })
        };
        let known = |cx: &mut TestAppContext| {
            session.read_with(cx, |session, _| {
                session.known_context().map(|breakdown| breakdown.tokens)
            })
        };
        let grow = |tokens, cx: &mut TestAppContext| {
            session.update(cx, |session, cx| {
                let event = AgentEvent::ContextUsage {
                    tokens: Some(tokens),
                    window: Some(200_000),
                };
                session.apply_event(event, cx);
            })
        };
        assert_eq!(known(cx), None);
        for _ in 0..2 {
            ask(false, cx).await.expect("an answer");
            assert_eq!((times_asked.get(), known(cx)), (1, Some(1)));
        }

        grow(20_000, cx);
        let answer = ask(true, cx);
        assert_eq!(known(cx), Some(1), "shown until there is a new one");
        answer.await.expect_err("it fails");
        assert_eq!((times_asked.get(), known(cx)), (2, Some(1)));

        ask(false, cx).await.expect("asked again after a failure");
        assert_eq!((times_asked.get(), known(cx)), (3, Some(3)));

        // The card was closed before the answer came.
        grow(30_000, cx);
        drop(ask(false, cx));
        cx.run_until_parked();
        assert_eq!((times_asked.get(), known(cx)), (4, Some(4)));

        grow(40_000, cx);
        drop(ask(true, cx));
        cx.run_until_parked();
        ask(false, cx).await.expect("asked again after a failure nobody saw");
        assert_eq!((times_asked.get(), known(cx)), (6, Some(6)));
    }

    fn last_reply(session: &Entity<AgentSession>, cx: &mut TestAppContext) -> String {
        session.read_with(cx, |session, cx| {
            session
                .entries()
                .iter()
                .rev()
                .find_map(|entry| match entry {
                    Entry::Assistant { markdown, .. } => {
                        Some(markdown.read(cx).source().to_string())
                    }
                    _ => None,
                })
                .unwrap_or_default()
        })
    }

    #[cfg(unix)]
    #[gpui::test]
    async fn changed_settings_restart_the_agent_with_new_flags(cx: &mut TestAppContext) {
        use std::os::unix::fs::PermissionsExt as _;
        let directory = tempfile::tempdir().expect("temporary directory");
        let script = directory.path().join("echo-args-claude");
        std::fs::write(
            &script,
            r#"#!/bin/sh
args="$*"
printf '{"type":"system","subtype":"init","model":"m","tools":[],"cwd":"/tmp","session_id":"sess-args"}\n'
while read -r line; do
  printf '{"type":"stream_event","parent_tool_use_id":null,"event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"%s"}}}\n' "$args"
  printf '{"type":"assistant","parent_tool_use_id":null,"message":{"content":[]}}\n'
  printf '{"type":"result","subtype":"success","result":"ok","errors":[],"usage":{"input_tokens":1,"output_tokens":1},"session_id":"sess-args"}\n'
done
"#,
        )
        .expect("write fixture");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .expect("make fixture executable");
        let store = new_store(directory.path(), cx);
        store.update(cx, |store, _| {
            store.harnesses.insert(
                AgentKind::Claude,
                Arc::new(ClaudeHarness::new().with_executable(script)),
            );
        });
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        session.update(cx, |session, cx| {
            session.update_settings(
                |settings| {
                    settings.model = Some("claude-opus-5-5".into());
                    settings.reasoning = Some(ReasoningLevel::High);
                },
                cx,
            );
            session.send_message("first", cx);
        });
        run_until(cx, |cx| {
            session.read_with(cx, |session, _| !session.is_working())
        });
        let first = last_reply(&session, cx);
        assert!(first.contains("--model claude-opus-5-5"), "{first}");
        assert!(first.contains("--effort high"), "{first}");
        assert!(!first.contains("--resume"), "{first}");

        session.update(cx, |session, cx| {
            session.update_settings(
                |settings| settings.reasoning = Some(ReasoningLevel::Low),
                cx,
            );
            session.send_message("second", cx);
        });
        run_until(cx, |cx| {
            session.read_with(cx, |session, _| !session.is_working())
                && last_reply(&session, cx) != first
        });
        let second = last_reply(&session, cx);
        assert!(second.contains("--effort low"), "{second}");
        assert!(second.contains("--resume=sess-args"), "{second}");
    }

    #[cfg(unix)]
    #[gpui::test]
    async fn manual_compaction_reloads_claude_on_the_next_message(cx: &mut TestAppContext) {
        use std::os::unix::fs::PermissionsExt as _;
        let directory = tempfile::tempdir().expect("temporary directory");
        let script = directory.path().join("steer-aware-claude");
        std::fs::write(
            &script,
            r#"#!/bin/sh
case "$*" in *--resume*) run=resumed;; *) run=new;; esac
printf '{"type":"system","subtype":"init","model":"m","tools":[],"cwd":"/tmp","session_id":"sess-commands"}\n'
while read -r line; do
  case "$line" in *priority*) kind=steer;; *) kind=first;; esac
  case "$line" in
    *'"/compact'*)
      printf '{"type":"system","subtype":"status","status":"compacting","session_id":"sess-commands"}\n'
      printf '{"type":"system","subtype":"compact_boundary","session_id":"sess-commands","compact_metadata":{"trigger":"manual","pre_tokens":900,"post_tokens":120}}\n'
      printf '{"type":"system","subtype":"status","status":null,"compact_result":"success","session_id":"sess-commands"}\n';;
    *'"long task'*)
      printf '{"type":"system","subtype":"compact_boundary","session_id":"sess-commands","compact_metadata":{"trigger":"auto","pre_tokens":900,"post_tokens":150}}\n';;
    *'"doomed'*)
      printf '{"type":"system","subtype":"status","status":"compacting","session_id":"sess-commands"}\n'
      printf '{"type":"system","subtype":"status","status":null,"compact_result":"failed","compact_error":"prompt_too_long","session_id":"sess-commands"}\n';;
  esac
  printf '{"type":"stream_event","parent_tool_use_id":null,"event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"%s %s"}}}\n' "$run" "$kind"
  printf '{"type":"assistant","parent_tool_use_id":null,"message":{"content":[]}}\n'
  printf '{"type":"result","subtype":"success","result":"ok","errors":[],"usage":{"input_tokens":1,"output_tokens":1},"session_id":"sess-commands"}\n'
done
"#,
        )
        .expect("write fixture");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .expect("make fixture executable");
        let store = new_store(directory.path(), cx);
        store.update(cx, |store, _| {
            store.harnesses.insert(
                AgentKind::Claude,
                Arc::new(ClaudeHarness::new().with_executable(script)),
            );
        });
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });

        for (message, expected) in [
            ("hello", "new first"),
            ("follow up", "new steer"),
            ("/compact", "new steer"),
            ("after compacting", "resumed first"),
            ("long task", "resumed steer"),
            ("after auto compaction", "resumed steer"),
            ("doomed", "resumed steer"),
        ] {
            let entries_before = session.read_with(cx, |session, _| session.entries().len());
            session.update(cx, |session, cx| session.send_message(message, cx));
            run_until(cx, |cx| {
                session.read_with(cx, |session, _| {
                    !session.is_working() && session.entries().len() > entries_before + 1
                })
            });
            assert_eq!(last_reply(&session, cx), expected, "reply to {message:?}");
        }
        session.read_with(cx, |session, _| {
            assert!(!session.is_compacting());
            assert_eq!(
                session.metadata.context.and_then(|context| context.tokens),
                Some(150)
            );
            let notices: Vec<(&str, bool)> = session
                .entries()
                .iter()
                .filter_map(|entry| match entry {
                    Entry::Notice { text, is_error } => Some((text.as_ref(), *is_error)),
                    _ => None,
                })
                .collect();
            assert_eq!(
                notices,
                [
                    ("Context compacted.", false),
                    ("Context compacted.", false),
                    ("Couldn't compact the conversation: prompt_too_long", true),
                ]
            );
        });
    }

    #[gpui::test]
    async fn agent_titles_replace_the_first_message_but_not_a_rename(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Opencode, directory.path().to_path_buf(), cx)
        });
        let prompt = "Can you look at why login redirects twice after the session expires?";
        let title_changed = |title: &str| AgentEvent::TitleChanged {
            title: title.into(),
        };
        let id = session.update(cx, |session, cx| {
            session
                .transcript
                .push_user(prompt.into(), Vec::new(), Vec::new());
            session.metadata.title = title_from(prompt);
            session.apply_event(title_changed("Fix double login redirect"), cx);
            assert_eq!(session.metadata.title, "Fix double login redirect");
            session.apply_event(title_changed("Something else"), cx);
            assert_eq!(session.metadata.title, "Fix double login redirect");
            session.metadata.title = title_from(prompt);
            session.metadata.id.clone()
        });
        store.update(cx, |store, cx| {
            store.rename_session(&id, "Login bug".into(), cx)
        });
        session.update(cx, |session, cx| {
            session.apply_event(title_changed("Fix double login redirect"), cx);
            assert_eq!(session.metadata.title, "Login bug");
        });
    }

    #[gpui::test]
    async fn titles_cut_short_by_an_earlier_version_are_restored(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let prompt = "Can you look at why login redirects twice after the session expires?";
        let cut_title = "Can you look at why…";
        let ids = ["cut", "renamed"].map(|name| {
            let session = store.update(cx, |store, cx| {
                store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
            });
            let mut metadata = session.read_with(cx, |session, _| session.metadata().clone());
            metadata.id = name.into();
            metadata.title = cut_title.into();
            let first_message = if name == "cut" { prompt } else { "Something else" };
            std::fs::write(
                entries_path(directory.path(), name),
                format!(r#"{{"entries":[{{"type":"user","text":"{first_message}","at":1}}]}}"#),
            )
            .expect("a saved conversation");
            store.update(cx, |store, _| store.sessions.push(metadata));
            name
        });
        store.update(cx, |store, cx| store.restore_cut_titles(cx));
        cx.run_until_parked();
        let titles = store.read_with(cx, |store, _| {
            ids.map(|id| {
                let metadata = store.sessions.iter().find(|metadata| metadata.id == id);
                metadata.expect(id).title.clone()
            })
        });
        assert_eq!(titles, [prompt, cut_title]);
    }

    #[gpui::test]
    async fn compacting_label_follows_the_agent(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        session.update(cx, |session, cx| {
            session.working = true;
            session.apply_event(AgentEvent::Compacting { active: true }, cx);
            assert!(session.is_compacting());
            session.apply_event(AgentEvent::Compacting { active: false }, cx);
            assert!(!session.is_compacting());
            session.apply_event(AgentEvent::Compacting { active: true }, cx);
            session.apply_event(
                AgentEvent::Compacted {
                    tokens: None,
                    manual: false,
                },
                cx,
            );
            assert!(!session.is_compacting());
            assert!(!session.restart_on_next_send, "auto compaction keeps the process");
            assert_eq!(session.metadata.context.and_then(|context| context.tokens), None);
            session.apply_event(AgentEvent::Compacting { active: true }, cx);
            session.apply_event(
                AgentEvent::Done {
                    status: DoneStatus::Completed,
                    result: None,
                    error: None,
                    session_id: None,
                },
                cx,
            );
            assert!(!session.is_compacting());
        });
    }

    #[gpui::test]
    async fn commands_are_never_glued_to_messages_sent_while_stopping(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        use_quick_stopping_claude(&store, cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        session.update(cx, |session, cx| {
            session.send_message("scenario:interrupt", cx)
        });
        run_until(cx, |cx| {
            session.read_with(cx, |session, _| {
                session.metadata().native_session_id.is_some()
            })
        });
        session.update(cx, |session, cx| {
            session.stop(cx);
            session.send_message("/compact", cx);
            session.send_message("scenario:happy", cx);
            assert_eq!(
                session.prompt_after_stop.as_ref().map(|prompt| prompt.text.as_str()),
                Some("/compact")
            );
            let queued: Vec<&str> = session
                .queue()
                .iter()
                .map(|queued| queued.prompt.text.as_str())
                .collect();
            assert_eq!(queued, ["scenario:happy"]);
            assert!(!session.can_steer(&Prompt::from("/compact".to_string())));
        });
    }

    fn use_quick_stopping_claude(store: &Entity<AgentStore>, cx: &mut TestAppContext) {
        store.update(cx, |store, _| {
            store.harnesses.insert(
                AgentKind::Claude,
                Arc::new(
                    ClaudeHarness::new()
                        .with_executable(fake_claude())
                        .with_graces(Duration::from_millis(50), Duration::from_millis(50)),
                ),
            );
        });
    }

    #[gpui::test]
    async fn message_sent_while_stopping_runs_after_the_stop(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        use_quick_stopping_claude(&store, cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        session.update(cx, |session, cx| {
            session.send_message("scenario:interrupt", cx)
        });
        run_until(cx, |cx| {
            session.read_with(cx, |session, _| {
                session.metadata().native_session_id.is_some()
            })
        });
        session.update(cx, |session, cx| {
            session.stop(cx);
            session.send_message("scenario:happy", cx);
        });
        run_until(cx, |cx| {
            session.read_with(cx, |session, _| !session.is_working())
                && last_reply(&session, cx) == "Hello"
        });
    }

    #[gpui::test]
    async fn deleting_a_running_chat_removes_its_files_for_good(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        use_quick_stopping_claude(&store, cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        session.update(cx, |session, cx| {
            session.send_message("scenario:interrupt", cx)
        });
        run_until(cx, |cx| {
            session.read_with(cx, |session, _| {
                session.metadata().native_session_id.is_some()
            })
        });
        let id = session_id(&session, cx);
        let metadata_file = metadata_path(directory.path(), &id);
        run_until(cx, |_| metadata_file.exists());

        store.update(cx, |store, cx| store.delete_session(&id, cx));
        session.update(cx, |session, cx| {
            session.apply_event(
                AgentEvent::ContextUsage {
                    tokens: Some(1),
                    window: Some(2),
                },
                cx,
            );
            session.send_message("scenario:happy", cx);
        });
        cx.executor().advance_clock(SAVE_DEBOUNCE * 2);
        run_until(cx, |_| !metadata_file.exists());
        cx.executor().advance_clock(SAVE_DEBOUNCE * 2);
        cx.run_until_parked();
        assert!(!metadata_file.exists());
        assert!(!entries_path(directory.path(), &id).exists());
        session.read_with(cx, |session, _| assert!(!session.is_working()));
    }

    #[gpui::test]
    async fn a_steer_started_after_a_turn_ends_counts_as_working(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Codex, directory.path().to_path_buf(), cx)
        });
        session.update(cx, |session, cx| {
            session.apply_event(
                AgentEvent::Done {
                    status: DoneStatus::Completed,
                    result: None,
                    error: None,
                    session_id: None,
                },
                cx,
            );
            assert!(!session.is_working());
            session.apply_event(
                AgentEvent::Steered {
                    assistant_message_id: None,
                    next_assistant_message_id: None,
                },
                cx,
            );
            assert!(session.is_working());
        });
    }

    #[gpui::test]
    async fn the_computer_stays_awake_while_an_agent_works(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Codex, directory.path().to_path_buf(), cx)
        });
        let set_working = |working: bool, cx: &mut TestAppContext| {
            session.update(cx, |session, cx| {
                let event = if working {
                    AgentEvent::Steered {
                        assistant_message_id: None,
                        next_assistant_message_id: None,
                    }
                } else {
                    AgentEvent::Done {
                        status: DoneStatus::Completed,
                        result: None,
                        error: None,
                        session_id: None,
                    }
                };
                session.apply_event(event, cx);
            });
            cx.run_until_parked();
        };
        assert_eq!(cx.active_idle_sleep_preventions(), 0);

        set_working(true, cx);
        assert_eq!(cx.active_idle_sleep_preventions(), 1);

        update_chat_settings(cx, |settings| settings.prevent_idle_sleep = Some(false));
        cx.run_until_parked();
        assert_eq!(cx.active_idle_sleep_preventions(), 0);

        update_chat_settings(cx, |settings| settings.prevent_idle_sleep = Some(true));
        cx.run_until_parked();
        assert_eq!(cx.active_idle_sleep_preventions(), 1);

        session.update(cx, |session, cx| {
            session.pending_questions.push(PendingQuestion {
                questions: Vec::new(),
                responder: None,
            });
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(cx.active_idle_sleep_preventions(), 0);

        session.update(cx, |session, cx| {
            session.pending_questions.clear();
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(cx.active_idle_sleep_preventions(), 1);

        set_working(false, cx);
        assert_eq!(cx.active_idle_sleep_preventions(), 0);
    }

    #[gpui::test]
    async fn a_stopped_message_can_be_edited_until_the_agent_changes_something(
        cx: &mut TestAppContext,
    ) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        let stopped_turn = |session: &Entity<AgentSession>, prompts, call, cx: &mut _| {
            feed_stopped_turn(session, "fix teh bug", prompts, call, cx)
        };
        let read = || ToolCall::ReadFile {
            path: "src/main.rs".into(),
        };
        let editable = |cx: &mut TestAppContext| {
            session.read_with(cx, |session, _| session.editable_message())
        };

        stopped_turn(&session, 1, read(), cx);
        assert_eq!(editable(cx), Some(0));
        let prompt = session.update(cx, |session, cx| session.edit_last_message(cx));
        assert_eq!(
            prompt.map(|prompt| prompt.text),
            Some("fix teh bug".to_string())
        );
        session.read_with(cx, |session, _| {
            assert!(session.entries().is_empty());
            assert_eq!(
                session.metadata().dropped_prompt.as_deref(),
                Some("prompt-1")
            );
            assert_eq!(session.metadata().title, "");
        });

        session.update(cx, |session, _| session.transcript.entries.clear());
        stopped_turn(
            &session,
            1,
            ToolCall::Exec {
                command: "rm -rf build".into(),
            },
            cx,
        );
        assert_eq!(editable(cx), None);

        session.update(cx, |session, _| session.transcript.entries.clear());
        stopped_turn(&session, 2, read(), cx);
        assert_eq!(
            editable(cx),
            None,
            "a steered turn holds more than the last message"
        );

        session.update(cx, |session, _| session.transcript.entries.clear());
        stopped_turn(&session, 1, read(), cx);
        session.update(cx, |session, cx| session.send_message("scenario:happy", cx));
        assert_eq!(editable(cx), None);
        session.read_with(cx, |session, _| {
            assert_eq!(
                session.metadata().dropped_prompt,
                None,
                "the next run forgets it"
            );
        });
    }

    #[gpui::test]
    async fn a_turn_the_agent_starts_on_its_own_counts_as_working(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        let done = || AgentEvent::Done {
            status: DoneStatus::Completed,
            result: None,
            error: None,
            session_id: None,
        };
        session.update(cx, |session, cx| {
            for wake in [
                AgentEvent::TextDelta {
                    text: "The build finished.".into(),
                },
                AgentEvent::ReasoningDelta {
                    text: "Checking the output".into(),
                },
                AgentEvent::ToolCall {
                    id: "tool-1".into(),
                    call: ToolCall::Exec {
                        command: "cat build.log".into(),
                    },
                },
            ] {
                session.apply_event(done(), cx);
                assert!(!session.is_working());
                session.apply_event(wake, cx);
                assert!(session.is_working());
                assert!(session.working_since().is_some());
            }
            session.apply_event(done(), cx);
            session.apply_event(
                AgentEvent::TaskFinished {
                    task_id: "task-1".into(),
                    status: DoneStatus::Completed,
                },
                cx,
            );
            session.apply_event(
                AgentEvent::ContextUsage {
                    tokens: Some(10),
                    window: None,
                },
                cx,
            );
            assert!(!session.is_working());
        });
    }

    #[gpui::test]
    async fn a_chat_deleted_while_opening_stays_deleted(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let id = store.update(cx, |store, cx| {
            let session =
                store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx);
            session.read(cx).metadata().id.clone()
        });
        store.update(cx, |store, _| store.live.clear());
        let opening = store.update(cx, |store, cx| store.open_session(&id, cx));
        store.update(cx, |store, cx| store.delete_session(&id, cx));
        assert!(opening.await.is_err());
        store.read_with(cx, |store, _| assert!(!store.live.contains_key(&id)));
    }

    #[gpui::test]
    async fn background_tasks_follow_the_live_list(cx: &mut TestAppContext) {
        use agent_harness::{BackgroundTaskInfo, BackgroundTaskKind};
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        let info = |task_id: &str, kind| BackgroundTaskInfo {
            task_id: task_id.into(),
            kind,
            description: String::new(),
        };
        feed_events(
            &session,
            vec![
                AgentEvent::TaskStarted {
                    task_id: "fg1".into(),
                    tool_use_id: Some("toolu_fg".into()),
                    kind: BackgroundTaskKind::Shell,
                    description: "Foreground command".into(),
                },
                AgentEvent::TaskStarted {
                    task_id: "bg1".into(),
                    tool_use_id: Some("toolu_bg".into()),
                    kind: BackgroundTaskKind::Shell,
                    description: "Run tests".into(),
                },
            ],
            cx,
        );
        let tasks = |cx: &mut TestAppContext| {
            session.read_with(cx, |session, _| {
                session
                    .background_tasks()
                    .iter()
                    .map(|task| (task.task_id.clone(), task.description.clone(), task.tool_use_id.clone()))
                    .collect::<Vec<_>>()
            })
        };
        assert!(tasks(cx).is_empty(), "started tasks are not background work by themselves");
        feed_events(
            &session,
            vec![AgentEvent::BackgroundTasksChanged {
                tasks: vec![
                    info("bg1", BackgroundTaskKind::Shell),
                    info("a1", BackgroundTaskKind::Agent),
                ],
            }],
            cx,
        );
        assert_eq!(
            tasks(cx),
            [
                ("bg1".into(), "Run tests".into(), Some("toolu_bg".into())),
                ("a1".into(), String::new(), None),
            ]
        );
        feed_events(
            &session,
            vec![AgentEvent::TaskStarted {
                task_id: "a1".into(),
                tool_use_id: Some("toolu_agent".into()),
                kind: BackgroundTaskKind::Agent,
                description: "Explore".into(),
            }],
            cx,
        );
        assert_eq!(
            tasks(cx)[1],
            ("a1".into(), "Explore".into(), Some("toolu_agent".into())),
            "a start message after the list fills in the task"
        );
        feed_events(
            &session,
            vec![AgentEvent::BackgroundTasksChanged {
                tasks: vec![info("a1", BackgroundTaskKind::Agent)],
            }],
            cx,
        );
        assert_eq!(tasks(cx).len(), 1, "the list replaces the set even without an end message");
        feed_events(
            &session,
            vec![AgentEvent::TaskFinished {
                task_id: "a1".into(),
                status: DoneStatus::Completed,
            }],
            cx,
        );
        assert!(tasks(cx).is_empty());
        feed_events(
            &session,
            vec![AgentEvent::BackgroundTasksChanged {
                tasks: vec![info("bg2", BackgroundTaskKind::Shell)],
            }],
            cx,
        );
        session.update(cx, |session, cx| session.run_ended(cx));
        assert!(tasks(cx).is_empty(), "tasks end with the agent process");
    }

    #[gpui::test]
    async fn empty_reasoning_never_adds_a_thought(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        feed_events(
            &session,
            vec![
                AgentEvent::ReasoningDelta {
                    text: String::new(),
                },
                AgentEvent::TextDelta {
                    text: "one ".into(),
                },
                AgentEvent::ReasoningDelta {
                    text: String::new(),
                },
                AgentEvent::TextDelta { text: "two".into() },
            ],
            cx,
        );
        assert_eq!(last_reply(&session, cx), "one two");
        session.read_with(cx, |session, _| {
            assert_eq!(session.entries().len(), 1);
        });
    }

    pub(crate) fn feed_user(session: &Entity<AgentSession>, text: &str, cx: &mut TestAppContext) {
        session.update(cx, |session, cx| {
            session
                .transcript
                .push_user(text.to_string(), Vec::new(), Vec::new());
            cx.notify();
        });
    }

    pub(crate) fn feed_events(
        session: &Entity<AgentSession>,
        events: Vec<AgentEvent>,
        cx: &mut TestAppContext,
    ) {
        session.update(cx, |session, cx| {
            session.working = true;
            for event in events {
                session.apply_event(event, cx);
            }
        });
    }

    /// Like [`feed_events`], for events that come between turns.
    pub(crate) fn feed_between_turns(
        session: &Entity<AgentSession>,
        events: Vec<AgentEvent>,
        cx: &mut TestAppContext,
    ) {
        session.update(cx, |session, cx| {
            assert!(!session.working);
            for event in events {
                session.apply_event(event, cx);
            }
        });
    }

    pub(crate) fn end_process(session: &Entity<AgentSession>, cx: &mut TestAppContext) {
        session.update(cx, |session, cx| session.run_ended(cx));
    }

    pub(crate) fn feed_stopped_turn(
        session: &Entity<AgentSession>,
        text: &str,
        prompts: usize,
        call: ToolCall,
        cx: &mut TestAppContext,
    ) {
        session.update(cx, |session, _| {
            session
                .transcript
                .push_user(text.into(), Vec::new(), Vec::new());
            session.metadata.title = title_from(text);
            session.turn_prompts = prompts;
            session.turn_prompt_id = None;
            session.editable_prompt = None;
            session.user_stopped = true;
        });
        feed_events(
            session,
            vec![
                AgentEvent::PromptRecorded {
                    id: "prompt-1".into(),
                },
                AgentEvent::PromptRecorded {
                    id: "prompt-2".into(),
                },
                AgentEvent::ToolCall {
                    id: "tool-1".into(),
                    call,
                },
                AgentEvent::Done {
                    status: DoneStatus::Interrupted,
                    result: None,
                    error: None,
                    session_id: None,
                },
            ],
            cx,
        );
    }

    pub(crate) fn feed_subagent(session: &Entity<AgentSession>, cx: &mut TestAppContext) {
        let child = |event| AgentEvent::Subagent {
            parent_tool_use_id: "spawn-1".into(),
            event: Box::new(event),
        };
        session.update(cx, |session, cx| {
            session.working = true;
            for event in [
                AgentEvent::ToolCall {
                    id: "spawn-1".into(),
                    call: ToolCall::Unknown {
                        name: "Agent: scan the repo".into(),
                        input: None,
                    },
                },
                child(AgentEvent::UserMessage {
                    text: "Scan the repo".into(),
                }),
                // Claude Code says it again on the subagent's own feed.
                child(AgentEvent::UserMessage {
                    text: "Scan the repo\n".into(),
                }),
                child(AgentEvent::TextDelta {
                    text: "Looking".into(),
                }),
                child(AgentEvent::ToolCall {
                    id: "child-tool".into(),
                    call: ToolCall::Exec {
                        command: "ls".into(),
                    },
                }),
            ] {
                session.apply_event(event, cx);
            }
        });
    }

    fn summarize(entries: &[Entry], cx: &App) -> Vec<String> {
        entries
            .iter()
            .map(|entry| match entry {
                Entry::User { text, .. } => format!("user: {text}"),
                Entry::Assistant { markdown, .. } => {
                    format!("assistant: {}", markdown.read(cx).source())
                }
                Entry::Thinking(markdown) => format!("thinking: {}", markdown.read(cx).source()),
                Entry::Tool(tool) => format!("tool {}: {:?}", tool.id, tool.status),
                Entry::Notice { text, .. } => format!("notice: {text}"),
                Entry::Image { path } => format!("image: {}", path.display()),
            })
            .collect()
    }

    #[gpui::test]
    async fn subagent_activity_gets_its_own_saved_transcript(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        feed_subagent(&session, cx);
        session.read_with(cx, |session, cx| {
            assert_eq!(summarize(session.entries(), cx), ["tool spawn-1: Running"]);
            let subagent = session.subagent("spawn-1").expect("subagent recorded");
            assert_eq!(
                summarize(subagent.entries(), cx),
                [
                    "user: Scan the repo",
                    "assistant: Looking",
                    "tool child-tool: Running"
                ]
            );
            assert_eq!(subagent.status(), None);
        });
        session.update(cx, |session, cx| {
            session.apply_event(
                AgentEvent::Subagent {
                    parent_tool_use_id: "spawn-1".into(),
                    event: Box::new(AgentEvent::Done {
                        status: DoneStatus::Completed,
                        result: None,
                        error: None,
                        session_id: None,
                    }),
                },
                cx,
            );
            assert!(!session.subagent_running("spawn-1"));
        });

        let id = session_id(&session, cx);
        session.update(cx, |session, cx| session.touch(cx));
        cx.executor().advance_clock(SAVE_DEBOUNCE * 2);
        cx.run_until_parked();
        let reopened_store = new_store(directory.path(), cx);
        cx.run_until_parked();
        let reopened = reopened_store
            .update(cx, |store, cx| store.open_session(&id, cx))
            .await
            .expect("chat reopens");
        reopened.read_with(cx, |session, cx| {
            let subagent = session.subagent("spawn-1").expect("subagent saved");
            assert_eq!(subagent.status(), Some(DoneStatus::Completed));
            assert_eq!(
                summarize(subagent.entries(), cx),
                [
                    "user: Scan the repo",
                    "assistant: Looking",
                    "tool child-tool: Canceled"
                ]
            );
        });
    }

    #[gpui::test]
    async fn a_background_subagent_runs_after_the_turn_that_spawned_it(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        feed_subagent(&session, cx);
        session.update(cx, |session, cx| {
            let (steering, _) = tokio::sync::mpsc::channel(1);
            session.run = Some(ActiveRun {
                steering,
                interrupt: CancellationToken::new(),
                permission: tokio::sync::watch::channel(PermissionMode::Ask).0,
                remote_control: Arc::new(tokio::sync::watch::channel(None).0),
                _events: Task::ready(()),
            });
            for event in [
                AgentEvent::TaskStarted {
                    task_id: "agent-task".into(),
                    tool_use_id: Some("spawn-1".into()),
                    kind: agent_harness::BackgroundTaskKind::Agent,
                    description: "Scan the repo".into(),
                },
                AgentEvent::ToolResult {
                    id: "spawn-1".into(),
                    is_error: false,
                    output: Some("Started in the background".into()),
                    diff: None,
                },
                AgentEvent::Done {
                    status: DoneStatus::Completed,
                    result: None,
                    error: None,
                    session_id: None,
                },
            ] {
                session.apply_event(event, cx);
            }
            assert!(!session.is_working());
            assert!(session.subagent_running("spawn-1"));
            session.apply_event(
                AgentEvent::TaskFinished {
                    task_id: "agent-task".into(),
                    status: DoneStatus::Completed,
                },
                cx,
            );
            assert!(!session.subagent_running("spawn-1"));
        });
    }

    #[gpui::test]
    async fn claude_background_subagent_traffic_lands_in_its_transcript(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        session.update(cx, |session, cx| {
            session.send_message("scenario:wake", cx)
        });
        run_until(cx, |cx| {
            session.read_with(cx, |session, _| session.run.is_none() && !session.is_working())
        });
        session.read_with(cx, |session, cx| {
            let subagent = session.subagent("toolu_agent").expect("subagent recorded");
            assert_eq!(
                summarize(subagent.entries(), cx),
                ["assistant: sub working", "tool sub-t1: Completed"]
            );
            assert!(!summarize(session.entries(), cx).contains(&"assistant: sub working".into()));
        });
    }

    #[test]
    fn a_conversation_sent_again_keeps_the_start_of_the_latest_outputs() {
        let tool = |id: usize| SerializedEntry::Tool {
            id: format!("t{id}"),
            call: ToolCall::Exec {
                command: format!("cat {id}"),
            },
            status: ToolStatus::Completed,
            output: Some("x".repeat(CONTEXT_OUTPUT_MAX_CHARS * 2)),
            diff: None,
            started_at: None,
            ended_at: None,
        };
        let entries: Vec<_> = (0..100).map(tool).collect();
        let context = fork_context(&entries).expect("a conversation");
        assert!(context.contains("cat 0\\") && context.contains("cat 99\\"));
        // More than half of one: each output sent again holds it once.
        let output = "x".repeat(CONTEXT_OUTPUT_MAX_CHARS / 2 + 1);
        assert_eq!(
            context.matches(output.as_str()).count(),
            CONTEXT_OUTPUTS_MAX_CHARS / CONTEXT_OUTPUT_MAX_CHARS
        );
        let first_kept = context.find(output.as_str()).expect("an output");
        assert!(context.find("cat 60\\").expect("a call") < first_kept);
    }

    #[test]
    fn transcripts_saved_before_subagents_still_load() {
        let saved: SavedTranscript =
            serde_json::from_str(r#"[{"type":"user","text":"hi","at":1}]"#).expect("parses");
        assert!(matches!(saved, SavedTranscript::EntriesOnly(entries) if entries.len() == 1));
        let saved: SavedTranscript =
            serde_json::from_str(r#"{"entries":[],"subagents":[{"id":"a","entries":[]}]}"#)
                .expect("parses");
        assert!(
            matches!(saved, SavedTranscript::Current { subagents, .. } if subagents.len() == 1)
        );
        let saved: SavedTranscript =
            serde_json::from_str(r#"{"entries":[],"queue":[{"text":"later"}]}"#).expect("parses");
        assert!(matches!(saved, SavedTranscript::Current { queue, .. } if queue.len() == 1));
    }

    fn user_texts(session: &Entity<AgentSession>, cx: &mut TestAppContext) -> Vec<String> {
        session.read_with(cx, |session, _| {
            session
                .entries()
                .iter()
                .filter_map(|entry| match entry {
                    Entry::User { text, .. } => Some(text.to_string()),
                    _ => None,
                })
                .collect()
        })
    }

    fn update_chat_settings(
        cx: &mut TestAppContext,
        update: impl FnOnce(&mut settings::AgentChatSettingsContent),
    ) {
        cx.update(|cx| {
            <settings::SettingsStore as gpui::UpdateGlobal>::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |content| {
                    update(content.agent_chat.get_or_insert_default())
                })
            })
        });
    }

    #[gpui::test]
    async fn new_chats_start_with_the_default_effort_and_permission(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let remembered = RunSettings {
            model: Some("opus".into()),
            reasoning: Some(ReasoningLevel::Low),
            permission: PermissionMode::Ask,
            ..RunSettings::default()
        };
        let remembered_without_permission = RunSettings {
            permission: PermissionMode::Auto,
            ..remembered.clone()
        };
        store.update(cx, |store, cx| {
            store.remember_settings(AgentKind::Claude, remembered.clone(), cx);
            store.remember_settings(AgentKind::Codex, remembered.clone(), cx);
        });
        let new_chat_settings = |kind, cx: &mut TestAppContext| {
            store.update(cx, |store, cx| {
                let session = store.create_session(kind, directory.path().to_path_buf(), cx);
                session.read(cx).settings().clone()
            })
        };
        assert_eq!(
            new_chat_settings(AgentKind::Claude, cx),
            remembered_without_permission
        );

        update_chat_settings(cx, |content| {
            content.default_effort = Some(settings::AgentChatDefaultEffort::High);
            content.default_permission = Some(settings::AgentChatDefaultPermissionContent {
                claude_code: Some(settings::ClaudeCodePermissionDefault::Bypass),
                ..Default::default()
            });
        });
        let claude = new_chat_settings(AgentKind::Claude, cx);
        assert_eq!(claude.model.as_deref(), Some("opus"));
        assert_eq!(claude.reasoning, Some(ReasoningLevel::High));
        assert_eq!(claude.permission, PermissionMode::FullAccess);
        let codex = new_chat_settings(AgentKind::Codex, cx);
        assert_eq!(codex.reasoning, Some(ReasoningLevel::High));
        assert_eq!(codex.permission, PermissionMode::Auto);
    }

    #[test]
    fn effort_the_model_does_not_offer_falls_back_to_the_model_default() {
        let model = |id: &str, levels: Vec<ReasoningLevel>| Model {
            id: id.into(),
            label: id.into(),
            description: None,
            reasoning_levels: levels,
            options: Vec::new(),
        };
        let models = [
            model(
                "gpt",
                vec![
                    ReasoningLevel::Low,
                    ReasoningLevel::Medium,
                    ReasoningLevel::High,
                ],
            ),
            model("haiku", Vec::new()),
        ];
        let settings = |model: &str, reasoning| RunSettings {
            model: Some(model.into()),
            reasoning: Some(reasoning),
            ..RunSettings::default()
        };
        assert_eq!(
            reasoning_for_model(&settings("gpt", ReasoningLevel::Max), &models),
            Some(Some(ReasoningLevel::High))
        );
        assert_eq!(
            reasoning_for_model(&settings("gpt", ReasoningLevel::Low), &models),
            None
        );
        assert_eq!(
            reasoning_for_model(&settings("haiku", ReasoningLevel::High), &models),
            Some(None)
        );
        assert_eq!(
            reasoning_for_model(&settings("custom", ReasoningLevel::Max), &models),
            None
        );
    }

    #[gpui::test]
    async fn messages_sent_while_working_steer_when_set_to(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        use_quick_stopping_claude(&store, cx);
        update_chat_settings(cx, |content| {
            content.while_working = Some(settings::AgentChatWhileWorking::Steer);
        });
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        session.update(cx, |session, cx| {
            session.send_message("scenario:interrupt", cx)
        });
        run_until(cx, |cx| {
            session.read_with(cx, |session, _| session.run.is_some())
        });
        session.update(cx, |session, cx| session.send_message("change of plan", cx));
        assert!(session.read_with(cx, |session, _| session.queue().is_empty()));
        assert_eq!(
            user_texts(&session, cx),
            ["scenario:interrupt", "change of plan"]
        );
    }

    #[gpui::test]
    async fn messages_sent_while_working_queue_and_go_out_after_the_turn(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        use_quick_stopping_claude(&store, cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        session.update(cx, |session, cx| session.send_message("scenario:interrupt", cx));
        run_until(cx, |cx| session.read_with(cx, |session, _| session.run.is_some()));
        session.update(cx, |session, cx| {
            session.send_message("first queued", cx);
            session.send_message("second queued", cx);
            session.send_message("third queued", cx);
        });
        let ids: Vec<u64> = session.read_with(cx, |session, _| {
            session.queue().iter().map(|queued| queued.id).collect()
        });
        assert_eq!(ids.len(), 3);
        assert_eq!(user_texts(&session, cx), ["scenario:interrupt"]);
        session.update(cx, |session, cx| {
            session.move_queued(ids[2], 0, cx);
            session.remove_queued(ids[1], cx);
        });
        let prompt = session
            .update(cx, |session, cx| session.begin_queued_edit(ids[0], cx))
            .expect("queued message");
        session.update(cx, |session, cx| {
            session.finish_queued_edit(
                ids[0],
                Some(Prompt::text(format!("{} edited", prompt.text))),
                cx,
            )
        });
        let queued: Vec<String> = session.read_with(cx, |session, _| {
            session.queue().iter().map(|queued| queued.prompt.text.clone()).collect()
        });
        assert_eq!(queued, ["third queued", "first queued edited"]);

        session.update(cx, |session, cx| {
            session.apply_event(
                AgentEvent::Done {
                    status: DoneStatus::Completed,
                    result: None,
                    error: None,
                    session_id: None,
                },
                cx,
            );
        });
        assert_eq!(
            user_texts(&session, cx),
            ["scenario:interrupt", "third queued"]
        );
        session.read_with(cx, |session, _| {
            assert_eq!(session.queue().len(), 1);
            assert!(session.is_working());
        });
    }

    #[gpui::test]
    async fn send_now_shows_the_message_and_queue_order_survives_idle(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        use_quick_stopping_claude(&store, cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        session.update(cx, |session, cx| session.send_message("scenario:interrupt", cx));
        run_until(cx, |cx| session.read_with(cx, |session, _| session.run.is_some()));
        session.update(cx, |session, cx| session.send_message("scenario:happy", cx));
        let id = session.read_with(cx, |session, _| session.queue()[0].id);
        session.update(cx, |session, cx| session.send_queued_now(id, cx));
        assert_eq!(
            user_texts(&session, cx),
            ["scenario:interrupt", "scenario:happy"]
        );
        run_until(cx, |cx| {
            session.read_with(cx, |session, _| !session.is_working())
                && last_reply(&session, cx) == "Hello"
        });

        session.update(cx, |session, cx| {
            session.enqueue(Prompt::text("older"), cx);
            session.send_message("newer", cx);
        });
        assert_eq!(user_texts(&session, cx).last().map(String::as_str), Some("older"));
        let queued: Vec<String> = session.read_with(cx, |session, _| {
            session.queue().iter().map(|queued| queued.prompt.text.clone()).collect()
        });
        assert_eq!(queued, ["newer"]);
    }

    #[gpui::test]
    async fn the_queue_continues_after_a_failed_turn_but_not_after_stop(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        let done = |status| AgentEvent::Done {
            status,
            result: None,
            error: None,
            session_id: None,
        };
        session.update(cx, |session, cx| {
            session.enqueue(Prompt::text("after error"), cx);
            session.working = true;
            session.apply_event(done(DoneStatus::Errored), cx);
        });
        assert_eq!(user_texts(&session, cx).last().map(String::as_str), Some("after error"));

        session.update(cx, |session, cx| {
            session.enqueue(Prompt::text("after stop"), cx);
            session.stop(cx);
            session.working = true;
            session.apply_event(done(DoneStatus::Interrupted), cx);
            session.run_ended(cx);
        });
        session.read_with(cx, |session, _| assert_eq!(session.queue().len(), 1));
    }

    #[gpui::test]
    async fn a_chat_is_saved_while_the_agent_keeps_writing_and_on_quit(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        let file = entries_path(directory.path(), &session_id(&session, cx));
        let mut saves = 0;
        for _ in 0..100 {
            note(&session, cx);
            session.update(cx, |session, cx| session.save_entries(cx));
            cx.executor().advance_clock(SAVE_DEBOUNCE / 2);
            cx.run_until_parked();
            if file.exists() {
                saves += 1;
                std::fs::remove_file(&file).expect("removed");
            }
        }
        assert_eq!(saves, 2, "one every 10 of 25 seconds");

        note(&session, cx);
        session.update(cx, |session, cx| session.save_entries(cx));
        assert!(!file.exists());
        store.update(cx, |store, cx| store.save_before_quit(cx)).await;
        assert!(file.exists());
    }

    /// Puts something in the chat, which then no longer shows as a new one.
    pub(crate) fn note(session: &Entity<AgentSession>, cx: &mut TestAppContext) {
        session.update(cx, |session, cx| session.push_notice("a note".into(), false, cx));
    }

    pub(crate) fn ask(
        session: &Entity<AgentSession>,
        questions: Vec<UserInputQuestion>,
        cx: &mut TestAppContext,
    ) -> tokio::sync::oneshot::Receiver<Vec<UserInputAnswer>> {
        let (responder, answers) = tokio::sync::oneshot::channel();
        session.update(cx, |session, cx| {
            session.pending_questions.push(PendingQuestion {
                questions,
                responder: Some(responder),
            });
            cx.notify();
        });
        answers
    }

    pub(crate) fn enqueue(session: &Entity<AgentSession>, text: &str, cx: &mut TestAppContext) {
        session.update(cx, |session, cx| session.enqueue(Prompt::text(text), cx));
    }

    fn saved_queue(session: &Entity<AgentSession>, cx: &mut TestAppContext) -> Vec<String> {
        session.read_with(cx, |session, cx| match session.saved_transcript(cx) {
            SavedTranscript::Current { queue, .. } => {
                queue.into_iter().map(|prompt| prompt.text).collect()
            }
            SavedTranscript::EntriesOnly(_) => Vec::new(),
        })
    }

    #[gpui::test]
    async fn a_queued_message_being_edited_stays_saved_and_is_not_sent(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        enqueue(&session, "being edited", cx);
        enqueue(&session, "next up", cx);
        let edited_id = session.read_with(cx, |session, _| session.queue()[0].id);
        let prompt = session
            .update(cx, |session, cx| session.begin_queued_edit(edited_id, cx))
            .expect("queued message");
        assert_eq!(prompt.text, "being edited");
        assert_eq!(saved_queue(&session, cx), ["being edited", "next up"]);

        session.update(cx, |session, cx| {
            session.working = true;
            session.apply_event(
                AgentEvent::Done {
                    status: DoneStatus::Completed,
                    result: None,
                    error: None,
                    session_id: None,
                },
                cx,
            );
        });
        assert_eq!(user_texts(&session, cx).last().map(String::as_str), Some("next up"));
        assert_eq!(saved_queue(&session, cx), ["being edited"]);

        session.update(cx, |session, cx| {
            session.finish_queued_edit(edited_id, Some(Prompt::text("  ")), cx)
        });
        session.read_with(cx, |session, _| assert_eq!(session.editing_queued(), None));
        assert_eq!(saved_queue(&session, cx), ["being edited"]);
    }

    #[gpui::test]
    async fn an_agent_that_never_starts_ends_the_turn_with_its_error(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Codex, directory.path().to_path_buf(), cx)
        });
        let ended = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let _subscription = cx.update(|cx| {
            let ended = ended.clone();
            cx.subscribe(&session, move |_, event: &SessionEvent, _| {
                if let SessionEvent::Finished { errored } = event {
                    ended.borrow_mut().push(*errored);
                }
            })
        });
        session.update(cx, |session, cx| {
            session.transcript.push_user("go".into(), Vec::new(), Vec::new());
            session.fail_run("Codex isn't installed.".into(), cx);
        });
        assert_eq!(*ended.borrow(), [true], "a workflow waiting on it must not wait for ever");
        session.read_with(cx, |session, _| {
            assert_eq!(session.last_error().as_deref(), Some("Codex isn't installed."));
        });
    }

    #[gpui::test]
    async fn retrying_keeps_unrelated_errors(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        session.update(cx, |session, cx| {
            session.transcript.push_notice("older crash".into(), true);
            session
                .transcript
                .push_user("failed".into(), Vec::new(), Vec::new());
            session.fail_run("could not start".into(), cx);
        });
        let index = session.read_with(cx, |session, _| {
            session
                .entries()
                .iter()
                .position(|entry| matches!(entry, Entry::User { undelivered: true, .. }))
                .expect("undelivered message")
        });
        session.update(cx, |session, cx| session.retry_undelivered(index, cx));
        session.read_with(cx, |session, cx| {
            let summary = summarize(session.entries(), cx);
            assert_eq!(summary[0], "notice: older crash");
            assert!(!summary.contains(&"notice: could not start".to_string()));
            assert_eq!(summary.iter().filter(|line| *line == "user: failed").count(), 1);
        });
    }

    #[gpui::test]
    async fn pins_and_names_are_saved_without_opening_the_chat(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let id = store.update(cx, |store, cx| {
            let session = store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx);
            session.update(cx, |session, cx| session.touch(cx));
            session.read(cx).metadata().id.clone()
        });
        store.update(cx, |store, _| store.live.clear());
        store.update(cx, |store, cx| {
            store.rename_session(&id, "  Renamed  ".into(), cx);
            store.set_pinned(&id, true, cx);
        });
        cx.run_until_parked();
        let reopened = new_store(directory.path(), cx);
        cx.run_until_parked();
        reopened.read_with(cx, |store, cx| {
            let summary = &store.sessions_in(&[directory.path().to_path_buf()], cx)[0];
            assert_eq!(summary.title.as_ref(), "Renamed");
            assert!(summary.pinned);
        });
    }

    #[gpui::test]
    async fn saved_messages_toggle_persist_and_leave_with_their_chat(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        cx.run_until_parked();
        let id = store.update(cx, |store, cx| {
            let session =
                store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx);
            session.read(cx).metadata().id.clone()
        });
        store.update(cx, |store, cx| {
            store.toggle_saved_message(&id, 0, "fix the bug".into(), false, cx);
            store.toggle_saved_message(&id, 1, "Fixed it.".into(), true, cx);
            store.toggle_saved_message(&id, 1, "Fixed it.".into(), true, cx);
            store.toggle_saved_message(&id, 3, "Old reply".into(), true, cx);
            store.toggle_saved_message(&id, 3, "Old reply, then more".into(), true, cx);
        });
        cx.run_until_parked();
        let saved = |store: &Entity<AgentStore>, cx: &mut TestAppContext| {
            store.read_with(cx, |store, _| {
                store
                    .saved_messages()
                    .iter()
                    .map(|message| (message.entry, message.text.clone()))
                    .collect::<Vec<_>>()
            })
        };
        let expected = vec![
            (0, "fix the bug".to_string()),
            (3, "Old reply, then more".to_string()),
        ];
        assert_eq!(saved(&store, cx), expected);
        let reopened = new_store(directory.path(), cx);
        cx.run_until_parked();
        assert_eq!(saved(&reopened, cx), expected);

        reopened.update(cx, |store, cx| store.delete_session(&id, cx));
        assert!(saved(&reopened, cx).is_empty());
    }

    #[gpui::test]
    async fn messages_saved_with_the_chat_list_move_to_their_own_file(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let saved = serde_json::json!({
            "chat_id": "a",
            "entry": 2,
            "text": "Fixed it.",
            "from_agent": true,
            "saved_at": 1,
        });
        std::fs::write(
            chat_list_path(directory.path()),
            serde_json::json!({ "compact_rows": true, "saved_messages": [saved] }).to_string(),
        )
        .expect("chat list");
        let store = new_store(directory.path(), cx);
        cx.run_until_parked();
        store.read_with(cx, |store, _| {
            assert!(store.list_prefs().compact_rows);
            assert_eq!(store.saved_text("a", 2), Some("Fixed it."));
        });
        let file = |path: PathBuf| std::fs::read_to_string(path).expect("written");
        assert!(file(saved_messages_path(directory.path())).contains("Fixed it."));
        assert!(!file(chat_list_path(directory.path())).contains("Fixed it."));
    }

    #[test]
    fn chats_and_list_settings_saved_with_sections_or_archived_still_load() {
        let metadata: SessionMetadata = serde_json::from_value(serde_json::json!({
            "id": "a",
            "kind": "claude",
            "title": "",
            "cwd": "/tmp",
            "created_at": 1,
            "updated_at": 1,
            "native_session_id": null,
            "settings": {},
            "section": "old-section",
            "archived": true,
        }))
        .expect("old metadata loads");
        assert_eq!(metadata.id, "a");
        let prefs: ChatListPrefs = serde_json::from_value(serde_json::json!({
            "sections": [{ "id": "old-section", "name": "Later" }],
            "compact_rows": true,
        }))
        .expect("old list settings load");
        assert!(prefs.compact_rows);
        assert_eq!(prefs.upgraded().group_by, ChatGrouping::None);
        let prefs: ChatListPrefs =
            serde_json::from_value(serde_json::json!({ "group_by_project": true }))
                .expect("old list settings load");
        let mut prefs = prefs.upgraded();
        assert_eq!(prefs.group_by, ChatGrouping::Folder);
        prefs.group_by = ChatGrouping::None;
        let saved = serde_json::to_value(&prefs).expect("they are saved");
        let prefs: ChatListPrefs = serde_json::from_value(saved).expect("they load");
        assert_eq!(prefs.upgraded().group_by, ChatGrouping::None);
    }

    #[gpui::test]
    async fn a_chat_goes_to_a_terminal_and_comes_back_with_what_was_said(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        let left = |cx: &mut TestAppContext| {
            session.update(cx, |session, cx| session.leave_for_terminal(cx).is_some())
        };
        assert!(left(cx));
        assert!(!left(cx), "it is there already");
        session.update(cx, |session, cx| {
            session.send_message("From here", cx);
            assert!(!session.is_working(), "two processes must not write one chat");
            session.metadata.context = Some(ContextSnapshot {
                tokens: Some(10),
                window: Some(1_000),
            });
            let said = vec![
                AgentEvent::UserMessage {
                    text: "From there".into(),
                },
                AgentEvent::ContextUsage {
                    tokens: Some(20),
                    window: Some(200),
                },
            ];
            session.return_from_terminal(said, cx);
            let context = session.metadata.context.expect("it is known");
            assert_eq!((context.tokens, context.window), (Some(20), Some(1_000)));
            assert!(!session.is_in_terminal());
            let entries = session.serialized_entries(cx);
            let entries = serde_json::to_string(&entries).expect("entries");
            assert!(entries.contains("From there"), "{entries}");
            assert!(entries.contains(TERMINAL_NOTICE), "{entries}");
            assert!(!entries.contains("From here"), "{entries}");
        });
    }

    #[gpui::test]
    async fn an_agent_is_ended_and_its_chat_archived_until_the_next_message(
        cx: &mut TestAppContext,
    ) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        let id = session.read_with(cx, |session, _| session.metadata().id.clone());
        let summary = |cx: &mut TestAppContext| {
            store.read_with(cx, |store, cx| {
                store.sessions_in(&[directory.path().to_path_buf()], cx)[0].clone()
            })
        };
        session.update(cx, |session, cx| session.send_message("Hello", cx));
        assert!(summary(cx).has_agent && summary(cx).busy);
        session.update(cx, |session, cx| session.end_agent(cx));
        cx.run_until_parked();
        assert!(!summary(cx).has_agent && !summary(cx).busy);

        store.update(cx, |store, cx| store.set_archived(&id, true, cx));
        cx.run_until_parked();
        assert!(summary(cx).archived);
        store.update(cx, |store, cx| store.set_archived(&id, false, cx));
        cx.run_until_parked();
        assert!(!summary(cx).archived);
        store.update(cx, |store, cx| store.set_archived(&id, true, cx));
        session.update(cx, |session, cx| session.send_message("Go on", cx));
        cx.run_until_parked();
        assert!(!summary(cx).archived);
        session.update(cx, |session, cx| session.end_agent(cx));
    }

    #[gpui::test]
    async fn a_chat_goes_on_from_its_own_copy_once_the_agents_is_removed(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let config = tempfile::tempdir().expect("temporary directory");
        let folder = config.path().join("projects/some-project");
        std::fs::create_dir_all(&folder).expect("a folder of saved sessions");
        let store = new_store(directory.path(), cx);
        let mut saved = SessionMetadata::new(
            AgentKind::Claude,
            directory.path().to_path_buf(),
            RunSettings::default(),
        );
        saved.workflow = true;
        saved.native_session_id = Some("0b7c1c1e-7d1f-4f43-9d0c-1f0f7f0d1a11".into());
        let ours = folder.join("0b7c1c1e-7d1f-4f43-9d0c-1f0f7f0d1a11.jsonl");
        let other = folder.join("0b7c1c1e-7d1f-4f43-9d0c-1f0f7f0d1a12.jsonl");
        for file in [&ours, &other] {
            std::fs::write(file, "{}\n").expect("a saved session");
        }
        let id = saved.id.clone();
        store.update(cx, |store, _| {
            store.harnesses.insert(
                AgentKind::Claude,
                Arc::new(ClaudeHarness::new().with_config_dir(config.path())),
            );
            store.sessions.push(saved);
        });

        // Without a conversation of its own to go on from, the chat keeps the agent's.
        let remove = |cx: &mut TestAppContext| {
            let id = id.clone();
            store.update(cx, |store, cx| store.remove_agent_session(&id, cx))
        };
        assert!(!remove(cx).await.expect("looked at"));
        assert!(ours.exists());

        std::fs::write(
            entries_path(directory.path(), &id),
            r#"{"entries":[{"type":"user","text":"Write the endpoint","at":1}]}"#,
        )
        .expect("a saved conversation");
        assert!(remove(cx).await.expect("removed"));
        assert!(!ours.exists() && other.exists(), "only the chat's own");
        assert!(!remove(cx).await.expect("looked at"), "there is none left");

        let session = store
            .update(cx, |store, cx| store.open_session(&id, cx))
            .await
            .expect("the chat still opens");
        session.read_with(cx, |session, _| {
            assert_eq!(session.metadata().native_session_id, None);
            let context = session.metadata().fork_context.clone().expect("history");
            assert!(context.contains("Write the endpoint"));
        });
        session.update(cx, |session, cx| {
            session.set_native_session_id("new".into(), cx);
            assert!(!session.metadata().agent_session_removed);
        });
        // An open chat may be written to at any moment.
        assert!(!remove(cx).await.expect("looked at"));
    }

    #[gpui::test]
    async fn saved_chats_load_their_history_and_keep_its_context(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        let exec = |command: &str| ToolCall::Exec {
            command: command.into(),
        };
        session.update(cx, |session, cx| {
            session.load_external_history(
                vec![
                    AgentEvent::UserMessage {
                        text: "Fix the bug".into(),
                    },
                    AgentEvent::ReasoningDelta {
                        text: "Check the tests".into(),
                    },
                    AgentEvent::ToolCall {
                        id: "t1".into(),
                        call: exec("cargo test"),
                    },
                    AgentEvent::ToolResult {
                        id: "t1".into(),
                        is_error: false,
                        output: None,
                        diff: None,
                    },
                    AgentEvent::TextDelta {
                        text: "Fixed.".into(),
                    },
                    AgentEvent::AssistantMessageCompleted {
                        assistant_message_id: String::new(),
                    },
                    AgentEvent::ToolCall {
                        id: "t2".into(),
                        call: exec("git push"),
                    },
                ],
                "Claude Code".into(),
                cx,
            )
        });
        session.read_with(cx, |session, cx| {
            assert_eq!(
                summarize(session.entries(), cx),
                [
                    "user: Fix the bug",
                    "thinking: Check the tests",
                    "tool t1: Completed",
                    "assistant: Fixed.",
                    "tool t2: Canceled",
                    "notice: Continued from a saved Claude Code chat",
                ]
            );
            let context = session.metadata().fork_context.clone().expect("history");
            assert!(context.contains("Fix the bug") && context.contains("Fixed."));
            assert!(!session.is_working());
        });
    }

    #[gpui::test]
    async fn forks_get_the_next_free_number(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let parent = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        let parent_id = session_id(&parent, cx);
        store.update(cx, |store, cx| {
            store.rename_session(&parent_id, "Chat".to_string(), cx)
        });

        let mut titles = Vec::new();
        for _ in 0..2 {
            let fork = store
                .update(cx, |store, cx| store.fork_session(&parent_id, false, cx))
                .await
                .expect("fork");
            titles.push(fork.read_with(cx, |fork, _| fork.metadata().title.clone()));
        }
        let fork_of_fork_id = store
            .update(cx, |store, cx| store.fork_session(&parent_id, false, cx))
            .await
            .map(|fork| session_id(&fork, cx))
            .expect("fork");
        let fork_of_fork = store
            .update(cx, |store, cx| store.fork_session(&fork_of_fork_id, false, cx))
            .await
            .expect("fork of fork");
        titles.push(fork_of_fork.read_with(cx, |fork, _| fork.metadata().title.clone()));

        assert_eq!(titles, ["Chat (2)", "Chat (3)", "Chat (5)"]);
    }

    #[gpui::test]
    async fn unlisted_models_stay_pickable_after_switching_away(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let ids = |selected: &str, cx: &mut TestAppContext| {
            store.read_with(cx, |store, _| {
                store
                    .picker_models(AgentKind::Codex, Some(selected))
                    .into_iter()
                    .map(|model| model.id)
                    .collect::<Vec<_>>()
            })
        };
        assert_eq!(ids("gpt-6.1-sol", cx), ["gpt-6.1-sol"]);

        store.update(cx, |store, _| {
            store.remember_unlisted_model(AgentKind::Codex, "gpt-6.1-sol")
        });
        assert_eq!(ids("gpt-6-astra", cx), ["gpt-6-astra", "gpt-6.1-sol"]);
        assert_eq!(ids("gpt-6.1-sol", cx), ["gpt-6.1-sol"]);
    }

    #[gpui::test]
    async fn a_fork_from_a_turn_keeps_only_the_conversation_up_to_it(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let parent = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        parent.update(cx, |session, cx| session.send_message("scenario:happy", cx));
        run_until(cx, |cx| parent.read_with(cx, |session, _| !session.is_working()));
        parent.update(cx, |session, cx| session.send_message("scenario:happy again", cx));
        run_until(cx, |cx| {
            parent.read_with(cx, |session, _| {
                !session.is_working()
                    && session
                        .entries()
                        .iter()
                        .filter(|entry| matches!(entry, Entry::User { .. }))
                        .count()
                        == 2
            })
        });
        let second_user = parent.read_with(cx, |session, _| {
            session
                .entries()
                .iter()
                .rposition(|entry| matches!(entry, Entry::User { .. }))
                .expect("second message")
        });
        let parent_id = session_id(&parent, cx);
        let elsewhere = directory.path().join("forked-worktree");

        let fork = store
            .update(cx, |store, cx| {
                store.fork_session_in(
                    &parent_id,
                    false,
                    Some(ForkWorktree {
                        path: elsewhere.clone(),
                        branch: "forked".into(),
                        base_commit: Some("abc123".into()),
                        keep_entries: Some(second_user),
                    }),
                    cx,
                )
            })
            .await
            .expect("fork");

        fork.read_with(cx, |fork, cx| {
            let summary = summarize(fork.entries(), cx);
            assert_eq!(summary.first().map(String::as_str), Some("user: scenario:happy"));
            assert!(
                !summary.iter().any(|line| line.contains("scenario:happy again")),
                "{summary:?}"
            );
            assert!(summary.last().is_some_and(|last| last.starts_with("notice: Forked from")));
            let metadata = fork.metadata();
            assert_eq!(metadata.cwd, elsewhere);
            assert_eq!(metadata.base_commit.as_deref(), Some("abc123"));
            assert_eq!(metadata.branch.as_deref(), Some("forked"));
            assert!(metadata.fork_source.is_none());
            let context = metadata.fork_context.clone().expect("history");
            assert!(context.contains("scenario:happy") && !context.contains("happy again"));
        });
    }

    #[gpui::test]
    async fn forks_copy_history_and_send_it_with_their_first_message(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let parent = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        parent.update(cx, |session, cx| session.send_message("scenario:happy", cx));
        run_until(cx, |cx| parent.read_with(cx, |session, _| !session.is_working()));
        parent.update(cx, |session, cx| {
            session.update_settings(
                |settings| settings.permission = PermissionMode::FullAccess,
                cx,
            )
        });
        let parent_id = session_id(&parent, cx);

        let fork = store
            .update(cx, |store, cx| store.fork_session(&parent_id, false, cx))
            .await
            .expect("fork");
        fork.read_with(cx, |fork, cx| {
            let summary = summarize(fork.entries(), cx);
            assert_eq!(summary.first().map(String::as_str), Some("user: scenario:happy"));
            assert!(summary.last().is_some_and(|last| last.starts_with("notice: Forked from")));
            let context = fork.metadata().fork_context.clone().expect("history");
            assert!(context.contains("scenario:happy") && context.contains("Hello"));
            assert_eq!(fork.metadata().parent_id.as_deref(), Some(parent_id.as_str()));
            assert!(!fork.metadata().side_chat);
            assert_eq!(fork.settings().permission, PermissionMode::FullAccess);
        });

        let side = store
            .update(cx, |store, cx| store.fork_session(&parent_id, true, cx))
            .await
            .expect("side chat");
        side.read_with(cx, |side, cx| {
            assert_eq!(summarize(side.entries(), cx).len(), 1);
            assert!(side.metadata().side_chat);
            assert!(side.metadata().fork_context.is_some());
        });
        side.update(cx, |side, cx| side.send_message("scenario:happy", cx));
        run_until(cx, |cx| side.read_with(cx, |session, _| !session.is_working()));
        side.read_with(cx, |side, _| assert!(side.metadata().fork_context.is_none()));
    }

    async fn forked_from_finished_parent(
        cx: &mut TestAppContext,
    ) -> (tempfile::TempDir, Entity<AgentSession>) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let parent = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        parent.update(cx, |session, cx| session.send_message("scenario:happy", cx));
        run_until(cx, |cx| {
            parent.read_with(cx, |session, _| !session.is_working())
        });
        let parent_id = session_id(&parent, cx);
        let fork = store
            .update(cx, |store, cx| store.fork_session(&parent_id, false, cx))
            .await
            .expect("fork");
        fork.read_with(cx, |fork, _| {
            assert_eq!(fork.metadata().fork_source.as_deref(), Some("sess-1"));
            assert!(fork.metadata().fork_context.is_some());
        });
        (directory, fork)
    }

    #[gpui::test]
    async fn forks_continue_a_copy_of_the_agents_own_session(cx: &mut TestAppContext) {
        let (_directory, fork) = forked_from_finished_parent(cx).await;
        fork.update(cx, |fork, cx| fork.send_message("scenario:fork", cx));
        run_until(cx, |cx| {
            fork.read_with(cx, |session, _| !session.is_working())
        });
        fork.read_with(cx, |fork, cx| {
            assert!(!fork.run_failed(), "{:?}", summarize(fork.entries(), cx));
            assert_eq!(
                fork.metadata().native_session_id.as_deref(),
                Some("sess-forked")
            );
            assert!(fork.metadata().fork_source.is_none());
            assert!(fork.metadata().fork_context.is_none());
        });
    }

    #[gpui::test]
    async fn a_fork_drops_the_native_copy_once_its_parent_moves_on(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let parent = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        parent.update(cx, |session, cx| session.send_message("scenario:happy", cx));
        run_until(cx, |cx| {
            parent.read_with(cx, |session, _| !session.is_working())
        });
        let parent_id = session_id(&parent, cx);
        let fork = store
            .update(cx, |store, cx| store.fork_session(&parent_id, false, cx))
            .await
            .expect("fork");
        fork.read_with(cx, |fork, _| assert!(fork.metadata().fork_source.is_some()));

        parent.update(cx, |session, cx| session.send_message("scenario:happy", cx));
        run_until(cx, |cx| {
            parent.read_with(cx, |session, _| !session.is_working())
        });
        fork.read_with(cx, |fork, _| {
            assert!(fork.metadata().fork_source.is_none());
            assert!(
                fork.metadata().fork_context.is_some(),
                "the fork keeps its own history"
            );
        });
    }

    #[gpui::test]
    async fn a_failed_native_fork_falls_back_to_sending_the_history(cx: &mut TestAppContext) {
        let (_directory, fork) = forked_from_finished_parent(cx).await;
        fork.update(cx, |fork, cx| {
            fork.send_message("scenario:fork-fallback", cx)
        });
        run_until(cx, |cx| {
            fork.read_with(cx, |session, _| !session.is_working())
        });
        fork.read_with(cx, |fork, cx| {
            let summary = summarize(fork.entries(), cx);
            assert!(!fork.run_failed(), "{summary:?}");
            assert!(
                !fork
                    .entries()
                    .iter()
                    .any(|entry| matches!(entry, Entry::Notice { is_error: true, .. })),
                "the failed attempt stays out of the chat: {summary:?}"
            );
            assert_eq!(
                fork.metadata().native_session_id.as_deref(),
                Some("sess-fallback")
            );
            assert!(fork.metadata().fork_source.is_none());
            assert!(fork.metadata().fork_context.is_none());
        });
    }

    #[gpui::test]
    async fn finished_runs_stay_unseen_until_viewed(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        session.update(cx, |session, cx| session.send_message("scenario:happy", cx));
        run_until(cx, |cx| session.read_with(cx, |session, _| !session.is_working()));
        session.read_with(cx, |session, _| {
            assert_eq!(session.metadata().outcome, Some(ChatOutcome::Completed));
            assert!(session.metadata().unseen);
        });
        session.update(cx, |session, cx| session.mark_seen(cx));
        session.read_with(cx, |session, _| assert!(!session.metadata().unseen));
    }

    fn session_id(session: &Entity<AgentSession>, cx: &mut TestAppContext) -> String {
        session.read_with(cx, |session, _| session.metadata().id.clone())
    }

    #[gpui::test]
    async fn chats_of_workflow_tasks_are_not_listed(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let roots = [directory.path().to_path_buf()];
        let store = new_store(directory.path(), cx);
        let create = |cx: &mut TestAppContext| {
            store.update(cx, |store, cx| {
                store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
            })
        };
        let own = session_id(&create(cx), cx);
        let mut task = |scheduled: bool| {
            let task = create(cx);
            task.update(cx, |session, cx| {
                session.update_metadata(
                    |metadata| {
                        metadata.workflow = true;
                        metadata.scheduled = scheduled;
                    },
                    cx,
                )
            });
            session_id(&task, cx)
        };
        task(false);
        let scheduled = task(true);
        cx.run_until_parked();
        let listed = |cx: &mut TestAppContext| -> HashSet<String> {
            store.read_with(cx, |store, cx| {
                assert_eq!(store.sessions_in(&roots, cx).len(), 3);
                let listed = store.listed_sessions_in(&roots, cx).into_iter();
                listed.map(|summary| summary.id).collect()
            })
        };
        assert_eq!(listed(cx), HashSet::from_iter([own.clone()]));
        store.update(cx, |store, cx| {
            store.update_list_prefs(|prefs| prefs.show_scheduled = true, cx)
        });
        assert_eq!(listed(cx), HashSet::from_iter([own, scheduled]));
    }

    #[test]
    fn a_chat_saved_before_the_mark_is_known_from_its_run() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let save = || {
            let metadata = SessionMetadata::new(
                AgentKind::Claude,
                directory.path().to_path_buf(),
                RunSettings::default(),
            );
            let mut json = serde_json::to_value(&metadata).expect("serializes");
            json.as_object_mut().expect("an object").remove("workflow");
            std::fs::write(
                metadata_path(directory.path(), &metadata.id),
                json.to_string(),
            )
            .expect("written");
            metadata.id
        };
        let (own, of_task) = (save(), save());
        let workflow = orchestrator::Workflow::parse(
            "name = \"w\"\n[[task]]\nid = \"plan\"\nprompt = \"Plan it\"\n",
        )
        .expect("a valid workflow");
        let mut run = orchestrator::Run::new(workflow).expect("a valid run");
        run.start("plan").expect("starts");
        run.set_chat("plan", of_task.clone()).expect("runs");
        let runs = directory.path().join(WORKFLOW_RUNS_DIRECTORY);
        std::fs::create_dir(&runs).expect("created");
        std::fs::write(
            runs.join("run.json"),
            serde_json::to_vec(&run).expect("serializes"),
        )
        .expect("written");

        let sessions = load_all_metadata(directory.path()).expect("loads");
        let is_workflow = |id: &str| {
            sessions
                .iter()
                .find(|metadata| metadata.id == id)
                .map(|metadata| metadata.workflow)
        };
        assert_eq!(is_workflow(&own), Some(false));
        assert_eq!(is_workflow(&of_task), Some(true));
    }

    #[gpui::test]
    async fn a_turn_in_a_chat_worktree_records_the_files_it_changed(cx: &mut TestAppContext) {
        use turn_history::tests::git;

        let history = tempfile::tempdir().expect("temporary directory");
        let repository = tempfile::tempdir().expect("temporary directory");
        git(repository.path(), &["init", "-b", "main"]);
        git(repository.path(), &["commit", "--allow-empty", "-m", "initial"]);
        let project_root = repository.path().join("project");
        std::fs::create_dir(&project_root).expect("project directory");
        let store = new_store(history.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session_in(
                AgentKind::Claude,
                repository.path().to_path_buf(),
                Some(project_root),
                None,
                None,
                cx,
            )
        });
        let id = session_id(&session, cx);

        session.update(cx, |session, cx| {
            session.send_message("scenario:interrupt", cx)
        });
        run_until(cx, |cx| {
            session.read_with(cx, |session, _| session.run.is_some())
        });
        let (_, base) = session
            .read_with(cx, |session, _| session.turn_snapshot.clone())
            .expect("a chat with its own worktree takes a snapshot when the turn starts");
        base.await.expect("snapshot succeeds");
        std::fs::write(repository.path().join("agent.txt"), "written by the agent\n")
            .expect("file is written");
        session.update(cx, |session, cx| session.stop(cx));
        run_until(cx, |cx| {
            session.read_with(cx, |session, _| !session.is_working())
        });
        let recording = session.update(cx, |session, _| {
            std::mem::replace(&mut session.turn_history_task, Task::ready(()))
        });
        recording.await;

        let turns = turn_history::load_turns(history.path(), &id).expect("history loads");
        assert_eq!(turns.len(), 1);
        assert_eq!(
            turns[0].files,
            [turn_history::FileChange {
                path: "agent.txt".into(),
                added: Some(1),
                removed: Some(0),
            }]
        );

        // The turn's commits must outlive `git gc`: a commit on a ref is reachable, a bare tree is not.
        let reference = turn_history::history_ref(&id);
        let git_output = |arguments: &[&str]| {
            let output = turn_history::tests::git_output(repository.path(), arguments);
            (output.status.success(), String::from_utf8_lossy(&output.stdout).trim().to_string())
        };
        assert_eq!(git_output(&["rev-parse", &reference]).1, turns[0].commit);
        assert!(git_output(&["merge-base", "--is-ancestor", &turns[0].base_commit, &turns[0].commit]).0);
        git(repository.path(), &["gc", "--prune=now", "--quiet"]);
        assert!(git_output(&["cat-file", "-e", &turns[0].base_commit]).0);
        assert!(git_output(&["cat-file", "-e", &turns[0].commit]).0);
        assert_eq!(
            git_output(&["show", &format!("{}:agent.txt", turns[0].commit)]).1,
            "written by the agent"
        );

        store.update(cx, |store, cx| store.delete_session(&id, cx));
        let mut deleted = false;
        for _ in 0..500 {
            cx.run_until_parked();
            if !git_output(&["rev-parse", "--verify", "--quiet", &reference]).0 {
                deleted = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(deleted, "the history ref was not deleted with the chat");
    }

    #[gpui::test]
    async fn a_chat_in_its_project_root_takes_no_turn_snapshot(cx: &mut TestAppContext) {
        let history = tempfile::tempdir().expect("temporary directory");
        let store = new_store(history.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, history.path().to_path_buf(), cx)
        });

        session.update(cx, |session, cx| session.begin_turn_snapshot(cx));

        session.read_with(cx, |session, _| assert!(session.turn_snapshot.is_none()));
    }
}
