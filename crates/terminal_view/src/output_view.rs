use std::{collections::VecDeque, ops::Range, path::PathBuf, rc::Rc, sync::Arc, time::Duration};

use crate::terminal_panel::TerminalPanel;
use collections::HashSet;
use db::kvp::KeyValueStore;
use editor::{
    Editor, EditorEvent, HighlightKey, MinimapVisibility, MultiBuffer, MultiBufferOffset,
    actions::{Cancel, MoveToEnd},
};
use gpui::{
    Anchor, App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    PathPromptOptions, Pixels, Size, Subscription, Task, WeakEntity, Window, actions, canvas,
};
use i18n::t;
use language::{Buffer, Point};
use lsp::MessageType;
use project::{
    Fs, Project,
    lsp_store::log_store::{GlobalLogStore, LanguageServerLogKey, Message as _},
};
use regex::{Regex, RegexBuilder};
use settings::CurrentLineHighlight;
use ui::{Checkbox, ContextMenu, PopoverMenu, Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::{
    ModalView, OpenMode, OpenOptions, Toast, Workspace, notifications::NotificationId,
};

const DEFAULT_LOG_LEVEL_KEY: &str = "output_default_log_level";
const DEFAULT_SERVER_LOG_LEVEL_KEY: &str = "output_server_log_level";
const GIT_CHANNEL: &str = "Git";
const MAX_CHANNEL_LINES: usize = 5000;
const REFRESH_INTERVAL: Duration = Duration::from_millis(500);
// Matches VS Code, which moves the filter below the header of views narrower than this.
const FILTER_IN_HEADER_MIN_WIDTH: Pixels = px(600.);
const FILTER_IN_BODY_MIN_HEIGHT: Pixels = px(100.);
const LOG_LEVELS: [log::Level; 5] = [
    log::Level::Trace,
    log::Level::Debug,
    log::Level::Info,
    log::Level::Warn,
    log::Level::Error,
];
// The language server protocol has no trace level.
const SERVER_LOG_LEVELS: [log::Level; 4] = [
    log::Level::Debug,
    log::Level::Info,
    log::Level::Warn,
    log::Level::Error,
];

actions!(
    output,
    [
        /// Clears the active output channel.
        ClearOutput,
        /// Toggles scrolling to the newest output.
        ToggleOutputAutoScroll,
        /// Opens the active output channel in an editor.
        OpenOutputInEditor,
        /// Opens the active output channel in a new window.
        OpenOutputInNewWindow,
        /// Saves the active output channel to a file.
        SaveOutputAs,
        /// Saves several output channels to a folder.
        ExportLogs,
        /// Imports log files as output channels.
        ImportLog,
        /// Merges several channels into one.
        AddCompoundLog,
        /// Removes imported and compound channels.
        RemoveOutput,
        /// Picks the output channel to show.
        ShowOutputChannels,
        /// Picks a log to show in the Output tab.
        ShowLogs,
        /// Picks a log to open in an editor.
        OpenLogChannel,
    ]
);

#[derive(Clone, Copy)]
pub(crate) enum OutputCommand {
    Clear,
    ToggleAutoScroll,
    OpenInEditor,
    OpenInNewWindow,
    SaveAs,
    Export,
    Import,
    AddCompound,
    Remove,
    ShowChannels,
    ShowLogs,
    OpenLog,
}

pub(crate) struct ChannelChanged;

#[derive(Clone, PartialEq)]
enum Channel {
    App,
    Git,
    Named(SharedString),
    Server(LanguageServerLogKey),
    Imported(PathBuf),
    Compound(Vec<Channel>),
}

impl Channel {
    fn group(&self) -> u8 {
        match self {
            Channel::Server(_) => 0,
            Channel::App | Channel::Git | Channel::Named(_) => 1,
            Channel::Imported(_) | Channel::Compound(_) => 2,
        }
    }
}

struct Line {
    level: Option<log::Level>,
    text: String,
}

/// VS Code's Output filter syntax: comma-separated terms, `!` to exclude, matched as
/// case-insensitive literal text.
struct TextFilter {
    include: Vec<Regex>,
    exclude: Vec<Regex>,
}

impl TextFilter {
    fn parse(query: &str) -> Self {
        let mut terms = vec![String::new()];
        let mut quoted = false;
        for character in query.chars() {
            if character == ',' && !quoted {
                terms.push(String::new());
                continue;
            }
            quoted ^= character == '"';
            if let Some(term) = terms.last_mut() {
                term.push(character);
            }
        }

        let literal = |term: &str| {
            RegexBuilder::new(&regex::escape(term))
                .case_insensitive(true)
                .build()
                .log_err()
        };
        let mut include = Vec::new();
        let mut exclude = Vec::new();
        for term in terms.iter().map(|term| term.trim()) {
            if let Some(excluded) = term.strip_prefix('!') {
                let excluded = excluded.trim();
                if !excluded.is_empty() {
                    exclude.extend(literal(excluded));
                }
            } else if !term.is_empty() {
                include.extend(literal(term));
            }
        }
        Self { include, exclude }
    }

    fn matches(&self, text: &str) -> bool {
        !self.exclude.iter().any(|term| term.is_match(text))
            && (self.include.is_empty() || self.include.iter().any(|term| term.is_match(text)))
    }

    fn highlights(&self, text: &str) -> Vec<Range<usize>> {
        let mut ranges = self
            .include
            .iter()
            .flat_map(|term| term.find_iter(text).map(|found| found.range()))
            .collect::<Vec<_>>();
        ranges.sort_by_key(|range| range.start);
        ranges
    }
}

pub fn apply_default_log_level(cx: &App) {
    if let Some(level) = KeyValueStore::global(cx)
        .read_kvp(DEFAULT_LOG_LEVEL_KEY)
        .log_err()
        .flatten()
        .and_then(|level| level.parse().ok())
    {
        zlog::filter::set_global_level(level);
    }
}

fn write_setting(key: String, value: String, cx: &App) {
    let store = KeyValueStore::global(cx);
    cx.background_spawn(async move { store.write_kvp(key, value).await })
        .detach_and_log_err(cx);
}

fn parse_level(text: &str) -> Option<log::Level> {
    text.split_whitespace().nth(1)?.parse().ok()
}

fn level_label(level: log::Level) -> SharedString {
    match level {
        log::Level::Trace => t!("Trace"),
        log::Level::Debug => t!("Debug"),
        log::Level::Info => t!("Info"),
        log::Level::Warn => t!("Warning"),
        log::Level::Error => t!("Error"),
    }
}

fn level_from_message_type(message_type: MessageType) -> log::Level {
    match message_type {
        MessageType::ERROR => log::Level::Error,
        MessageType::WARNING => log::Level::Warn,
        MessageType::INFO => log::Level::Info,
        _ => log::Level::Debug,
    }
}

fn message_type_from_level(level: log::Level) -> MessageType {
    match level {
        log::Level::Error => MessageType::ERROR,
        log::Level::Warn => MessageType::WARNING,
        log::Level::Info => MessageType::INFO,
        log::Level::Debug | log::Level::Trace => MessageType::LOG,
    }
}

fn server_name(key: &LanguageServerLogKey, cx: &App) -> Option<SharedString> {
    cx.try_global::<GlobalLogStore>()?
        .0
        .read(cx)
        .language_servers
        .get(key)?
        .name
        .as_ref()
        .map(|name| name.0.clone())
}

pub(crate) struct OutputView {
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    fs: Arc<dyn Fs>,
    editor: Entity<Editor>,
    buffer: Entity<Buffer>,
    filter: Entity<Editor>,
    size: Option<Size<Pixels>>,
    shown_text: String,
    highlighted_query: String,
    /// Something was added while the tab was not in view, where refreshing it would be wasted.
    is_stale: bool,
    active: Channel,
    // A restored channel that does not exist yet, such as a language server still starting.
    pending_channel: Option<String>,
    app_lines: VecDeque<(u64, log::Level, String)>,
    next_app_sequence: u64,
    next_git_sequence: u64,
    cleared_git_sequence: u64,
    named: Vec<(SharedString, String)>,
    imported: Vec<(PathBuf, String)>,
    compounds: Vec<Vec<Channel>>,
    // How far "Clear" hides channels whose content is owned elsewhere. These are positions rather
    // than numbers of lines, as old lines are dropped and levels filtered out in the meantime.
    cleared: Vec<(Channel, Vec<u64>)>,
    servers_with_default_level: HashSet<LanguageServerLogKey>,
    hidden_levels: HashSet<log::Level>,
    auto_scroll: bool,
    _refresh: Task<()>,
    _subscriptions: [Subscription; 2],
}

impl EventEmitter<ChannelChanged> for OutputView {}

impl OutputView {
    pub fn new(
        workspace: WeakEntity<Workspace>,
        project: Entity<Project>,
        fs: Arc<dyn Fs>,
        restored_channel: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let buffer = cx.new(|cx| Buffer::local("", cx));
        let editor = cx.new(|cx| {
            let mut editor = Editor::for_buffer(buffer.clone(), None, window, cx);
            editor.set_read_only(true);
            editor.set_soft_wrap();
            editor.set_show_gutter(false, cx);
            editor.set_current_line_highlight(Some(CurrentLineHighlight::None));
            editor.set_minimap_visibility(MinimapVisibility::Disabled, window, cx);
            editor
        });
        // As in VS Code, the newest output is followed while the cursor is on the last line.
        let cursor_subscription = cx.subscribe(&editor, |this, editor, event, cx| {
            if !matches!(event, EditorEvent::SelectionsChanged { local: true }) {
                return;
            }
            let is_on_last_line = editor.update(cx, |editor, cx| {
                let cursor = editor
                    .selections
                    .newest::<Point>(&editor.display_snapshot(cx))
                    .head();
                cursor.row == editor.buffer().read(cx).snapshot(cx).max_point().row
            });
            if this.auto_scroll != is_on_last_line {
                this.auto_scroll = is_on_last_line;
                cx.notify();
            }
        });
        let filter = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text(
                &t!("Filter (e.g. text, !excludeText, text1,text2)"),
                window,
                cx,
            );
            editor
        });
        let filter_subscription = cx.subscribe_in(&filter, window, |this, _, event, window, cx| {
            if matches!(event, EditorEvent::BufferEdited) {
                this.refresh(window, cx);
            }
        });
        let refresh = cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(REFRESH_INTERVAL).await;
                let updated = this.update_in(cx, |this, window, cx| this.poll(window, cx));
                if updated.is_err() {
                    break;
                }
            }
        });
        let mut this = Self {
            workspace,
            project,
            fs,
            editor,
            buffer,
            filter,
            size: None,
            shown_text: String::new(),
            highlighted_query: String::new(),
            is_stale: false,
            active: Channel::App,
            pending_channel: restored_channel,
            app_lines: VecDeque::new(),
            next_app_sequence: 0,
            next_git_sequence: 0,
            cleared_git_sequence: 0,
            named: Vec::new(),
            imported: Vec::new(),
            compounds: Vec::new(),
            cleared: Vec::new(),
            servers_with_default_level: HashSet::default(),
            hidden_levels: HashSet::default(),
            auto_scroll: true,
            _refresh: refresh,
            _subscriptions: [cursor_subscription, filter_subscription],
        };
        this.collect_app_lines();
        this.restore_pending_channel(cx);
        this.refresh(window, cx);
        this
    }

    /// Identifies the active channel across restarts. Imported and compound channels
    /// only live as long as the app, so they have no identifier.
    pub fn channel_id(&self, cx: &App) -> Option<String> {
        if self.pending_channel.is_some() {
            return self.pending_channel.clone();
        }
        match &self.active {
            Channel::App => Some("app".to_string()),
            Channel::Git => Some("git".to_string()),
            Channel::Named(name) => Some(format!("named:{name}")),
            Channel::Server(key) => server_name(key, cx).map(|name| format!("server:{name}")),
            Channel::Imported(_) | Channel::Compound(_) => None,
        }
    }

    fn restore_pending_channel(&mut self, cx: &App) -> bool {
        let Some(id) = self.pending_channel.as_deref() else {
            return false;
        };
        let channel = if id == "app" {
            Some(Channel::App)
        } else if id == "git" {
            Some(Channel::Git)
        } else if let Some(name) = id.strip_prefix("named:") {
            let name = SharedString::from(name.to_string());
            if !self.named.iter().any(|(candidate, _)| *candidate == name) {
                self.named.push((name.clone(), String::new()));
            }
            Some(Channel::Named(name))
        } else if let Some(name) = id.strip_prefix("server:") {
            self.server_channels(cx).into_iter().find(|channel| {
                matches!(channel, Channel::Server(key)
                    if server_name(key, cx).is_some_and(|candidate| candidate.as_ref() == name))
            })
        } else {
            None
        };
        let Some(channel) = channel else {
            return false;
        };
        self.active = channel;
        self.pending_channel = None;
        true
    }

    fn poll(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let restored = self.restore_pending_channel(cx);
        let has_new_app_lines = self.collect_app_lines();
        let next_git_sequence = git::command_log::next_sequence();
        let has_new_git_lines = next_git_sequence != self.next_git_sequence;
        self.next_git_sequence = next_git_sequence;
        let is_live = match &self.active {
            Channel::App => has_new_app_lines,
            Channel::Git => has_new_git_lines,
            Channel::Server(_) | Channel::Compound(_) => true,
            Channel::Named(_) | Channel::Imported(_) => false,
        };
        self.is_stale |= restored || is_live;
        if self.is_stale && self.is_in_view(cx) {
            self.refresh(window, cx);
        }
    }

    fn is_in_view(&self, cx: &App) -> bool {
        self.workspace
            .upgrade()
            .and_then(|workspace| workspace.read(cx).panel::<TerminalPanel>(cx))
            .is_some_and(|panel| panel.read(cx).is_showing_output())
    }

    pub fn append(
        &mut self,
        channel: SharedString,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if channel == GIT_CHANNEL {
            git::command_log::record(log::Level::Info, text.trim_end());
            self.activate(Channel::Git, window, cx);
            return;
        }
        let index = match self.named.iter().position(|(name, _)| *name == channel) {
            Some(index) => index,
            None => {
                self.named.push((channel.clone(), String::new()));
                self.named.len() - 1
            }
        };
        if let Some((_, content)) = self.named.get_mut(index) {
            content.push_str(text.trim_end());
            content.push_str("\n\n");
        }
        self.activate(Channel::Named(channel), window, cx);
    }

    fn collect_app_lines(&mut self) -> bool {
        let lines = zlog::sink::recent_lines_since(self.next_app_sequence);
        let Some(last) = lines.last() else {
            return false;
        };
        self.next_app_sequence = last.sequence + 1;
        self.app_lines
            .extend(lines.into_iter().map(|line| (line.sequence, line.level, line.text)));
        // Trimmed in batches, because dropping the oldest line forces the whole buffer to be
        // replaced, which loses the scroll position.
        if self.app_lines.len() > MAX_CHANNEL_LINES + MAX_CHANNEL_LINES / 5 {
            let excess = self.app_lines.len() - MAX_CHANNEL_LINES;
            self.app_lines.drain(..excess);
        }
        true
    }

    fn server_channels(&self, cx: &App) -> Vec<Channel> {
        let Some(store) = cx.try_global::<GlobalLogStore>() else {
            return Vec::new();
        };
        let project_id = self.project.entity_id();
        let mut keys = store
            .0
            .read(cx)
            .language_servers
            .keys()
            .filter(|key| {
                key.kind
                    .project()
                    .is_none_or(|project| project.entity_id() == project_id)
            })
            .cloned()
            .collect::<Vec<_>>();
        keys.sort_by_key(|key| key.server_id);
        keys.into_iter().map(Channel::Server).collect()
    }

    fn server_level(&self, key: &LanguageServerLogKey, cx: &App) -> Option<log::Level> {
        let store = cx.try_global::<GlobalLogStore>()?;
        let state = store.0.read(cx).language_servers.get(key)?;
        Some(level_from_message_type(state.log_level))
    }

    fn set_server_level(
        &mut self,
        key: &LanguageServerLogKey,
        level: log::Level,
        cx: &mut Context<Self>,
    ) {
        let Some(store) = cx
            .try_global::<GlobalLogStore>()
            .map(|store| store.0.clone())
        else {
            return;
        };
        store.update(cx, |store, cx| {
            if let Some(state) = store.get_language_server_state(key) {
                state.log_level = message_type_from_level(level);
                cx.notify();
            }
        });
    }

    fn apply_server_default_level(&mut self, key: &LanguageServerLogKey, cx: &mut Context<Self>) {
        let Some(name) = server_name(key, cx) else {
            return;
        };
        if !self.servers_with_default_level.insert(key.clone()) {
            return;
        }
        if let Some(level) = KeyValueStore::global(cx)
            .read_kvp(&format!("{DEFAULT_SERVER_LOG_LEVEL_KEY}:{name}"))
            .log_err()
            .flatten()
            .and_then(|level| level.parse().ok())
        {
            self.set_server_level(key, level, cx);
        }
    }

    fn log_channels(&self, cx: &App) -> Vec<Channel> {
        let mut channels = vec![Channel::App, Channel::Git];
        channels.extend(self.server_channels(cx));
        channels.extend(
            self.imported
                .iter()
                .map(|(path, _)| Channel::Imported(path.clone())),
        );
        channels
    }

    fn all_channels(&self, cx: &App) -> Vec<Channel> {
        let mut channels = self.log_channels(cx);
        channels.extend(
            self.named
                .iter()
                .map(|(name, _)| Channel::Named(name.clone())),
        );
        channels.extend(self.compounds.iter().cloned().map(Channel::Compound));
        // VS Code lists extension channels, then built-in ones, then the user's.
        channels.sort_by_key(Channel::group);
        channels
    }

    fn label(&self, channel: &Channel, cx: &App) -> SharedString {
        match channel {
            Channel::App => "Crab".into(),
            Channel::Git => GIT_CHANNEL.into(),
            Channel::Named(name) => name.clone(),
            Channel::Server(key) => server_name(key, cx)
                .unwrap_or_else(|| t!("Language server {id}", id = key.server_id.0.to_string())),
            Channel::Imported(path) => path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string())
                .into(),
            Channel::Compound(members) => members
                .iter()
                .map(|member| self.label(member, cx).to_string())
                .collect::<Vec<_>>()
                .join(" + ")
                .into(),
        }
    }

    /// Where what comes next in `channel` starts, for each channel it is made of.
    fn end_positions(&self, channel: &Channel, cx: &App) -> Vec<u64> {
        match channel {
            Channel::App => vec![self.next_app_sequence],
            Channel::Git => vec![git::command_log::next_sequence()],
            Channel::Server(key) => vec![
                cx.try_global::<GlobalLogStore>()
                    .and_then(|store| store.0.read(cx).server_log_count(key))
                    .unwrap_or(0),
            ],
            // Nothing is added to these.
            Channel::Named(_) | Channel::Imported(_) => vec![u64::MAX],
            Channel::Compound(members) => members
                .iter()
                .flat_map(|member| self.end_positions(member, cx))
                .collect(),
        }
    }

    fn lines(&self, channel: &Channel, cx: &App) -> Vec<Line> {
        self.lines_from(channel, 0, cx)
    }

    /// The lines of `channel` at `start` and after that "Clear" did not hide.
    fn lines_from(&self, channel: &Channel, start: u64, cx: &App) -> Vec<Line> {
        let cleared = self
            .cleared
            .iter()
            .find(|(cleared, _)| cleared == channel)
            .map_or(&[][..], |(_, positions)| positions);
        let start = match channel {
            Channel::Compound(_) => start,
            _ => start.max(cleared.first().copied().unwrap_or(0)),
        };
        match channel {
            Channel::App => self
                .app_lines
                .iter()
                .filter(|(sequence, _, _)| *sequence >= start)
                .map(|(_, level, text)| Line {
                    level: Some(*level),
                    text: text.clone(),
                })
                .collect(),
            Channel::Git => git::command_log::lines_since(start.max(self.cleared_git_sequence))
                .into_iter()
                .map(|line| {
                    let time = chrono::DateTime::<chrono::Local>::from(line.time)
                        .format("%Y-%m-%dT%H:%M:%S%:z");
                    Line {
                        level: Some(line.level),
                        text: format!("{time} {:<5} {}", line.level, line.text),
                    }
                })
                .collect(),
            Channel::Named(name) => self
                .named
                .iter()
                .find(|(candidate, _)| candidate == name)
                .map(|(_, content)| {
                    content
                        .lines()
                        .map(|text| Line {
                            level: Some(log::Level::Info),
                            text: text.to_string(),
                        })
                        .collect()
                })
                .unwrap_or_default(),
            Channel::Server(key) => cx
                .try_global::<GlobalLogStore>()
                .and_then(|store| {
                    let store = store.0.read(cx);
                    let minimum = store.language_servers.get(key)?.log_level;
                    let messages = store.server_logs(key)?;
                    let dropped = store
                        .server_log_count(key)?
                        .saturating_sub(messages.len() as u64);
                    let hidden = usize::try_from(start.saturating_sub(dropped))
                        .unwrap_or(usize::MAX);
                    Some(
                        messages
                            .iter()
                            .skip(hidden)
                            .filter(|message| message.should_include(minimum))
                            .map(|message| Line {
                                level: Some(level_from_message_type(message.message_type())),
                                text: message.as_ref().to_string(),
                            })
                            .collect(),
                    )
                })
                .unwrap_or_default(),
            Channel::Imported(_) if start > 0 => Vec::new(),
            Channel::Imported(path) => {
                let mut level = None;
                self.imported
                    .iter()
                    .find(|(candidate, _)| candidate == path)
                    .map(|(_, content)| {
                        let mut entries: Vec<Line> = Vec::new();
                        for text in content.lines() {
                            let parsed = parse_level(text);
                            // Continuation lines are filtered together with their entry.
                            if parsed.is_none()
                                && level.is_some()
                                && let Some(entry) = entries.last_mut()
                            {
                                entry.text.push('\n');
                                entry.text.push_str(text);
                                continue;
                            }
                            level = parsed.or(level);
                            entries.push(Line {
                                level,
                                text: text.to_string(),
                            });
                        }
                        entries
                    })
                    .unwrap_or_default()
            }
            Channel::Compound(members) => {
                let mut merged = members
                    .iter()
                    .enumerate()
                    .flat_map(|(index, member)| {
                        let prefix = self.label(member, cx);
                        let mut timestamp = String::new();
                        let start = cleared.get(index).copied().unwrap_or(0);
                        self.lines_from(member, start, cx).into_iter().map(move |line| {
                            if line.text.starts_with(|first: char| first.is_ascii_digit()) {
                                timestamp = line
                                    .text
                                    .split_whitespace()
                                    .next()
                                    .unwrap_or_default()
                                    .to_string();
                            }
                            let text = format!("[{prefix}] {}", line.text);
                            (timestamp.clone(), Line { text, ..line })
                        })
                    })
                    .collect::<Vec<_>>();
                merged.sort_by(|(left, _), (right, _)| left.cmp(right));
                merged.into_iter().map(|(_, line)| line).collect::<Vec<_>>()
            }
        }
    }

    fn channel_text(&self, channel: &Channel, cx: &App) -> String {
        let mut text = String::new();
        for line in self.lines(channel, cx) {
            text.push_str(&line.text);
            text.push('\n');
        }
        text
    }

    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Channel::Server(key) = self.active.clone() {
            self.apply_server_default_level(&key, cx);
        }
        self.is_stale = false;
        let query = self.filter.read(cx).text(cx);
        let filter = TextFilter::parse(&query);
        let is_new_query = query != self.highlighted_query;
        self.highlighted_query = query;
        let mut text = String::new();
        // Named channels have no levels, nor the menu to show hidden ones again.
        let has_levels = !matches!(self.active, Channel::Named(_));
        for line in self.lines(&self.active, cx) {
            let level_hidden = has_levels
                && line
                    .level
                    .is_some_and(|level| self.hidden_levels.contains(&level));
            if level_hidden || !filter.matches(&line.text) {
                continue;
            }
            text.push_str(&line.text);
            text.push('\n');
        }
        if text == self.shown_text {
            if is_new_query {
                self.highlight_matches(&filter, cx);
            }
            return;
        }
        self.buffer.update(cx, |buffer, cx| {
            // Appending keeps the scroll position when auto scrolling is off.
            if let Some(suffix) = text.strip_prefix(self.shown_text.as_str()) {
                let end = buffer.len();
                buffer.edit([(end..end, suffix)], None, cx);
            } else {
                buffer.set_text(text.as_str(), cx);
            }
        });
        self.shown_text = text;
        self.highlight_matches(&filter, cx);
        if self.auto_scroll {
            self.editor
                .update(cx, |editor, cx| editor.move_to_end(&MoveToEnd, window, cx));
        }
        cx.notify();
    }

    fn highlight_matches(&mut self, filter: &TextFilter, cx: &mut Context<Self>) {
        let matches = filter.highlights(&self.shown_text);
        self.editor.update(cx, |editor, cx| {
            let snapshot = editor.buffer().read(cx).snapshot(cx);
            let anchors = matches
                .into_iter()
                .map(|range| {
                    snapshot.anchor_after(MultiBufferOffset(range.start))
                        ..snapshot.anchor_before(MultiBufferOffset(range.end))
                })
                .collect::<Vec<_>>();
            editor.highlight_background(
                HighlightKey::PickerPreview,
                &anchors,
                |_, theme| theme.colors().search_match_background,
                cx,
            );
        });
    }

    fn activate(&mut self, channel: Channel, window: &mut Window, cx: &mut Context<Self>) {
        self.active = channel;
        self.pending_channel = None;
        self.refresh(window, cx);
        cx.emit(ChannelChanged);
        cx.notify();
    }

    fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.active.clone() {
            Channel::App => self.app_lines.clear(),
            Channel::Git => self.cleared_git_sequence = git::command_log::next_sequence(),
            Channel::Named(name) => {
                if let Some((_, content)) = self
                    .named
                    .iter_mut()
                    .find(|(candidate, _)| *candidate == name)
                {
                    content.clear();
                }
            }
            channel => {
                self.cleared.retain(|(cleared, _)| *cleared != channel);
                let positions = self.end_positions(&channel, cx);
                self.cleared.push((channel, positions));
            }
        }
        self.refresh(window, cx);
    }

    fn set_auto_scroll(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.auto_scroll = !self.auto_scroll;
        if self.auto_scroll {
            self.editor
                .update(cx, |editor, cx| editor.move_to_end(&MoveToEnd, window, cx));
        }
        cx.notify();
    }

    pub fn run(&mut self, command: OutputCommand, window: &mut Window, cx: &mut Context<Self>) {
        match command {
            OutputCommand::Clear => self.clear(window, cx),
            OutputCommand::ToggleAutoScroll => self.set_auto_scroll(window, cx),
            OutputCommand::OpenInEditor => self.open_in_editor(self.active.clone(), window, cx),
            OutputCommand::OpenInNewWindow => self.open_in_new_window(window, cx),
            OutputCommand::SaveAs => self.save_as(window, cx),
            OutputCommand::Import => self.import(window, cx),
            OutputCommand::Export => self.pick_channels(
                t!("Export Logs..."),
                self.all_channels(cx),
                true,
                Self::export,
                window,
                cx,
            ),
            OutputCommand::AddCompound => self.pick_channels(
                t!("Add Compound Log..."),
                self.log_channels(cx),
                true,
                |this, members, window, cx| {
                    if members.len() > 1 {
                        this.compounds.push(members.clone());
                        this.activate(Channel::Compound(members), window, cx);
                    }
                },
                window,
                cx,
            ),
            OutputCommand::Remove => {
                let removable = self
                    .all_channels(cx)
                    .into_iter()
                    .filter(|channel| {
                        matches!(channel, Channel::Imported(_) | Channel::Compound(_))
                    })
                    .collect();
                self.pick_channels(
                    t!("Remove Output..."),
                    removable,
                    true,
                    Self::remove,
                    window,
                    cx,
                )
            }
            OutputCommand::ShowChannels | OutputCommand::ShowLogs | OutputCommand::OpenLog => {
                let (title, channels) = match command {
                    OutputCommand::ShowChannels => {
                        (t!("Show Output Channels..."), self.all_channels(cx))
                    }
                    OutputCommand::ShowLogs => (t!("Show Logs..."), self.log_channels(cx)),
                    _ => (t!("Open Log..."), self.log_channels(cx)),
                };
                let open_in_editor = matches!(command, OutputCommand::OpenLog);
                self.pick_channels(
                    title,
                    channels,
                    false,
                    move |this, channels, window, cx| {
                        let Some(channel) = channels.into_iter().next() else {
                            return;
                        };
                        if open_in_editor {
                            this.open_in_editor(channel, window, cx);
                        } else {
                            this.activate(channel, window, cx);
                        }
                    },
                    window,
                    cx,
                )
            }
        }
    }

    fn pick_channels(
        &mut self,
        title: SharedString,
        channels: Vec<Channel>,
        multiple: bool,
        on_confirm: impl Fn(&mut Self, Vec<Channel>, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let items = channels
            .iter()
            .map(|channel| self.label(channel, cx))
            .collect::<Vec<_>>();
        let this = cx.weak_entity();
        let on_confirm: ConfirmSelection = Rc::new(move |selected, window, cx| {
            let chosen = selected
                .into_iter()
                .filter_map(|index| channels.get(index).cloned())
                .collect::<Vec<_>>();
            this.update(cx, |this, cx| on_confirm(this, chosen, window, cx))
                .log_err();
        });
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    workspace.toggle_modal(window, cx, |_, cx| ChannelPicker {
                        title,
                        selected: vec![false; items.len()],
                        items,
                        multiple,
                        on_confirm,
                        focus_handle: cx.focus_handle(),
                    });
                })
                .log_err();
        });
    }

    fn open_in_editor(&mut self, channel: Channel, window: &mut Window, cx: &mut Context<Self>) {
        let title = self.label(&channel, cx).to_string();
        let text = self.channel_text(&channel, cx);
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    let buffer = cx.new(|cx| Buffer::local(text, cx));
                    let buffer = cx.new(|cx| MultiBuffer::singleton(buffer, cx).with_title(title));
                    let editor = cx.new(|cx| {
                        let mut editor = Editor::for_multibuffer(buffer, None, window, cx);
                        editor.set_read_only(true);
                        editor
                    });
                    workspace.add_item_to_center(Box::new(editor), window, cx);
                })
                .log_err();
        });
    }

    fn file_name(&self, channel: &Channel, cx: &App) -> String {
        let name = self
            .label(channel, cx)
            .replace(|character: char| !character.is_alphanumeric(), "-");
        format!("{name}.log")
    }

    fn report_failure(
        &self,
        task: Task<anyhow::Result<()>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |_, cx| {
            if let Err(error) = task.await {
                workspace
                    .update(cx, |workspace, cx| {
                        workspace.show_toast(
                            Toast::new(
                                NotificationId::unique::<ChannelPicker>(),
                                format!("{error:#}"),
                            ),
                            cx,
                        );
                    })
                    .log_err();
            }
        })
        .detach();
    }

    fn save_as(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.channel_text(&self.active, cx);
        let name = self.file_name(&self.active, cx);
        let path = cx.prompt_for_new_path(paths::home_dir(), Some(&name));
        let fs = self.fs.clone();
        let task = cx.background_spawn(async move {
            if let Some(path) = path.await?? {
                fs.atomic_write(path, text).await?;
            }
            anyhow::Ok(())
        });
        self.report_failure(task, window, cx);
    }

    fn export(&mut self, channels: Vec<Channel>, window: &mut Window, cx: &mut Context<Self>) {
        if channels.is_empty() {
            return;
        }
        let files = channels
            .iter()
            .map(|channel| (self.file_name(channel, cx), self.channel_text(channel, cx)))
            .collect::<Vec<_>>();
        let directories = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        });
        let fs = self.fs.clone();
        let task = cx.background_spawn(async move {
            let Some(directory) = directories
                .await??
                .and_then(|paths| paths.into_iter().next())
            else {
                return anyhow::Ok(());
            };
            for (name, text) in files {
                fs.atomic_write(directory.join(name), text).await?;
            }
            Ok(())
        });
        self.report_failure(task, window, cx);
    }

    fn import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: None,
        });
        let fs = self.fs.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            for path in paths.await??.unwrap_or_default() {
                let content = fs.load(&path).await?;
                this.update_in(cx, |this, window, cx| {
                    this.imported.retain(|(imported, _)| *imported != path);
                    this.imported.push((path.clone(), content));
                    let channel = Channel::Imported(path);
                    this.cleared.retain(|(cleared, _)| match cleared {
                        Channel::Compound(members) => !members.contains(&channel),
                        cleared => *cleared != channel,
                    });
                    this.activate(channel, window, cx);
                })?;
            }
            anyhow::Ok(())
        });
        self.report_failure(task, window, cx);
    }

    fn remove(&mut self, channels: Vec<Channel>, window: &mut Window, cx: &mut Context<Self>) {
        self.imported
            .retain(|(path, _)| !channels.contains(&Channel::Imported(path.clone())));
        self.compounds
            .retain(|members| !channels.contains(&Channel::Compound(members.clone())));
        self.cleared
            .retain(|(cleared, _)| !channels.contains(cleared));
        if channels.contains(&self.active) {
            self.activate(Channel::App, window, cx);
        }
    }

    fn open_in_new_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.channel_text(&self.active, cx);
        let path = std::env::temp_dir().join(self.file_name(&self.active, cx));
        let fs = self.fs.clone();
        let workspace = self.workspace.clone();
        // Spawned so the workspace is read after any update that dispatched this has finished.
        let task = cx.spawn(async move |_, cx| {
            fs.atomic_write(path.clone(), text).await?;
            let app_state =
                workspace.read_with(cx, |workspace, _| workspace.app_state().clone())?;
            cx.update(|cx| {
                workspace::open_paths(
                    &[path],
                    app_state,
                    OpenOptions {
                        open_mode: OpenMode::NewWindow,
                        ..Default::default()
                    },
                    cx,
                )
            })
            .await?;
            anyhow::Ok(())
        });
        self.report_failure(task, window, cx);
    }

    fn filter_is_in_body(&self) -> bool {
        self.size.is_some_and(|size| {
            size.width < FILTER_IN_HEADER_MIN_WIDTH && size.height > FILTER_IN_BODY_MIN_HEIGHT
        })
    }

    fn render_level_filter(&self, cx: &mut Context<Self>) -> PopoverMenu<ContextMenu> {
        let this = cx.weak_entity();
        PopoverMenu::new("output-level-filter")
            .trigger(
                IconButton::new("output-level-filter-button", IconName::Filter)
                    .icon_size(IconSize::Small)
                    .toggle_state(!self.hidden_levels.is_empty())
                    .tooltip(Tooltip::text(t!("More Filters..."))),
            )
            .anchor(Anchor::TopRight)
            .menu(move |window, cx| {
                let hidden = this.upgrade()?.read(cx).hidden_levels.clone();
                let this = this.clone();
                Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                    for level in LOG_LEVELS {
                        let this = this.clone();
                        menu = menu.toggleable_entry(
                            level_label(level),
                            !hidden.contains(&level),
                            IconPosition::Start,
                            None,
                            move |window, cx| {
                                this.update(cx, |this, cx| {
                                    if !this.hidden_levels.remove(&level) {
                                        this.hidden_levels.insert(level);
                                    }
                                    this.refresh(window, cx);
                                })
                                .log_err();
                            },
                        );
                    }
                    menu
                }))
            })
    }

    fn clear_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter
            .update(cx, |filter, cx| filter.set_text("", window, cx));
        self.refresh(window, cx);
    }

    fn render_filter(&self, cx: &mut Context<Self>) -> Div {
        let level_filter =
            (!matches!(self.active, Channel::Named(_))).then(|| self.render_level_filter(cx));
        h_flex()
            .pl_1()
            .gap_1()
            .border_1()
            .rounded_sm()
            .border_color(cx.theme().colors().border)
            // Escape is the one or the other, depending on the keymap.
            .on_action(cx.listener(|this, _: &menu::Cancel, window, cx| {
                this.clear_filter(window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &Cancel, window, cx| this.clear_filter(window, cx)),
            )
            .child(div().flex_1().min_w_0().child(self.filter.clone()))
            .children(level_filter)
    }

    pub fn render_toolbar(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.weak_entity();
        let channel_label = self.label(&self.active, cx);

        let channel_menu = PopoverMenu::new("output-channel")
            .trigger(
                Button::new("output-channel-button", channel_label)
                    .style(ButtonStyle::Outlined)
                    .label_size(LabelSize::Small)
                    .end_icon(Icon::new(IconName::ChevronDown).size(IconSize::XSmall)),
            )
            .anchor(Anchor::TopRight)
            .menu({
                let this = this.clone();
                move |window, cx| {
                    let view = this.upgrade()?;
                    let active = view.read(cx).active.clone();
                    let entries = {
                        let view = view.read(cx);
                        view.all_channels(cx)
                            .into_iter()
                            .map(|channel| (view.label(&channel, cx), channel))
                            .collect::<Vec<_>>()
                    };
                    let this = this.clone();
                    Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                        let mut previous_group = None;
                        for (label, channel) in entries {
                            let group = channel.group();
                            if previous_group.is_some_and(|previous| previous != group) {
                                menu = menu.separator();
                            }
                            previous_group = Some(group);
                            let this = this.clone();
                            menu = menu.toggleable_entry(
                                label,
                                channel == active,
                                IconPosition::Start,
                                None,
                                move |window, cx| {
                                    this.update(cx, |this, cx| {
                                        this.activate(channel.clone(), window, cx)
                                    })
                                    .log_err();
                                },
                            );
                        }
                        menu
                    }))
                }
            });

        let server = match &self.active {
            Channel::Server(key) => Some(key.clone()),
            _ => None,
        };
        let has_log_level = matches!(self.active, Channel::App | Channel::Server(_));
        let log_level = PopoverMenu::new("output-log-level")
            .trigger(
                IconButton::new("output-log-level-button", IconName::Settings)
                    .icon_size(IconSize::Small)
                    .tooltip(Tooltip::text(t!("Set Log Level..."))),
            )
            .anchor(Anchor::TopRight)
            .menu({
                let this = this.clone();
                move |window, cx| {
                    let view = this.upgrade()?;
                    let current = match &server {
                        Some(key) => view
                            .read(cx)
                            .server_level(key, cx)
                            .map(|level| level.to_level_filter()),
                        None => Some(zlog::filter::global_level()),
                    };
                    let levels = match &server {
                        Some(_) => SERVER_LOG_LEVELS
                            .iter()
                            .map(|level| level.to_level_filter())
                            .collect::<Vec<_>>(),
                        None => LOG_LEVELS
                            .iter()
                            .map(|level| level.to_level_filter())
                            .chain([log::LevelFilter::Off])
                            .collect(),
                    };
                    let this = this.clone();
                    let server = server.clone();
                    Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                        for level in levels {
                            let label = level
                                .to_level()
                                .map(level_label)
                                .unwrap_or_else(|| t!("Off"));
                            let this = this.clone();
                            let server = server.clone();
                            menu = menu.toggleable_entry(
                                label,
                                Some(level) == current,
                                IconPosition::Start,
                                None,
                                move |window, cx| {
                                    let Some(key) = &server else {
                                        zlog::filter::set_global_level(level);
                                        return;
                                    };
                                    let Some(level) = level.to_level() else {
                                        return;
                                    };
                                    this.update(cx, |this, cx| {
                                        this.set_server_level(key, level, cx);
                                        this.refresh(window, cx);
                                    })
                                    .log_err();
                                },
                            );
                        }
                        menu.separator()
                            .entry(t!("Set As Default"), None, move |_, cx| {
                                let Some(key) = &server else {
                                    write_setting(
                                        DEFAULT_LOG_LEVEL_KEY.to_string(),
                                        zlog::filter::global_level().to_string(),
                                        cx,
                                    );
                                    return;
                                };
                                let Some(view) = this.upgrade() else {
                                    return;
                                };
                                let level = view.read(cx).server_level(key, cx);
                                if let Some((name, level)) = server_name(key, cx).zip(level) {
                                    write_setting(
                                        format!("{DEFAULT_SERVER_LOG_LEVEL_KEY}:{name}"),
                                        level.to_string(),
                                        cx,
                                    );
                                }
                            })
                    }))
                }
            });

        let more = PopoverMenu::new("output-more")
            .trigger(
                IconButton::new("output-more-button", IconName::Ellipsis)
                    .icon_size(IconSize::Small)
                    .tooltip(Tooltip::text(t!("More Actions..."))),
            )
            .anchor(Anchor::TopRight)
            .menu(move |window, cx| {
                let this = this.clone();
                Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                    let groups = [
                        [
                            (t!("Open Output in Editor"), OutputCommand::OpenInEditor),
                            (
                                t!("Open Output in New Window"),
                                OutputCommand::OpenInNewWindow,
                            ),
                        ],
                        [
                            (t!("Save Output As..."), OutputCommand::SaveAs),
                            (t!("Export Logs..."), OutputCommand::Export),
                        ],
                        [
                            (t!("Add Compound Log..."), OutputCommand::AddCompound),
                            (t!("Import Log..."), OutputCommand::Import),
                        ],
                    ];
                    for (index, group) in groups.into_iter().enumerate() {
                        if index > 0 {
                            menu = menu.separator();
                        }
                        for (label, command) in group {
                            let this = this.clone();
                            menu = menu.entry(label, None, move |window, cx| {
                                this.update(cx, |this, cx| this.run(command, window, cx))
                                    .log_err();
                            });
                        }
                    }
                    menu
                }))
            });

        let (lock_icon, lock_tooltip) = if self.auto_scroll {
            (IconName::Lock, t!("Turn Auto Scrolling Off"))
        } else {
            (IconName::LockOpen, t!("Turn Auto Scrolling On"))
        };
        let header_filter =
            (!self.filter_is_in_body()).then(|| self.render_filter(cx).w(ui::scaled_px(300.)));
        h_flex()
            .gap_1()
            .items_center()
            .children(header_filter)
            .child(channel_menu)
            .child(
                IconButton::new("output-clear", IconName::ClearAll)
                    .icon_size(IconSize::Small)
                    .tooltip(Tooltip::text(t!("Clear Output")))
                    .on_click(cx.listener(|this, _, window, cx| this.clear(window, cx))),
            )
            .child(
                IconButton::new("output-auto-scroll", lock_icon)
                    .icon_size(IconSize::Small)
                    .toggle_state(!self.auto_scroll)
                    .tooltip(Tooltip::text(lock_tooltip))
                    .on_click(cx.listener(|this, _, window, cx| this.set_auto_scroll(window, cx))),
            )
            .when(has_log_level, |toolbar| toolbar.child(log_level))
            .child(more)
            .into_any_element()
    }
}

impl Focusable for OutputView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl Render for OutputView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.weak_entity();
        let known_size = self.size;
        let measure = canvas(
            move |bounds, _, cx| {
                let size = bounds.size;
                if known_size != Some(size) {
                    cx.defer(move |cx| {
                        this.update(cx, |this, cx| {
                            this.size = Some(size);
                            cx.notify();
                        })
                        .log_err();
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full();
        let body_filter = self
            .filter_is_in_body()
            .then(|| self.render_filter(cx).m_1().flex_none());

        v_flex()
            .size_full()
            .relative()
            .child(measure)
            .children(body_filter)
            .child(div().flex_1().min_h_0().child(self.editor.clone()))
    }
}

type ConfirmSelection = Rc<dyn Fn(Vec<usize>, &mut Window, &mut App)>;

struct ChannelPicker {
    title: SharedString,
    items: Vec<SharedString>,
    selected: Vec<bool>,
    multiple: bool,
    on_confirm: ConfirmSelection,
    focus_handle: FocusHandle,
}

impl ChannelPicker {
    fn confirm(&mut self, selected: Vec<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let on_confirm = self.on_confirm.clone();
        window.defer(cx, move |window, cx| on_confirm(selected, window, cx));
        cx.emit(DismissEvent);
    }
}

impl EventEmitter<DismissEvent> for ChannelPicker {}

impl Focusable for ChannelPicker {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ModalView for ChannelPicker {}

impl Render for ChannelPicker {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let multiple = self.multiple;
        let rows = self
            .items
            .iter()
            .zip(&self.selected)
            .enumerate()
            .map(|(index, (label, selected))| {
                if multiple {
                    Checkbox::new(("output-pick", index), (*selected).into())
                        .label(label.clone())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(selected) = this.selected.get_mut(index) {
                                *selected = !*selected;
                            }
                            cx.notify();
                        }))
                        .into_any_element()
                } else {
                    Button::new(("output-pick", index), label.clone())
                        .full_width()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.confirm(vec![index], window, cx)
                        }))
                        .into_any_element()
                }
            })
            .collect::<Vec<_>>();

        v_flex()
            .key_context("OutputChannelPicker")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            .elevation_3(cx)
            .w(ui::scaled_px(420.))
            .p_2()
            .gap_2()
            .child(Label::new(self.title.clone()))
            .child(
                v_flex()
                    .id("output-pick-list")
                    .max_h(ui::scaled_px(320.))
                    .overflow_y_scroll()
                    .gap_1()
                    .children(rows),
            )
            .when(multiple, |modal| {
                modal.child(h_flex().justify_end().child(
                    Button::new("output-pick-confirm", t!("OK")).on_click(cx.listener(
                        |this, _, window, cx| {
                            let selected = this
                                .selected
                                .iter()
                                .enumerate()
                                .filter_map(|(index, selected)| selected.then_some(index))
                                .collect();
                            this.confirm(selected, window, cx)
                        },
                    )),
                ))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use editor::actions::MoveToBeginning;
    use gpui::{TestAppContext, VisualTestContext};
    use project::FakeFs;
    use workspace::MultiWorkspace;

    #[gpui::test]
    async fn a_channel_is_filtered_cleared_and_followed(cx: &mut TestAppContext) {
        crate::terminal_panel::tests::init_test(cx);
        let files = FakeFs::new(cx.executor());
        let project = Project::test(files.clone(), [], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().downgrade());
        let view = multi_workspace.update_in(cx, |_, window, cx| {
            cx.new(|cx| OutputView::new(workspace, project, files, None, window, cx))
        });
        let shown = |cx: &mut VisualTestContext| {
            view.read_with(cx, |view, cx| view.editor.read(cx).text(cx))
        };
        let append = |text: &str, cx: &mut VisualTestContext| {
            view.update_in(cx, |view, window, cx| {
                view.append("Build".into(), text, window, cx)
            });
            cx.run_until_parked();
        };
        append("compiling\nerror: no", cx);
        assert_eq!(shown(cx), "compiling\nerror: no\n\n");
        assert!(view.read_with(cx, |view, _| view.auto_scroll));

        view.update_in(cx, |view, window, cx| {
            view.editor.update(cx, |editor, cx| {
                editor.move_to_beginning(&MoveToBeginning, window, cx)
            })
        });
        cx.run_until_parked();
        assert!(!view.read_with(cx, |view, _| view.auto_scroll));

        view.update_in(cx, |view, window, cx| {
            view.filter
                .update(cx, |filter, cx| filter.set_text("ERROR", window, cx))
        });
        cx.run_until_parked();
        assert_eq!(shown(cx), "error: no\n");
        view.update_in(cx, |view, window, cx| view.clear_filter(window, cx));
        assert_eq!(shown(cx), "compiling\nerror: no\n\n");

        view.update_in(cx, |view, window, cx| view.clear(window, cx));
        assert_eq!(shown(cx), "");
        append("again", cx);
        assert_eq!(shown(cx), "again\n\n");

        view.update_in(cx, |view, window, cx| {
            view.hidden_levels.insert(log::Level::Info);
            view.refresh(window, cx);
        });
        assert_eq!(shown(cx), "again\n\n", "it has no levels to hide");
    }

    #[gpui::test]
    async fn clearing_a_server_log_only_hides_what_was_there(cx: &mut TestAppContext) {
        use project::lsp_store::log_store::{self, LanguageServerKind};

        crate::terminal_panel::tests::init_test(cx);
        let store = cx.update(|cx| log_store::init(false, cx));
        let files = FakeFs::new(cx.executor());
        let project = Project::test(files.clone(), [], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().downgrade());
        let kind = LanguageServerKind::Local { project: project.downgrade() };
        let view = multi_workspace.update_in(cx, |_, window, cx| {
            cx.new(|cx| OutputView::new(workspace, project, files, None, window, cx))
        });
        let id = lsp::LanguageServerId(0);
        let key = LanguageServerLogKey::new(kind.clone(), id);
        store.update(cx, |store, cx| {
            store.add_language_server(kind, id, None, None, None, cx);
        });
        let log = |range: Range<usize>, level: MessageType, cx: &mut VisualTestContext| {
            store.update(cx, |store, cx| {
                for index in range {
                    store.add_language_server_log(&key, level, &format!("line {index}"), cx);
                }
            });
        };
        let server = Channel::Server(key.clone());
        let compound = Channel::Compound(vec![Channel::Imported("none".into()), server.clone()]);
        for (round, channel) in [server, compound].into_iter().enumerate() {
            // More than is kept, with some that a stricter level leaves out.
            let start = round * 10_000;
            log(start..start + 3000, MessageType::LOG, cx);
            let shown = view.update_in(cx, |view, window, cx| {
                view.activate(channel.clone(), window, cx);
                view.clear(window, cx);
                view.lines(&channel, cx).len()
            });
            assert_eq!(shown, 0);
            view.update(cx, |view, cx| view.set_server_level(&key, log::Level::Warn, cx));
            log(start + 3000..start + 3002, MessageType::WARNING, cx);
            let shown = view.read_with(cx, |view, cx| view.lines(&channel, cx).len());
            assert_eq!(shown, 2);
            view.update(cx, |view, cx| view.set_server_level(&key, log::Level::Debug, cx));
        }
    }

    #[test]
    fn test_text_filter_terms() {
        let filter = TextFilter::parse("Error, warn, !ignored");
        assert!(filter.matches("an ERROR happened"));
        assert!(filter.matches("a warning"));
        assert!(!filter.matches("an ignored error"));
        assert!(!filter.matches("all good"));

        assert!(TextFilter::parse("").matches("anything"));
        assert!(TextFilter::parse("!").matches("anything"));
        assert!(!TextFilter::parse("\"a,b\"").matches("a"));
        assert_eq!(TextFilter::parse("ab").highlights("AB cab"), [0..2, 4..6]);
    }
}
