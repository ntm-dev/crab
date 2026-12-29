//! The mini map in the bottom right corner of a diagram: every node, small, and a frame round
//! the part of the diagram in view. A press or a drag in it moves the view there. It can be
//! hidden, leaving a button that shows it again.

use crate::{
    appearance::node_color,
    geometry::{Point, Rect, Size, bounds_of_rects, node_rect, to_world},
    follow::centered_on,
    style::{CONTROL_SEPARATOR_WIDTH, CONTROLS_MARGIN, Palette},
    view::DiagramView,
};
use gpui::{
    AnyElement, BorderStyle, Bounds, Context, Hsla, MouseButton, MouseDownEvent,
    MouseMoveEvent, Pixels, canvas, fill, outline, point, px, size,
};
use i18n::t;
use ui::{Tooltip, prelude::*};

pub(crate) const MINIMAP_WIDTH: f32 = 200.;
pub(crate) const MINIMAP_HEIGHT: f32 = 130.;
/// Room left round what the map draws.
const MINIMAP_PADDING: f32 = 8.;
/// The opacity of a node drawn in the map.
const NODE_OPACITY: f32 = 0.6;
/// How far the button that hides the map is from its top and right edges, the same both ways.
const HIDE_BUTTON_INSET: f32 = 4.;
/// The hover group of the map, which shows the button that hides it.
const MINIMAP_GROUP: &str = "diagram-minimap";

/// How the map draws the diagram: the world rect it shows, scaled to fit inside its padding and
/// centered.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct MapScale {
    world_origin: Point,
    map_origin: Point,
    scale: f32,
}

impl MapScale {
    pub(crate) fn fit(world: &Rect, map: Size) -> MapScale {
        let inner = Size {
            width: (map.width - 2. * MINIMAP_PADDING).max(1.),
            height: (map.height - 2. * MINIMAP_PADDING).max(1.),
        };
        let scale = (inner.width / world.size.width.max(1.))
            .min(inner.height / world.size.height.max(1.));
        MapScale {
            world_origin: world.origin,
            map_origin: Point {
                x: MINIMAP_PADDING + (inner.width - world.size.width * scale) / 2.,
                y: MINIMAP_PADDING + (inner.height - world.size.height * scale) / 2.,
            },
            scale,
        }
    }

    pub(crate) fn to_map(&self, world: Point) -> Point {
        Point {
            x: self.map_origin.x + (world.x - self.world_origin.x) * self.scale,
            y: self.map_origin.y + (world.y - self.world_origin.y) * self.scale,
        }
    }

    pub(crate) fn to_world(&self, map: Point) -> Point {
        Point {
            x: self.world_origin.x + (map.x - self.map_origin.x) / self.scale,
            y: self.world_origin.y + (map.y - self.map_origin.y) / self.scale,
        }
    }

    fn rect_to_map(&self, world: &Rect) -> Rect {
        Rect {
            origin: self.to_map(world.origin),
            size: Size {
                width: world.size.width * self.scale,
                height: world.size.height * self.scale,
            },
        }
    }
}

fn map_size() -> Size {
    Size {
        width: MINIMAP_WIDTH,
        height: MINIMAP_HEIGHT,
    }
}

fn pixels(origin: gpui::Point<Pixels>, rect: &Rect) -> Bounds<Pixels> {
    Bounds::new(
        origin + point(px(rect.origin.x), px(rect.origin.y)),
        size(px(rect.size.width), px(rect.size.height)),
    )
}

impl DiagramView {
    /// The part of the diagram in view, in world units.
    pub(crate) fn visible_world(&self) -> Rect {
        let area = self.bounds.get().size;
        let view = self.diagram.viewport;
        Rect {
            origin: to_world(&view, Point { x: 0., y: 0. }),
            size: Size {
                width: f32::from(area.width) / view.zoom,
                height: f32::from(area.height) / view.zoom,
            },
        }
    }

    /// How the map draws the diagram now: every node and the part in view. None without nodes.
    pub(crate) fn map_scale(&self) -> Option<MapScale> {
        let nodes = self
            .shown_diagram()
            .nodes
            .iter()
            .chain(self.subagent_nodes())
            .map(node_rect)
            .reduce(|a, b| bounds_of_rects(&a, &b))?;
        let world = bounds_of_rects(&nodes, &self.visible_world());
        Some(MapScale::fit(&world, map_size()))
    }

    pub(crate) fn minimap_hidden(&self) -> bool {
        self.editing.minimap_hidden
    }

    pub(crate) fn set_minimap_hidden(&mut self, hidden: bool, cx: &mut Context<Self>) {
        self.editing.minimap_hidden = hidden;
        self.editing.minimap_drag = None;
        cx.notify();
    }

    /// Moves the view so the point under `position` (in the map) is in its middle. A drag keeps
    /// the scale it began with, so the map does not shift under the pointer.
    pub(crate) fn move_view_from_map(&mut self, position: Point, cx: &mut Context<Self>) {
        let Some(scale) = self.editing.minimap_drag.or_else(|| self.map_scale()) else {
            return;
        };
        let world = scale.to_world(position);
        let area = self.bounds.get().size;
        let viewport = centered_on(
            &self.diagram.viewport,
            &Rect {
                origin: world,
                size: Size::default(),
            },
            Size {
                width: f32::from(area.width),
                height: f32::from(area.height),
            },
        );
        self.stop_following(cx);
        self.set_viewport(viewport, cx);
    }

    fn map_point(&self, position: gpui::Point<Pixels>) -> Point {
        let origin = self.editing.minimap_bounds.get().origin;
        Point {
            x: f32::from(position.x - origin.x),
            y: f32::from(position.y - origin.y),
        }
    }

    fn press_map(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) {
        self.editing.minimap_drag = self.map_scale();
        let position = self.map_point(event.position);
        self.move_view_from_map(position, cx);
        cx.stop_propagation();
    }

    fn drag_map(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        if self.editing.minimap_drag.is_none() {
            return;
        }
        if event.pressed_button != Some(MouseButton::Left) {
            // Released outside the map: the drag is over, and the hide button shows again.
            self.editing.minimap_drag = None;
            cx.notify();
            return;
        }
        let position = self.map_point(event.position);
        self.move_view_from_map(position, cx);
    }

    /// The mini map, or, hidden, the button that shows it. Nothing for a diagram without nodes.
    pub(crate) fn render_minimap(&self, palette: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let scale = self.map_scale()?;
        if self.minimap_hidden() {
            return Some(
                div()
                    .debug_selector(|| "diagram-minimap-show".into())
                    .absolute()
                    .right(px(CONTROLS_MARGIN))
                    .bottom(px(CONTROLS_MARGIN))
                    .occlude()
                    .bg(palette.controls_background)
                    .border(px(CONTROL_SEPARATOR_WIDTH))
                    .border_color(palette.controls_separator)
                    .child(
                        IconButton::new("diagram-minimap-show", IconName::Screen)
                            .icon_size(IconSize::XSmall)
                            .size(ButtonSize::Compact)
                            .tooltip(Tooltip::text(t!("Show mini map")))
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.set_minimap_hidden(false, cx)
                            })),
                    )
                    .into_any_element(),
            );
        }
        let settings = self.shown_diagram().settings.clone();
        let nodes: Vec<(Rect, Hsla)> = self
            .shown_diagram()
            .nodes
            .iter()
            .map(|node| {
                let color = node_color(node, &settings).unwrap_or(palette.node_muted);
                (scale.rect_to_map(&node_rect(node)), color.opacity(NODE_OPACITY))
            })
            .chain(self.subagent_nodes().iter().map(|node| {
                let color = palette.node_muted.opacity(NODE_OPACITY / 2.);
                (scale.rect_to_map(&node_rect(node)), color)
            }))
            .collect();
        let visible = scale.rect_to_map(&self.visible_world());
        let frame = palette.node_text;
        let drawn_at = self.editing.minimap_bounds.clone();
        let map = canvas(
            move |bounds, _, _| drawn_at.set(bounds),
            move |bounds, _, window, _| {
                window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
                    for (rect, color) in &nodes {
                        window.paint_quad(fill(pixels(bounds.origin, rect), *color));
                    }
                    window.paint_quad(fill(pixels(bounds.origin, &visible), frame.opacity(0.08)));
                    window.paint_quad(outline(
                        pixels(bounds.origin, &visible),
                        frame.opacity(0.7),
                        BorderStyle::Solid,
                    ));
                });
            },
        )
        .absolute()
        .size_full();
        Some(
            div()
                .id("diagram-minimap")
                .group(MINIMAP_GROUP)
                .debug_selector(|| "diagram-minimap".into())
                .absolute()
                .right(px(CONTROLS_MARGIN))
                .bottom(px(CONTROLS_MARGIN))
                .w(px(MINIMAP_WIDTH))
                .h(px(MINIMAP_HEIGHT))
                .occlude()
                .bg(palette.controls_background)
                .border(px(CONTROL_SEPARATOR_WIDTH))
                .border_color(palette.controls_separator)
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, cx.listener(|view, event, _, cx| {
                    view.press_map(event, cx)
                }))
                .on_mouse_move(cx.listener(|view, event, _, cx| view.drag_map(event, cx)))
                .on_mouse_up(MouseButton::Left, cx.listener(|view, _, _, cx| {
                    view.editing.minimap_drag = None;
                    cx.notify();
                }))
                .child(map)
                // Shown only while the pointer is over the map, and not while it is dragged.
                .when(self.editing.minimap_drag.is_none(), |minimap| {
                    minimap.child(
                    div()
                        .debug_selector(|| "diagram-minimap-hide".into())
                        .absolute()
                        .top(px(HIDE_BUTTON_INSET))
                        .right(px(HIDE_BUTTON_INSET))
                        .opacity(0.)
                        .group_hover(MINIMAP_GROUP, |style| style.opacity(1.))
                        // A press on the button is not a press on the map: the view stays.
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            IconButton::new("diagram-minimap-hide", IconName::Close)
                                // Square, so the icon is as far from the top as from the right.
                                .shape(ui::IconButtonShape::Square)
                                .icon_size(IconSize::XSmall)
                                .icon_color(Color::Muted)
                                .size(ButtonSize::Compact)
                                .tooltip(Tooltip::text(t!("Hide mini map")))
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.set_minimap_hidden(true, cx)
                                })),
                        ),
                    )
                })
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::tests::{init, saved, two_nodes};
    use gpui::{Modifiers, TestAppContext, VisualTestContext};

    #[test]
    fn the_map_fits_the_world_inside_its_padding_and_maps_both_ways() {
        let world = Rect {
            origin: Point { x: -100., y: 50. },
            size: Size {
                width: 1000.,
                height: 200.,
            },
        };
        let scale = MapScale::fit(&world, map_size());
        let top_left = scale.to_map(world.origin);
        let bottom_right = scale.to_map(Point {
            x: 900.,
            y: 250.,
        });
        assert!((top_left.x - MINIMAP_PADDING).abs() < 0.01, "{top_left:?}");
        assert!((bottom_right.x - (MINIMAP_WIDTH - MINIMAP_PADDING)).abs() < 0.01);
        // Wider than tall: centered up and down.
        let middle = (top_left.y + bottom_right.y) / 2.;
        assert!((middle - MINIMAP_HEIGHT / 2.).abs() < 0.01, "{middle}");
        let back = scale.to_world(scale.to_map(Point { x: 123., y: 77. }));
        assert!((back.x - 123.).abs() < 0.01 && (back.y - 77.).abs() < 0.01);
    }

    #[gpui::test]
    async fn a_press_in_the_map_moves_the_view_there_and_it_can_be_hidden(
        cx: &mut TestAppContext,
    ) {
        init(cx);
        let diagram = two_nodes();
        let (_directory, store) = saved(&diagram);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        cx.run_until_parked();
        let map = cx.debug_bounds("diagram-minimap").expect("the map is drawn");
        let area = view.read_with(cx, |view, _| view.bounds.get());
        assert!(map.right() <= area.right() && map.bottom() <= area.bottom());

        // A press on "build" in the map puts it in the middle of the view.
        let (build, scale) = view.read_with(cx, |view, _| {
            let node = view.diagram.nodes.iter().find(|node| node.id == "build").unwrap();
            (node_rect(node), view.map_scale().unwrap())
        });
        let middle = Point {
            x: build.origin.x + build.size.width / 2.,
            y: build.origin.y + build.size.height / 2.,
        };
        let on_map = scale.to_map(middle);
        // The map draws inside its border.
        let drawn = view.read_with(cx, |view, _| view.editing.minimap_bounds.get().origin);
        let at = drawn + point(px(on_map.x), px(on_map.y));
        let hide = cx.debug_bounds("diagram-minimap-hide").unwrap();
        assert_eq!(
            hide.top() - map.top(),
            map.right() - hide.right(),
            "the hide button is as far from the top as from the right"
        );
        cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("diagram-minimap-hide").is_none(),
            "no hide button while the map is dragged"
        );
        cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("diagram-minimap-hide").is_some());
        cx.run_until_parked();
        let (x, y) = view.read_with(cx, |view, _| {
            let screen = crate::geometry::to_screen(&view.diagram.viewport, middle);
            let area = view.bounds.get().size;
            (
                screen.x - f32::from(area.width) / 2.,
                screen.y - f32::from(area.height) / 2.,
            )
        });
        assert!(x.abs() < 1. && y.abs() < 1., "build is in the middle: {x} {y}");
        assert!(view.read_with(cx, |view, _| view.selected().is_none()), "nothing selected");

        let click = |selector: &'static str, cx: &mut VisualTestContext| {
            let bounds = cx.debug_bounds(selector).unwrap();
            cx.simulate_click(bounds.center(), Modifiers::none());
            cx.run_until_parked();
        };
        let before = view.read_with(cx, |view, _| view.diagram.viewport);
        click("diagram-minimap-hide", cx);
        assert!(cx.debug_bounds("diagram-minimap").is_none());
        assert_eq!(
            view.read_with(cx, |view, _| view.diagram.viewport),
            before,
            "hiding the map does not move the view"
        );
        click("diagram-minimap-show", cx);
        assert!(cx.debug_bounds("diagram-minimap").is_some());
    }

    #[gpui::test]
    async fn an_empty_diagram_has_no_map(cx: &mut TestAppContext) {
        init(cx);
        let diagram = orchestrator::Diagram::new("Empty");
        let (_directory, store) = saved(&diagram);
        let (_view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("diagram-minimap").is_none());
        assert!(cx.debug_bounds("diagram-minimap-show").is_none());
    }
}
