use gpui::{AnyElement, Canvas, Hsla, IntoElement, PathBuilder, Stateful, canvas, point};
use smallvec::SmallVec;

use crate::prelude::*;

fn scaled_pixels(cx: &App, value: f32) -> Pixels {
    theme::theme_settings(cx).ui_font_size(cx) * (value / crate::REFERENCE_UI_FONT_SIZE)
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum TabCloseSide {
    Start,
    End,
}

#[derive(IntoElement, RegisterComponent)]
pub struct Tab {
    div: Stateful<Div>,
    selected: bool,
    at_start: bool,
    close_side: TabCloseSide,
    start_slot: Option<AnyElement>,
    end_slot: Option<AnyElement>,
    children: SmallVec<[AnyElement; 2]>,
}

impl Tab {
    pub fn new(id: impl Into<ElementId>) -> Self {
        let id = id.into();
        Self {
            div: div()
                .id(id.clone())
                .debug_selector(|| format!("TAB-{}", id)),
            selected: false,
            at_start: false,
            close_side: TabCloseSide::End,
            start_slot: None,
            end_slot: None,
            children: SmallVec::new(),
        }
    }

    /// Whether the tab starts at the left edge of its bar, with nothing before it.
    pub fn at_start(mut self, at_start: bool) -> Self {
        self.at_start = at_start;
        self
    }

    pub fn close_side(mut self, close_side: TabCloseSide) -> Self {
        self.close_side = close_side;
        self
    }

    pub fn start_slot<E: IntoElement>(mut self, element: impl Into<Option<E>>) -> Self {
        self.start_slot = element.into().map(IntoElement::into_any_element);
        self
    }

    pub fn end_slot<E: IntoElement>(mut self, element: impl Into<Option<E>>) -> Self {
        self.end_slot = element.into().map(IntoElement::into_any_element);
        self
    }

    pub fn content_height(cx: &App) -> Pixels {
        scaled_pixels(cx, 27.)
    }

    pub fn container_height(cx: &App) -> Pixels {
        scaled_pixels(cx, 28.)
    }
}

impl InteractiveElement for Tab {
    fn interactivity(&mut self) -> &mut gpui::Interactivity {
        self.div.interactivity()
    }
}

impl StatefulInteractiveElement for Tab {}

impl Toggleable for Tab {
    fn toggle_state(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }
}

impl ParentElement for Tab {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements)
    }
}

impl RenderOnce for Tab {
    #[allow(refining_impl_trait)]
    fn render(self, _: &mut Window, cx: &mut App) -> Stateful<Div> {
        let colors = cx.theme().colors();
        let text_color = if self.selected {
            colors.tab_active_foreground
        } else {
            colors.text_muted
        };
        let selected_background = colors.tab_active_background;
        let border = colors.border_variant;
        let hover_background = colors.element_hover;

        let has_end_slot = self.end_slot.is_some();
        let slot_layer = || h_flex().absolute().inset_0().justify_center();
        let slot = h_flex()
            .relative()
            .flex_none()
            .size(crate::scaled_px(18.))
            .when_some(self.start_slot, |slot, indicator| {
                slot.child(
                    slot_layer()
                        .when(has_end_slot, |layer| {
                            layer.group_hover("", |style| style.invisible())
                        })
                        .child(indicator),
                )
            })
            .when_some(self.end_slot, |slot, end_slot| {
                slot.child(slot_layer().child(end_slot))
            });

        let content = h_flex()
            .flex_1()
            .min_w_0()
            .gap(px(3.))
            .children(self.children);

        let selected = self.selected;
        let at_start = self.at_start;
        let inner = h_flex()
            .relative()
            .h(if selected {
                crate::scaled_px(28.)
            } else {
                crate::scaled_px(24.)
            })
            .flex_1()
            .min_w_0()
            .items_center()
            .pl(if at_start { px(10.) } else { px(4.) })
            .pr(px(2.))
            .gap(px(3.))
            .overflow_hidden()
            .map(|this| match self.close_side {
                TabCloseSide::End => this.child(content).child(slot),
                TabCloseSide::Start => this.child(slot).child(content),
            });

        self.div
            .group("")
            .relative()
            .flex()
            .flex_none()
            .h(crate::scaled_px(28.))
            // Every tab leaves room for the feet, so selecting one does not move the others.
            .pr(TAB_FLARE)
            .when(!at_start, |this| this.pl(TAB_FLARE))
            .text_color(text_color)
            .cursor_pointer()
            .map(|this| {
                if selected {
                    // Its top line goes a pixel past the bar, so the border above is that line.
                    this.items_end().child(
                        round_out_tab(
                            selected_background,
                            border,
                            TAB_FLARE,
                            at_start.then_some(TAB_FLARE),
                        )
                        .top(px(-1.)),
                    )
                } else {
                    // A layer of its own: the tab's own background is taken by drags over it.
                    this.items_center().child(
                        div()
                            .absolute()
                            .inset_0()
                            .rounded_t(TAB_FLARE)
                            .group_hover("", |style| style.bg(hover_background)),
                    )
                }
            })
            .child(inner)
    }
}

const TAB_FLARE: Pixels = px(6.);

/// The shape behind a selected tab: rounded at the top, and curving outwards at the bottom into
/// what the tab shows. It fills the tab, whose sides stand `radius` in from either edge, the
/// feet taking the room outside them.
///
/// A tab at the start of its bar has no left foot: its left side lies a pixel outside it, so the
/// border around the bar is that side. `start_corner` is then the radius of its top left corner,
/// which has to follow whatever rounded corner surrounds the bar there.
pub fn round_out_tab(
    fill: Hsla,
    border: Hsla,
    radius: Pixels,
    start_corner: Option<Pixels>,
) -> Canvas<()> {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let half = px(0.5);
            let right = bounds.right();
            let (top, bottom) = (bounds.top() + half, bounds.bottom() - half);
            let (left, inner_left) = if start_corner.is_some() {
                let edge = bounds.left() - half;
                (edge, edge)
            } else {
                (bounds.left(), bounds.left() + radius)
            };
            let inner_right = right - radius;
            let outline = |path: &mut PathBuilder| {
                if start_corner == Some(px(0.)) {
                    path.move_to(point(left, bounds.bottom()));
                    path.line_to(point(left, top));
                } else if let Some(corner) = start_corner {
                    path.move_to(point(left, bounds.bottom()));
                    path.line_to(point(left, top + corner));
                    // A true arc: a curve would stick out past the rounded border.
                    path.arc_to(
                        point(corner, corner),
                        px(0.),
                        false,
                        true,
                        point(left + corner, top),
                    );
                } else {
                    path.move_to(point(left, bottom));
                    path.curve_to(
                        point(inner_left, bottom - radius),
                        point(inner_left, bottom),
                    );
                    path.line_to(point(inner_left, top + radius));
                    path.curve_to(point(inner_left + radius, top), point(inner_left, top));
                }
                path.line_to(point(inner_right - radius, top));
                path.curve_to(point(inner_right, top + radius), point(inner_right, top));
                path.line_to(point(inner_right, bottom - radius));
                path.curve_to(point(right, bottom), point(inner_right, bottom));
            };
            let mut area = PathBuilder::fill();
            outline(&mut area);
            area.line_to(point(right, bounds.bottom()));
            area.line_to(point(left, bounds.bottom()));
            area.close();
            if let Ok(area) = area.build() {
                window.paint_path(area, fill);
            }
            let mut line = PathBuilder::stroke(px(1.));
            outline(&mut line);
            if let Ok(line) = line.build() {
                window.paint_path(line, border);
            }
        },
    )
    .absolute()
    .inset_0()
}

impl Component for Tab {
    fn scope() -> ComponentScope {
        ComponentScope::Navigation
    }

    fn description() -> &'static str {
        "A rounded tab chip for tabbed interfaces, with selected and unselected states."
    }

    fn preview(_window: &mut Window, _cx: &mut App) -> AnyElement {
        v_flex()
            .gap_6()
            .children(vec![example_group_with_title(
                "Variations",
                vec![
                    single_example(
                        "Default",
                        Tab::new("default").child("Default Tab").into_any_element(),
                    ),
                    single_example(
                        "Selected",
                        Tab::new("selected")
                            .toggle_state(true)
                            .child("Selected Tab")
                            .into_any_element(),
                    ),
                ],
            )])
            .into_any_element()
    }
}
