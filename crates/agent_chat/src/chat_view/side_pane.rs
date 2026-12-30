use super::{ChatView, SubagentRef, attachments, links::FileTarget};
use crate::{ChatDetails, chat_style::hairline};
use editor::Editor;
use gpui::{
    Animation, AnimationExt as _, AnyElement, AnyView, App, Context, CursorStyle, DispatchPhase,
    Entity, FocusHandle, Focusable, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ParentElement, SharedString, Styled, Task, Window, canvas, ease_out_quint, px,
};
use i18n::t;
use std::time::Duration;
use theme::ActiveTheme as _;
use ui::{Icon, IconButton, IconName, IconSize, Label, LabelSize, Tooltip, prelude::*};
use util::ResultExt as _;

const SLIDE_IN: Duration = Duration::from_millis(220);
const WIDTH_FRACTION: f32 = 0.5;
const MIN_WIDTH: f32 = 380.;
const FALLBACK_AVAILABLE_WIDTH: f32 = 960.;
const HEADER_HEIGHT: f32 = 36.;
/// The width of the details of the chat until they are dragged, and the least of it.
const DETAILS_WIDTH: f32 = 340.;
const DETAILS_MIN_WIDTH: f32 = 260.;
/// The least of the chat they leave beside them.
const DETAILS_CHAT_MIN_WIDTH: f32 = 380.;
const DETAILS_GRIP: f32 = 6.;

pub(super) enum SidePaneContent {
    Subagent {
        subagent: SubagentRef,
        view: Entity<ChatView>,
    },
    File {
        target: FileTarget,
        editor: Entity<Editor>,
    },
    /// What the chat's agent and its subagents did (see [`crate::ChatDetails`]).
    Details { view: AnyView },
}

impl SidePaneContent {
    /// `None` for one that is only looked at: the focus stays in the message box.
    fn focus_handle(&self, cx: &App) -> Option<FocusHandle> {
        match self {
            SidePaneContent::Subagent { view, .. } => Some(view.focus_handle(cx)),
            SidePaneContent::File { editor, .. } => Some(editor.focus_handle(cx)),
            SidePaneContent::Details { .. } => None,
        }
    }
}

pub(super) struct SidePane {
    content: SidePaneContent,
    opening: usize,
    /// While its left edge is dragged: where the pointer was at the press, and the width then.
    resizing: Option<(f32, f32)>,
}

impl ChatView {
    pub(super) fn side_pane_content(&self) -> Option<&SidePaneContent> {
        self.side_pane.as_ref().map(|pane| &pane.content)
    }

    fn show_in_side_pane(
        &mut self,
        content: SidePaneContent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let opening = match &self.side_pane {
            Some(pane) => pane.opening,
            None => {
                self.side_pane_openings += 1;
                self.side_pane_openings
            }
        };
        if let Some(focus_handle) = content.focus_handle(cx) {
            window.focus(&focus_handle, cx);
        }
        self.side_pane = Some(SidePane {
            content,
            opening,
            resizing: None,
        });
        cx.notify();
    }

    pub(super) fn shows_details(&self) -> bool {
        matches!(self.side_pane_content(), Some(SidePaneContent::Details { .. }))
    }

    pub(super) fn toggle_details(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.shows_details() {
            self.close_side_pane(window, cx);
            return;
        }
        if let Some(view) = self.make_details(cx) {
            // What it takes the place of can have the focus.
            self.close_side_pane(window, cx);
            self.show_in_side_pane(SidePaneContent::Details { view }, window, cx);
        }
    }

    fn make_details(&self, cx: &mut App) -> Option<AnyView> {
        let make = cx.try_global::<ChatDetails>()?.0;
        let languages = self.project.read(cx).languages().clone();
        let chat = self.session.read(cx).metadata().id.clone();
        make(languages, &chat, self.workspace.clone(), cx)
    }

    /// Makes the details again, if they are open, for the workspace the chat is in now: they
    /// open files in it.
    pub(super) fn remake_details(&mut self, cx: &mut App) {
        if !self.shows_details() {
            return;
        }
        let made = self.make_details(cx);
        if let Some((pane, view)) = self.side_pane.as_mut().zip(made) {
            pane.content = SidePaneContent::Details { view };
        }
    }

    /// The details leave the chat room to be read, and take its place where there is none.
    fn details_width(&self, available: f32) -> f32 {
        let most = available - DETAILS_CHAT_MIN_WIDTH;
        if most < DETAILS_MIN_WIDTH {
            return available;
        }
        self.details_width
            .unwrap_or(DETAILS_WIDTH)
            .clamp(DETAILS_MIN_WIDTH, most)
    }

    #[cfg(test)]
    pub(super) fn details_width_for_test(&self) -> f32 {
        self.details_width(self.available_width())
    }

    fn available_width(&self) -> f32 {
        self.root_bounds
            .get()
            .map_or(FALLBACK_AVAILABLE_WIDTH, |bounds| {
                f32::from(bounds.size.width)
            })
    }

    fn resize_details(&mut self, pointer: f32, cx: &mut Context<Self>) {
        let Some((from, width)) = self.side_pane.as_ref().and_then(|pane| pane.resizing) else {
            return;
        };
        let available = self.available_width();
        let before = self.details_width(available);
        self.details_width = Some(width + from - pointer);
        let width = self.details_width(available);
        self.details_width = Some(width);
        if width != before {
            cx.notify();
        }
    }

    /// The left edge of the details, which can be dragged.
    fn render_details_grip(&self, width: f32, cx: &Context<Self>) -> impl IntoElement {
        let is_resizing = self
            .side_pane
            .as_ref()
            .is_some_and(|pane| pane.resizing.is_some());
        let view = cx.entity().downgrade();
        let follow = is_resizing.then(|| {
            canvas(
                |_, _, _| {},
                move |_, _, window, _| {
                    let moving = view.clone();
                    window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                        if phase == DispatchPhase::Bubble {
                            moving
                                .update(cx, |view, cx| {
                                    view.resize_details(f32::from(event.position.x), cx)
                                })
                                .ok();
                        }
                    });
                    window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                        if phase == DispatchPhase::Bubble && event.button == MouseButton::Left {
                            view.update(cx, |view, cx| {
                                if let Some(pane) = &mut view.side_pane {
                                    pane.resizing = None;
                                }
                                cx.notify();
                            })
                            .ok();
                        }
                    });
                },
            )
            .absolute()
            .size_full()
        });
        div()
            .debug_selector(|| "agent-chat-details-resize".into())
            .absolute()
            .top_0()
            .bottom_0()
            .left_0()
            .w(px(DETAILS_GRIP))
            .cursor(CursorStyle::ResizeColumn)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    if let Some(pane) = &mut this.side_pane {
                        pane.resizing = Some((f32::from(event.position.x), width));
                    }
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .children(follow)
    }

    pub(super) fn open_subagent_in_side_pane(
        &mut self,
        subagent: SubagentRef,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.docked {
            self.open_subagent_in_tab(subagent, window, cx);
            return;
        }
        if let Some(SidePaneContent::Subagent {
            subagent: open,
            view,
        }) = self.side_pane_content()
            && open.id == subagent.id
        {
            window.focus(&view.focus_handle(cx), cx);
            return;
        }
        self._side_pane_load = Task::ready(());
        let session = self.session.clone();
        let store = self.store.clone();
        let project = self.project.clone();
        let workspace = self.workspace.clone();
        let host = cx.entity().downgrade();
        let view = cx.new(|cx| {
            let mut view = ChatView::build(
                session,
                Some(subagent.clone()),
                store,
                project,
                workspace,
                window,
                cx,
            );
            view.host = Some(host);
            view
        });
        self.show_in_side_pane(SidePaneContent::Subagent { subagent, view }, window, cx);
    }

    pub(super) fn open_file_in_side_pane(
        &mut self,
        target: FileTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if attachments::is_image_path(&target.path) {
            self.open_image(target.path, window, cx);
            return;
        }
        if self.docked {
            self.open_file_in_tab(target, window, cx);
            return;
        }
        if let Some(SidePaneContent::File {
            target: open,
            editor,
        }) = self.side_pane_content()
            && open.path == target.path
        {
            let editor = editor.clone();
            editor.update(cx, |editor, cx| {
                if let Some(line) = target.line {
                    editor.go_to_singleton_buffer_point(
                        language::Point::new(line.saturating_sub(1), 0),
                        window,
                        cx,
                    );
                }
            });
            window.focus(&editor.focus_handle(cx), cx);
            self._side_pane_load = Task::ready(());
            return;
        }
        let opening = self.project.update(cx, |project, cx| {
            project.open_local_buffer(&target.path, cx)
        });
        let project = self.project.clone();
        self._side_pane_load = cx.spawn_in(window, async move |this, cx| {
            let Some(buffer) = opening.await.log_err() else {
                this.update_in(cx, |this, window, cx| {
                    this.open_file_in_tab(target, window, cx)
                })
                .log_err();
                return;
            };
            this.update_in(cx, |this, window, cx| {
                let editor = cx.new(|cx| {
                    let mut editor = Editor::for_buffer(buffer, Some(project), window, cx);
                    editor.set_read_only(true);
                    editor.set_show_code_actions(false, cx);
                    editor.set_show_runnables(false, cx);
                    editor.set_show_breakpoints(false, cx);
                    editor.set_show_bookmarks(false, cx);
                    editor.set_gutter_matches_text_background(true, cx);
                    if let Some(line) = target.line {
                        editor.go_to_singleton_buffer_point(
                            language::Point::new(line.saturating_sub(1), 0),
                            window,
                            cx,
                        );
                    }
                    editor
                });
                this.show_in_side_pane(SidePaneContent::File { target, editor }, window, cx);
            })
            .log_err();
        });
    }

    pub(super) fn close_side_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self._side_pane_load = Task::ready(());
        let Some(pane) = self.side_pane.take() else {
            return;
        };
        if pane
            .content
            .focus_handle(cx)
            .is_some_and(|focus_handle| focus_handle.contains_focused(window, cx))
        {
            window.focus(&self.focus_handle(cx), cx);
        }
        cx.notify();
    }

    pub(super) fn move_side_pane_to_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self._side_pane_load = Task::ready(());
        let Some(pane) = self.side_pane.take() else {
            return;
        };
        match pane.content {
            SidePaneContent::Subagent { subagent, .. } => {
                self.open_subagent_in_tab(subagent, window, cx)
            }
            SidePaneContent::File { target, .. } => self.open_file_in_tab(target, window, cx),
            SidePaneContent::Details { .. } => {}
        }
        cx.notify();
    }

    pub(super) fn track_root_bounds(&self) -> impl IntoElement {
        let root_bounds = self.root_bounds.clone();
        let pane_open = self.side_pane.is_some();
        canvas(
            move |bounds, window, _| {
                let resized = root_bounds
                    .get()
                    .is_some_and(|previous| previous.size.width != bounds.size.width);
                root_bounds.set(Some(bounds));
                // The chat is laid out at the width measured last frame, so catch up after a resize.
                if pane_open && resized {
                    window.request_animation_frame();
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full()
    }

    pub(super) fn render_with_side_pane(&self, chat: AnyElement, cx: &Context<Self>) -> AnyElement {
        let Some(pane) = self.side_pane.as_ref() else {
            return chat;
        };
        let background = cx.theme().colors().editor_background;
        let available = self.available_width();
        let is_details = self.shows_details();
        let width = if is_details {
            self.details_width(available)
        } else {
            (available * WIDTH_FRACTION).max(MIN_WIDTH).min(available)
        };
        // A file's folder, or a subagent's model.
        let (icon, title, detail, body): (_, SharedString, Option<SharedString>, AnyElement) =
            match &pane.content {
                SidePaneContent::Subagent { subagent, view } => (
                    IconName::AgentBot,
                    subagent.title.clone(),
                    self.subagent_model(&subagent.id, subagent.asked_model.as_deref(), cx),
                    view.clone().into_any_element(),
                ),
                SidePaneContent::File { target, editor } => {
                    let cwd = &self.session.read(cx).metadata().cwd;
                    let shown = target.path.strip_prefix(cwd).unwrap_or(&target.path);
                    (
                        IconName::File,
                        shown
                            .file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_default()
                            .into(),
                        shown
                            .parent()
                            .filter(|parent| !parent.as_os_str().is_empty())
                            .map(|parent| parent.to_string_lossy().into_owned().into()),
                        editor.clone().into_any_element(),
                    )
                }
                SidePaneContent::Details { view } => (
                    IconName::ListTree,
                    t!("Details"),
                    None,
                    view.clone().into_any_element(),
                ),
            };
        let header = h_flex()
            .h(px(HEADER_HEIGHT))
            .flex_none()
            .gap(px(8.))
            .pl(px(12.))
            .pr(px(6.))
            .bg(background)
            .border_b_1()
            .border_color(hairline(0.07, cx))
            .child(Icon::new(icon).size(IconSize::Small).color(Color::Muted))
            .child(
                h_flex()
                    .min_w_0()
                    .flex_1()
                    .gap(px(6.))
                    .child(
                        Label::new(title)
                            .size(LabelSize::Small)
                            .single_line()
                            .truncate(),
                    )
                    .children(detail.map(|detail| {
                        Label::new(detail)
                            .size(LabelSize::Small)
                            .color(Color::Muted)
                            .single_line()
                            .truncate()
                    })),
            )
            .when(!is_details, |header| {
                header.child(
                    IconButton::new("agent-side-pane-open-in-tab", IconName::Maximize)
                        .icon_size(IconSize::Small)
                        .tooltip(Tooltip::text(t!("Open in Tab")))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.move_side_pane_to_tab(window, cx)
                        })),
                )
            })
            .child(
                IconButton::new("agent-side-pane-close", IconName::Close)
                    .icon_size(IconSize::Small)
                    .tooltip(Tooltip::text(t!("Close")))
                    .on_click(cx.listener(|this, _, window, cx| this.close_side_pane(window, cx))),
            );
        // Where the details take the chat's place there is nothing to give room to.
        let grip = (is_details && width < available).then(|| self.render_details_grip(width, cx));
        let pane = div()
            .id("agent-side-pane")
            .debug_selector(|| "agent-side-pane".into())
            .relative()
            .key_context("AgentSidePane")
            .on_action(
                cx.listener(|this, _: &menu::Cancel, window, cx| this.close_side_pane(window, cx)),
            )
            .h_full()
            .flex_none()
            .overflow_hidden()
            .border_l_1()
            .border_color(hairline(0.08, cx))
            .child(
                v_flex()
                    .h_full()
                    .w(px(width))
                    .child(header)
                    .child(div().flex_1().min_h_0().child(body)),
            )
            .children(grip)
            .with_animation(
                ("agent-side-pane-slide", pane.opening),
                Animation::new(SLIDE_IN).with_easing(ease_out_quint()),
                move |this, delta| this.w(px(width * delta)),
            );
        // The chat takes its final width at once, so the slide doesn't rewrap it every frame.
        h_flex()
            .size_full()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_hidden()
                    .bg(background)
                    .child(
                        v_flex()
                            .h_full()
                            .w(px((available - width).max(0.)))
                            .child(chat),
                    ),
            )
            .child(pane)
            .into_any_element()
    }
}
