use crate::{
    AgentKind,
    chat_style::{accent, hairline, popover_card, selected_row, text_faint, ui},
    agent_chat_settings::AgentChatSettings,
    session::{AgentSession, AgentStore, ContextSnapshot},
};
use agent_harness::{
    ContextBreakdown, ContextItem, ContextPart, ContextPartKind, usage::UsageWindow,
};
use anyhow::{Result, anyhow};
use gpui::{
    AnyElement, App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    FontWeight, Hsla, IntoElement, ParentElement, PathBuilder, Render, ScrollHandle, SharedString,
    Styled, Subscription, Task, Window, canvas, div, point, px, relative, rgb,
};
use i18n::{t, tc};
use settings::{ContextTokens, Settings as _, SettingsStore};
use theme::ActiveTheme as _;
use ui::{LoadingBar, WithScrollbar as _, prelude::*};
use util::{ResultExt as _, paths::PathExt as _};

const USAGE_WARNING: f32 = 0.75;
const USAGE_DANGER: f32 = 0.9;
const BAR_PARTS: usize = 5;
const BAR_PART_GAP: f32 = 2.0;
/// How far the top of a part lies to the right of its bottom.
const BAR_SLANT: f32 = 3.0;
const CHIP_BAR_WIDTH: f32 = 60.0;
const USAGE_BAR_HEIGHT: f32 = 5.0;
const USAGE_LABEL_WIDTH: f32 = 52.0;
const USAGE_BAR_WIDTH: f32 = 100.0;
const USAGE_PERCENT_WIDTH: f32 = 34.0;
const USAGE_CARD_WIDTH: f32 = 362.0;
const CARD_INSET: f32 = 4.0;
const MENU_ITEM_RADIUS: f32 = 7.0;

/// How much of each part of a bar is filled, from 0 to 1.
fn filled_parts(fraction: f32) -> [f32; BAR_PARTS] {
    std::array::from_fn(|part| {
        (fraction.clamp(0.0, 1.0) * BAR_PARTS as f32 - part as f32).clamp(0.0, 1.0)
    })
}

/// A bar in parts with a slanted gap between them, `/`, and round ends.
fn usage_bar(fraction: f32, width: f32, height: f32, color: Hsla, cx: &App) -> impl IntoElement {
    let track = text_faint(cx).opacity(0.25);
    let part_width =
        (width - BAR_SLANT - BAR_PART_GAP * (BAR_PARTS - 1) as f32) / BAR_PARTS as f32;
    let radius = height / 2.0;
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let mut paint = |part: usize, filled: f32, color| {
                if filled <= 0.0 {
                    return;
                }
                let at = |x: f32, y| point(bounds.left() + px(x), y);
                let radii = point(px(radius), px(radius));
                let left = part as f32 * (part_width + BAR_PART_GAP);
                let right = left + part_width * filled;
                let is_first = part == 0;
                let is_last = part + 1 == BAR_PARTS;
                let round_right = is_last && filled >= 1.0;
                let (top_left, bottom_left) = if is_first {
                    (radius, radius)
                } else {
                    (left + BAR_SLANT, left)
                };
                let (top_right, bottom_right) = if round_right {
                    (width - radius, width - radius)
                } else {
                    // A part filled a little keeps clear of the round ends.
                    let limit = if is_last { width - radius } else { width };
                    (
                        (right + BAR_SLANT).max(top_left).min(limit),
                        right.max(bottom_left).min(limit),
                    )
                };
                let mut path = PathBuilder::fill();
                path.move_to(at(top_left, bounds.top()));
                path.line_to(at(top_right, bounds.top()));
                if round_right {
                    let end = at(bottom_right, bounds.bottom());
                    path.arc_to(radii, px(0.), false, true, end);
                } else {
                    path.line_to(at(bottom_right, bounds.bottom()));
                }
                path.line_to(at(bottom_left, bounds.bottom()));
                if is_first {
                    let start = at(top_left, bounds.top());
                    path.arc_to(radii, px(0.), false, true, start);
                }
                path.close();
                if let Some(path) = path.build().log_err() {
                    window.paint_path(path, color);
                }
            };
            for (part, filled) in filled_parts(fraction).into_iter().enumerate() {
                paint(part, 1.0, track);
                paint(part, filled, color);
            }
        },
    )
    .flex_none()
    .w(px(width))
    .h(px(height))
}

fn chip_content(fraction: Option<f32>, bar: Hsla, text: Hsla, cx: &App) -> gpui::Div {
    let label: SharedString = fraction
        .map(|fraction| format!("{:.0}%", fraction * 100.0))
        .unwrap_or_else(|| "–".into())
        .into();
    div()
        .flex()
        .items_center()
        .gap(px(5.0))
        .h(px(24.0))
        .px(px(6.0))
        .text_size(px(11.0))
        .text_color(text)
        .child(usage_bar(
            fraction.unwrap_or(0.0),
            CHIP_BAR_WIDTH,
            USAGE_BAR_HEIGHT,
            bar,
            cx,
        ))
        .child(label)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UsageLevel {
    Normal,
    Warn,
    Critical,
}

fn usage_level(fraction: f32) -> UsageLevel {
    if fraction >= USAGE_DANGER {
        UsageLevel::Critical
    } else if fraction >= USAGE_WARNING {
        UsageLevel::Warn
    } else {
        UsageLevel::Normal
    }
}

fn usage_color(level: UsageLevel, cx: &App) -> Hsla {
    match level {
        UsageLevel::Normal => accent(cx),
        UsageLevel::Warn => cx.theme().status().warning,
        UsageLevel::Critical => cx.theme().status().error,
    }
}

fn usage_text_color(level: UsageLevel, cx: &App) -> Hsla {
    match level {
        UsageLevel::Normal => cx.theme().colors().text_muted,
        _ => usage_color(level, cx),
    }
}

pub(crate) fn usage_chip(fraction: Option<f32>, cx: &App) -> gpui::Div {
    let level = fraction.map(usage_level);
    let bar = usage_color(level.unwrap_or(UsageLevel::Normal), cx);
    let text = match level {
        Some(level) => usage_text_color(level, cx),
        None => text_faint(cx),
    };
    chip_content(fraction, bar, text, cx)
}

fn with_separators(count: u64) -> String {
    let digits = count.to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

pub(crate) fn context_details(context: Option<ContextSnapshot>) -> String {
    match context.unwrap_or_default() {
        ContextSnapshot {
            tokens: Some(tokens),
            window: Some(window),
        } if window > 0 => format!(
            "{}\n{}",
            t!(
                "{used} / {total} tokens",
                used = with_separators(tokens),
                total = with_separators(window)
            ),
            t!(
                "{count} tokens remaining",
                count = with_separators(window.saturating_sub(tokens))
            )
        ),
        ContextSnapshot {
            tokens: Some(tokens),
            ..
        } => format!(
            "{}\n{}",
            t!("{count} tokens used", count = with_separators(tokens)),
            t!("Context limit not reported")
        ),
        ContextSnapshot {
            window: Some(window),
            ..
        } if window > 0 => format!(
            "{}\n{}",
            t!("{count} token capacity", count = with_separators(window)),
            t!("Waiting for context usage")
        ),
        _ => t!("Context usage not reported by this agent yet").to_string(),
    }
}

fn tracked_upper(label: &str) -> String {
    let mut tracked = String::with_capacity(label.len() * 2);
    for (index, character) in label.to_uppercase().chars().enumerate() {
        if index > 0 {
            tracked.push('\u{200A}');
        }
        tracked.push(character);
    }
    tracked
}

pub(crate) fn menu_heading(label: &str, cx: &App) -> impl IntoElement {
    div()
        .px(px(8.))
        .pt(px(6.))
        .pb(px(4.))
        .text_size(ui(10.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(cx.theme().colors().text_muted)
        .child(tracked_upper(label))
}

fn menu_separator(cx: &App) -> impl IntoElement {
    div()
        .h(px(1.))
        .mx(px(-CARD_INSET))
        .my(px(2.))
        .bg(hairline(0.07, cx))
}

fn usage_meter(window: &UsageWindow, cx: &App) -> gpui::Div {
    let fraction = window.used_fraction.clamp(0.0, 1.0);
    let level = usage_level(fraction);
    h_flex()
        .h(px(16.))
        .gap(px(8.))
        .text_size(ui(11.5))
        .child(
            div()
                .w(px(USAGE_LABEL_WIDTH))
                .flex_none()
                .truncate()
                .text_color(cx.theme().colors().text_muted)
                .child(window.label.clone()),
        )
        .child(usage_bar(
            fraction,
            USAGE_BAR_WIDTH,
            USAGE_BAR_HEIGHT,
            usage_color(level, cx),
            cx,
        ))
        .child(
            div()
                .w(px(USAGE_PERCENT_WIDTH))
                .flex_none()
                .text_right()
                .text_color(usage_text_color(level, cx))
                .child(format!("{}%", (fraction * 100.0).round() as u32)),
        )
}

fn meta_line(fragments: Vec<AnyElement>, cx: &App) -> gpui::Div {
    let muted = cx.theme().colors().text_muted;
    let mut line = h_flex()
        .mt(px(1.))
        .min_w_0()
        .max_w_full()
        .flex_wrap()
        .gap_x(px(8.))
        .gap_y(px(2.))
        .text_size(ui(12.))
        .line_height(ui(16.))
        .text_color(muted);
    for (index, fragment) in fragments.into_iter().enumerate() {
        if index > 0 {
            line = line.child(div().text_color(muted.opacity(0.3)).child("·"));
        }
        line = line.child(div().min_w_0().max_w_full().child(fragment));
    }
    line
}

fn resets_in(resets_at: chrono::DateTime<chrono::Utc>) -> Option<String> {
    let minutes = (resets_at - chrono::Utc::now()).num_minutes();
    if minutes <= 0 {
        return None;
    }
    Some(
        match (minutes / (60 * 24), minutes / 60 % 24, minutes % 60) {
            (0, 0, minutes) => t!("Resets in {minutes}m", minutes = minutes).to_string(),
            (0, hours, minutes) => t!(
                "Resets in {hours}h {minutes}m",
                hours = hours,
                minutes = minutes
            )
            .to_string(),
            (days, hours, _) => {
                t!("Resets in {days}d {hours}h", days = days, hours = hours).to_string()
            }
        },
    )
}

/// Sizes offered for compacting by itself, in tokens.
const COMPACT_LIMITS: [u64; 7] = [
    100_000, 200_000, 300_000, 400_000, 500_000, 750_000, 1_000_000,
];
const RECOMMENDED_COMPACT_LIMIT: u64 = 400_000;
const CONTEXT_BAR_HEIGHT: f32 = 5.0;
const CONTEXT_CARD_MAX_HEIGHT: f32 = 560.0;
/// The least room the card leaves in the window, above and below.
const CONTEXT_CARD_MARGIN: f32 = 120.0;

/// A number of tokens, short: "830", "114.3K", "1M".
fn short_tokens(tokens: u64) -> String {
    let short = |amount: f64, unit: &str| {
        let text = format!("{amount:.1}");
        format!("{}{unit}", text.strip_suffix(".0").unwrap_or(&text))
    };
    if tokens >= 999_950 {
        short(tokens as f64 / 1_000_000., "M")
    } else if tokens >= 1_000 {
        short(tokens as f64 / 1_000., "K")
    } else {
        tokens.to_string()
    }
}

fn share(tokens: u64, window: u64) -> f32 {
    if window == 0 {
        return 0.;
    }
    (tokens as f64 / window as f64).clamp(0., 1.) as f32
}

fn part_label(part: &ContextPart) -> SharedString {
    match part.id.as_str() {
        "messages" => tc!("context", "Messages"),
        "system_prompt" => t!("System prompt"),
        "system_tools" => t!("System tools"),
        "system_tools_deferred" => t!("System tools (loaded on demand)"),
        "mcp_tools" => t!("MCP tools"),
        "mcp_tools_deferred" => t!("MCP tools (loaded on demand)"),
        "mcp_instructions" => t!("MCP server instructions"),
        "memory_files" => t!("Memory files"),
        "skills" => t!("Skills"),
        "custom_agents" => t!("Custom agents"),
        "autocompact_buffer" => t!("Auto-compact buffer"),
        "free_space" => t!("Free space"),
        _ => part.name.clone().into(),
    }
}

fn part_color(part: &ContextPart, cx: &App) -> Hsla {
    let faint = text_faint(cx);
    match (part.kind, part.id.as_str()) {
        (ContextPartKind::Free, _) => faint.opacity(0.25),
        (ContextPartKind::Buffer | ContextPartKind::Deferred, _) => faint.opacity(0.6),
        // The colors Claude's own apps give these parts, the same in every theme.
        (_, "messages") => rgb(0x257DE0).into(),
        (_, "system_tools") => rgb(0xF47230).into(),
        (_, "skills") => rgb(0x00B894).into(),
        (_, "mcp_tools") => rgb(0xF2A600).into(),
        _ => cx.theme().colors().text_muted,
    }
}

/// Asks the agent what fills the context of `session`.
pub(crate) fn load_context(
    session: &Entity<AgentSession>,
    store: &Entity<AgentStore>,
    cx: &mut App,
) -> Task<Result<Option<ContextBreakdown>>> {
    let kind = session.read(cx).kind();
    let Some(request) = session.read(cx).context_request(cx) else {
        return Task::ready(Ok(None));
    };
    let harness = store.update(cx, |store, _| store.harness(kind));
    let ask = move |request, cx: &mut App| {
        let asking = gpui_tokio::Tokio::spawn(cx, async move {
            harness.context_breakdown(request).await
        });
        cx.spawn(async move |_| Ok(asking.await??))
    };
    let answer = session.update(cx, |session, cx| session.ask_context(request, ask, cx));
    cx.spawn(async move |_| answer.await.map_err(|error| anyhow!("{error}")))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ContextList {
    McpTools,
    Skills,
    MemoryFiles,
}

impl ContextList {
    const ALL: [Self; 3] = [Self::McpTools, Self::Skills, Self::MemoryFiles];

    fn key(self) -> &'static str {
        match self {
            Self::McpTools => "mcp-tools",
            Self::Skills => "skills",
            Self::MemoryFiles => "memory-files",
        }
    }

    fn label(self) -> SharedString {
        match self {
            Self::McpTools => t!("MCP tools"),
            Self::Skills => t!("Skills"),
            Self::MemoryFiles => t!("Memory files"),
        }
    }

    fn items(self, breakdown: &ContextBreakdown) -> &[ContextItem] {
        match self {
            Self::McpTools => &breakdown.mcp_tools,
            Self::Skills => &breakdown.skills,
            Self::MemoryFiles => &breakdown.memory_files,
        }
    }
}

type LoadContext = Box<dyn Fn(&mut App) -> Task<Result<Option<ContextBreakdown>>>>;

/// What fills a chat's context window, and at what size the agent compacts it.
pub struct ContextCard {
    context: Option<ContextSnapshot>,
    /// Whether the agent compacts at a size chosen in Crab.
    has_limit: bool,
    limit: Option<u64>,
    choosing_limit: bool,
    breakdown: Option<ContextBreakdown>,
    loading: bool,
    error: Option<SharedString>,
    open_lists: Vec<ContextList>,
    scroll: ScrollHandle,
    focus_handle: FocusHandle,
    load: LoadContext,
    _loading: Task<()>,
    _settings: Subscription,
}

impl ContextCard {
    /// Shows `known`, what is known to fill the context, until `load` says what does now.
    pub(crate) fn new(
        context: Option<ContextSnapshot>,
        known: Option<ContextBreakdown>,
        has_limit: bool,
        load: impl Fn(&mut App) -> Task<Result<Option<ContextBreakdown>>> + 'static,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut card = Self {
            context,
            has_limit,
            limit: AgentChatSettings::get_global(cx).auto_compact_tokens,
            choosing_limit: false,
            breakdown: known,
            loading: false,
            error: None,
            open_lists: Vec::new(),
            scroll: ScrollHandle::new(),
            focus_handle: cx.focus_handle(),
            load: Box::new(load),
            _loading: Task::ready(()),
            _settings: cx.observe_global::<SettingsStore>(|card, cx| {
                let limit = AgentChatSettings::get_global(cx).auto_compact_tokens;
                if card.limit != limit {
                    card.limit = limit;
                    card.reload(cx);
                }
            }),
        };
        card.reload(cx);
        card
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        self.loading = true;
        self.error = None;
        let loading = (self.load)(cx);
        self._loading = cx.spawn(async move |card, cx| {
            let loaded = loading.await;
            card.update(cx, |card, cx| {
                card.loading = false;
                match loaded {
                    Ok(breakdown) => card.breakdown = breakdown,
                    Err(error) => card.error = Some(error.to_string().into()),
                }
                cx.notify();
            })
            .log_err();
        });
        cx.notify();
    }

    fn set_limit(&mut self, limit: Option<u64>, cx: &mut Context<Self>) {
        self.choosing_limit = false;
        settings::update_settings_file(<dyn fs::Fs>::global(cx), cx, move |content, _| {
            let content = content.agent_chat.get_or_insert_default();
            content.auto_compact = Some(limit.is_some());
            if let Some(limit) = limit {
                content.auto_compact_limit = Some(ContextTokens(limit));
            }
        });
        cx.notify();
    }

    /// The sizes to pick from: those the model can hold, and the one picked.
    fn limits(&self) -> Vec<u64> {
        let window = self.context.and_then(|context| context.window);
        let mut limits: Vec<u64> = COMPACT_LIMITS
            .into_iter()
            .filter(|limit| window.is_none_or(|window| *limit <= window))
            .chain(self.limit)
            .collect();
        limits.sort_unstable();
        limits.dedup();
        limits
    }

    fn render_limit(&self, cx: &Context<Self>) -> gpui::Div {
        let muted = cx.theme().colors().text_muted;
        let automatic = match self.breakdown.as_ref().filter(|_| self.limit.is_none()) {
            Some(breakdown) => t!("Automatic ({size})", size = short_tokens(breakdown.window)),
            None => t!("Automatic"),
        };
        let picked = match self.limit {
            Some(limit) => short_tokens(limit).into(),
            None => automatic.clone(),
        };
        let choices = std::iter::once((None, automatic)).chain(
            self.limits()
                .into_iter()
                .map(|limit| {
                    let size = short_tokens(limit);
                    let label = if limit == RECOMMENDED_COMPACT_LIMIT {
                        t!("{size} (recommended)", size = size)
                    } else {
                        size.into()
                    };
                    (Some(limit), label)
                }),
        );
        v_flex()
            .gap(px(4.))
            .child(
                h_flex()
                    .id("context-limit")
                    .debug_selector(|| "context-limit".into())
                    .justify_between()
                    .cursor_pointer()
                    .on_click(cx.listener(|card, _, _, cx| {
                        card.choosing_limit = !card.choosing_limit;
                        cx.notify();
                    }))
                    .child(t!("Auto-compact at"))
                    .child(
                        h_flex().gap(px(4.)).child(picked).child(
                            Icon::new(if self.choosing_limit {
                                IconName::ChevronUp
                            } else {
                                IconName::ChevronDown
                            })
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                        ),
                    ),
            )
            .when(self.choosing_limit, |this| {
                this.child(h_flex().flex_wrap().gap(px(4.)).children(choices.map(
                    |(limit, label)| {
                        let key = limit.map_or_else(|| "auto".into(), |limit| limit.to_string());
                        div()
                            .id(SharedString::from(format!("context-limit-{key}")))
                            .debug_selector(move || format!("context-limit-{key}"))
                            .px(px(8.))
                            .py(px(2.))
                            .rounded(px(MENU_ITEM_RADIUS))
                            .border_1()
                            .border_color(hairline(0.12, cx))
                            .cursor_pointer()
                            .when(limit == self.limit, |this| this.bg(selected_row(cx)))
                            .hover(|style| style.bg(selected_row(cx)))
                            .on_click(
                                cx.listener(move |card, _, _, cx| card.set_limit(limit, cx)),
                            )
                            .child(label)
                    },
                )))
            })
            .child(div().text_size(ui(11.)).text_color(muted).child(t!(
                "A lower limit uses up your plan more slowly, as older messages are summarized sooner. Applies to all Claude Code and Codex chats, from the next message."
            )))
    }

    fn render_breakdown(
        &self,
        breakdown: &ContextBreakdown,
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        let colors = cx.theme().colors();
        let window = breakdown.window;
        let of_kind = |kinds: &[ContextPartKind]| {
            let mut parts: Vec<&ContextPart> = breakdown
                .parts
                .iter()
                .filter(|part| kinds.contains(&part.kind) && part.tokens > 0)
                .collect();
            if kinds.contains(&ContextPartKind::Used) {
                parts.sort_by_key(|part| std::cmp::Reverse(part.tokens));
            }
            parts
        };
        let row = |part: &ContextPart| {
            let percent = match part.kind {
                ContextPartKind::Deferred => "–".into(),
                _ if share(part.tokens, window) < 0.0005 => "<0.1%".into(),
                _ => format!("{:.1}%", share(part.tokens, window) * 100.),
            };
            h_flex()
                .h(px(20.))
                .gap(px(8.))
                .child(
                    div()
                        .flex_none()
                        .size(px(9.))
                        .rounded(px(2.))
                        .bg(part_color(part, cx)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(colors.text_muted)
                        .child(part_label(part)),
                )
                .child(
                    div()
                        .flex_none()
                        .text_color(colors.text_muted)
                        .child(short_tokens(part.tokens)),
                )
                .child(div().flex_none().w(px(44.)).text_right().child(percent))
        };
        let groups = [
            of_kind(&[ContextPartKind::Used]),
            of_kind(&[ContextPartKind::Buffer, ContextPartKind::Free]),
            of_kind(&[ContextPartKind::Deferred]),
        ];
        let mut rows: Vec<AnyElement> = groups
            .into_iter()
            .filter(|parts| !parts.is_empty())
            .map(|parts| {
                v_flex()
                    .pt(px(6.))
                    .children(parts.into_iter().map(row))
                    .into_any_element()
            })
            .collect();
        for list in ContextList::ALL {
            let items = list.items(breakdown);
            if items.is_empty() {
                continue;
            }
            let is_open = self.open_lists.contains(&list);
            let header = h_flex()
                .id(list.key())
                .debug_selector(move || format!("context-{}", list.key()))
                .h(px(22.))
                .gap(px(6.))
                .cursor_pointer()
                .text_color(colors.text_muted)
                .on_click(cx.listener(move |card, _, _, cx| {
                    if card.open_lists.contains(&list) {
                        card.open_lists.retain(|open| *open != list);
                    } else {
                        card.open_lists.push(list);
                    }
                    cx.notify();
                }))
                .child(
                    Icon::new(if is_open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .size(IconSize::XSmall)
                    .color(Color::Muted),
                )
                .child(div().flex_1().min_w_0().child(list.label()))
                .child(items.len().to_string());
            let items = is_open.then(|| {
                items.iter().map(move |item| {
                    let name = match list {
                        ContextList::MemoryFiles => std::path::Path::new(&item.name)
                            .compact()
                            .to_string_lossy()
                            .into_owned(),
                        ContextList::McpTools | ContextList::Skills => item.name.clone(),
                    };
                    h_flex()
                        .h(px(20.))
                        .pl(px(20.))
                        .gap(px(8.))
                        .text_color(colors.text_muted)
                        .child(div().flex_1().min_w_0().truncate().child(name))
                        .child(div().flex_none().child(short_tokens(item.tokens)))
                })
            });
            rows.push(
                v_flex()
                    .child(header)
                    .children(items.into_iter().flatten())
                    .into_any_element(),
            );
        }
        rows
    }

    /// The whole window as one line: a stretch for each part in use, and the room kept free for
    /// compacting.
    fn render_context_bar(&self, breakdown: &ContextBreakdown, cx: &App) -> gpui::Div {
        let mut parts: Vec<&ContextPart> = breakdown
            .parts
            .iter()
            .filter(|part| {
                matches!(part.kind, ContextPartKind::Used | ContextPartKind::Buffer)
                    && part.tokens > 0
            })
            .collect();
        parts.sort_by_key(|part| {
            (
                part.kind == ContextPartKind::Buffer,
                std::cmp::Reverse(part.tokens),
            )
        });
        h_flex()
            .w_full()
            .h(px(CONTEXT_BAR_HEIGHT))
            .rounded(px(CONTEXT_BAR_HEIGHT / 2.))
            .overflow_hidden()
            .bg(text_faint(cx).opacity(0.25))
            .children(parts.into_iter().map(|part| {
                div()
                    .flex_none()
                    .h_full()
                    .w(relative(share(part.tokens, breakdown.window)))
                    .bg(part_color(part, cx))
            }))
    }
}

impl EventEmitter<DismissEvent> for ContextCard {}

impl Focusable for ContextCard {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ContextCard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().colors().text_muted;
        let details = |context| {
            let lines: Vec<_> = context_details(context)
                .lines()
                .map(|line| div().child(SharedString::from(line.to_string())))
                .collect();
            v_flex().text_color(muted).children(lines)
        };
        let summary = match &self.breakdown {
            Some(breakdown) => v_flex()
                .gap(px(6.))
                .child(
                    h_flex()
                        .justify_between()
                        .child(t!(
                            "{percent}% used",
                            percent = format!(
                                "{:.0}",
                                share(breakdown.tokens, breakdown.window) * 100.
                            )
                        ))
                        .child(div().text_color(muted).child(format!(
                            "{} / {}",
                            short_tokens(breakdown.tokens),
                            short_tokens(breakdown.window)
                        ))),
                )
                .child(self.render_context_bar(breakdown, cx)),
            None => details(self.context),
        };
        let rows = self
            .breakdown
            .as_ref()
            .map(|breakdown| self.render_breakdown(breakdown, cx))
            .unwrap_or_default();
        let max_height = (f32::from(window.viewport_size().height) - CONTEXT_CARD_MARGIN)
            .clamp(120., CONTEXT_CARD_MAX_HEIGHT);
        let body = v_flex()
            .id("context-card-body")
            .max_h(px(max_height))
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .pl(px(8.))
            // Room for the scrollbar beside the numbers.
            .pr(px(14.))
            .pb(px(6.))
            .gap(px(4.))
            .text_size(ui(12.))
            .child(summary)
            .when_some(self.error.clone(), |this, error| {
                this.child(div().text_color(muted).child(error))
            })
            .when(self.has_limit, |this| {
                this.child(div().pt(px(6.)).child(self.render_limit(cx)))
            })
            .children(rows);
        popover_card(cx)
            .key_context("menu")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            .on_mouse_down_out(cx.listener(|_, _, _, cx| cx.emit(DismissEvent)))
            .w(px(USAGE_CARD_WIDTH))
            .child(menu_heading(&t!("Context window"), cx))
            .child(
                div()
                    .relative()
                    .child(body)
                    .when(self.loading, |this| {
                        this.child(LoadingBar::new("context-card-loading").delayed().at_top())
                    })
                    .vertical_scrollbar_for(&self.scroll, window, cx),
            )
    }
}

pub struct UsageCard {
    store: Entity<AgentStore>,
    kind: AgentKind,
    focus_handle: FocusHandle,
    _subscription: Subscription,
}

impl UsageCard {
    pub fn new(store: Entity<AgentStore>, kind: AgentKind, cx: &mut Context<Self>) -> Self {
        store.update(cx, |store, cx| {
            store.refresh_plan_usage(kind, true, cx);
            store.refresh_accounts(kind, cx);
        });
        Self {
            _subscription: cx.observe(&store, |_, _, cx| cx.notify()),
            store,
            kind,
            focus_handle: cx.focus_handle(),
        }
    }
}

impl EventEmitter<DismissEvent> for UsageCard {}

impl Focusable for UsageCard {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for UsageCard {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let state = self.store.read(cx).plan_usage(self.kind);
        let usage = state.and_then(|state| state.usage.clone());
        let error = state.and_then(|state| state.error.clone());
        let loading = state.is_some_and(|state| state.loading);
        let plan_label = usage
            .as_ref()
            .and_then(|usage| usage.plan_label.clone())
            .unwrap_or_else(|| self.kind.label().to_string());
        popover_card(cx)
            .key_context("menu")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            .on_mouse_down_out(cx.listener(|_, _, _, cx| cx.emit(DismissEvent)))
            .w(px(USAGE_CARD_WIDTH))
            .child(menu_heading(&plan_label, cx))
            .child(
                v_flex()
                    .px(px(8.))
                    .pb(px(6.))
                    .gap(px(2.))
                    .children(
                        usage
                            .iter()
                            .flat_map(|usage| usage.windows.iter())
                            .map(|window| {
                                usage_meter(window, cx).when_some(
                                    window.resets_at.and_then(resets_in),
                                    |this, resets| {
                                        this.child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_color(text_faint(cx))
                                                .child(resets),
                                        )
                                    },
                                )
                            }),
                    )
                    .when_some(error, |this, error| {
                        this.child(
                            div()
                                .text_size(px(12.))
                                .text_color(colors.text_muted)
                                .child(error),
                        )
                    })
                    .when(loading && usage.is_none(), |this| {
                        this.relative()
                            .child(LoadingBar::new("usage-card-loading").delayed().at_top())
                    }),
            )
            .children(self.render_accounts(cx).unwrap_or_default())
    }
}

impl UsageCard {
    fn render_accounts(&self, cx: &Context<Self>) -> Option<Vec<AnyElement>> {
        let state = self.store.read(cx).accounts(self.kind)?;
        if state.accounts.is_empty() && state.error.is_none() {
            return None;
        }
        let colors = cx.theme().colors();
        let switching = state.switching.clone();
        let rows = state.accounts.iter().map(|account| {
            let account_usage = state.usage.get(&account.id);
            let windows: Vec<UsageWindow> = if account.active {
                Vec::new()
            } else {
                account_usage
                    .and_then(|usage| usage.as_ref().ok())
                    .map(|usage| usage.windows.iter().take(2).cloned().collect())
                    .unwrap_or_default()
            };
            let usage_error = account_usage
                .and_then(|usage| usage.as_ref().err())
                .filter(|_| !account.active)
                .cloned();
            let mut meta: Vec<AnyElement> = account
                .plan
                .iter()
                .map(|plan| div().child(plan.clone()).into_any_element())
                .collect();
            if account.active {
                meta.push(
                    div()
                        .text_color(accent(cx))
                        .child(t!("In use"))
                        .into_any_element(),
                );
            } else if let Some(reason) = usage_error {
                meta.push(div().child(reason).into_any_element());
            }
            if switching.as_deref() == Some(account.id.as_str()) {
                meta.push(div().child(t!("Switching…")).into_any_element());
            }
            let account_id = account.id.clone();
            let active = account.active;
            let text = colors.text;
            let hover = selected_row(cx);
            h_flex()
                .id(SharedString::from(format!("agent-account-{}", account.id)))
                .gap(px(10.))
                .px(px(8.))
                .py(px(6.))
                .rounded(px(MENU_ITEM_RADIUS))
                .text_size(ui(13.))
                .map(|this| {
                    if active {
                        this.bg(hover).text_color(text)
                    } else {
                        this.cursor_pointer()
                            .text_color(text.opacity(0.9))
                            .hover(move |style| style.bg(hover).text_color(text))
                    }
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .truncate()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .child(account.label.clone()),
                        )
                        .when(!meta.is_empty(), |this| this.child(meta_line(meta, cx))),
                )
                .child(
                    v_flex()
                        .flex_none()
                        .gap(px(2.))
                        .children(windows.iter().map(|window| usage_meter(window, cx))),
                )
                .when(!active, |this| {
                    this.on_click(cx.listener(move |this, _, _, cx| {
                        let account_id = account_id.clone();
                        this.store.update(cx, |store, cx| {
                            store.activate_account(this.kind, account_id, cx)
                        });
                    }))
                })
                .into_any_element()
        });
        let mut elements = vec![
            menu_separator(cx).into_any_element(),
            menu_heading(&t!("{agent} accounts", agent = self.kind.label()), cx).into_any_element(),
        ];
        elements.extend(rows);
        if let Some(error) = state.error.clone() {
            elements.push(
                div()
                    .px(px(8.))
                    .py(px(4.))
                    .text_size(px(12.))
                    .text_color(cx.theme().status().error)
                    .child(error)
                    .into_any_element(),
            );
        }
        elements.push(
            div()
                .px(px(8.))
                .pb(px(6.))
                .text_size(ui(11.))
                .text_color(text_faint(cx))
                .child(t!(
                    "Sign in to another account in the CLI and Crab remembers it here."
                ))
                .into_any_element(),
        );
        Some(elements)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, VisualTestContext};
    use ui::{PopoverMenu, PopoverMenuHandle};

    struct Host {
        card: PopoverMenuHandle<ContextCard>,
    }

    fn breakdown() -> ContextBreakdown {
        let item = |name: &str| ContextItem {
            name: name.into(),
            tokens: 63,
        };
        ContextBreakdown {
            tokens: 156_600,
            window: 400_000,
            parts: vec![ContextPart {
                id: "messages".into(),
                name: "Messages".into(),
                kind: ContextPartKind::Used,
                tokens: 156_600,
            }],
            mcp_tools: vec![item("docs · search"), item("docs · read")],
            skills: vec![item("dataviz")],
            memory_files: Vec::new(),
        }
    }

    #[test]
    fn token_counts_are_short() {
        assert_eq!(short_tokens(830), "830");
        assert_eq!(short_tokens(114_310), "114.3K");
        assert_eq!(short_tokens(400_000), "400K");
        assert_eq!(short_tokens(999_990), "1M");
        assert_eq!(share(100, 0), 0.);
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            h_flex()
                .size_full()
                .items_start()
                .child(
                    div().debug_selector(|| "context-chip".into()).child(
                        PopoverMenu::new("context")
                            .with_handle(self.card.clone())
                            .trigger(Button::new("context-trigger", "Context"))
                            .menu(|_, cx| {
                                Some(cx.new(|cx| {
                                    ContextCard::new(
                                        None,
                                        None,
                                        true,
                                        |_| Task::ready(Ok(Some(breakdown()))),
                                        cx,
                                    )
                                }))
                            }),
                    ),
                )
                .child(div().w(px(600.)))
                .child(div().debug_selector(|| "outside".into()).size(px(40.)))
        }
    }

    #[gpui::test]
    fn context_card_closes_on_a_click_elsewhere(cx: &mut TestAppContext) {
        cx.update(workspace::AppState::test);
        let card = PopoverMenuHandle::default();
        let window = cx.add_window({
            let card = card.clone();
            move |_, _| Host { card }
        });
        let cx = &mut VisualTestContext::from_window(*window, cx);
        cx.run_until_parked();
        let chip = cx.debug_bounds("context-chip").expect("chip is drawn").center();
        cx.simulate_click(chip, gpui::Modifiers::none());
        cx.run_until_parked();
        assert!(card.is_deployed());

        let click = |selector: &'static str, cx: &mut VisualTestContext| {
            let target = cx.debug_bounds(selector).expect(selector).center();
            cx.simulate_click(target, gpui::Modifiers::none());
            cx.run_until_parked();
        };
        let closed = cx.debug_bounds("context-skills").expect("a list").origin.y;
        click("context-mcp-tools", cx);
        let opened = cx.debug_bounds("context-skills").expect("a list").origin.y;
        assert_ne!(closed, opened, "the tools are listed between the headings");
        assert!(cx.debug_bounds("context-memory-files").is_none(), "nothing to list");
        assert!(cx.debug_bounds("context-limit-200000").is_none());
        click("context-limit", cx);
        assert!(cx.debug_bounds("context-limit-200000").is_some());
        assert!(card.is_deployed(), "clicks inside the card keep it open");

        let outside = cx.debug_bounds("outside").expect("outside area is drawn").center();
        cx.simulate_click(outside, gpui::Modifiers::none());
        cx.run_until_parked();
        assert!(!card.is_deployed(), "clicking elsewhere closes the card");
    }

    #[gpui::test]
    fn context_card_shows_a_bar_while_it_loads(cx: &mut TestAppContext) {
        cx.update(workspace::AppState::test);
        let (_, cx) = cx.add_window_view(|_, cx| {
            let load = |cx: &mut App| {
                let timer = cx.background_executor().timer(std::time::Duration::from_secs(1));
                cx.background_spawn(async move {
                    timer.await;
                    Ok(Some(breakdown()))
                })
            };
            ContextCard::new(None, None, true, load, cx)
        });
        cx.executor().advance_clock(std::time::Duration::from_millis(400));
        cx.run_until_parked();
        assert!(cx.debug_bounds("loading-bar").is_some());
        cx.executor().advance_clock(std::time::Duration::from_secs(2));
        cx.run_until_parked();
        assert!(cx.debug_bounds("loading-bar").is_none());
        assert!(cx.debug_bounds("context-skills").is_some());
    }

    #[test]
    fn a_bar_fills_part_by_part_and_changes_color_near_the_limit() {
        assert_eq!(filled_parts(0.0), [0.0; BAR_PARTS]);
        assert_eq!(filled_parts(0.5), [1.0, 1.0, 0.5, 0.0, 0.0]);
        assert_eq!(filled_parts(1.4), [1.0; BAR_PARTS]);
        assert_eq!(usage_level(0.74), UsageLevel::Normal);
        assert_eq!(usage_level(0.75), UsageLevel::Warn);
        assert_eq!(usage_level(0.9), UsageLevel::Critical);
    }

    #[test]
    fn token_counts_are_grouped_by_thousands() {
        assert_eq!(with_separators(0), "0");
        assert_eq!(with_separators(999), "999");
        assert_eq!(with_separators(5417), "5,417");
        assert_eq!(with_separators(1_048_576), "1,048,576");
    }

    #[test]
    fn missing_usage_is_distinct_from_zero_and_overflow() {
        assert!(context_details(None).contains("not reported"));
        assert!(
            context_details(Some(ContextSnapshot {
                tokens: Some(0),
                window: Some(200)
            }))
            .contains("200 tokens remaining")
        );
        assert!(
            context_details(Some(ContextSnapshot {
                tokens: Some(250),
                window: Some(200)
            }))
            .contains("0 tokens remaining")
        );
        assert_eq!(
            context_details(Some(ContextSnapshot {
                tokens: Some(5417),
                window: Some(1_048_576)
            })),
            "5,417 / 1,048,576 tokens\n1,043,159 tokens remaining"
        );
    }
}
