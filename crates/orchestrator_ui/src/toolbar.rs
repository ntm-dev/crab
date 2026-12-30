//! The column in the top right corner of a diagram: the toolbar (undo and redo, "Run" ("Stop"
//! while a run is going), "Follow live" (see [`crate::follow`]), "Results" once the diagram has
//! run (see [`crate::results`]), "Add node", "Fit view", "Auto layout", and the gear that opens
//! the settings; "Run", "Follow live", "Add node", "Fit view" and "Auto layout" only once the
//! diagram has a node; only "Results" and "Fit view" while a past run is looked at, with the
//! strip that leads back to editing under it), and under it the message of a refused connection
//! or run. Each part occludes the diagram, so a press on it neither pans nor changes the
//! selection; the gaps between them do not.
//!
//! Beside the diagram is the sidebar with the settings (see [`crate::appearance`]) or the
//! inspector of the selection.

use crate::{
    chrome,
    edit::Selection,
    style::{
        CONTROL_SEPARATOR_WIDTH, CONTROLS_MARGIN, INSPECTOR_PADDING, Palette, SIDEBAR_WIDTH,
        TOOLBAR_PADDING,
    },
    view::DiagramView,
};
use gpui::{
    Context, CursorStyle, MouseButton, MouseDownEvent, Pixels, ScrollHandle, Stateful, Window,
};
use i18n::t;
use ui::{Tooltip, prelude::*};

/// The least and the most the sidebar can be dragged to.
const SIDEBAR_MIN_WIDTH: f32 = 260.;
const SIDEBAR_MAX_WIDTH: f32 = 720.;
/// The least of the diagram dragging the sidebar leaves beside it.
const CANVAS_MIN_WIDTH: f32 = 320.;
/// How far over and under its left edge a press starts resizing the sidebar.
const RESIZE_GRIP: f32 = 6.;
/// The room the sidebar keeps for its scrollbar, on top of the panel's own padding.
pub(crate) const SIDEBAR_SCROLL_ROOM: f32 = 6.;

/// The sidebar's state, kept while the diagram view lives.
#[derive(Default)]
pub(crate) struct Sidebar {
    /// Its width once dragged; [`SIDEBAR_WIDTH`] until then.
    width: Option<f32>,
    /// While its left edge is dragged: where the pointer was at the press, and the width then.
    resizing: Option<(f32, f32)>,
    pub(crate) scroll: ScrollHandle,
    /// What it showed when last drawn, to start at the top of something else.
    shown: Option<SidebarContent>,
}

#[derive(Clone, PartialEq)]
enum SidebarContent {
    Settings,
    Schedule,
    Selection(Selection),
    Subagent(String),
}

impl Sidebar {
    pub(crate) fn width(&self) -> f32 {
        self.width.unwrap_or(SIDEBAR_WIDTH)
    }

    pub(crate) fn is_resizing(&self) -> bool {
        self.resizing.is_some()
    }

    pub(crate) fn start_resize(&mut self, pointer: gpui::Point<Pixels>) {
        self.resizing = Some((f32::from(pointer.x), self.width()));
    }

    /// Follows the pointer dragging the left edge, leaving the diagram beside it, `canvas` wide
    /// now, at least [`CANVAS_MIN_WIDTH`]. Returns whether the width changed.
    pub(crate) fn resize_to(&mut self, pointer: gpui::Point<Pixels>, canvas: Pixels) -> bool {
        let Some((from, width)) = self.resizing else {
            return false;
        };
        let current = self.width();
        let most = (f32::from(canvas) + current - CANVAS_MIN_WIDTH)
            .clamp(SIDEBAR_MIN_WIDTH, SIDEBAR_MAX_WIDTH);
        let width = (width + from - f32::from(pointer.x)).clamp(SIDEBAR_MIN_WIDTH, most);
        if width == current {
            return false;
        }
        self.width = Some(width);
        true
    }

    /// Returns whether it was being resized.
    pub(crate) fn end_resize(&mut self) -> bool {
        self.resizing.take().is_some()
    }
}

/// The left edge of a sidebar, where a press starts resizing it.
pub(crate) fn sidebar_grip(selector: &'static str) -> Div {
    div()
        .debug_selector(move || selector.into())
        .absolute()
        .top_0()
        .bottom_0()
        .left(px(-RESIZE_GRIP / 2.))
        .w(px(RESIZE_GRIP))
        .cursor(CursorStyle::ResizeColumn)
}

/// The box the buttons over a diagram are in.
pub(crate) fn toolbar_box(palette: &Palette) -> Div {
    h_flex()
        // Beside a wide sidebar the buttons take a second row.
        .flex_wrap()
        .justify_end()
        .occlude()
        .p(px(TOOLBAR_PADDING))
        .gap(px(TOOLBAR_PADDING))
        .bg(palette.controls_background)
        .border(px(CONTROL_SEPARATOR_WIDTH))
        .border_color(palette.controls_separator)
}

pub(crate) fn follow_button(following: bool, tooltip: SharedString) -> Button {
    Button::new("diagram-follow", t!("Follow live"))
        .label_size(LabelSize::Small)
        .start_icon(Icon::new(IconName::Crosshair).size(IconSize::Small))
        .toggle_state(following)
        .tooltip(Tooltip::text(tooltip))
}

pub(crate) fn fit_view_button() -> Button {
    Button::new("diagram-fit-view", t!("Fit view"))
        .label_size(LabelSize::Small)
        .start_icon(Icon::new(IconName::Maximize).size(IconSize::Small))
}

/// `viewing`: a past run is looked at, so the buttons that edit or run the diagram are left
/// out. `has_nodes`: there is something for "Fit view" to fit. `results`: whether the results
/// drawer is open, or `None` for a diagram that never ran. `schedule`: when the diagram runs by
/// itself next.
fn render_toolbar(
    palette: &Palette,
    (settings_open, schedule_open, schedule): (bool, bool, Option<u64>),
    (can_undo, can_redo): (bool, bool),
    (viewing, has_nodes): (bool, bool),
    (running, following): (bool, bool),
    (results, subagents): (Option<bool>, Option<bool>),
    cx: &mut Context<DiagramView>,
) -> Div {
    let subagents = subagents.map(|shown| {
        Button::new("diagram-subagents", t!("Subagents"))
            .label_size(LabelSize::Small)
            .start_icon(Icon::new(IconName::AgentBot).size(IconSize::Small))
            .toggle_state(shown)
            .tooltip(Tooltip::text(if shown {
                t!("Hide the subagents each node started")
            } else {
                t!("Show the subagents each node started")
            }))
            .on_click(cx.listener(|view, _, _, cx| view.toggle_subagents(cx)))
    });
    let results = results.map(|open| {
        Button::new("diagram-results", t!("Results"))
            .label_size(LabelSize::Small)
            .start_icon(Icon::new(IconName::Table).size(IconSize::Small))
            .toggle_state(open)
            .tooltip(Tooltip::text(t!("When each task ran, and what failed")))
            .on_click(cx.listener(|view, _, _, cx| view.toggle_drawer(cx)))
    });
    // On while the view follows runs; it can be turned on before a run starts.
    let follow = follow_button(following, t!("Keep the running tasks in view"))
        .on_click(cx.listener(|view, _, _, cx| view.toggle_follow(cx)));
    let undo = Button::new("diagram-undo", t!("Undo"))
        .label_size(LabelSize::Small)
        .start_icon(Icon::new(IconName::Undo).size(IconSize::Small))
        .disabled(!can_undo)
        .on_click(cx.listener(|view, _, window, cx| {
            window.focus(&view.focus_handle, cx);
            view.undo(cx)
        }));
    let redo = Button::new("diagram-redo", t!("Redo"))
        .label_size(LabelSize::Small)
        .start_icon(Icon::new(IconName::Redo).size(IconSize::Small))
        .disabled(!can_redo)
        .on_click(cx.listener(|view, _, window, cx| {
            window.focus(&view.focus_handle, cx);
            view.redo(cx)
        }));
    // While a run goes, "Run" gives way to "Stop", which asks first.
    let (run, run_selector) = if running {
        (
            Button::new("diagram-stop", t!("Stop"))
                .label_size(LabelSize::Small)
                .start_icon(
                    Icon::new(IconName::Stop)
                        .size(IconSize::Small)
                        .color(Color::Error),
                )
                .on_click(cx.listener(|view, _, window, cx| view.confirm_stop(window, cx))),
            "diagram-stop",
        )
    } else {
        (
            Button::new("diagram-run", t!("Run"))
                .label_size(LabelSize::Small)
                .start_icon(Icon::new(IconName::PlayFilled).size(IconSize::Small))
                .on_click(cx.listener(|view, _, window, cx| view.run_diagram(window, cx))),
            "diagram-run",
        )
    };
    let add_node = Button::new("diagram-add-node", t!("Add node"))
        .label_size(LabelSize::Small)
        .start_icon(Icon::new(IconName::Plus).size(IconSize::Small))
        .on_click(cx.listener(|view, _, _, cx| view.add_node(cx)));
    let fit_view =
        fit_view_button().on_click(cx.listener(|view, _, _, cx| view.fit_to_window(cx)));
    let auto_layout = Button::new("diagram-auto-layout", t!("Auto layout"))
        .label_size(LabelSize::Small)
        .start_icon(Icon::new(IconName::Layout).size(IconSize::Small))
        .on_click(cx.listener(|view, _, _, cx| view.auto_layout(cx)));
    let schedule_label = schedule.map_or_else(
        || t!("Schedule"),
        |next| orchestrator::schedule::clock_label(next, orchestrator::now_ms()).into(),
    );
    let schedule = Button::new("diagram-schedule-open", schedule_label)
        .label_size(LabelSize::Small)
        .start_icon(
            Icon::new(IconName::Clock)
                .size(IconSize::Small)
                .color(if schedule.is_some() {
                    Color::Accent
                } else {
                    Color::Default
                }),
        )
        .toggle_state(schedule_open)
        .tooltip(Tooltip::text(t!("Run this workflow by itself at a set time")))
        .on_click(cx.listener(|view, _, window, cx| {
            window.focus(&view.focus_handle, cx);
            view.toggle_schedule(cx)
        }));
    let settings = IconButton::new("diagram-settings", IconName::Settings)
        .icon_size(IconSize::Small)
        .toggle_state(settings_open)
        .tooltip(Tooltip::text(t!("Agent workflow settings")))
        .on_click(cx.listener(|view, _, window, cx| {
            // Focus the diagram, so `Escape` reaches it and closes the settings.
            window.focus(&view.focus_handle, cx);
            view.toggle_settings(cx)
        }));
    let editing = !viewing;
    toolbar_box(palette)
        .debug_selector(|| "diagram-toolbar".into())
        .when(editing, |toolbar| {
            toolbar
                .child(div().debug_selector(|| "diagram-undo".into()).child(undo))
                .child(div().debug_selector(|| "diagram-redo".into()).child(redo))
        })
        .when(editing && has_nodes, |toolbar| {
            toolbar
                .child(div().debug_selector(move || run_selector.into()).child(run))
                .child(
                    div()
                        .debug_selector(|| "diagram-schedule-open".into())
                        .child(schedule),
                )
        })
        .when(editing && has_nodes, |toolbar| {
            toolbar.child(
                div()
                    .debug_selector(|| "diagram-follow".into())
                    .child(follow),
            )
        })
        .when_some(results, |toolbar, results| {
            toolbar.child(
                div()
                    .debug_selector(|| "diagram-results".into())
                    .child(results),
            )
        })
        .when_some(subagents, |toolbar, subagents| {
            toolbar.child(
                div()
                    .debug_selector(|| "diagram-subagents".into())
                    .child(subagents),
            )
        })
        // An empty diagram offers "Add node" in its middle instead, over its hint.
        .when(editing && has_nodes, |toolbar| {
            toolbar.child(
                div()
                    .debug_selector(|| "diagram-add-node".into())
                    .child(add_node),
            )
        })
        .when(has_nodes, |toolbar| {
            toolbar.child(
                div()
                    .debug_selector(|| "diagram-fit-view".into())
                    .child(fit_view),
            )
        })
        .when(editing && has_nodes, |toolbar| {
            toolbar.child(
                div()
                    .debug_selector(|| "diagram-auto-layout".into())
                    .child(auto_layout),
            )
        })
        .when(editing, |toolbar| {
            toolbar.child(
                div()
                    .debug_selector(|| "diagram-settings-button".into())
                    .child(settings),
            )
        })
}

impl DiagramView {
    pub(crate) fn render_side(&self, palette: &Palette, cx: &mut Context<Self>) -> Div {
        let message = self.message().cloned().map(|message| {
            div()
                .debug_selector(|| "diagram-connect-message".into())
                .occlude()
                .p(px(TOOLBAR_PADDING))
                .bg(palette.controls_background)
                .border(px(CONTROL_SEPARATOR_WIDTH))
                .border_color(palette.controls_separator)
                .child(
                    Label::new(message)
                        .size(LabelSize::Small)
                        .color(Color::Error),
                )
        });
        v_flex()
            .absolute()
            .top(px(CONTROLS_MARGIN))
            .left(px(CONTROLS_MARGIN))
            .right(px(CONTROLS_MARGIN))
            .items_end()
            .gap(px(TOOLBAR_PADDING))
            .child(render_toolbar(
                palette,
                (
                    self.editing.settings_open,
                    self.editing.schedule.open,
                    self.editing
                        .schedule
                        .saved
                        .as_ref()
                        .and_then(|saved| saved.next),
                ),
                (self.can_undo(), self.can_redo()),
                (self.viewing(), !self.drawn().nodes.is_empty()),
                (self.can_follow(cx), self.following()),
                (
                    (self.has_history() || self.drawer_open()).then(|| self.drawer_open()),
                    // Only a run has subagents.
                    self.run_handle().map(|_| self.shows_subagents()),
                ),
                cx,
            ))
            .children(self.render_viewing_banner(palette, cx))
            .children(self.render_pause_banner(palette, cx))
            .children(message)
    }

    /// Scrolls the sidebar back to the top when what it shows changes.
    pub(crate) fn sync_sidebar(&mut self) {
        let shown = if self.editing.settings_open {
            Some(SidebarContent::Settings)
        } else if self.editing.schedule.open {
            Some(SidebarContent::Schedule)
        } else if let Some(id) = self.picked_subagent() {
            Some(SidebarContent::Subagent(id.to_string()))
        } else {
            self.selection().cloned().map(SidebarContent::Selection)
        };
        let sidebar = &mut self.editing.sidebar;
        if sidebar.shown != shown {
            sidebar.shown = shown;
            sidebar.scroll.set_offset(Default::default());
        }
    }

    /// Closes the sidebar whatever it shows: the settings, and the inspector with the selection
    /// it is of.
    pub(crate) fn close_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_settings(cx);
        self.select(None, cx);
        window.focus(&self.focus_handle, cx);
    }

    fn start_sidebar_resize(
        &mut self,
        event: &MouseDownEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editing.sidebar.start_resize(event.position);
        cx.stop_propagation();
        cx.notify();
    }

    fn resize_sidebar(&mut self, pointer: gpui::Point<Pixels>, cx: &mut Context<Self>) {
        let canvas = self.bounds.get().size.width;
        if self.editing.sidebar.resize_to(pointer, canvas) {
            cx.notify();
        }
    }

    fn end_sidebar_resize(&mut self, cx: &mut Context<Self>) {
        if self.editing.sidebar.end_resize() {
            cx.notify();
        }
    }

    /// The column beside the diagram, while the settings or an inspector are open: its title
    /// and the button that closes it, and the panel under them, which scrolls. Its left edge can
    /// be dragged.
    pub(crate) fn render_sidebar(
        &self,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let panel = self
            .render_settings(palette, cx)
            .or_else(|| self.render_schedule(palette, cx))
            .or_else(|| self.render_subagent_details(palette, window, cx))
            .or_else(|| self.render_inspector(palette, window, cx))
            .or_else(|| self.render_edge_inspector(palette, cx))?;
        let title = if self.editing.settings_open {
            t!("Agent workflow settings")
        } else if self.editing.schedule.open {
            t!("Schedule")
        } else if self.picked_subagent().is_some() {
            t!("Subagent details")
        } else if self.selected().is_some() {
            t!("Node")
        } else {
            t!("Arrow")
        };
        let header = h_flex()
            .debug_selector(|| "diagram-sidebar-title".into())
            .flex_none()
            .h(px(chrome::TAB_HEIGHT))
            .justify_between()
            .px(px(INSPECTOR_PADDING))
            .border_b(px(CONTROL_SEPARATOR_WIDTH))
            .border_color(palette.controls_separator)
            .child(Label::new(title).size(LabelSize::Small).truncate())
            .child(
                div()
                    .debug_selector(|| "diagram-sidebar-close".into())
                    .child(
                        IconButton::new("diagram-sidebar-close", IconName::Close)
                            .icon_size(IconSize::Small)
                            .tooltip(Tooltip::text(t!("Close")))
                            .on_click(
                                cx.listener(|view, _, window, cx| view.close_sidebar(window, cx)),
                            ),
                    ),
            );
        let sidebar = &self.editing.sidebar;
        let body = chrome::scrolled(
            "diagram-sidebar-scrollbar",
            div()
                .id("diagram-sidebar-body")
                .debug_selector(|| "diagram-sidebar-body".into())
                .pr(px(SIDEBAR_SCROLL_ROOM))
                .child(panel),
            &sidebar.scroll,
            window,
            cx,
        );
        let grip = sidebar_grip("diagram-sidebar-resize")
            .on_mouse_down(MouseButton::Left, cx.listener(Self::start_sidebar_resize));
        let resizing = sidebar.is_resizing().then(|| {
            chrome::follow_drag(
                cx.entity().downgrade(),
                Self::resize_sidebar,
                Self::end_sidebar_resize,
            )
        });
        Some(
            v_flex()
                .id("diagram-sidebar")
                .debug_selector(|| "diagram-sidebar".into())
                .relative()
                .occlude()
                .flex_none()
                .w(px(sidebar.width()))
                .h_full()
                .bg(palette.controls_background)
                .border_l(px(CONTROL_SEPARATOR_WIDTH))
                .border_color(palette.controls_separator)
                .child(header)
                .child(div().flex_1().min_h_0().child(body))
                .child(grip)
                .children(resizing),
        )
    }
}
