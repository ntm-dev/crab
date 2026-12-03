use crate::commit_view::CommitView;
use anyhow::Result;
use askpass::AskPassDelegate;
use editor::hover_markdown_style;
use futures::Future;
use git::blame::BlameEntry;
use git::repository::{CommitStat, LogSource, RepoPath};
use git::{GitRemote, Oid, commit::ParsedCommitMessage};
use git_ui_core::askpass_modal::AskPassModal;
use git_ui_core::notifications::show_error_toast;
use gpui::{
    AbsoluteLength, App, Asset, Element, Entity, MouseButton, ParentElement, Pixels, Render,
    ScrollHandle, StatefulInteractiveElement, Task, WeakEntity, Window, prelude::*,
};
use i18n::t;
use markdown::{Markdown, MarkdownElement};
use notifications::status_toast::StatusToast;
use project::git_store::{Repository, UnshallowState};
use settings::Settings;
use std::hash::Hash;
use theme_settings::ThemeSettings;
use time::{OffsetDateTime, UtcOffset};
use ui::{
    Avatar, CopyButton, Divider, ScrollAxes, Scrollbars, Tooltip, WithScrollbar, prelude::*,
    tooltip_container,
};
use util::ResultExt as _;
use workspace::Workspace;

#[derive(Clone, Debug)]
pub struct CommitDetails {
    pub sha: SharedString,
    pub author_name: SharedString,
    pub author_email: SharedString,
    pub commit_time: OffsetDateTime,
    pub message: Option<ParsedCommitMessage>,
    pub refs: Vec<CommitRef>,
    pub boundary: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommitRefKind {
    Current,
    Local,
    Remote,
    Tag,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitRef {
    pub name: SharedString,
    pub kind: CommitRefKind,
}

impl CommitRef {
    pub fn tag(name: SharedString) -> Self {
        Self {
            name,
            kind: CommitRefKind::Tag,
        }
    }

    pub fn from_git_ref(raw: &str, remote_names: &[SharedString]) -> Option<Self> {
        let (name, kind) = if let Some(name) = raw.strip_prefix("HEAD -> ") {
            (name, CommitRefKind::Current)
        } else if let Some(name) = raw.strip_prefix("tag: ") {
            (name, CommitRefKind::Tag)
        } else if raw == "HEAD" {
            return None;
        } else if raw
            .split_once('/')
            .is_some_and(|(remote, _)| remote_names.iter().any(|name| name == remote))
        {
            (raw, CommitRefKind::Remote)
        } else {
            (raw, CommitRefKind::Local)
        };
        (!name.is_empty()).then(|| Self {
            name: SharedString::from(name.to_string()),
            kind,
        })
    }
}

pub(crate) fn commit_tag_chips(
    refs: &[CommitRef],
    remote_icon: IconName,
    cx: &App,
) -> Option<impl IntoElement> {
    if refs.is_empty() {
        return None;
    }

    Some(
        h_flex()
            .gap_2()
            .children(refs.iter().enumerate().map(|(ix, commit_ref)| {
                let (icon, tooltip) = match commit_ref.kind {
                    CommitRefKind::Current => (IconName::Target, t!("Current Branch")),
                    CommitRefKind::Local => (IconName::GitBranch, t!("Local Branch")),
                    CommitRefKind::Remote => (remote_icon, t!("Remote Branch")),
                    CommitRefKind::Tag => (IconName::Tag, t!("Tag")),
                };
                h_flex()
                    .id(("commit-ref", ix))
                    .tooltip(Tooltip::text(tooltip))
                    .gap_0p5()
                    .child(Icon::new(icon).size(IconSize::XSmall).color(Color::Muted))
                    .child(
                        Label::new(commit_ref.name.clone())
                            .size(LabelSize::Small)
                            .buffer_font(cx)
                            .single_line(),
                    )
            }))
            .child(Divider::vertical()),
    )
}

const COMMIT_AVATAR_BORDER_WIDTH: Pixels = px(1.);

pub struct CommitAvatar<'a> {
    sha: &'a SharedString,
    author_email: Option<SharedString>,
    remote: Option<&'a GitRemote>,
    size: Option<AbsoluteLength>,
}

impl<'a> CommitAvatar<'a> {
    pub fn new(
        sha: &'a SharedString,
        author_email: Option<SharedString>,
        remote: Option<&'a GitRemote>,
    ) -> Self {
        Self {
            sha,
            author_email,
            remote,
            size: None,
        }
    }

    pub fn from_commit_details(details: &'a CommitDetails) -> Self {
        Self {
            sha: &details.sha,
            author_email: Some(details.author_email.clone()),
            remote: details
                .message
                .as_ref()
                .and_then(|details| details.remote.as_ref()),
            size: None,
        }
    }

    pub fn size(mut self, size: impl Into<AbsoluteLength>) -> Self {
        self.size = Some(size.into());
        self
    }

    pub fn rendered_size(size: impl Into<AbsoluteLength>, window: &Window) -> Pixels {
        size.into().to_pixels(window.rem_size()) + COMMIT_AVATAR_BORDER_WIDTH * 2.
    }

    pub fn render(&'a self, window: &mut Window, cx: &mut App) -> AnyElement {
        let border_color = cx.theme().colors().border_variant;

        match self.avatar(window, cx) {
            None => {
                let container_size = self.size.map(|size| Self::rendered_size(size, window));

                h_flex()
                    .when_some(container_size, |this, size| this.size(size))
                    .justify_center()
                    .rounded_full()
                    .border(COMMIT_AVATAR_BORDER_WIDTH)
                    .border_color(border_color)
                    .bg(cx.theme().colors().element_disabled)
                    .child(
                        Icon::new(IconName::Person)
                            .color(Color::Muted)
                            .size(IconSize::XSmall),
                    )
                    .into_any_element()
            }
            Some(avatar) => avatar
                .when_some(self.size, |this, size| this.size(size))
                .border_color(border_color)
                .into_any_element(),
        }
    }

    pub fn render_if_available(&'a self, window: &mut Window, cx: &mut App) -> Option<AnyElement> {
        let border_color = cx.theme().colors().border_variant;
        self.avatar(window, cx).map(|avatar| {
            avatar
                .when_some(self.size, |this, size| this.size(size))
                .border_color(border_color)
                .into_any_element()
        })
    }

    pub fn avatar(&'a self, window: &mut Window, cx: &mut App) -> Option<Avatar> {
        // Bail early if the email isn't available yet. Without it,
        // the GitHub provider skips the fast CDN path and falls back
        // to an unauthenticated per-commit API call that is slow and
        // rate-limited. Worse, a failed lookup gets permanently
        // cached under the key (sha, host) — so even when the email
        // arrives on a later render, the cached None shadows the
        // fast path forever.
        self.author_email.as_ref()?;

        let remote = self
            .remote
            .filter(|remote| remote.host_supports_avatars())?;
        let avatar_url =
            CommitAvatarAsset::new(remote.clone(), self.sha.clone(), self.author_email.clone());

        let url = window.use_asset::<CommitAvatarAsset>(&avatar_url, cx)??;
        Some(Avatar::new(url.to_string()))
    }
}

#[derive(Clone, Debug)]
struct CommitAvatarAsset {
    sha: SharedString,
    author_email: Option<SharedString>,
    remote: GitRemote,
}

impl Hash for CommitAvatarAsset {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.sha.hash(state);
        self.remote.host.name().hash(state);
    }
}

impl CommitAvatarAsset {
    fn new(remote: GitRemote, sha: SharedString, author_email: Option<SharedString>) -> Self {
        Self {
            remote,
            sha,
            author_email,
        }
    }
}

impl Asset for CommitAvatarAsset {
    type Source = Self;
    type Output = Option<SharedString>;

    fn load(
        source: Self::Source,
        cx: &mut App,
    ) -> impl Future<Output = Self::Output> + Send + 'static {
        let client = cx.http_client();

        async move {
            source
                .remote
                .avatar_url(source.sha, source.author_email, client)
                .await
                .map(|url| SharedString::from(url.to_string()))
        }
    }
}

const MAX_LINE_CHANGE_ROWS: usize = 6;

fn shown_whitespace_offsets(
    line: &str,
    setting: language::language_settings::ShowWhitespaceSetting,
) -> std::collections::HashSet<usize> {
    use language::language_settings::ShowWhitespaceSetting;

    let whitespace: Vec<(usize, char)> = line
        .char_indices()
        .filter(|(_, character)| matches!(character, ' ' | '\t'))
        .collect();
    let is_whitespace_at =
        |offset: usize| matches!(line.as_bytes().get(offset), Some(b' ' | b'\t'));
    match setting {
        ShowWhitespaceSetting::None | ShowWhitespaceSetting::Selection => Default::default(),
        ShowWhitespaceSetting::All => whitespace.into_iter().map(|(offset, _)| offset).collect(),
        ShowWhitespaceSetting::Trailing => {
            let trimmed_len = line.trim_end_matches([' ', '\t']).len();
            whitespace
                .into_iter()
                .map(|(offset, _)| offset)
                .filter(|offset| *offset >= trimmed_len)
                .collect()
        }
        ShowWhitespaceSetting::Boundary => whitespace
            .into_iter()
            .filter(|(offset, character)| {
                *character == '\t'
                    || *offset == 0
                    || *offset + 1 == line.len()
                    || (*offset > 0 && is_whitespace_at(*offset - 1))
                    || is_whitespace_at(*offset + 1)
            })
            .map(|(offset, _)| offset)
            .collect(),
    }
}

type ChangedLine = (SharedString, Vec<std::ops::Range<usize>>);

#[derive(Default, Clone)]
pub struct LineChange {
    removed: Vec<ChangedLine>,
    added: Vec<ChangedLine>,
}

fn changed_lines(
    text: &str,
    starts: &[usize],
    rows: impl IntoIterator<Item = usize>,
    inner_changes: &[std::ops::Range<usize>],
) -> Vec<ChangedLine> {
    rows.into_iter()
        .filter_map(|row| {
            let start = *starts.get(row)?;
            let end = starts
                .get(row + 1)
                .map_or(text.len(), |next_start| next_start - 1);
            let line = &text[start..end];
            let line = line.strip_suffix('\r').unwrap_or(line);
            let line_end = start + line.len();
            let ranges = inner_changes
                .iter()
                .filter_map(|range| {
                    let range_start = range.start.max(start);
                    let range_end = range.end.min(line_end);
                    (range_start < range_end).then(|| range_start - start..range_end - start)
                })
                .collect();
            Some((SharedString::from(line.to_string()), ranges))
        })
        .collect()
}

pub struct LineChangeState {
    change: Option<LineChange>,
    loaded: bool,
    scroll_handle: ScrollHandle,
    _task: Task<()>,
}

impl LineChangeState {
    pub fn is_loaded(&self) -> bool {
        self.loaded
    }

    pub fn new(
        repository: &Entity<Repository>,
        sha: String,
        filename: String,
        line_start: u32,
        line_count: u32,
        cx: &mut Context<Self>,
    ) -> Self {
        let receiver =
            repository.update(cx, |repository, _| repository.load_commit_diff(sha, true));
        let task = cx.spawn(async move |this, cx| {
            let change = async {
                let Some(diff) = receiver.await.ok().and_then(|result| result.log_err()) else {
                    return None;
                };
                let Some(file) = diff
                    .files
                    .into_iter()
                    .find(|file| file.path.as_unix_str() == filename)
                else {
                    return None;
                };
                if file.is_binary {
                    return None;
                }
                let old_text = file.old_text.unwrap_or_default();
                let new_text = file.new_text.unwrap_or_default();
                let old_starts = buffer_diff::line_start_offsets(&old_text);
                let new_starts = buffer_diff::line_start_offsets(&new_text);
                let target_start = line_start.saturating_sub(1) as usize;
                let target_end = target_start + line_count.max(1) as usize;

                let mut change = LineChange::default();
                for line_diff in buffer_diff::compute_line_diff(&old_text, &new_text) {
                    let old_rows = line_diff.base_rows;
                    let new_rows = line_diff.buffer_rows;
                    if new_rows.is_empty()
                        || new_rows.start >= target_end
                        || new_rows.end <= target_start
                    {
                        continue;
                    }
                    let (old_inner, new_inner): (Vec<_>, Vec<_>) =
                        line_diff.inner_changes.into_iter().unzip();
                    let overlapping_rows =
                        new_rows.start.max(target_start)..new_rows.end.min(target_end);
                    let removed_rows = if old_rows.len() == new_rows.len() {
                        overlapping_rows
                            .clone()
                            .map(|row| old_rows.start + row - new_rows.start)
                            .collect::<Vec<_>>()
                    } else {
                        old_rows.collect()
                    };
                    change.removed.extend(changed_lines(
                        &old_text,
                        &old_starts,
                        removed_rows,
                        &old_inner,
                    ));
                    change.added.extend(changed_lines(
                        &new_text,
                        &new_starts,
                        overlapping_rows,
                        &new_inner,
                    ));
                }
                if change.removed.is_empty() && change.added.is_empty() {
                    return None;
                }
                Some(change)
            }
            .await;
            this.update(cx, |this, cx| {
                this.change = change;
                this.loaded = true;
                cx.notify();
            })
            .log_err();
        });
        Self {
            change: None,
            loaded: false,
            scroll_handle: ScrollHandle::new(),
            _task: task,
        }
    }

    pub fn render(
        state: &Entity<Self>,
        language_settings: &language::language_settings::LanguageSettings,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<impl IntoElement + use<>> {
        let (change, scroll_handle) = {
            let state = state.read(cx);
            (state.change.clone()?, state.scroll_handle.clone())
        };
        let change = &change;
        let status = cx.theme().status();
        let removed_background = status.deleted_background;
        let added_background = status.created_background;
        let colors = cx.theme().colors();
        let invisible_color = colors.text_muted;
        let whitespace_setting = language_settings.show_whitespaces;
        let whitespace_map = language_settings.whitespace_map.clone();
        let removed_word_background = colors.version_control_word_deleted;
        let added_word_background = colors.version_control_word_added;
        let theme_settings = ThemeSettings::get_global(cx);
        let buffer_font = theme_settings.buffer_font.clone();

        let font_size = theme_settings.buffer_font_size(cx);
        let cell_width = {
            let text_system = window.text_system();
            let font_id = text_system.resolve_font(&buffer_font);
            text_system
                .em_advance(font_id, font_size)
                .unwrap_or(font_size * 0.6)
        };
        let line_height = font_size * theme_settings.line_height();
        let tab_size = language_settings.tab_size.get();

        let row = |prefix: &'static str,
                   line: &SharedString,
                   background,
                   word_background,
                   ranges: &[std::ops::Range<usize>]| {
            let shown = shown_whitespace_offsets(line, whitespace_setting);
            let in_word = |offset: usize| ranges.iter().any(|range| range.contains(&offset));
            let mut segments: Vec<AnyElement> = Vec::new();
            let mut text = String::new();
            let mut text_in_word = false;
            let flush = |segments: &mut Vec<AnyElement>, text: &mut String, text_in_word: bool| {
                if text.is_empty() {
                    return;
                }
                let content = SharedString::from(std::mem::take(text));
                segments.push(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .when(text_in_word, |this| this.bg(word_background))
                        .child(content)
                        .into_any_element(),
                );
            };
            for (offset, character) in line.char_indices() {
                let marked = in_word(offset);
                let symbol = match character {
                    ' ' if shown.contains(&offset) => Some((whitespace_map.space.clone(), 1)),
                    '\t' if shown.contains(&offset) => Some((whitespace_map.tab.clone(), tab_size)),
                    _ => None,
                };
                match symbol {
                    Some((symbol, cells)) => {
                        flush(&mut segments, &mut text, text_in_word);
                        segments.push(
                            div()
                                .flex_none()
                                .flex()
                                .items_center()
                                .justify_center()
                                .self_stretch()
                                .w(cell_width * cells as f32)
                                .text_size(font_size / 2.)
                                .line_height(line_height)
                                .text_color(invisible_color)
                                .when(marked, |this| this.bg(word_background))
                                .child(SharedString::from(symbol.to_string()))
                                .into_any_element(),
                        );
                    }
                    None => {
                        if marked != text_in_word {
                            flush(&mut segments, &mut text, text_in_word);
                        }
                        text_in_word = marked;
                        text.push(character);
                    }
                }
            }
            flush(&mut segments, &mut text, text_in_word);
            h_flex()
                .px_1()
                .gap_1()
                .bg(background)
                .font(buffer_font.clone())
                .text_size(font_size)
                .line_height(line_height)
                .child(div().flex_none().child(prefix))
                .child(h_flex().flex_none().children(segments))
        };
        let copy_text = change
            .removed
            .iter()
            .map(|(line, _)| format!("- {line}"))
            .chain(change.added.iter().map(|(line, _)| format!("+ {line}")))
            .collect::<Vec<_>>()
            .join("\n");
        let scroll_area = h_flex()
            .id("line-change-scroll")
            .items_start()
            .flex_1()
            .min_w_0()
            .py_1()
            .custom_scrollbars(
                Scrollbars::new(ScrollAxes::Horizontal)
                    .id(("line-change-scrollbar", state.entity_id()))
                    .tracked_scroll_handle(&scroll_handle),
                window,
                cx,
            )
            .overflow_x_scroll()
            .child(
                v_flex()
                    .min_w_full()
                    .flex_none()
                    .children(change.removed.iter().take(MAX_LINE_CHANGE_ROWS).map(
                        |(line, ranges)| {
                            row(
                                "-",
                                line,
                                removed_background,
                                removed_word_background,
                                ranges,
                            )
                        },
                    ))
                    .children(change.added.iter().take(MAX_LINE_CHANGE_ROWS).map(
                        |(line, ranges)| {
                            row("+", line, added_background, added_word_background, ranges)
                        },
                    )),
            );
        Some(
            h_flex()
                .w_full()
                .items_start()
                .gap_1()
                .child(scroll_area)
                .child(
                    div().pt_1().child(
                        CopyButton::new("copy-line-change", copy_text)
                            .tooltip_label(t!("Copy Changes")),
                    ),
                ),
        )
    }
}

pub struct CommitTooltip {
    commit: CommitDetails,
    scroll_handle: ScrollHandle,
    markdown: Entity<Markdown>,
    repository: Entity<Repository>,
    workspace: WeakEntity<Workspace>,
    line_change: Option<Entity<LineChangeState>>,
    blame: Option<BlameEntry>,
    stat: Option<CommitStat>,
    _stat_task: Task<()>,
}

impl CommitTooltip {
    pub fn blame_entry(
        blame: &BlameEntry,
        details: Option<ParsedCommitMessage>,
        tag_names: Vec<SharedString>,
        repository: Entity<Repository>,
        workspace: WeakEntity<Workspace>,
        cx: &mut Context<Self>,
    ) -> Self {
        let commit_time = blame
            .author_offset_date_time()
            .unwrap_or(OffsetDateTime::now_utc());

        let filename = blame.filename.clone();
        let line_start = blame.original_line_number;
        let line_count = blame.range.end.saturating_sub(blame.range.start);

        let mut this = Self::new(
            CommitDetails {
                sha: blame.sha.to_string().into(),
                commit_time,
                author_name: blame
                    .author
                    .clone()
                    .unwrap_or(t!("<no name>").to_string())
                    .into(),
                author_email: blame.author_mail.clone().unwrap_or("".to_string()).into(),
                message: details,
                refs: tag_names.into_iter().map(CommitRef::tag).collect(),
                boundary: blame.boundary,
            },
            repository,
            workspace,
            cx,
        );
        this.blame = Some(blame.clone());
        let sha = this.commit.sha.to_string();
        let repository = this.repository.clone();
        this.line_change = Some(cx.new(|cx| {
            LineChangeState::new(&repository, sha, filename, line_start, line_count, cx)
        }));
        this
    }

    pub fn new(
        commit: CommitDetails,
        repository: Entity<Repository>,
        workspace: WeakEntity<Workspace>,
        cx: &mut Context<Self>,
    ) -> Self {
        let markdown = cx.new(|cx| {
            Markdown::new(
                commit
                    .message
                    .as_ref()
                    .map(|message| message.message.clone())
                    .unwrap_or_default(),
                None,
                None,
                cx,
            )
        });
        let stat_receiver = repository.update(cx, |repository, cx| {
            repository.commit_stat(commit.sha.to_string(), cx)
        });
        let stat_task = cx.spawn(async move |this, cx| {
            if let Ok(Ok(stat)) = stat_receiver.await {
                this.update(cx, |this, cx| {
                    this.stat = Some(stat);
                    cx.notify();
                })
                .ok();
            }
        });
        Self {
            commit,
            repository,
            workspace,
            scroll_handle: ScrollHandle::new(),
            markdown,
            line_change: None,
            blame: None,
            stat: None,
            _stat_task: stat_task,
        }
    }
}

impl Render for CommitTooltip {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let avatar =
            CommitAvatar::from_commit_details(&self.commit).render_if_available(window, cx);
        let message = self
            .commit
            .message
            .as_ref()
            .map(|_| {
                MarkdownElement::new(self.markdown.clone(), hover_markdown_style(window, cx))
                    .scroll_handle(self.scroll_handle.clone())
                    .into_any()
            })
            .unwrap_or(t!("<no commit message>").into_any());
        let language_settings =
            language::language_settings::LanguageSettings::resolve(None, None, cx);
        let line_change = self
            .line_change
            .as_ref()
            .and_then(|state| LineChangeState::render(state, &language_settings, window, cx))
            .map(IntoElement::into_any_element);

        CommitHover {
            sha: self.commit.sha.clone(),
            author_name: self.commit.author_name.clone(),
            author_email: self.commit.author_email.clone(),
            commit_time: self.commit.commit_time,
            details: self.commit.message.clone(),
            refs: self.commit.refs.clone(),
            boundary: self.commit.boundary,
            blame: self.blame.clone(),
            repository: self.repository.clone(),
            workspace: self.workspace.clone(),
            stat: self.stat.clone(),
        }
        .render(
            avatar,
            message,
            &self.scroll_handle,
            line_change,
            window,
            cx,
        )
    }
}

pub(crate) struct CommitHover {
    pub sha: SharedString,
    pub author_name: SharedString,
    pub author_email: SharedString,
    pub commit_time: OffsetDateTime,
    pub details: Option<ParsedCommitMessage>,
    pub refs: Vec<CommitRef>,
    pub boundary: bool,
    pub blame: Option<BlameEntry>,
    pub repository: Entity<Repository>,
    pub workspace: WeakEntity<Workspace>,
    pub stat: Option<CommitStat>,
}

impl CommitHover {
    pub(crate) fn render(
        self,
        avatar: Option<AnyElement>,
        message: AnyElement,
        scroll_handle: &ScrollHandle,
        line_change: Option<AnyElement>,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let ui_font_size = ThemeSettings::get_global(cx).ui_font_size(cx);
        let message_max_height = window.line_height() * 12 + (ui_font_size / 0.4);
        let message_max_width = (window.viewport_size().width * 0.66).max(px(500.));
        let message_width = self
            .details
            .as_ref()
            .map(|details| {
                let style = hover_markdown_style(window, cx).base_text_style;
                let font = style.font();
                let color = style.color;
                let widest = details
                    .message
                    .lines()
                    .map(|line| {
                        let text: SharedString = line.to_string().into();
                        let run = gpui::TextRun {
                            len: text.len(),
                            font: font.clone(),
                            color,
                            background_color: None,
                            underline: None,
                            strikethrough: None,
                        };
                        window
                            .text_system()
                            .shape_line(text, ui_font_size, &[run], None)
                            .width
                    })
                    .fold(px(0.), Pixels::max);
                (widest + px(12.)).min(message_max_width)
            })
            .unwrap_or(px(0.));
        let boundary_notice = self
            .boundary
            .then(|| {
                shallow_boundary_notice(self.repository.clone(), self.workspace.clone(), window, cx)
            })
            .flatten();
        let header = self.render_header(avatar, cx);
        let stat = self.render_stat(cx);
        let actions = self.render_actions(cx);
        let changes = self.render_changes(cx);
        let scroll_handle = scroll_handle.clone();

        tooltip_container(cx, move |this, _| {
            this.occlude()
                .on_mouse_move(|_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    v_flex()
                        .min_w(gpui::rems(30.))
                        .child(header)
                        .children(stat)
                        .children(boundary_notice)
                        .child(
                            div()
                                .id("inline-blame-commit-message")
                                .track_scroll(&scroll_handle)
                                .py_1p5()
                                .w(message_width)
                                .max_w(message_max_width)
                                .max_h(message_max_height)
                                .overflow_y_scroll()
                                .child(message),
                        )
                        .child(actions)
                        .children(line_change)
                        .children(changes),
                )
        })
        .into_any_element()
    }

    fn render_header(&self, avatar: Option<AnyElement>, cx: &App) -> AnyElement {
        let colors = cx.theme().colors();
        let email: SharedString = self
            .author_email
            .trim_start_matches('<')
            .trim_end_matches('>')
            .to_string()
            .into();
        let local_offset = UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC);
        let now = OffsetDateTime::now_utc();
        let relative = time_format::format_localized_timestamp(
            self.commit_time,
            now,
            local_offset,
            time_format::TimestampFormat::Relative,
        );
        let absolute = time_format::format_localized_timestamp(
            self.commit_time,
            now,
            local_offset,
            time_format::TimestampFormat::Absolute,
        );

        h_flex()
            .pb_1()
            .gap_2()
            .overflow_x_hidden()
            .flex_wrap()
            .border_b_1()
            .border_color(colors.border_variant)
            .children(avatar)
            .child(
                div()
                    .id("commit-author")
                    .font_weight(gpui::FontWeight::BOLD)
                    .child(self.author_name.clone())
                    .when(!email.is_empty(), |this| {
                        let mailto = format!("mailto:{email}");
                        this.cursor_pointer()
                            .tooltip(Tooltip::text(email.clone()))
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                cx.open_url(&mailto);
                            })
                    }),
            )
            .child(
                h_flex()
                    .gap_1()
                    .text_color(colors.text_muted)
                    .child(
                        Icon::new(IconName::HistoryRerun)
                            .size(IconSize::Small)
                            .color(Color::Muted),
                    )
                    .child(relative)
                    .child(div().italic().child(format!("({absolute})"))),
            )
            .into_any_element()
    }

    fn render_stat(&self, cx: &App) -> Option<AnyElement> {
        let stat = self.stat.as_ref()?;
        let files = stat.files_changed();
        if files == 0 {
            return None;
        }
        let colors = cx.theme().colors();
        let status = cx.theme().status();
        let files_label: SharedString = if files == 1 {
            t!("1 file changed").to_string().into()
        } else {
            t!("{count} files changed")
                .replace("{count}", &files.to_string())
                .into()
        };
        let count_label = |count: usize, one: &str, many: &str| -> SharedString {
            if count == 1 {
                one.to_string().into()
            } else {
                many.replace("{count}", &count.to_string()).into()
            }
        };
        let additions = count_label(stat.additions, &t!("1 addition"), &t!("{count} additions"));
        let deletions = count_label(stat.deletions, &t!("1 deletion"), &t!("{count} deletions"));
        Some(
            h_flex()
                .py_1()
                .gap_2()
                .flex_wrap()
                .text_color(colors.text_muted)
                .child(
                    h_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_color(status.created)
                                .child(format!("+{}", stat.files_added)),
                        )
                        .child(
                            div()
                                .text_color(status.modified)
                                .child(format!("~{}", stat.files_modified)),
                        )
                        .child(
                            div()
                                .text_color(status.deleted)
                                .child(format!("-{}", stat.files_deleted)),
                        ),
                )
                .child(div().italic().child(format!("({files_label})")))
                .child(
                    h_flex()
                        .gap_1()
                        .child(div().text_color(status.created).child(additions))
                        .child(div().child(","))
                        .child(div().text_color(status.deleted).child(deletions)),
                )
                .into_any_element(),
        )
    }

    fn render_actions(&self, cx: &App) -> AnyElement {
        let pull_request = self
            .details
            .as_ref()
            .and_then(|details| details.pull_request.clone());
        let provider = self.details.as_ref().and_then(|details| {
            Some((
                details.remote.as_ref()?.host.name(),
                details.permalink.clone()?,
            ))
        });
        let remote_icon = provider
            .as_ref()
            .map(|(name, _)| ui::git_hosting_provider_icon(name.as_str()))
            .unwrap_or(IconName::GitBranch);
        let oid = self.sha.parse::<Oid>().ok();
        let blame_path = self
            .blame
            .as_ref()
            .and_then(|blame| RepoPath::new(&blame.filename).ok());
        let previous = self
            .blame
            .as_ref()
            .and_then(|blame| blame.previous_revision_target());
        let has_file_actions = blame_path.is_some() || previous.is_some();
        let sha = self.sha.clone();
        let repository = self.repository.clone();
        let workspace = self.workspace.clone();

        h_flex()
            .py_1()
            .gap_1()
            .flex_nowrap()
            .items_center()
            .border_t_1()
            .border_color(cx.theme().colors().border_variant)
            .children(commit_tag_chips(&self.refs, remote_icon, cx))
            .child(commit_sha_button(
                "commit-sha-button",
                sha.to_string(),
                Color::Muted,
                repository.clone(),
                workspace.clone(),
            ))
            .child(
                CopyButton::new("copy-commit-sha", sha.to_string()).tooltip_label(t!("Copy SHA")),
            )
            .when(has_file_actions, |this| this.child(Divider::vertical()))
            .when_some(blame_path, |this, path| {
                this.child(open_changes_button(
                    "open-changes-with-previous",
                    t!("Open Changes with Previous Revision"),
                    sha.to_string(),
                    path,
                    repository.clone(),
                    workspace.clone(),
                ))
            })
            .when_some(previous, |this, (revision, path)| {
                let repository = repository.clone();
                let workspace = workspace.clone();
                this.child(
                    IconButton::new("open-blame-prior", IconName::HistoryRerun)
                        .icon_size(IconSize::Small)
                        .icon_color(Color::Muted)
                        .tooltip(Tooltip::text(t!("Open Blame Prior to this Change")))
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            crate::blame_ui::open_buffer_blame_at_revision(
                                repository.clone(),
                                workspace.clone(),
                                path.clone(),
                                revision,
                                window,
                                cx,
                            );
                        }),
                )
            })
            .child(Divider::vertical())
            .when_some(oid, |this, oid| {
                let workspace = workspace.clone();
                this.child(
                    IconButton::new("reveal-in-git-panel", IconName::MagnifyingGlass)
                        .icon_size(IconSize::Small)
                        .icon_color(Color::Muted)
                        .tooltip(Tooltip::text(t!("Reveal in Git Panel")))
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            reveal_in_git_panel(oid, &workspace, window, cx);
                        }),
                )
            })
            .child({
                let sha = sha.to_string();
                IconButton::new("show-in-git-graph", IconName::GitGraph)
                    .icon_size(IconSize::Small)
                    .icon_color(Color::Muted)
                    .tooltip(Tooltip::text(t!("Show in Git Graph")))
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        show_in_git_graph(sha.clone(), &repository, &workspace, window, cx);
                    })
            })
            .when_some(provider, |this, (provider_name, url)| {
                this.child(
                    IconButton::new("view-on-provider", IconName::Globe)
                        .icon_size(IconSize::Small)
                        .icon_color(Color::Accent)
                        .tooltip(Tooltip::text(t!(
                            "View on {provider}",
                            provider = provider_name
                        )))
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            cx.open_url(url.as_str());
                        }),
                )
            })
            .when_some(pull_request, |this, pr| {
                this.child(Divider::vertical()).child(
                    Button::new(
                        "pull-request-button",
                        t!("PR #{number}", number = pr.number),
                    )
                    .color(Color::Accent)
                    .start_icon(
                        Icon::new(IconName::PullRequest)
                            .size(IconSize::Small)
                            .color(Color::Accent),
                    )
                    .tooltip(Tooltip::text(t!("Open Pull Request")))
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        cx.open_url(pr.url.as_str())
                    }),
                )
            })
            .into_any_element()
    }

    fn render_changes(&self, cx: &App) -> Option<AnyElement> {
        let blame = self.blame.as_ref()?;
        let (previous_sha, _) = blame.previous_sha_and_filename()?;
        let path = RepoPath::new(&blame.filename).ok()?;
        Some(
            h_flex()
                .pt_1()
                .gap_1()
                .items_center()
                .border_t_1()
                .border_color(cx.theme().colors().border_variant)
                .child(Label::new(t!("Changes")).color(Color::Muted))
                .child(commit_sha_button(
                    "changes-previous-sha",
                    previous_sha.to_string(),
                    Color::Accent,
                    self.repository.clone(),
                    self.workspace.clone(),
                ))
                .child(div().text_color(cx.theme().colors().text_muted).child("⟷"))
                .child(commit_sha_button(
                    "changes-current-sha",
                    self.sha.to_string(),
                    Color::Accent,
                    self.repository.clone(),
                    self.workspace.clone(),
                ))
                .child(Divider::vertical())
                .child(open_changes_button(
                    "open-changes",
                    t!("Open Changes"),
                    self.sha.to_string(),
                    path,
                    self.repository.clone(),
                    self.workspace.clone(),
                ))
                .into_any_element(),
        )
    }
}

fn commit_sha_button(
    id: &'static str,
    sha: String,
    color: Color,
    repository: Entity<Repository>,
    workspace: WeakEntity<Workspace>,
) -> Button {
    let short_sha = sha.get(..git::SHORT_SHA_LENGTH).unwrap_or(&sha).to_string();
    Button::new(id, short_sha)
        .color(color)
        .start_icon(
            Icon::new(IconName::GitCommit)
                .size(IconSize::Small)
                .color(Color::Muted),
        )
        .tooltip(Tooltip::text(t!("View Commit")))
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            CommitView::open(
                sha.clone(),
                repository.downgrade(),
                workspace.clone(),
                None,
                None,
                window,
                cx,
            );
        })
}

fn open_changes_button(
    id: &'static str,
    tooltip: SharedString,
    sha: String,
    path: RepoPath,
    repository: Entity<Repository>,
    workspace: WeakEntity<Workspace>,
) -> IconButton {
    IconButton::new(id, IconName::FileDiff)
        .icon_size(IconSize::Small)
        .icon_color(Color::Muted)
        .tooltip(Tooltip::text(tooltip))
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            CommitView::open(
                sha.clone(),
                repository.downgrade(),
                workspace.clone(),
                None,
                Some(path.clone()),
                window,
                cx,
            );
        })
}

fn reveal_in_git_panel(
    sha: Oid,
    workspace: &WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    workspace
        .update(cx, |workspace, cx| {
            if let Some(panel) = workspace.focus_panel::<crate::git_panel::GitPanel>(window, cx) {
                panel.update(cx, |panel, cx| panel.reveal_commit(sha, window, cx));
            }
        })
        .ok();
}

fn show_in_git_graph(
    sha: String,
    repository: &Entity<Repository>,
    workspace: &WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    let repo_id = repository.read(cx).id;
    workspace
        .update(cx, |workspace, cx| {
            let git_store = workspace.project().read(cx).git_store().clone();
            crate::git_graph::open_or_reuse_graph(
                workspace,
                repo_id,
                git_store,
                LogSource::All,
                Some(sha),
                window,
                cx,
            );
        })
        .ok();
}

fn blame_entry_timestamp(blame_entry: &BlameEntry, format: time_format::TimestampFormat) -> String {
    match blame_entry.author_offset_date_time() {
        Ok(timestamp) => {
            let local_offset = UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC);
            time_format::format_localized_timestamp(
                timestamp,
                time::OffsetDateTime::now_utc(),
                local_offset,
                format,
            )
        }
        Err(_) => t!("Error parsing date").to_string(),
    }
}

pub fn blame_entry_relative_timestamp(blame_entry: &BlameEntry) -> String {
    blame_entry_timestamp(blame_entry, time_format::TimestampFormat::Relative)
}

pub(crate) fn shallow_boundary_notice(
    repository: Entity<Repository>,
    workspace: WeakEntity<Workspace>,
    window: &Window,
    cx: &App,
) -> Option<impl IntoElement + use<>> {
    let unshallow_state = repository.read(cx).unshallow_state();
    if unshallow_state == UnshallowState::Unshallowed {
        return None;
    }
    let in_flight = unshallow_state == UnshallowState::InProgress;
    let avatar_width = CommitAvatar::rendered_size(rems(1.), window);
    let can_fetch = workspace.upgrade().is_some();
    Some(
        v_flex()
            .py_1()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().colors().border_variant)
            .child(
                h_flex()
                    .gap_2()
                    .items_start()
                    .child(
                        h_flex().w(avatar_width).justify_center().child(
                            Icon::new(IconName::Warning)
                                .size(IconSize::Small)
                                .color(Color::Warning),
                        ),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            Label::new(t!(
                                "Shallow clone boundary: earlier history is missing, so these lines may come from an older commit."
                            ))
                            .size(LabelSize::Small)
                            .line_height_style(LineHeightStyle::UiLabel),
                        ),
                    ),
            )
            .when(can_fetch, |this| {
                this.child(
                    h_flex()
                        .gap_2()
                        .child(div().w(avatar_width))
                        .child(
                            Button::new(
                                "fetch-unshallow",
                                if in_flight {
                                    t!("Fetching…")
                                } else {
                                    t!("Fetch Missing History")
                                },
                            )
                            .style(ButtonStyle::Outlined)
                            .label_size(LabelSize::Small)
                            .disabled(in_flight)
                            .tooltip(Tooltip::text(t!(
                                "Run `git fetch --unshallow` to download the full history"
                            )))
                            .on_click(move |_, window, cx| {
                                cx.stop_propagation();
                                fetch_unshallow(
                                    repository.clone(),
                                    workspace.clone(),
                                    window,
                                    cx,
                                )
                                .detach_and_log_err(cx);
                            }),
                        ),
                )
            }),
    )
}

pub(crate) fn fetch_unshallow(
    repository: Entity<Repository>,
    workspace: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Task<Result<()>> {
    if repository.read(cx).unshallow_state() != UnshallowState::Idle {
        return Task::ready(Ok(()));
    }
    let askpass = {
        let workspace = workspace.clone();
        let window_handle = window.window_handle();
        AskPassDelegate::new_with_cancellation(
            &mut cx.to_async(),
            move |prompt, tx, cancellation, cx| {
                window_handle
                    .update(cx, |_, window, cx| {
                        workspace
                            .update(cx, |workspace, cx| {
                                workspace.toggle_modal(window, cx, |window, cx| {
                                    AskPassModal::new(
                                        "git fetch --unshallow".into(),
                                        prompt.into(),
                                        tx,
                                        cancellation,
                                        window,
                                        cx,
                                    )
                                });
                            })
                            .ok();
                    })
                    .ok();
            },
        )
    };
    let fetch = repository.update(cx, |repository, cx| repository.fetch_unshallow(askpass, cx));
    window.refresh();
    window.spawn(cx, async move |cx| {
        let result = match fetch.await {
            Ok(result) => result,
            Err(canceled) => Err(anyhow::Error::from(canceled)),
        };
        cx.update(|window, cx| {
            window.refresh();
            let Some(workspace) = workspace.upgrade() else {
                return Ok(());
            };
            match result {
                Ok(_) => {
                    workspace.update(cx, |workspace, cx| {
                        let toast = StatusToast::new(
                            t!("Fetched the missing commit history"),
                            cx,
                            |this, _| {
                                this.icon(
                                    Icon::new(IconName::GitBranch)
                                        .size(IconSize::Small)
                                        .color(Color::Muted),
                                )
                            },
                        );
                        workspace.toggle_status_toast(toast, cx);
                    });
                    Ok(())
                }
                Err(error) => {
                    show_error_toast(workspace, "fetch --unshallow", error, cx);
                    Err(anyhow::anyhow!("git fetch --unshallow failed"))
                }
            }
        })?
    })
}
