//! A diagram opened as a tab in the editor area. This first version only draws it: a dot grid
//! that follows the viewport, edges as bezier curves with an arrowhead, nodes as cards with an
//! input handle on the left and an output handle on the right, and the zoom controls (not yet
//! wired) in the bottom left corner. The look follows xyflow; see [`crate::style`].

use crate::{
    MAX_ZOOM, MIN_ZOOM,
    geometry::{self, Rect, Size, arrow_head, edge_curve, node_rect, to_screen},
    style::{
        CONTROL_BUTTON_SIZE, CONTROL_SEPARATOR_WIDTH, CONTROLS_MARGIN, DOT_DIAMETER, DOT_GAP,
        EDGE_STROKE_WIDTH, HANDLE_BORDER_WIDTH, HANDLE_DIAMETER, MIN_DOT_SPACING,
        NODE_CORNER_RADIUS, NODE_FONT_SIZE, NODE_PADDING, Palette, node_border,
    },
};
use gpui::{
    App, Bounds, Context, EventEmitter, FocusHandle, Focusable, Hsla, IntoElement, PathBuilder,
    Pixels, Render, Window, canvas, fill, point, size,
};
use i18n::t;
use orchestrator::{Diagram, DiagramStore, Viewport};
use ui::prelude::*;
use workspace::item::{Item, ItemEvent};

/// Where a node stands in a run. Drawn from Task 8 on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeStatus {
    Idle,
    Blocked,
    Ready,
    Running,
    Done,
    Failed,
}

/// A theme color for a [`NodeBadge`].
pub type BadgeColor = Color;

/// A short label shown on a node card, such as a token count or a warning.
#[derive(Clone, Debug, PartialEq)]
pub struct NodeBadge {
    pub label: SharedString,
    pub color: BadgeColor,
}

pub fn node_status_color(status: NodeStatus, cx: &App) -> Hsla {
    let theme = cx.theme();
    match status {
        NodeStatus::Idle => theme.colors().border,
        NodeStatus::Blocked => theme.colors().text_muted,
        NodeStatus::Ready => theme.status().warning,
        NodeStatus::Running => theme.status().info,
        NodeStatus::Done => theme.status().success,
        NodeStatus::Failed => theme.status().error,
    }
}

/// A node as it is drawn: its screen bounds inside the view and its title.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct NodeCard {
    pub id: String,
    pub title: SharedString,
    pub bounds: Rect,
}

/// The cards of every node, in drawing order (the last one on top).
pub(crate) fn node_cards(diagram: &Diagram, view: &Viewport) -> Vec<NodeCard> {
    diagram
        .nodes
        .iter()
        .map(|node| {
            let world = node_rect(node);
            NodeCard {
                id: node.id.clone(),
                title: display_title(&node.title),
                bounds: Rect {
                    origin: to_screen(view, world.origin),
                    size: Size {
                        width: world.size.width * view.zoom,
                        height: world.size.height * view.zoom,
                    },
                },
            }
        })
        .collect()
}

/// An edge in screen coordinates: a cubic bezier and the triangle of its arrowhead.
#[derive(Clone, Copy, Debug, PartialEq)]
struct EdgeShape {
    curve: [geometry::Point; 4],
    arrow: [geometry::Point; 3],
}

/// The shape of every edge whose two nodes exist. Computed in world units and then mapped to
/// the screen, so the arrowhead scales with the zoom like the rest of the diagram.
fn edge_shapes(diagram: &Diagram, view: &Viewport) -> Vec<EdgeShape> {
    let rect_of = |id: &str| {
        diagram
            .nodes
            .iter()
            .find(|node| node.id == id)
            .map(node_rect)
    };
    diagram
        .edges
        .iter()
        .filter_map(|edge| {
            let curve = edge_curve(&rect_of(&edge.from)?, &rect_of(&edge.to)?);
            let [_, _, control_b, end] = curve;
            let arrow = arrow_head(
                end,
                geometry::Point {
                    x: end.x - control_b.x,
                    y: end.y - control_b.y,
                },
            );
            Some(EdgeShape {
                curve: curve.map(|world| to_screen(view, world)),
                arrow: arrow.map(|world| to_screen(view, world)),
            })
        })
        .collect()
}

/// A saved viewport that cannot be drawn (a zoom that is not a positive number, or a pan that
/// is not finite) becomes the default; a zoom out of range is clamped.
fn sanitize_viewport(view: Viewport) -> Viewport {
    if !view.x.is_finite() || !view.y.is_finite() || !view.zoom.is_finite() || view.zoom <= 0. {
        return Viewport::default();
    }
    Viewport {
        zoom: view.zoom.clamp(MIN_ZOOM, MAX_ZOOM),
        ..view
    }
}

pub(crate) fn display_title(title: &str) -> SharedString {
    if title.trim().is_empty() {
        t!("Untitled")
    } else {
        SharedString::from(title.to_string())
    }
}

pub(crate) fn empty_hint() -> SharedString {
    t!("This diagram has no tasks yet.")
}

pub struct DiagramView {
    diagram: Diagram,
    /// Saves changes once the view can edit (Task 6 on).
    _store: DiagramStore,
    focus_handle: FocusHandle,
}

impl DiagramView {
    pub fn new(mut diagram: Diagram, store: DiagramStore, cx: &mut Context<Self>) -> Self {
        diagram.viewport = sanitize_viewport(diagram.viewport);
        Self {
            diagram,
            _store: store,
            focus_handle: cx.focus_handle(),
        }
    }

    pub fn diagram_id(&self) -> &str {
        &self.diagram.id
    }

    pub fn viewport(&self) -> Viewport {
        self.diagram.viewport
    }

    pub(crate) fn node_cards(&self) -> Vec<NodeCard> {
        node_cards(&self.diagram, &self.diagram.viewport)
    }
}

impl EventEmitter<ItemEvent> for DiagramView {}

impl Focusable for DiagramView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Item for DiagramView {
    type Event = ItemEvent;

    fn to_item_events(event: &ItemEvent, f: &mut dyn FnMut(ItemEvent)) {
        f(*event)
    }

    fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
        display_title(&self.diagram.title)
    }

    fn tab_icon(&self, _: &Window, _: &App) -> Option<Icon> {
        Some(Icon::new(IconName::GitGraph))
    }
}

fn pixels(point: geometry::Point) -> gpui::Point<Pixels> {
    gpui::point(px(point.x), px(point.y))
}

/// Dots on every multiple of [`DOT_GAP`] in world units, so the grid moves with the viewport.
fn paint_dots(bounds: Bounds<Pixels>, view: &Viewport, color: Hsla, window: &mut Window) {
    let spacing = DOT_GAP * view.zoom;
    if spacing < MIN_DOT_SPACING {
        return;
    }
    let diameter = DOT_DIAMETER * view.zoom;
    let radius = diameter / 2.;
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    let mut y = view.y.rem_euclid(spacing);
    while y <= height + radius {
        let mut x = view.x.rem_euclid(spacing);
        while x <= width + radius {
            let origin = bounds.origin + point(px(x - radius), px(y - radius));
            window.paint_quad(
                fill(Bounds::new(origin, size(px(diameter), px(diameter))), color)
                    .corner_radii(px(radius)),
            );
            x += spacing;
        }
        y += spacing;
    }
}

fn paint_edges(
    bounds: Bounds<Pixels>,
    edges: &[EdgeShape],
    zoom: f32,
    color: Hsla,
    window: &mut Window,
) {
    let at = |point: geometry::Point| bounds.origin + pixels(point);
    for edge in edges {
        let [start, control_a, control_b, end] = edge.curve;
        let mut line = PathBuilder::stroke(px(EDGE_STROKE_WIDTH * zoom));
        line.move_to(at(start));
        line.cubic_bezier_to(at(end), at(control_a), at(control_b));
        if let Ok(path) = line.build() {
            window.paint_path(path, color);
        }
        let mut arrow = PathBuilder::fill();
        arrow.add_polygon(&edge.arrow.map(at), true);
        if let Ok(path) = arrow.build() {
            window.paint_path(path, color);
        }
    }
}

/// A round connection handle centered on the left (input) or right (output) edge of a card.
fn render_handle(
    card: &NodeCard,
    zoom: f32,
    card_border_width: f32,
    palette: &Palette,
    left: bool,
) -> Div {
    let diameter = HANDLE_DIAMETER * zoom;
    // Insets are measured from inside the card's border.
    let inset = -(diameter / 2. + card_border_width);
    let top = card.bounds.size.height / 2. - diameter / 2. - card_border_width;
    let handle = div()
        .absolute()
        .top(px(top))
        .size(px(diameter))
        .rounded_full()
        .bg(palette.handle_fill)
        .border(px(HANDLE_BORDER_WIDTH * zoom))
        .border_color(palette.handle_border);
    if left {
        handle.left(px(inset))
    } else {
        handle.right(px(inset))
    }
}

fn render_card(card: &NodeCard, zoom: f32, palette: &Palette, cx: &App) -> Div {
    let (border_color, border_width) = node_border(false, cx);
    let border_width = border_width * zoom;
    div()
        .debug_selector(|| format!("diagram-node-{}", card.id))
        .absolute()
        .left(px(card.bounds.origin.x))
        .top(px(card.bounds.origin.y))
        .w(px(card.bounds.size.width))
        .h(px(card.bounds.size.height))
        .p(px(NODE_PADDING * zoom))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(NODE_CORNER_RADIUS * zoom))
        .border(px(border_width))
        .border_color(border_color)
        .bg(palette.node_background)
        .child(
            div()
                .w_full()
                .text_center()
                .text_size(px(NODE_FONT_SIZE * zoom))
                .text_color(palette.node_text)
                .line_clamp(2)
                .child(card.title.clone()),
        )
        .child(render_handle(card, zoom, border_width, palette, true))
        .child(render_handle(card, zoom, border_width, palette, false))
}

/// Zoom in, zoom out and fit, as in xyflow's `Controls`. Not wired yet.
fn render_controls(palette: &Palette) -> Div {
    let button = |icon: IconName, last: bool| {
        div()
            .size(px(CONTROL_BUTTON_SIZE))
            .flex()
            .items_center()
            .justify_center()
            .when(!last, |button| {
                button
                    .border_b(px(CONTROL_SEPARATOR_WIDTH))
                    .border_color(palette.controls_separator)
            })
            .child(Icon::new(icon).size(IconSize::XSmall))
    };
    v_flex()
        .absolute()
        .left(px(CONTROLS_MARGIN))
        .bottom(px(CONTROLS_MARGIN))
        .bg(palette.controls_background)
        .border(px(CONTROL_SEPARATOR_WIDTH))
        .border_color(palette.controls_separator)
        .child(button(IconName::Plus, false))
        .child(button(IconName::Dash, false))
        .child(button(IconName::Maximize, true))
}

impl Render for DiagramView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::from_theme(cx);
        let root = div()
            .key_context("DiagramView")
            .track_focus(&self.focus_handle)
            .size_full()
            .relative()
            .overflow_hidden()
            .bg(palette.background);
        if self.diagram.nodes.is_empty() {
            return root.child(
                v_flex()
                    .debug_selector(|| "diagram-empty-hint".into())
                    .size_full()
                    .items_center()
                    .justify_center()
                    .child(Label::new(empty_hint()).color(Color::Muted)),
            );
        }

        let view = self.diagram.viewport;
        let edges = edge_shapes(&self.diagram, &view);
        let background = canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                paint_dots(bounds, &view, palette.dot, window);
                paint_edges(bounds, &edges, view.zoom, palette.edge, window);
            },
        )
        .size_full();
        let cards: Vec<Div> = self
            .node_cards()
            .iter()
            .map(|card| render_card(card, view.zoom, &palette, cx))
            .collect();

        root.child(
            div()
                .debug_selector(|| "diagram-canvas".into())
                .absolute()
                .size_full()
                .child(background),
        )
        .children(cards)
        .child(render_controls(&palette))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Entity, TestAppContext, VisualTestContext};
    use std::path::PathBuf;

    fn init(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings = settings::SettingsStore::test(cx);
            cx.set_global(settings);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });
    }

    /// The view only keeps the store for later saves; these tests never write.
    fn store() -> DiagramStore {
        DiagramStore::new(PathBuf::from("diagrams-these-tests-never-write"))
    }

    fn open(
        diagram: Diagram,
        cx: &mut TestAppContext,
    ) -> (Entity<DiagramView>, &mut VisualTestContext) {
        init(cx);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store(), cx));
        cx.run_until_parked();
        (view, cx)
    }

    #[gpui::test]
    async fn an_empty_diagram_renders_a_hint_instead_of_a_canvas(cx: &mut TestAppContext) {
        let (_, cx) = open(Diagram::new("Empty"), cx);

        assert!(
            cx.debug_bounds("diagram-empty-hint").is_some(),
            "the hint is drawn"
        );
        assert!(
            cx.debug_bounds("diagram-canvas").is_none(),
            "no canvas is drawn"
        );
        assert_eq!(empty_hint().as_ref(), "This diagram has no tasks yet.");
    }

    #[gpui::test]
    async fn a_diagram_with_three_nodes_renders_three_cards_with_their_titles(
        cx: &mut TestAppContext,
    ) {
        let mut diagram = Diagram::new("Release");
        let plan = diagram.add_node("Plan", 0., 0.);
        let build = diagram.add_node("Build", 300., 0.);
        let ship = diagram.add_node("Ship", 600., 120.);
        diagram.connect(&plan, &build).unwrap();
        diagram.connect(&build, &ship).unwrap();
        let (view, cx) = open(diagram, cx);

        let cards = view.read_with(cx, |view, _| view.node_cards());
        let titles: Vec<&str> = cards.iter().map(|card| card.title.as_ref()).collect();
        assert_eq!(titles, ["Plan", "Build", "Ship"]);
        assert_eq!(
            cards
                .iter()
                .map(|card| card.id.as_str())
                .collect::<Vec<_>>(),
            ["plan", "build", "ship"]
        );

        assert!(
            cx.debug_bounds("diagram-canvas").is_some(),
            "the canvas is drawn"
        );
        assert!(cx.debug_bounds("diagram-empty-hint").is_none(), "no hint");
        for selector in [
            "diagram-node-plan",
            "diagram-node-build",
            "diagram-node-ship",
        ] {
            let bounds = cx
                .debug_bounds(selector)
                .unwrap_or_else(|| panic!("{selector} is drawn"));
            assert_eq!(bounds.size.width, px(240.), "{selector}");
            assert_eq!(bounds.size.height, px(88.), "{selector}");
        }
        let ship = cx.debug_bounds("diagram-node-ship").unwrap();
        assert_eq!((ship.origin.x, ship.origin.y), (px(600.), px(120.)));
    }

    #[gpui::test]
    fn the_tab_shows_the_diagram_title(cx: &mut TestAppContext) {
        init(cx);
        let view = cx.new(|cx| DiagramView::new(Diagram::new("Nightly release"), store(), cx));

        let title = view.read_with(cx, |view, cx| view.tab_content_text(0, cx));

        assert_eq!(title.as_ref(), "Nightly release");
    }

    #[gpui::test]
    fn a_corrupt_viewport_is_replaced_by_the_default(cx: &mut TestAppContext) {
        init(cx);
        let opened_with = |viewport: Viewport, cx: &mut TestAppContext| {
            let mut diagram = Diagram::new("Corrupt");
            diagram.viewport = viewport;
            let view = cx.new(|cx| DiagramView::new(diagram, store(), cx));
            view.read_with(cx, |view, _| view.viewport())
        };
        let at = |x: f32, y: f32, zoom: f32| Viewport { x, y, zoom };

        for zoom in [0., -1., f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(
                opened_with(at(5., 7., zoom), cx),
                Viewport::default(),
                "zoom {zoom}"
            );
        }
        for (x, y) in [(f32::NAN, 7.), (5., f32::INFINITY)] {
            assert_eq!(
                opened_with(at(x, y, 1.5), cx),
                Viewport::default(),
                "pan {x}, {y}"
            );
        }
        assert_eq!(opened_with(at(5., 7., 10.), cx), at(5., 7., 3.));
        assert_eq!(opened_with(at(5., 7., 0.05), cx), at(5., 7., 0.2));
        assert_eq!(opened_with(at(5., 7., 1.5), cx), at(5., 7., 1.5));
    }
}
