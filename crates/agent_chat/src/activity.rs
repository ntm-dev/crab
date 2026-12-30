//! What a chat did, for the views that show it as nodes: every agent in it (the chat's own and
//! the subagents, nested ones too), the tools and MCP calls each made, the files it created or
//! edited and the pages it published. Read from what Crab records of a chat, whichever agent it
//! is with, and never by opening the chat: that would make the worktree of a finished workflow
//! task again.

use crate::{
    AgentKind,
    agent_panel::agent_chat_enabled,
    chat_view::tool_icon,
    model_picker::agent_icon_name,
    session::{
        AgentSession, AgentStore, ChatOutcome, Entry, SavedTranscript, SerializedEntry,
        SessionMetadata, ToolStatus, display_title, read_transcript,
    },
};
use agent_harness::{DoneStatus, RunningState, ToolCall, view};
use collections::HashMap;
use gpui::{App, AppContext as _, Context, Entity, SharedString, Subscription, Task};
use language::LanguageRegistry;
use std::{
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::Duration,
};
use ui::IconName;
use util::ResultExt as _;

/// How often a chat that is working is read again: it changes with every word.
const REFRESH_INTERVAL: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentState {
    Working,
    /// It asked the user something and waits for the answer.
    Waiting,
    Done,
    Failed,
    Stopped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepKind {
    Command,
    Read,
    Edit,
    Search,
    Web,
    Mcp,
    Agent,
    Other,
}

/// One tool an agent used.
#[derive(Clone, Debug, PartialEq)]
pub struct ActivityStep {
    pub id: SharedString,
    pub kind: StepKind,
    pub icon: IconName,
    /// What it is, such as "Read", and on what.
    pub label: SharedString,
    pub detail: SharedString,
    pub status: ToolStatus,
    /// In milliseconds since the Unix epoch, when known.
    pub started_at: Option<u64>,
    pub ended_at: Option<u64>,
    /// The agent it started, as an index among the chat's agents.
    pub spawned: Option<usize>,
}

/// A file an agent created or changed with its own tools.
#[derive(Clone, Debug, PartialEq)]
pub struct ActivityFile {
    pub path: PathBuf,
    /// The path as shown: relative to the folder the chat works in, when it is in there.
    pub label: SharedString,
    pub created: bool,
}

/// A page an agent published, such as a claude.ai artifact.
#[derive(Clone, Debug, PartialEq)]
pub struct Artifact {
    pub title: SharedString,
    pub url: SharedString,
}

/// One agent of a chat and what it did.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentActivity {
    /// The tool call that started it; `None` for the chat's own agent.
    pub id: Option<SharedString>,
    /// The agent it works for, as an index among the chat's agents.
    pub parent: Option<usize>,
    pub title: SharedString,
    /// What it was asked first.
    pub task: SharedString,
    pub icon: IconName,
    pub model: Option<SharedString>,
    pub state: AgentState,
    /// How many tokens a subagent's conversation holds, what it read from the cache included.
    /// `None` when its agent does not say.
    pub tokens: Option<u64>,
    pub started_at: Option<u64>,
    pub ended_at: Option<u64>,
    pub steps: Vec<ActivityStep>,
    pub files: Vec<ActivityFile>,
    pub artifacts: Vec<Artifact>,
}

/// All that was sent to a tool and all that is kept of what it gave back.
pub struct StepDetail {
    pub input: String,
    pub output: Option<String>,
}

enum Source {
    Reading,
    Live(Entity<AgentSession>),
    Saved(SavedTranscript),
    /// The chat was deleted, or its file cannot be read.
    Missing,
}

/// Follows what chat `chat` does. It is notified only when what it holds changed.
pub struct ActivityFeed {
    chat: String,
    store: Option<Entity<AgentStore>>,
    source: Source,
    agents: Rc<Vec<AgentActivity>>,
    refresh: Option<Task<()>>,
    _reading: Task<()>,
    _session: Option<Subscription>,
    _store: Option<Subscription>,
}

/// The feed of chat `chat`. `None` while agent chat is turned off: its chats are not loaded.
pub fn chat_activity(
    languages: Arc<LanguageRegistry>,
    chat: &str,
    cx: &mut App,
) -> Option<Entity<ActivityFeed>> {
    if !agent_chat_enabled(cx) {
        return None;
    }
    let store = AgentStore::global(languages, cx);
    let chat = chat.to_string();
    Some(cx.new(|cx| ActivityFeed::new(chat, store, cx)))
}

impl ActivityFeed {
    /// A feed that follows no chat and holds `agents`, to test what shows a feed.
    pub fn of_agents(agents: Vec<AgentActivity>) -> Self {
        Self {
            chat: String::new(),
            store: None,
            source: Source::Missing,
            agents: Rc::new(agents),
            refresh: None,
            _reading: Task::ready(()),
            _session: None,
            _store: None,
        }
    }

    /// Replaces the agents of a feed made by [`Self::of_agents`].
    pub fn set_agents(&mut self, agents: Vec<AgentActivity>, cx: &mut Context<Self>) {
        self.agents = Rc::new(agents);
        cx.notify();
    }

    pub(crate) fn new(chat: String, store: Entity<AgentStore>, cx: &mut Context<Self>) -> Self {
        let watching = cx.observe(&store, |feed, store, cx| {
            let live = open_session(&store, &feed.chat, cx);
            match (&feed.source, live) {
                (Source::Live(followed), Some(session)) if *followed == session => {}
                (_, Some(session)) => feed.follow(session, cx),
                // Its title may be known only now, or have changed.
                (_, None) => feed.schedule_refresh(cx),
            }
        });
        let live = open_session(&store, &chat, cx);
        let directory = store.read(cx).directory();
        let mut feed = Self {
            chat,
            store: Some(store),
            source: Source::Reading,
            agents: Rc::default(),
            refresh: None,
            _reading: Task::ready(()),
            _session: None,
            _store: Some(watching),
        };
        match live {
            Some(session) => feed.follow(session, cx),
            None => feed.read_saved(directory, cx),
        }
        feed
    }

    pub fn chat(&self) -> &str {
        &self.chat
    }

    /// The chat's agents: its own first, then each subagent after the one it works for.
    pub fn agents(&self) -> &Rc<Vec<AgentActivity>> {
        &self.agents
    }

    pub fn is_reading(&self) -> bool {
        matches!(self.source, Source::Reading)
    }

    fn follow(&mut self, session: Entity<AgentSession>, cx: &mut Context<Self>) {
        self._session = Some(cx.observe(&session, |feed, _, cx| feed.schedule_refresh(cx)));
        self._reading = Task::ready(());
        self.source = Source::Live(session);
        self.collect(cx);
        cx.notify();
    }

    fn read_saved(&mut self, directory: Arc<Path>, cx: &mut Context<Self>) {
        let chat = self.chat.clone();
        self._reading = cx.spawn(async move |this, cx| {
            let saved = cx
                .background_spawn(async move { read_transcript(&directory, &chat) })
                .await;
            this.update(cx, |feed, cx| {
                feed.source = match saved.log_err() {
                    Some(saved) => Source::Saved(saved),
                    None => Source::Missing,
                };
                feed.collect(cx);
                cx.notify();
            })
            .ok();
        });
    }

    fn schedule_refresh(&mut self, cx: &mut Context<Self>) {
        if self.refresh.is_some() {
            return;
        }
        self.refresh = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(REFRESH_INTERVAL).await;
            this.update(cx, |feed, cx| {
                feed.refresh = None;
                if feed.collect(cx) {
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    fn metadata(&self, cx: &App) -> Option<SessionMetadata> {
        if let Source::Live(session) = &self.source {
            return Some(session.read(cx).metadata().clone());
        }
        self.store
            .as_ref()?
            .read(cx)
            .sessions_metadata()
            .find(|metadata| metadata.id == self.chat)
            .cloned()
    }

    /// Reads the agents again. Returns whether anything about them changed.
    fn collect(&mut self, cx: &App) -> bool {
        let Some(metadata) = self.metadata(cx) else {
            let had_agents = !self.agents.is_empty();
            self.agents = Rc::default();
            return had_agents;
        };
        let agents = match &self.source {
            Source::Reading | Source::Missing => Vec::new(),
            Source::Live(session) => {
                let session = session.read(cx);
                let state = if !session.pending_questions().is_empty() {
                    AgentState::Waiting
                } else if session.is_working() {
                    AgentState::Working
                } else if let Some(running) = session.outside() {
                    match running.state {
                        RunningState::Waiting { .. } if !session.outside_ended() => {
                            AgentState::Waiting
                        }
                        _ => AgentState::Done,
                    }
                } else {
                    ended_state(metadata.outcome)
                };
                let subagents = session
                    .subagents()
                    .map(|(id, subagent)| Thread {
                        id,
                        pieces: pieces(subagent.entries()),
                        status: subagent.status(),
                        running: session.subagent_running(id),
                        ended_at: subagent.ended_at(),
                        tokens: subagent.tokens(),
                        model: subagent.model(),
                    })
                    .collect();
                agents_of(&metadata, state, pieces(session.entries()), subagents)
            }
            Source::Saved(saved) => {
                let (entries, subagents) = parts(saved);
                let subagents = subagents
                    .iter()
                    .map(|subagent| Thread {
                        id: &subagent.id,
                        pieces: saved_pieces(&subagent.entries),
                        status: subagent.status,
                        running: false,
                        ended_at: subagent.ended_at,
                        tokens: subagent.tokens,
                        model: subagent.model.as_deref(),
                    })
                    .collect();
                agents_of(
                    &metadata,
                    ended_state(metadata.outcome),
                    saved_pieces(entries),
                    subagents,
                )
            }
        };
        if *self.agents == agents {
            return false;
        }
        self.agents = Rc::new(agents);
        true
    }

    /// What step `step` was sent and gave back, read only when asked for: it can be long.
    pub fn step_detail(&self, step: &str, cx: &App) -> Option<StepDetail> {
        match &self.source {
            Source::Reading | Source::Missing => None,
            Source::Live(session) => {
                let tool = session.read(cx).tool_entry(step)?;
                Some(StepDetail {
                    input: view::tool_call_text(&tool.call),
                    output: tool.output.as_ref().map(|output| output.to_string()),
                })
            }
            Source::Saved(saved) => {
                let (entries, subagents) = parts(saved);
                entries
                    .iter()
                    .chain(subagents.iter().flat_map(|subagent| &subagent.entries))
                    .find_map(|entry| match entry {
                        SerializedEntry::Tool {
                            id, call, output, ..
                        } if id == step => Some(StepDetail {
                            input: view::tool_call_text(call),
                            output: output.clone(),
                        }),
                        _ => None,
                    })
            }
        }
    }
}

/// Chat `chat` if it is open, whether it is one of Crab or shows a session outside.
fn open_session(store: &Entity<AgentStore>, chat: &str, cx: &App) -> Option<Entity<AgentSession>> {
    let store = store.read(cx);
    store
        .live_session(chat)
        .or_else(|| store.outside_session(chat, cx))
}

fn parts(saved: &SavedTranscript) -> (&[SerializedEntry], &[crate::session::SavedSubagent]) {
    match saved {
        SavedTranscript::EntriesOnly(entries) => (entries, &[]),
        SavedTranscript::Current {
            entries, subagents, ..
        } => (entries, subagents),
    }
}

fn ended_state(outcome: Option<ChatOutcome>) -> AgentState {
    match outcome {
        Some(ChatOutcome::Completed) => AgentState::Done,
        Some(ChatOutcome::Errored) => AgentState::Failed,
        None => AgentState::Stopped,
    }
}

/// The parts of a transcript that say what an agent did, of a chat that is open or a saved one.
enum Piece<'a> {
    Prompt(&'a str),
    Tool(ToolPiece<'a>),
    Image(&'a Path),
}

struct ToolPiece<'a> {
    id: &'a str,
    call: &'a ToolCall,
    status: ToolStatus,
    output: Option<&'a str>,
    started_at: Option<u64>,
    ended_at: Option<u64>,
}

struct Thread<'a> {
    id: &'a str,
    pieces: Vec<Piece<'a>>,
    status: Option<DoneStatus>,
    running: bool,
    ended_at: Option<u64>,
    tokens: Option<u64>,
    model: Option<&'a str>,
}

fn pieces(entries: &[Entry]) -> Vec<Piece<'_>> {
    entries
        .iter()
        .filter_map(|entry| match entry {
            Entry::User { text, .. } => Some(Piece::Prompt(text)),
            Entry::Tool(tool) => Some(Piece::Tool(ToolPiece {
                id: &tool.id,
                call: &tool.call,
                status: tool.status,
                output: tool.output.as_deref(),
                started_at: tool.started_at,
                ended_at: tool.ended_at,
            })),
            Entry::Image { path } => Some(Piece::Image(path)),
            Entry::Assistant { .. } | Entry::Thinking(_) | Entry::Notice { .. } => None,
        })
        .collect()
}

fn saved_pieces(entries: &[SerializedEntry]) -> Vec<Piece<'_>> {
    entries
        .iter()
        .filter_map(|entry| match entry {
            SerializedEntry::User { text, .. } => Some(Piece::Prompt(text)),
            SerializedEntry::Tool {
                id,
                call,
                status,
                output,
                started_at,
                ended_at,
                ..
            } => Some(Piece::Tool(ToolPiece {
                id,
                call,
                // Whatever ran when Crab closed did not finish.
                status: match status {
                    ToolStatus::Running => ToolStatus::Canceled,
                    status => *status,
                },
                output: output.as_deref(),
                started_at: *started_at,
                ended_at: *ended_at,
            })),
            SerializedEntry::Image { path } => Some(Piece::Image(path)),
            SerializedEntry::Assistant { .. }
            | SerializedEntry::Thinking { .. }
            | SerializedEntry::Notice { .. } => None,
        })
        .collect()
}

fn agents_of(
    metadata: &SessionMetadata,
    state: AgentState,
    pieces: Vec<Piece>,
    subagents: Vec<Thread>,
) -> Vec<AgentActivity> {
    let mut threads: HashMap<&str, Thread> = subagents
        .into_iter()
        .map(|thread| (thread.id, thread))
        .collect();
    let mut agents = vec![AgentActivity {
        id: None,
        parent: None,
        title: display_title(&metadata.title),
        task: SharedString::default(),
        icon: agent_icon_name(metadata.kind),
        model: metadata
            .settings
            .model
            .as_deref()
            .map(|model| view::model_name(model).into()),
        state,
        tokens: None,
        started_at: None,
        ended_at: None,
        steps: Vec::new(),
        files: Vec::new(),
        artifacts: Vec::new(),
    }];
    add_steps(0, pieces, metadata, &mut threads, &mut agents);
    // One whose start was not recorded where it can be found works for the chat's own agent.
    let mut lost: Vec<Thread> = threads.drain().map(|(_, thread)| thread).collect();
    lost.sort_by(|left, right| left.id.cmp(right.id));
    for thread in lost {
        let index = agents.len();
        agents.push(subagent(None, Some(&thread), metadata.kind));
        add_steps(index, thread.pieces, metadata, &mut threads, &mut agents);
    }
    if let Some(root) = agents.first_mut() {
        root.started_at = root.steps.iter().find_map(|step| step.started_at);
        if !matches!(state, AgentState::Working | AgentState::Waiting) {
            root.ended_at = root.steps.iter().filter_map(|step| step.ended_at).max();
        }
    }
    agents
}

fn subagent(call: Option<&ToolPiece>, thread: Option<&Thread>, kind: AgentKind) -> AgentActivity {
    let state = match thread {
        Some(thread) if thread.running => AgentState::Working,
        Some(Thread {
            status: Some(status),
            ..
        }) => match status {
            DoneStatus::Completed => AgentState::Done,
            DoneStatus::Errored => AgentState::Failed,
            DoneStatus::Interrupted => AgentState::Stopped,
        },
        _ => match call.map(|call| call.status) {
            Some(ToolStatus::Running) => AgentState::Working,
            Some(ToolStatus::Completed) => AgentState::Done,
            Some(ToolStatus::Failed) => AgentState::Failed,
            Some(ToolStatus::Canceled) | None => AgentState::Stopped,
        },
    };
    let title = call
        .map(|call| view::tool_chip_content(call.call))
        .map(|(label, detail)| {
            if detail.is_empty() {
                label
            } else {
                SharedString::from(detail)
            }
        })
        .unwrap_or_else(|| i18n::t!("Agent"));
    AgentActivity {
        id: call
            .map(|call| call.id)
            .or(thread.map(|thread| thread.id))
            .map(|id| SharedString::from(id.to_string())),
        parent: None,
        title,
        task: SharedString::default(),
        icon: agent_icon_name(kind),
        // What it was started with can be a short name without a version, or nothing.
        model: thread
            .and_then(|thread| thread.model)
            .or(call.and_then(|call| call.call.subagent_model()))
            .map(|model| view::model_name(model).into()),
        state,
        tokens: thread.and_then(|thread| thread.tokens),
        started_at: call.and_then(|call| call.started_at),
        ended_at: if state == AgentState::Working {
            None
        } else {
            thread
                .and_then(|thread| thread.ended_at)
                .or(call.and_then(|call| call.ended_at))
        },
        steps: Vec::new(),
        files: Vec::new(),
        artifacts: Vec::new(),
    }
}

/// Fills in what agent `index` did, and adds the agents it started after it.
fn add_steps<'a>(
    index: usize,
    pieces: Vec<Piece<'a>>,
    metadata: &SessionMetadata,
    threads: &mut HashMap<&'a str, Thread<'a>>,
    agents: &mut Vec<AgentActivity>,
) {
    let cwd = metadata.cwd.as_path();
    let mut task = None;
    let mut steps = Vec::new();
    let mut files = Files {
        cwd,
        seen: Vec::new(),
        touched: Vec::new(),
    };
    let mut artifacts: Vec<Artifact> = Vec::new();
    for piece in pieces {
        let tool = match piece {
            Piece::Prompt(text) => {
                if task.is_none() {
                    task = Some(SharedString::from(text.trim().to_string()));
                }
                continue;
            }
            Piece::Image(path) => {
                files.touch(path, true);
                continue;
            }
            Piece::Tool(tool) => tool,
        };
        files.add(&tool);
        if let Some(artifact) = artifact(&tool) {
            match artifacts.iter_mut().find(|known| known.url == artifact.url) {
                Some(known) => *known = artifact,
                None => artifacts.push(artifact),
            }
        }
        let spawned = tool.call.is_subagent_spawn().then(|| {
            let thread = threads.remove(tool.id);
            let spawned = agents.len();
            let mut agent = subagent(Some(&tool), thread.as_ref(), metadata.kind);
            agent.parent = Some(index);
            agents.push(agent);
            if let Some(thread) = thread {
                add_steps(spawned, thread.pieces, metadata, threads, agents);
            }
            spawned
        });
        let (label, detail) = view::tool_chip_content(tool.call);
        steps.push(ActivityStep {
            id: tool.id.to_string().into(),
            kind: step_kind(tool.call),
            icon: tool_icon(tool.call),
            label,
            detail: detail
                .replace(&format!("{}/", cwd.display()), "")
                .into(),
            status: tool.status,
            started_at: tool.started_at,
            ended_at: tool.ended_at,
            spawned,
        });
    }
    if let Some(agent) = agents.get_mut(index) {
        agent.task = task.unwrap_or_default();
        agent.steps = steps;
        agent.files = files.touched;
        agent.artifacts = artifacts;
        if index > 0 && agent.parent.is_none() {
            agent.parent = Some(0);
        }
    }
}

fn step_kind(call: &ToolCall) -> StepKind {
    match call {
        call if call.is_subagent_spawn() => StepKind::Agent,
        ToolCall::Exec { .. } => StepKind::Command,
        ToolCall::ReadFile { .. } => StepKind::Read,
        ToolCall::WriteFile { .. } | ToolCall::EditFile { .. } | ToolCall::ApplyPatch { .. } => {
            StepKind::Edit
        }
        ToolCall::Search { .. } | ToolCall::Glob { .. } => StepKind::Search,
        ToolCall::WebFetch { .. } | ToolCall::WebSearch { .. } => StepKind::Web,
        ToolCall::Mcp { .. } => StepKind::Mcp,
        ToolCall::Todo { .. } | ToolCall::Unknown { .. } => StepKind::Other,
    }
}

struct Files<'a> {
    cwd: &'a Path,
    /// Files it read, which were there before it wrote them.
    seen: Vec<PathBuf>,
    touched: Vec<ActivityFile>,
}

impl Files<'_> {
    fn add(&mut self, tool: &ToolPiece) {
        if tool.status != ToolStatus::Completed {
            return;
        }
        match tool.call {
            ToolCall::ReadFile { path } => self.seen.push(self.cwd.join(path)),
            ToolCall::WriteFile { path, .. } => {
                let path = Path::new(path);
                // Claude says which it was; the others are told apart by what they read before.
                let created = match tool.output {
                    Some(output) if output.contains("created successfully") => true,
                    Some(output) if output.contains("updated successfully") => false,
                    _ => !self.seen.contains(&self.cwd.join(path)),
                };
                self.touch(path, created);
            }
            ToolCall::EditFile { path, .. } | ToolCall::ApplyPatch { path: Some(path) } => {
                self.touch(Path::new(path), false)
            }
            ToolCall::Unknown {
                input: Some(input), ..
            } => {
                if let Some(path) = input.get("notebook_path").and_then(|path| path.as_str()) {
                    self.touch(Path::new(path), false);
                }
            }
            _ => {}
        }
    }

    fn touch(&mut self, path: &Path, created: bool) {
        if path.as_os_str().is_empty() {
            return;
        }
        let path = self.cwd.join(path);
        if self.touched.iter().any(|file| file.path == path) {
            return;
        }
        let label = path
            .strip_prefix(self.cwd)
            .unwrap_or(&path)
            .display()
            .to_string();
        self.touched.push(ActivityFile {
            path,
            label: label.into(),
            created,
        });
    }
}

/// The page `tool` published, if it is a tool that publishes one: Claude's own `Artifact`, or
/// the connector for claude.ai artifacts. Others can print links to pages they only read.
fn artifact(tool: &ToolPiece) -> Option<Artifact> {
    if tool.status != ToolStatus::Completed {
        return None;
    }
    let input = match tool.call {
        ToolCall::Unknown { name, input } if name == "Artifact" => input,
        ToolCall::Mcp {
            server,
            tool,
            input,
        } if server.to_lowercase().contains("artifact")
            && ["publish", "create", "edit"]
                .iter()
                .any(|verb| tool.starts_with(verb)) =>
        {
            input
        }
        _ => return None,
    };
    let url = artifact_url(tool.output?)?;
    let title = input.as_ref().and_then(|input| {
        ["title", "artifact_title"]
            .iter()
            .find_map(|key| input.get(*key)?.as_str())
            .map(str::to_string)
            .or_else(|| {
                let file = Path::new(input.get("file_path")?.as_str()?);
                Some(file.file_name()?.to_string_lossy().into_owned())
            })
    });
    Some(Artifact {
        title: title.unwrap_or_else(|| url.clone()).into(),
        url: url.into(),
    })
}

fn artifact_url(text: &str) -> Option<String> {
    text.match_indices("https://").find_map(|(start, _)| {
        let rest = &text[start..];
        let end = rest
            .find(|character: char| {
                character.is_whitespace() || "\"'<>()[]{}\\`,".contains(character)
            })
            .unwrap_or(rest.len());
        let url = rest[..end].trim_end_matches(['.', ':', ';']);
        let host = url.strip_prefix("https://")?.split('/').next()?;
        let is_claude = host == "claude.ai"
            || host.ends_with(".claude.ai")
            || host.ends_with(".claudeusercontent.com");
        (is_claude && url.len() > "https://".len() + host.len() + 1).then(|| url.to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::tests::{feed_events, new_store};
    use agent_harness::AgentEvent;
    use gpui::TestAppContext;

    fn call(id: &str, call: ToolCall) -> AgentEvent {
        AgentEvent::ToolCall {
            id: id.into(),
            call,
        }
    }

    fn result(id: &str, output: &str) -> AgentEvent {
        AgentEvent::ToolResult {
            id: id.into(),
            is_error: false,
            output: Some(output.into()),
            diff: None,
        }
    }

    fn within(parent: &str, event: AgentEvent) -> AgentEvent {
        AgentEvent::Subagent {
            parent_tool_use_id: parent.into(),
            event: Box::new(event),
        }
    }

    fn spawn(id: &str, description: &str) -> AgentEvent {
        call(
            id,
            ToolCall::Unknown {
                name: format!("Agent: {description}"),
                input: Some(serde_json::json!({ "model": "haiku" })),
            },
        )
    }

    fn write(path: &str) -> ToolCall {
        ToolCall::WriteFile {
            path: path.into(),
            content: Some("text".into()),
        }
    }

    /// A chat that called an MCP tool, wrote files, and started an agent that started another.
    fn busy_chat(cwd: &Path) -> Vec<AgentEvent> {
        vec![
            call(
                "mcp",
                ToolCall::Mcp {
                    server: "linear".into(),
                    tool: "search".into(),
                    input: Some(serde_json::json!({ "q": "bug" })),
                },
            ),
            result("mcp", "2 issues"),
            call("new", write(&cwd.join("new.md").to_string_lossy())),
            result("new", "File created successfully at: new.md"),
            spawn("outer", "scan"),
            within(
                "outer",
                AgentEvent::UserMessage {
                    text: "Scan it".into(),
                },
            ),
            within("outer", spawn("inner", "count")),
            within("inner", call("count", write("count.txt"))),
            within("inner", result("count", "The file has been updated successfully.")),
            within(
                "inner",
                AgentEvent::ContextUsage {
                    tokens: Some(20_886),
                    window: None,
                },
            ),
            within(
                "inner",
                AgentEvent::ModelReported {
                    model: "claude-haiku-5-5".into(),
                },
            ),
            within(
                "inner",
                AgentEvent::Done {
                    status: DoneStatus::Completed,
                    result: None,
                    error: None,
                    session_id: None,
                },
            ),
        ]
    }

    fn outline(agents: &[AgentActivity]) -> Vec<String> {
        agents
            .iter()
            .map(|agent| {
                let steps: Vec<_> = agent
                    .steps
                    .iter()
                    .map(|step| format!("{:?} {}", step.kind, step.detail))
                    .collect();
                let files: Vec<_> = agent
                    .files
                    .iter()
                    .map(|file| format!("{}{}", if file.created { '+' } else { '~' }, file.label))
                    .collect();
                format!(
                    "{:?} {:?} [{}] [{}]",
                    agent.parent,
                    agent.state,
                    steps.join(", "),
                    files.join(", ")
                )
            })
            .collect()
    }

    #[gpui::test]
    async fn a_chat_is_read_the_same_while_open_and_once_saved(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let store = new_store(directory.path(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        let chat = session.read_with(cx, |session, _| session.metadata().id.clone());
        let feed = cx.new(|cx| ActivityFeed::new(chat.clone(), store.clone(), cx));
        let notified = Rc::new(std::cell::Cell::new(0));
        cx.update(|cx| {
            let notified = notified.clone();
            cx.observe(&feed, move |_, _| notified.set(notified.get() + 1))
                .detach();
        });
        feed_events(&session, busy_chat(directory.path()), cx);
        cx.executor().advance_clock(REFRESH_INTERVAL * 2);
        cx.run_until_parked();

        let steps = "[Mcp linear · search, Edit new.md, Agent scan] [+new.md]";
        assert_eq!(
            outline(&feed.read_with(cx, |feed, _| feed.agents().clone())),
            [
                format!("None Working {steps}"),
                "Some(0) Working [Agent count] []".into(),
                "Some(1) Done [Edit count.txt] [~count.txt]".into(),
            ]
        );
        assert_eq!(notified.get(), 1, "read once for all of these events");
        feed.read_with(cx, |feed, cx| {
            let agents = feed.agents();
            assert_eq!(agents[1].title, "scan");
            assert_eq!(agents[1].task, "Scan it");
            assert_eq!(agents[1].model.as_deref(), Some("haiku"));
            assert_eq!(agents[2].model.as_deref(), Some("Haiku 5.5"));
            assert_eq!((agents[1].tokens, agents[2].tokens), (None, Some(20_886)));
            assert_eq!(agents[0].steps[2].spawned, Some(1));
            assert!(agents[0].steps[0].ended_at >= agents[0].steps[0].started_at);
            assert!(agents[0].steps[0].started_at.is_some() && agents[2].ended_at.is_some());
            let detail = feed.step_detail("mcp", cx).unwrap();
            assert!(detail.input.contains("\"q\": \"bug\""));
            assert_eq!(detail.output.as_deref(), Some("2 issues"));
        });

        // Words alone change nothing it shows.
        feed_events(
            &session,
            vec![AgentEvent::TextDelta { text: "hm".into() }],
            cx,
        );
        cx.executor().advance_clock(REFRESH_INTERVAL * 2);
        cx.run_until_parked();
        assert_eq!(notified.get(), 1);

        session.update(cx, |session, cx| session.touch(cx));
        cx.executor().advance_clock(Duration::from_secs(2));
        cx.run_until_parked();
        let reopened = new_store(directory.path(), cx);
        cx.run_until_parked();
        let saved = cx.new(|cx| ActivityFeed::new(chat.clone(), reopened.clone(), cx));
        cx.run_until_parked();
        assert_eq!(
            outline(&saved.read_with(cx, |feed, _| feed.agents().clone())),
            [
                format!("None Stopped {steps}"),
                "Some(0) Stopped [Agent count] []".into(),
                "Some(1) Done [Edit count.txt] [~count.txt]".into(),
            ]
        );
        saved.read_with(cx, |feed, cx| {
            assert_eq!(feed.agents()[2].tokens, Some(20_886));
            assert_eq!(feed.agents()[2].model.as_deref(), Some("Haiku 5.5"));
            assert_eq!(
                feed.step_detail("count", cx).unwrap().output.as_deref(),
                Some("The file has been updated successfully.")
            );
        });
        assert!(
            reopened.read_with(cx, |store, _| store.live_session(&chat).is_none()),
            "reading it did not open the chat"
        );
    }

    #[test]
    fn a_published_page_is_found_in_what_the_tool_said() {
        let publish = ToolCall::Mcp {
            server: "claude-artifacts".into(),
            tool: "publish_version".into(),
            input: Some(serde_json::json!({ "title": "Report" })),
        };
        let own = ToolCall::Unknown {
            name: "Artifact".into(),
            input: Some(serde_json::json!({ "file_path": "/tmp/report.html" })),
        };
        let read = ToolCall::Mcp {
            server: "claude-artifacts".into(),
            tool: "list_artifacts".into(),
            input: None,
        };
        let found = |call: &ToolCall, output: &str| {
            artifact(&ToolPiece {
                id: "a",
                call,
                status: ToolStatus::Completed,
                output: Some(output),
                started_at: None,
                ended_at: None,
            })
            .map(|artifact| (artifact.title.to_string(), artifact.url.to_string()))
        };
        let url = "https://claude.ai/code/artifact/abc-1".to_string();
        assert_eq!(
            found(&publish, &format!(r#"{{"slug":"abc-1","url":"{url}"}}"#)),
            Some(("Report".into(), url.clone()))
        );
        assert_eq!(
            found(&own, &format!("Published to {url}. Read https://docs.rs too")),
            Some(("report.html".into(), url.clone()))
        );
        assert_eq!(found(&read, &url), None);
        assert_eq!(found(&own, "https://evil.example/claude.ai/x"), None);
        assert_eq!(found(&own, "See https://claude.ai/ for more"), None);
    }
}
