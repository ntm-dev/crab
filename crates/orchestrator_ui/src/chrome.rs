//! Parts the results drawer and the sidebar share: rounded tabs, count badges, scrollbars that
//! stay in sight, and following the pointer while an edge is dragged.

use crate::{
    style::{CONTROL_SEPARATOR_WIDTH, Palette},
    view::DiagramView,
};
use gpui::{
    Context, DispatchPhase, ElementId, MouseButton, MouseMoveEvent, MouseUpEvent, Pixels,
    ScrollHandle, Stateful, WeakEntity, Window, canvas,
};
use ui::{ScrollAxes, ScrollableHandle, Scrollbars, WithScrollbar, prelude::*};

pub(crate) const TAB_HEIGHT: f32 = 30.;
/// How round the selected tab's corners are, and how far its feet flare out past its sides.
pub(crate) const TAB_RADIUS: f32 = 8.;

/// How a [`tab`] stands in its strip.
pub(crate) struct TabLook {
    pub(crate) selected: bool,
    /// The first of a strip that begins at a border, which is then the tab's left side.
    pub(crate) at_border: bool,
    /// The room on each side of its label.
    pub(crate) padding: f32,
}

/// A tab named `name`, both its id and its debug selector.
pub(crate) fn tab(
    name: String,
    label: SharedString,
    count: Option<usize>,
    look: TabLook,
    palette: &Palette,
    cx: &App,
) -> Stateful<Div> {
    let hover = palette.controls_hover;
    div()
        .id(SharedString::from(name.clone()))
        .debug_selector(move || name)
        .relative()
        .flex()
        .items_center()
        .flex_none()
        .gap_1()
        .h(px(TAB_HEIGHT))
        // The text's own room, and the room for the tab's foot on each side.
        .px(px(look.padding + TAB_RADIUS))
        .map(|this| {
            if look.selected {
                // Its top line goes under the border above the strip.
                this.child(
                    ui::round_out_tab(
                        palette.controls_background,
                        palette.controls_separator,
                        px(TAB_RADIUS),
                        // Nothing around the strip is rounded: a rounded corner would leave a
                        // sliver of the background outside it.
                        look.at_border.then_some(px(0.)),
                    )
                    .top(px(-1.)),
                )
            } else {
                this.cursor_pointer()
                    .rounded_t(px(TAB_RADIUS))
                    .hover(move |style| style.bg(hover))
            }
        })
        .child(
            Label::new(label)
                .size(LabelSize::Small)
                .color(if look.selected {
                    Color::Default
                } else {
                    Color::Muted
                })
                .single_line(),
        )
        .children(count.map(|count| count_badge(count, cx)))
}

/// `tabs` side by side, scrolled sideways when they don't fit.
pub(crate) fn tab_strip(
    id: &'static str,
    tabs: impl IntoIterator<Item = Stateful<Div>>,
) -> Stateful<Div> {
    h_flex()
        .id(id)
        .min_w_0()
        .items_end()
        .overflow_x_scroll()
        .children(tabs)
}

/// The line under a strip of tabs. A child of the strip, before its tabs, rather than its border:
/// a border is painted over the children, and the selected tab has to cover this line.
pub(crate) fn tab_line(palette: &Palette) -> Div {
    div()
        .absolute()
        .left_0()
        .right_0()
        .bottom_0()
        .h(px(CONTROL_SEPARATOR_WIDTH))
        .bg(palette.controls_separator)
}

/// How many there are of something, in a pill beside its name.
pub(crate) fn count_badge(count: usize, cx: &App) -> Div {
    let colors = cx.theme().colors();
    h_flex()
        .flex_none()
        .justify_center()
        .h(px(16.))
        .min_w(px(16.))
        .px(px(5.))
        .rounded_full()
        .bg(colors.tab_active_foreground)
        .child(
            Label::new(count.to_string())
                .size(LabelSize::XSmall)
                .color(Color::Custom(colors.title_bar_background)),
        )
}

/// A scrollbar that shows whenever there is more to scroll to, not only while scrolling.
pub(crate) fn scrollbar<Handle: ScrollableHandle>(
    id: impl Into<ElementId>,
    scroll: &Handle,
    cx: &App,
) -> Scrollbars<Handle> {
    let thumb = cx.theme().colors().text_muted;
    Scrollbars::always_visible(ScrollAxes::Vertical)
        .id(id)
        .thumb_colors(thumb.opacity(0.45), thumb.opacity(0.75))
        .tracked_scroll_handle(scroll)
}

/// `content` filling what it is put in, scrolled by `scroll`, with a [`scrollbar`].
pub(crate) fn scrolled(
    id: &'static str,
    content: Stateful<Div>,
    scroll: &ScrollHandle,
    window: &mut Window,
    cx: &mut App,
) -> Stateful<Div> {
    div()
        .relative()
        .size_full()
        .child(content.size_full().overflow_y_scroll().track_scroll(scroll))
        .custom_scrollbars(scrollbar(id, scroll, cx), window, cx)
}

/// Follows the pointer anywhere in the window while an edge is dragged, until the button is
/// released.
pub(crate) fn follow_drag(
    view: WeakEntity<DiagramView>,
    moved: fn(&mut DiagramView, gpui::Point<Pixels>, &mut Context<DiagramView>),
    ended: fn(&mut DiagramView, &mut Context<DiagramView>),
) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |_, _, window, _| {
            let moving = view.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                if phase == DispatchPhase::Bubble {
                    moving
                        .update(cx, |view, cx| moved(view, event.position, cx))
                        .ok();
                }
            });
            window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                if phase == DispatchPhase::Bubble && event.button == MouseButton::Left {
                    view.update(cx, |view, cx| ended(view, cx)).ok();
                }
            });
        },
    )
    .absolute()
    .size_full()
}
