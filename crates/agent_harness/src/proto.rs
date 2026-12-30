use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HarnessId {
    ClaudeCode,
    Codex,
    Opencode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReasoningLevel {
    Minimal,
    Low,
    Medium,
    High,
    XHigh,
    Max,
    Ultra,
    /// xhigh plus a harness-specific setting.
    Ultracode,
    /// Driven by a prompt prefix.
    Ultrathink,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SandboxLevel {
    ReadOnly,
    WorkspaceWrite,
    DangerFullAccess,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionMode {
    Ask,
    AcceptEdits,
    #[default]
    Auto,
    DontAsk,
    ReadOnly,
    ApproveForMe,
    FullAccess,
    /// Only for Claude Code, and no choice of its own: the agent reads and plans, and changes
    /// nothing until the user approves its plan. The chosen mode counts again from then on.
    Plan,
}

impl PermissionMode {
    pub fn choices(harness: HarnessId) -> &'static [PermissionMode] {
        match harness {
            HarnessId::ClaudeCode => &[
                Self::Ask,
                Self::AcceptEdits,
                Self::Auto,
                Self::DontAsk,
                Self::FullAccess,
            ],
            HarnessId::Codex => &[
                Self::ReadOnly,
                Self::Auto,
                Self::ApproveForMe,
                Self::FullAccess,
            ],
            HarnessId::Opencode => &[Self::Ask, Self::AcceptEdits, Self::Auto, Self::FullAccess],
        }
    }

    /// Falls back to `Auto` for modes the harness doesn't offer.
    pub fn for_harness(self, harness: HarnessId) -> Self {
        let plans = self == Self::Plan && harness == HarnessId::ClaudeCode;
        if plans || Self::choices(harness).contains(&self) {
            self
        } else {
            Self::Auto
        }
    }

    pub fn skips_prompts(self) -> bool {
        self == Self::FullAccess
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SteeringMode {
    StepBoundary,
    TurnBoundary,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Model {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub reasoning_levels: Vec<ReasoningLevel>,
    #[serde(default)]
    pub options: Vec<ModelOption>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelOption {
    pub id: String,
    pub label: String,
    pub choices: Vec<ModelOptionChoice>,
    pub default_choice: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelOptionChoice {
    pub id: String,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunRequest {
    /// Empty, and without files and skills, to only start Claude Code, which then waits.
    pub prompt: String,
    /// The id Claude Code is to save the prompt under, a UUID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_id: Option<String>,
    pub model: Option<String>,
    pub reasoning: Option<ReasoningLevel>,
    /// Option id to choice id.
    #[serde(default)]
    pub model_options: serde_json::Map<String, serde_json::Value>,
    pub cwd: String,
    #[serde(default)]
    pub permission: PermissionMode,
    /// Harness-native session id.
    pub resume: Option<String>,
    /// Harness-native session id to copy into a new session; ignored when `resume` is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork: Option<String>,
    /// Absolute image file paths.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<SkillRef>,
    /// Context size in tokens at which the agent compacts; `None` keeps the agent's own default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_compact_tokens: Option<u64>,
    /// Lets Claude Code use the browser through the Claude in Chrome extension.
    #[serde(default)]
    pub chrome: bool,
    /// A `PromptRecorded` id: the agent forgets that prompt and everything after it before this run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drop_prompt: Option<String>,
    /// The agent doesn't keep this run as a saved chat.
    #[serde(default)]
    pub ephemeral: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalSession {
    pub id: String,
    pub title: String,
    /// Unix seconds.
    pub updated_at: i64,
}

/// A chat going on right now in a process of its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningSession {
    pub id: String,
    pub agent: HarnessId,
    pub title: String,
    pub cwd: std::path::PathBuf,
    pub state: RunningState,
    pub process: SessionProcess,
    /// Unix seconds.
    pub started_at: i64,
    /// What [`CloudSession::id`] it has while Remote Control is on.
    pub web_id: Option<String>,
}

/// A chat of the user's account that has a page on the web.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudSession {
    pub id: String,
    pub title: String,
    pub state: RunningState,
    /// It runs on a computer of the user, with Remote Control on, and not in the cloud.
    pub is_remote_control: bool,
    /// Whether what runs it can be reached now.
    pub is_connected: bool,
    /// Whose repository it works in, and its name.
    pub repository: Option<(String, String)>,
    pub branch: Option<String>,
    /// What came of it so far, in the agent's own words.
    pub detail: Option<String>,
    pub archived: bool,
    /// Unix seconds.
    pub updated_at: i64,
}

/// A question asked beside a chat, which is no part of it, and what the agent answered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SideExchange {
    pub question: String,
    pub response: String,
}

/// What fills a chat's context window.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContextBreakdown {
    pub tokens: u64,
    /// The size the agent works with, which can be smaller than what the model could hold.
    pub window: u64,
    pub parts: Vec<ContextPart>,
    pub mcp_tools: Vec<ContextItem>,
    pub skills: Vec<ContextItem>,
    pub memory_files: Vec<ContextItem>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextPart {
    /// The agent's id for it, such as `system_prompt`; empty when it gave none.
    pub id: String,
    pub name: String,
    pub kind: ContextPartKind,
    pub tokens: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextPartKind {
    Used,
    /// Not in the context: loaded into it when the agent needs it.
    Deferred,
    /// Kept free for compacting.
    Buffer,
    Free,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextItem {
    pub name: String,
    pub tokens: u64,
}

/// A chat to go on with in a terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalChat<'a> {
    /// One the agent saved and nobody runs, by the agent's id for it.
    Saved(&'a str),
    /// See [`SessionProcess::Background`].
    Background(&'a str),
    /// See [`CloudSession::id`].
    Cloud(&'a str),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunningState {
    Working,
    /// Its agent needs its user, for `on` in the agent's own words.
    Waiting {
        on: Option<String>,
    },
    Idle,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionProcess {
    /// The process someone sees in a terminal or another app.
    Foreground(u32),
    /// A background session, by the id its agent's own commands take.
    Background(String),
    /// A service that runs the chats of all windows of its agent. Ending the chat stops only what
    /// it is doing: its window stays open.
    Service,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub path: Option<String>,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillRef {
    pub name: String,
    pub path: String,
}

/// Reappears in every segment of a run, so tool-id de-duplication must exempt it.
pub const LIVE_PLAN_TOOL_ID: &str = "acp-plan";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ToolCall {
    Exec {
        command: String,
    },
    ReadFile {
        path: String,
    },
    WriteFile {
        path: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        content: Option<String>,
    },
    EditFile {
        path: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        old_string: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        new_string: Option<String>,
    },
    ApplyPatch {
        #[serde(skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
    Search {
        pattern: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
    Glob {
        pattern: String,
    },
    WebFetch {
        url: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        prompt: Option<String>,
    },
    WebSearch {
        query: String,
    },
    Todo {
        #[serde(default)]
        items: Vec<TodoItem>,
    },
    Mcp {
        server: String,
        tool: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        input: Option<serde_json::Value>,
    },
    Unknown {
        name: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        input: Option<serde_json::Value>,
    },
}

impl ToolCall {
    pub fn is_subagent_spawn(&self) -> bool {
        let name = match self {
            ToolCall::Unknown { name, .. } => name,
            ToolCall::Mcp { tool, .. } => tool,
            _ => return false,
        };
        name == "Agent" || name.starts_with("Agent: ")
    }

    pub fn subagent_model(&self) -> Option<&str> {
        if !self.is_subagent_spawn() {
            return None;
        }
        let input = match self {
            ToolCall::Unknown { input, .. } | ToolCall::Mcp { input, .. } => input.as_ref()?,
            _ => return None,
        };
        SUBAGENT_MODEL_KEYS
            .iter()
            .find_map(|key| input.get(key).and_then(serde_json::Value::as_str))
            .map(str::trim)
            .filter(|model| !model.is_empty())
    }
}

/// In precedence order.
pub const SUBAGENT_MODEL_KEYS: [&str; 4] = ["model", "modelId", "model_id", "subagent_model"];

pub const SUBAGENT_INPUT_KEEP: [&str; 5] = [
    "model",
    "modelId",
    "model_id",
    "subagent_model",
    "subagent_type",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TodoStatus {
    #[default]
    Pending,
    InProgress,
    Completed,
}

impl TodoStatus {
    pub fn parse(raw: &str) -> Self {
        match raw {
            "completed" | "complete" | "done" => Self::Completed,
            "in_progress" | "inProgress" | "in-progress" | "active" => Self::InProgress,
            _ => Self::Pending,
        }
    }
}

/// `done` stays authoritative for completion; build with [`TodoItem::new`] to keep both consistent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoItem {
    pub text: String,
    pub done: bool,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_todo_status"
    )]
    pub status: Option<TodoStatus>,
}

impl TodoItem {
    pub fn new(text: impl Into<String>, status: TodoStatus) -> Self {
        Self {
            text: text.into(),
            done: status == TodoStatus::Completed,
            status: (status == TodoStatus::InProgress).then_some(status),
        }
    }

    pub fn status(&self) -> TodoStatus {
        if self.done {
            TodoStatus::Completed
        } else {
            self.status.unwrap_or_default()
        }
    }
}

// An unknown status must not fail the whole tool call.
fn lenient_todo_status<'de, D>(deserializer: D) -> Result<Option<TodoStatus>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(value.and_then(|v| serde_json::from_value(v).ok()))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlashCommand {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_hint: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_skill: bool,
}

/// `old_text: None` means a new file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolDiff {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_text: Option<String>,
    pub new_text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserInputQuestion {
    pub id: String,
    pub header: String,
    pub question: String,
    pub options: Vec<String>,
    #[serde(default)]
    pub multi_select: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefill: Option<String>,
    #[serde(default)]
    pub multiline: bool,
    #[serde(default)]
    pub accepts_typed_answer: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserInputAnswer {
    pub question_id: String,
    pub labels: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DoneStatus {
    Completed,
    Interrupted,
    Errored,
}

/// Why the agent could not go on with a turn through no fault of the work: the same chat can carry
/// on once the cause is gone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum InterruptionCause {
    UsageLimit,
    /// The agent's service could not be reached.
    Network,
    /// The agent's service was reached, but is overloaded or failing.
    Unavailable,
    SignIn,
    Billing,
}

impl InterruptionCause {
    /// What the agent's service says with HTTP status `status`; `None` for one that comes back
    /// however often the same is asked.
    pub(crate) fn of_status(status: u64) -> Option<Self> {
        match status {
            401 => Some(Self::SignIn),
            402 => Some(Self::Billing),
            408 | 429 | 500..=599 => Some(Self::Unavailable),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Interruption {
    pub cause: InterruptionCause,
    /// When a usage limit resets, in seconds since the Unix epoch, if the agent said so.
    pub resets_at: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BackgroundTaskKind {
    Shell,
    Agent,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackgroundTaskInfo {
    pub task_id: String,
    pub kind: BackgroundTaskKind,
    pub description: String,
}

/// Whether a chat can be used on claude.ai and in the Claude app, too.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteControl {
    pub state: RemoteControlState,
    /// The chat's page on claude.ai.
    pub url: Option<String>,
    /// Why it failed, in the agent's words.
    pub problem: Option<String>,
}

impl RemoteControl {
    /// What [`CloudSession::id`] the chat has while it is connected.
    pub fn web_id(&self) -> Option<&str> {
        (self.state == RemoteControlState::Connected)
            .then(|| self.url.as_deref()?.rsplit('/').next())
            .flatten()
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RemoteControlState {
    #[default]
    Off,
    Connecting,
    Connected,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum AgentEvent {
    RemoteControlChanged(RemoteControl),
    #[serde(rename_all = "camelCase")]
    SessionStarted {
        harness: HarnessId,
        model: String,
        #[serde(default)]
        tools: Vec<String>,
        cwd: String,
        session_id: String,
        assistant_message_id: String,
    },
    TextDelta {
        text: String,
    },
    /// The mode the CLI actually started in, which can differ from the one asked for.
    PermissionModeReported {
        mode: String,
    },
    #[serde(rename_all = "camelCase")]
    GeneratedImage {
        id: String,
        path: String,
        name: String,
        mime_type: String,
    },
    ReasoningDelta {
        text: String,
    },
    #[serde(rename_all = "camelCase")]
    AssistantMessageCompleted {
        assistant_message_id: String,
    },
    ToolCall {
        id: String,
        call: ToolCall,
    },
    #[serde(rename_all = "camelCase")]
    ToolResult {
        id: String,
        is_error: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        diff: Option<ToolDiff>,
    },
    /// Missing fields keep the previous measurement; zero tokens is valid.
    #[serde(rename_all = "camelCase")]
    ContextUsage {
        tokens: Option<u64>,
        window: Option<u64>,
    },
    Compacting {
        active: bool,
    },
    #[serde(rename_all = "camelCase")]
    TaskStarted {
        task_id: String,
        tool_use_id: Option<String>,
        kind: BackgroundTaskKind,
        description: String,
    },
    #[serde(rename_all = "camelCase")]
    TaskFinished {
        task_id: String,
        status: DoneStatus,
    },
    /// The complete set of live background tasks; replaces any earlier set.
    BackgroundTasksChanged {
        tasks: Vec<BackgroundTaskInfo>,
    },
    Compacted {
        tokens: Option<u64>,
        manual: bool,
    },
    #[serde(rename_all = "camelCase")]
    Usage {
        input_tokens: u64,
        output_tokens: u64,
    },
    /// What the session has cost so far, in millionths of a US dollar. A running total for the
    /// agent process, not for one turn, so a consumer adds only what it grew by.
    #[serde(rename_all = "camelCase")]
    Cost {
        total_micro_usd: u64,
    },
    #[serde(rename_all = "camelCase")]
    AvailableCommands {
        commands: Vec<SlashCommand>,
    },
    Error {
        message: String,
    },
    /// Comes right before the `Done` of a turn that ended with an error, when that error is one
    /// the chat can carry on from.
    Interruption(Interruption),
    #[serde(rename_all = "camelCase")]
    InputRequested {
        request_id: String,
        questions: Vec<UserInputQuestion>,
    },
    #[serde(rename_all = "camelCase")]
    InputResolved {
        request_id: String,
    },
    #[serde(rename_all = "camelCase")]
    Steered {
        assistant_message_id: Option<String>,
        next_assistant_message_id: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Done {
        status: DoneStatus,
        result: Option<String>,
        error: Option<String>,
        session_id: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    UserMessage {
        text: String,
    },
    /// Only in a saved chat: when what follows happened, in milliseconds since the Unix epoch.
    #[serde(rename_all = "camelCase")]
    HappenedAt {
        at_ms: u64,
    },
    /// Only about a subagent: the model it answers with, which the call that started it need not
    /// name.
    ModelReported {
        model: String,
    },
    /// The agent saved a prompt the chat sent, under this id of its own.
    PromptRecorded {
        id: String,
    },
    TitleChanged {
        title: String,
    },
    #[serde(rename_all = "camelCase")]
    Subagent {
        parent_tool_use_id: String,
        event: Box<AgentEvent>,
    },
}

/// The most characters kept of what a tool gave back.
pub const TOOL_OUTPUT_MAX_CHARS: usize = 20_000;

/// `text`, cut after `most` characters with an ellipsis.
pub fn clip_text(text: String, most: usize) -> String {
    match text.char_indices().nth(most) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text,
    }
}

/// What a tool gave back, as text: a string, or the content blocks MCP and Claude use. A block
/// that is not text, such as an image, only says what it is.
pub(crate) fn tool_output_text(content: &serde_json::Value) -> Option<String> {
    let text = match content {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Array(blocks) => blocks
            .iter()
            .filter_map(|block| {
                let text = |key: &str| block.get(key).and_then(serde_json::Value::as_str);
                text("text")
                    .map(str::to_owned)
                    .or_else(|| text("type").map(|kind| format!("[{kind}]")))
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => return None,
    };
    (!text.trim().is_empty()).then(|| clip_text(text, TOOL_OUTPUT_MAX_CHARS))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_tool_gave_back_is_read_as_text() {
        let read = |content| tool_output_text(&content);
        assert_eq!(read(serde_json::json!("done")).as_deref(), Some("done"));
        assert_eq!(
            read(serde_json::json!([
                { "type": "text", "text": "two bugs" },
                { "type": "image", "source": { "data": "iVBOR" } },
            ]))
            .as_deref(),
            Some("two bugs\n[image]")
        );
        for nothing in [serde_json::json!(null), serde_json::json!([]), serde_json::json!(" ")] {
            assert_eq!(read(nothing), None);
        }
        let long = "é".repeat(TOOL_OUTPUT_MAX_CHARS + 1);
        let kept = read(serde_json::json!(long)).unwrap();
        assert_eq!(kept.chars().count(), TOOL_OUTPUT_MAX_CHARS + 1);
        assert!(kept.ends_with("é…"));
    }

    #[test]
    fn agent_event_round_trips() {
        let ev = AgentEvent::ToolCall {
            id: "t1".into(),
            call: ToolCall::Exec {
                command: "cargo test".into(),
            },
        };
        let json = serde_json::to_string(&ev).unwrap();
        assert_eq!(serde_json::from_str::<AgentEvent>(&json).unwrap(), ev);
    }

    #[test]
    fn subagent_model_reads_every_spelling_and_only_off_a_spawn() {
        let spawn = |input: serde_json::Value| ToolCall::Unknown {
            name: "Agent: scan".into(),
            input: Some(input),
        };
        for key in SUBAGENT_MODEL_KEYS {
            let call = spawn(serde_json::json!({ key: "haiku" }));
            assert_eq!(call.subagent_model(), Some("haiku"), "key {key}");
        }
        assert_eq!(
            ToolCall::Mcp {
                server: "s".into(),
                tool: "Agent: scan".into(),
                input: Some(serde_json::json!({ "model": "sonnet" })),
            }
            .subagent_model(),
            Some("sonnet")
        );
        assert_eq!(
            ToolCall::Unknown {
                name: "Bash".into(),
                input: Some(serde_json::json!({ "model": "haiku" })),
            }
            .subagent_model(),
            None
        );
        assert_eq!(
            spawn(serde_json::json!({ "model": " " })).subagent_model(),
            None
        );
        assert_eq!(
            spawn(serde_json::json!({ "prompt": "x" })).subagent_model(),
            None
        );
        assert_eq!(
            ToolCall::Unknown {
                name: "Agent".into(),
                input: None
            }
            .subagent_model(),
            None
        );
        assert_eq!(
            spawn(serde_json::json!({ "model": 5 })).subagent_model(),
            None
        );
    }
}

#[cfg(test)]
mod generated_image_tests {
    use super::*;

    #[test]
    fn generated_image_event_round_trip() {
        let event = AgentEvent::GeneratedImage {
            id: "item:image".into(),
            path: "/uploads/generated.png".into(),
            name: "generated.png".into(),
            mime_type: "image/png".into(),
        };
        let value = serde_json::to_value(&event).unwrap();
        assert_eq!(value["type"], "generatedImage");
        assert_eq!(value["mimeType"], "image/png");
        assert_eq!(serde_json::from_value::<AgentEvent>(value).unwrap(), event);
    }
}

#[cfg(test)]
mod todo_item_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn legacy_items_without_status_derive_from_done() {
        let done: TodoItem = serde_json::from_value(json!({ "text": "a", "done": true })).unwrap();
        let open: TodoItem = serde_json::from_value(json!({ "text": "b", "done": false })).unwrap();
        assert_eq!(done.status(), TodoStatus::Completed);
        assert_eq!(open.status(), TodoStatus::Pending);
        assert_eq!(open.status, None);
    }

    #[test]
    fn only_in_progress_adds_a_field_so_other_docs_are_unchanged() {
        let pending = serde_json::to_value(TodoItem::new("a", TodoStatus::Pending)).unwrap();
        let done = serde_json::to_value(TodoItem::new("b", TodoStatus::Completed)).unwrap();
        let active = serde_json::to_value(TodoItem::new("c", TodoStatus::InProgress)).unwrap();
        assert_eq!(pending, json!({ "text": "a", "done": false }));
        assert_eq!(done, json!({ "text": "b", "done": true }));
        assert_eq!(
            active,
            json!({ "text": "c", "done": false, "status": "inProgress" })
        );
    }

    #[test]
    fn unknown_status_falls_back_to_done_instead_of_failing_the_call() {
        let call: ToolCall = serde_json::from_value(json!({
            "kind": "todo",
            "items": [
                { "text": "a", "done": false, "status": "blocked" },
                { "text": "b", "done": true, "status": 7 },
            ]
        }))
        .unwrap();
        let ToolCall::Todo { items } = call else {
            panic!("expected a todo call");
        };
        assert_eq!(items[0].status(), TodoStatus::Pending);
        assert_eq!(items[1].status(), TodoStatus::Completed);
    }

    #[test]
    fn done_outranks_a_stale_status() {
        let item = TodoItem {
            text: "a".into(),
            done: true,
            status: Some(TodoStatus::InProgress),
        };
        assert_eq!(item.status(), TodoStatus::Completed);
    }

    #[test]
    fn harness_status_strings_decode() {
        assert_eq!(TodoStatus::parse("completed"), TodoStatus::Completed);
        assert_eq!(TodoStatus::parse("in_progress"), TodoStatus::InProgress);
        assert_eq!(TodoStatus::parse("inProgress"), TodoStatus::InProgress);
        assert_eq!(TodoStatus::parse("pending"), TodoStatus::Pending);
        assert_eq!(TodoStatus::parse("cancelled"), TodoStatus::Pending);
        assert_eq!(TodoStatus::parse(""), TodoStatus::Pending);
    }
}
