// Derived from @xyflow/system (MIT, Copyright (c) 2019-2025 webkid GmbH),
// https://github.com/xyflow/xyflow commit 510a0c407862637b4ee4e8c43ef17174e770fce0:
// `getBoundsOfRects`, `getViewportForBounds`, `pointToRendererPoint`,
// `rendererPointToPoint`, `getBezierPath`, `getBezierEdgeCenter`.

//! Pure diagram geometry on `f32`. A [`Viewport`] maps world to screen as
//! `screen = world * zoom + (x, y)`.

use orchestrator::{
    Diagram, Edge, MAX_NODE_HEIGHT, MAX_NODE_WIDTH, MIN_NODE_HEIGHT, MIN_NODE_WIDTH, Node, Side,
    Viewport,
};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Size {
    pub width: f32,
    pub height: f32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub origin: Point,
    pub size: Size,
}

pub const NODE_SIZE: Size = Size {
    width: 240.0,
    height: 88.0,
};

/// Radius of a connection handle, in screen pixels.
pub const HANDLE_RADIUS: f32 = 7.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Position {
    Left,
    Right,
    Top,
    Bottom,
}

/// A cubic bezier from `start` to `end`, plus the middle of the curve for a label.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BezierPath {
    pub start: Point,
    pub control_a: Point,
    pub control_b: Point,
    pub end: Point,
    pub label: Point,
}

pub const MIN_ZOOM: f32 = 0.2;
pub const MAX_ZOOM: f32 = 3.0;
const FIT_MAX_ZOOM: f32 = 1.0;
/// Leaves the toolbar and the status bar, which lie over the canvas, clear of the nodes.
const FIT_PADDING: f32 = 64.0;
const EDGE_CURVATURE: f32 = 0.25;
/// How far the control points of a curve between two handles on the same side stand out, as a
/// share of the distance between the handles, and the least and the most of it.
const SAME_SIDE_BULGE: f32 = 0.25;
const MIN_BULGE: f32 = 56.0;
const MAX_BULGE: f32 = 140.0;
pub(crate) const ARROW_LENGTH: f32 = 10.0;
const ARROW_HALF_WIDTH: f32 = 5.0;

fn point(x: f32, y: f32) -> Point {
    Point { x, y }
}

/// `rendererPointToPoint`.
pub fn to_screen(view: &Viewport, world: Point) -> Point {
    point(world.x * view.zoom + view.x, world.y * view.zoom + view.y)
}

/// `pointToRendererPoint` (without grid snapping).
pub fn to_world(view: &Viewport, screen: Point) -> Point {
    point(
        (screen.x - view.x) / view.zoom,
        (screen.y - view.y) / view.zoom,
    )
}

/// Zooms by `factor`, clamped to `[0.2, 3.0]`, keeping the world point under
/// `screen_anchor` where it is. A non-finite or non-positive factor changes nothing.
pub fn zoom_at(view: &Viewport, screen_anchor: Point, factor: f32) -> Viewport {
    if !factor.is_finite() || factor <= 0.0 {
        return *view;
    }
    let zoom = (view.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
    let world = to_world(view, screen_anchor);
    Viewport {
        x: screen_anchor.x - world.x * zoom,
        y: screen_anchor.y - world.y * zoom,
        zoom,
    }
}

/// `getBoundsOfRects`.
pub fn bounds_of_rects(a: &Rect, b: &Rect) -> Rect {
    let left = a.origin.x.min(b.origin.x);
    let top = a.origin.y.min(b.origin.y);
    let right = (a.origin.x + a.size.width).max(b.origin.x + b.size.width);
    let bottom = (a.origin.y + a.size.height).max(b.origin.y + b.size.height);
    Rect {
        origin: point(left, top),
        size: Size {
            width: right - left,
            height: bottom - top,
        },
    }
}

/// `getViewportForBounds` with a uniform pixel `padding`. Unlike xyflow it
/// never returns NaN for bounds with no extent: such bounds fit at `max_zoom`.
pub fn viewport_for_bounds(
    bounds: &Rect,
    width: f32,
    height: f32,
    min_zoom: f32,
    max_zoom: f32,
    padding: f32,
) -> Viewport {
    let [x, y, zoom] = viewport_for_bounds_f64(
        [
            bounds.origin.x,
            bounds.origin.y,
            bounds.size.width,
            bounds.size.height,
        ]
        .map(f64::from),
        f64::from(width),
        f64::from(height),
        f64::from(min_zoom),
        f64::from(max_zoom),
        f64::from(padding),
    );
    Viewport {
        x: x as f32,
        y: y as f32,
        zoom: zoom as f32,
    }
}

/// The formula behind [`viewport_for_bounds`] on `[x, y, width, height]` bounds,
/// returning `[x, y, zoom]`. The applied paddings are floored, so a value that
/// lands on an integer flips with `f32` rounding of the inputs: the maths runs
/// in `f64`, which also lets the xyflow cases be checked without that noise.
fn viewport_for_bounds_f64(
    [bx, by, bw, bh]: [f64; 4],
    width: f64,
    height: f64,
    min_zoom: f64,
    max_zoom: f64,
    padding: f64,
) -> [f64; 3] {
    let padding = padding.floor();
    let fit_zoom = |available: f64, extent: f64| {
        let zoom = available / extent;
        if zoom.is_nan() { f64::INFINITY } else { zoom }
    };
    let x_zoom = fit_zoom(width - padding * 2.0, bw);
    let y_zoom = fit_zoom(height - padding * 2.0, bh);
    let mut zoom = x_zoom.min(y_zoom).max(min_zoom).min(max_zoom);
    if !zoom.is_finite() {
        zoom = 1.0_f64.max(min_zoom).min(max_zoom);
    }

    let x = width / 2.0 - (bx + bw / 2.0) * zoom;
    let y = height / 2.0 - (by + bh / 2.0) * zoom;

    // `calculateAppliedPaddings`
    let left = (bx * zoom + x).floor();
    let top = (by * zoom + y).floor();
    let right = (width - ((bx + bw) * zoom + x)).floor();
    let bottom = (height - ((by + bh) * zoom + y)).floor();
    let offset_left = (left - padding).min(0.0);
    let offset_top = (top - padding).min(0.0);
    let offset_right = (right - padding).min(0.0);
    let offset_bottom = (bottom - padding).min(0.0);

    [
        x - offset_left + offset_right,
        y - offset_top + offset_bottom,
        zoom,
    ]
}

/// A viewport that shows every node with a [`FIT_PADDING`] margin, zoomed at most to 1.0.
/// No nodes gives the default viewport.
pub fn fit(nodes: &[Node], area: Size) -> Viewport {
    let Some(bounds) = nodes
        .iter()
        .map(node_rect)
        .reduce(|a, b| bounds_of_rects(&a, &b))
    else {
        return Viewport::default();
    };
    viewport_for_bounds(
        &bounds,
        area.width,
        area.height,
        MIN_ZOOM,
        FIT_MAX_ZOOM,
        FIT_PADDING,
    )
}

/// A node's size in world units: the one it was resized to, else [`NODE_SIZE`]. A stored size
/// that is not finite is the default, one outside the resize limits is clamped, so nothing is
/// ever drawn at it.
pub fn node_size(node: &Node) -> Size {
    let (width, height) = node.size();
    Size { width, height }
}

/// `size` kept within the resize limits.
pub fn clamp_node_size(size: Size) -> Size {
    Size {
        width: size.width.clamp(MIN_NODE_WIDTH, MAX_NODE_WIDTH),
        height: size.height.clamp(MIN_NODE_HEIGHT, MAX_NODE_HEIGHT),
    }
}

pub fn node_rect(node: &Node) -> Rect {
    Rect {
        origin: point(node.x, node.y),
        size: node_size(node),
    }
}

/// Side of the square grip in a card's bottom right corner that resizes it, in screen pixels.
pub const RESIZE_GRIP: f32 = 14.0;

/// The grip's screen bounds on the card at `origin` / `size` (screen pixels). On a card
/// zoomed out small it shrinks to a third of the card, so it never reaches the output handle.
pub fn resize_grip_bounds(origin: Point, size: Size) -> Rect {
    let side = RESIZE_GRIP.min(size.width / 3.0).min(size.height / 3.0);
    Rect {
        origin: point(origin.x + size.width - side, origin.y + size.height - side),
        size: Size {
            width: side,
            height: side,
        },
    }
}

/// The node whose resize grip is under `screen`: the topmost node whose body is there (see
/// [`node_at`]), when the point is in the corner. The grip beats the body.
pub fn resize_grip_at(diagram: &Diagram, view: &Viewport, screen: Point) -> Option<String> {
    let id = node_at(diagram, view, screen)?;
    let node = diagram.nodes.iter().find(|node| node.id == id)?;
    let world = node_rect(node);
    let origin = to_screen(view, world.origin);
    let grip = resize_grip_bounds(
        origin,
        Size {
            width: world.size.width * view.zoom,
            height: world.size.height * view.zoom,
        },
    );
    (screen.x >= grip.origin.x && screen.y >= grip.origin.y).then_some(id)
}

impl From<Side> for Position {
    fn from(side: Side) -> Self {
        match side {
            Side::Left => Position::Left,
            Side::Right => Position::Right,
            Side::Top => Position::Top,
            Side::Bottom => Position::Bottom,
        }
    }
}

impl From<Position> for Side {
    fn from(position: Position) -> Self {
        match position {
            Position::Left => Side::Left,
            Position::Right => Side::Right,
            Position::Top => Side::Top,
            Position::Bottom => Side::Bottom,
        }
    }
}

impl Position {
    /// The side across the card.
    pub fn opposite(self) -> Position {
        match self {
            Position::Left => Position::Right,
            Position::Right => Position::Left,
            Position::Top => Position::Bottom,
            Position::Bottom => Position::Top,
        }
    }
}

/// The sides an edge leaves and arrives by: its own, else the usual right to left.
pub fn edge_positions(edge: &Edge) -> (Position, Position) {
    (edge.leaves_by().into(), edge.arrives_at().into())
}

/// The middle of the side `position` of `rect`: where that side's connection handle sits.
pub fn handle_point(rect: &Rect, position: Position) -> Point {
    let (x, y, width, height) = (
        rect.origin.x,
        rect.origin.y,
        rect.size.width,
        rect.size.height,
    );
    match position {
        Position::Left => point(x, y + height / 2.0),
        Position::Right => point(x + width, y + height / 2.0),
        Position::Top => point(x + width / 2.0, y),
        Position::Bottom => point(x + width / 2.0, y + height),
    }
}

/// Screen position of the connection handle on a node's side.
fn handle_center(view: &Viewport, node: &Node, position: Position) -> Point {
    to_screen(view, handle_point(&node_rect(node), position))
}

const POSITIONS: [Position; 4] = [
    Position::Right,
    Position::Left,
    Position::Top,
    Position::Bottom,
];

fn within_handle(view: &Viewport, node: &Node, position: Position, screen: Point) -> bool {
    let center = handle_center(view, node, position);
    let (dx, dy) = (screen.x - center.x, screen.y - center.y);
    dx * dx + dy * dy <= HANDLE_RADIUS * HANDLE_RADIUS
}

/// The topmost node (the last one in the list) whose body is under `screen`.
/// A point on a connection handle is not on the body.
pub fn node_at(diagram: &Diagram, view: &Viewport, screen: Point) -> Option<String> {
    let world = to_world(view, screen);
    diagram
        .nodes
        .iter()
        .rev()
        .find(|node| {
            let rect = node_rect(node);
            world.x >= rect.origin.x
                && world.x < rect.origin.x + rect.size.width
                && world.y >= rect.origin.y
                && world.y < rect.origin.y + rect.size.height
                && POSITIONS
                    .iter()
                    .all(|position| !within_handle(view, node, *position, screen))
        })
        .map(|node| node.id.clone())
}

/// The node and side whose connection handle is under `screen`: any of the four handles of a
/// node can start a connection and receive one. The topmost node wins.
pub fn handle_at(diagram: &Diagram, view: &Viewport, screen: Point) -> Option<(String, Position)> {
    diagram.nodes.iter().rev().find_map(|node| {
        POSITIONS
            .iter()
            .find(|position| within_handle(view, node, **position, screen))
            .map(|position| (node.id.clone(), *position))
    })
}

/// The side of `node` (a screen rectangle `origin` / `size`) that `screen` is nearest to. A tie
/// goes to the left, then right, top, bottom.
fn nearest_side(origin: Point, size: Size, screen: Point) -> Position {
    [
        (Position::Left, (screen.x - origin.x).abs()),
        (Position::Right, (origin.x + size.width - screen.x).abs()),
        (Position::Top, (screen.y - origin.y).abs()),
        (Position::Bottom, (origin.y + size.height - screen.y).abs()),
    ]
    .into_iter()
    .min_by(|a, b| a.1.total_cmp(&b.1))
    .map_or(Position::Left, |(position, _)| position)
}

/// Where a connection dropped at `screen` lands: on a handle, that one; on a node's body, the
/// side of that node nearest to the pointer; anywhere else nowhere.
pub fn drop_target_at(
    diagram: &Diagram,
    view: &Viewport,
    screen: Point,
) -> Option<(String, Position)> {
    if let Some(found) = handle_at(diagram, view, screen) {
        return Some(found);
    }
    let id = node_at(diagram, view, screen)?;
    let node = diagram.nodes.iter().find(|node| node.id == id)?;
    let rect = node_rect(node);
    let side = nearest_side(
        to_screen(view, rect.origin),
        Size {
            width: rect.size.width * view.zoom,
            height: rect.size.height * view.zoom,
        },
        screen,
    );
    Some((id, side))
}

pub fn output_handle_at(diagram: &Diagram, view: &Viewport, screen: Point) -> Option<String> {
    diagram
        .nodes
        .iter()
        .rev()
        .find(|node| within_handle(view, node, Position::Right, screen))
        .map(|node| node.id.clone())
}

pub fn input_handle_at(diagram: &Diagram, view: &Viewport, screen: Point) -> Option<String> {
    diagram
        .nodes
        .iter()
        .rev()
        .find(|node| within_handle(view, node, Position::Left, screen))
        .map(|node| node.id.clone())
}

/// How far inside a node's edge the pointer brings that edge's handle into view, in screen
/// pixels. The handle sticks out by [`HANDLE_RADIUS`] on the outside, which counts too.
pub const HANDLE_ZONE: f32 = 20.0;

/// The node and side whose edge the pointer is at, so that edge shows its handle: within
/// [`HANDLE_ZONE`] inside the edge or [`HANDLE_RADIUS`] outside it, along the length of the
/// edge. Near a corner it is the side whose edge is nearer (a tie goes to left, right, top,
/// bottom). The resize grip in the bottom right corner keeps its priority: inside it, no handle
/// shows. The topmost node wins.
pub fn handle_zone_at(
    diagram: &Diagram,
    view: &Viewport,
    screen: Point,
) -> Option<(String, Position)> {
    diagram.nodes.iter().rev().find_map(|node| {
        let rect = node_rect(node);
        let origin = to_screen(view, rect.origin);
        let size = Size {
            width: rect.size.width * view.zoom,
            height: rect.size.height * view.zoom,
        };
        let (right, bottom) = (origin.x + size.width, origin.y + size.height);
        let grip = resize_grip_bounds(origin, size);
        if screen.x >= grip.origin.x && screen.y >= grip.origin.y && screen.x <= right && screen.y <= bottom
        {
            return None;
        }
        let along_height = screen.y >= origin.y && screen.y <= bottom;
        let along_width = screen.x >= origin.x && screen.x <= right;
        // Each side: whether the pointer is in its zone, and how far it is from that edge.
        let candidates = [
            (
                Position::Left,
                along_height
                    && screen.x >= origin.x - HANDLE_RADIUS
                    && screen.x <= origin.x + HANDLE_ZONE,
                (screen.x - origin.x).abs(),
            ),
            (
                Position::Right,
                along_height
                    && screen.x <= right + HANDLE_RADIUS
                    && screen.x >= right - HANDLE_ZONE,
                (screen.x - right).abs(),
            ),
            (
                Position::Top,
                along_width
                    && screen.y >= origin.y - HANDLE_RADIUS
                    && screen.y <= origin.y + HANDLE_ZONE,
                (screen.y - origin.y).abs(),
            ),
            (
                Position::Bottom,
                along_width
                    && screen.y <= bottom + HANDLE_RADIUS
                    && screen.y >= bottom - HANDLE_ZONE,
                (screen.y - bottom).abs(),
            ),
        ];
        candidates
            .into_iter()
            .filter(|(_, in_zone, _)| *in_zone)
            .min_by(|a, b| a.2.total_cmp(&b.2))
            .map(|(side, _, _)| (node.id.clone(), side))
    })
}

/// How far from an edge's curve, in screen pixels, a click still lands on the edge.
pub const EDGE_HIT_TOLERANCE: f32 = 6.0;
/// Straight pieces an edge's curve is cut into for the edge hit test (`edge_paths::edge_at`).
pub(crate) const EDGE_HIT_SEGMENTS: usize = 32;

/// The point at `t` (0 to 1) on a cubic bezier.
pub(crate) fn cubic_point([start, control_a, control_b, end]: [Point; 4], t: f32) -> Point {
    let u = 1.0 - t;
    let (a, b, c, d) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
    point(
        a * start.x + b * control_a.x + c * control_b.x + d * end.x,
        a * start.y + b * control_a.y + c * control_b.y + d * end.y,
    )
}

/// Distance from `p` to the segment from `a` to `b`.
pub(crate) fn distance_to_segment(p: Point, a: Point, b: Point) -> f32 {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let length_squared = dx * dx + dy * dy;
    let t = if length_squared > 0.0 {
        (((p.x - a.x) * dx + (p.y - a.y) * dy) / length_squared).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (p.x - (a.x + t * dx)).hypot(p.y - (a.y + t * dy))
}

/// `calculateControlOffset`.
fn control_offset(distance: f32, curvature: f32) -> f32 {
    if distance >= 0.0 {
        0.5 * distance
    } else {
        curvature * 25.0 * (-distance).sqrt()
    }
}

/// `getControlWithCurvature`: the control point of the handle at `from` on `side`.
fn control(side: Position, from: Point, to: Point, curvature: f32) -> Point {
    match side {
        Position::Left => point(from.x - control_offset(from.x - to.x, curvature), from.y),
        Position::Right => point(from.x + control_offset(to.x - from.x, curvature), from.y),
        Position::Top => point(from.x, from.y - control_offset(from.y - to.y, curvature)),
        Position::Bottom => point(from.x, from.y + control_offset(to.y - from.y, curvature)),
    }
}

/// `getBezierPath` and `getBezierEdgeCenter`, with points instead of an SVG string.
pub fn bezier_path(
    source: Point,
    source_position: Position,
    target: Point,
    target_position: Position,
    curvature: f32,
) -> BezierPath {
    let control_a = control(source_position, source, target, curvature);
    let control_b = control(target_position, target, source, curvature);
    BezierPath {
        start: source,
        control_a,
        control_b,
        end: target,
        label: point(
            source.x * 0.125 + control_a.x * 0.375 + control_b.x * 0.375 + target.x * 0.125,
            source.y * 0.125 + control_a.y * 0.375 + control_b.y * 0.375 + target.y * 0.125,
        ),
    }
}

/// Cubic bezier control points from the right edge middle of `from` to the
/// left edge middle of `to`.
pub fn edge_curve(from: &Rect, to: &Rect) -> [Point; 4] {
    sided_edge_curve(from, Position::Right, to, Position::Left)
}

/// Cubic bezier control points from the handle on side `from_side` of `from` to the handle on
/// side `to_side` of `to`.
pub fn sided_edge_curve(
    from: &Rect,
    from_side: Position,
    to: &Rect,
    to_side: Position,
) -> [Point; 4] {
    sided_connection_curve(from, from_side, handle_point(to, to_side), to_side)
}

/// Cubic bezier control points from the right edge middle of `from` to `end`, entering it from
/// the left: an edge, or the line that follows the pointer while a connection is dragged.
pub fn connection_curve(from: &Rect, end: Point) -> [Point; 4] {
    sided_connection_curve(from, Position::Right, end, Position::Left)
}

/// Cubic bezier control points from the handle on side `from_side` of `from` to `end`, which
/// is entered from side `end_side`. Between two handles on the same side xyflow's curve goes
/// flat, along the edges of the cards, so there it bulges out past the outer of the two.
pub fn sided_connection_curve(
    from: &Rect,
    from_side: Position,
    end: Point,
    end_side: Position,
) -> [Point; 4] {
    let start = handle_point(from, from_side);
    let path = bezier_path(start, from_side, end, end_side, EDGE_CURVATURE);
    let bulge = |span: f32| (span.abs() * SAME_SIDE_BULGE).clamp(MIN_BULGE, MAX_BULGE);
    let (control_a, control_b) = if from_side != end_side {
        (path.control_a, path.control_b)
    } else {
        match end_side {
            Position::Left | Position::Right => {
                let out = bulge(end.y - start.y);
                let x = if end_side == Position::Left {
                    start.x.min(end.x) - out
                } else {
                    start.x.max(end.x) + out
                };
                (point(x, start.y), point(x, end.y))
            }
            Position::Top | Position::Bottom => {
                let out = bulge(end.x - start.x);
                let y = if end_side == Position::Top {
                    start.y.min(end.y) - out
                } else {
                    start.y.max(end.y) + out
                };
                (point(start.x, y), point(end.x, y))
            }
        }
    };
    [path.start, control_a, control_b, path.end]
}

/// Triangle with its tip at `end`, pointing along `tangent` (any length; a zero
/// tangent points right).
pub fn arrow_head(end: Point, tangent: Point) -> [Point; 3] {
    let length = tangent.x.hypot(tangent.y);
    let (dx, dy) = if length > 0.0 && length.is_finite() {
        (tangent.x / length, tangent.y / length)
    } else {
        (1.0, 0.0)
    };
    let base = point(end.x - dx * ARROW_LENGTH, end.y - dy * ARROW_LENGTH);
    [
        end,
        point(
            base.x - dy * ARROW_HALF_WIDTH,
            base.y + dx * ARROW_HALF_WIDTH,
        ),
        point(
            base.x + dy * ARROW_HALF_WIDTH,
            base.y - dx * ARROW_HALF_WIDTH,
        ),
    ]
}

/// Chords per rounded corner when a rounded rectangle is sampled into a polyline.
const CORNER_STEPS: usize = 8;

/// The outline of `bounds` with corners of `radius`, as a closed polyline (the first point is not
/// repeated at the end), clockwise from the top left corner. Empty for a rectangle with no area.
pub(crate) fn rounded_outline(bounds: &Rect, radius: f32) -> Vec<Point> {
    let Rect { origin, size } = *bounds;
    let empty = |length: f32| length.is_nan() || length <= 0.;
    if empty(size.width) || empty(size.height) {
        return Vec::new();
    }
    let radius = radius.clamp(0., size.width.min(size.height) / 2.);
    let (left, top) = (origin.x, origin.y);
    let (right, bottom) = (left + size.width, top + size.height);
    // Corner centers with the angle each arc starts at, clockwise on screen (y down).
    let corners = [
        (left + radius, top + radius, std::f32::consts::PI),
        (right - radius, top + radius, -std::f32::consts::FRAC_PI_2),
        (right - radius, bottom - radius, 0.),
        (left + radius, bottom - radius, std::f32::consts::FRAC_PI_2),
    ];
    let mut points = Vec::new();
    for (center_x, center_y, start) in corners {
        if radius == 0. {
            points.push(point(center_x, center_y));
            continue;
        }
        for step in 0..=CORNER_STEPS {
            let angle = start + std::f32::consts::FRAC_PI_2 * step as f32 / CORNER_STEPS as f32;
            points.push(point(
                center_x + radius * angle.cos(),
                center_y + radius * angle.sin(),
            ));
        }
    }
    points
}

/// The outline of `bounds` (see [`rounded_outline`]) cut into dashes `dash` long with `gap`
/// between them, as one polyline per dash. `phase` slides the dashes along the outline, so a
/// growing phase makes them travel clockwise. The pattern is stretched a little so that a whole
/// number of dashes fits the loop: it has no seam. Empty when there is no outline or no dash.
pub(crate) fn dashed_outline(
    bounds: &Rect,
    radius: f32,
    dash: f32,
    gap: f32,
    phase: f32,
) -> Vec<Vec<Point>> {
    let outline = rounded_outline(bounds, radius);
    let drawable = dash > 0. && gap >= 0. && phase.is_finite();
    if outline.len() < 2 || !drawable {
        return Vec::new();
    }
    // The sides of the closed loop, with where each starts along it.
    let mut sides: Vec<(Point, Point, f32)> = Vec::with_capacity(outline.len());
    let mut length = 0.;
    for index in 0..outline.len() {
        let (from, to) = (outline[index], outline[(index + 1) % outline.len()]);
        sides.push((from, to, length));
        length += (to.x - from.x).hypot(to.y - from.y);
    }
    if length.is_nan() || length <= 0. {
        return Vec::new();
    }
    let period = dash + gap;
    let count = (length / period).round().max(1.);
    let stretch = length / (count * period);
    let (dash, period) = (dash * stretch, period * stretch);

    let at = |distance: f32| -> Point {
        let (from, to, start) = sides
            .iter()
            .rev()
            .find(|(_, _, start)| *start <= distance)
            .copied()
            .unwrap_or(sides[0]);
        let side = (to.x - from.x).hypot(to.y - from.y);
        let along = if side > 0. {
            ((distance - start) / side).clamp(0., 1.)
        } else {
            0.
        };
        point(
            from.x + (to.x - from.x) * along,
            from.y + (to.y - from.y) * along,
        )
    };
    let mut dashes = Vec::new();
    // The dash that starts before the loop does is cut there and continues at its end.
    let mut start = phase.rem_euclid(period) - period;
    while start < length {
        let (from, to) = (start.max(0.), (start + dash).min(length));
        if to > from {
            let mut points = vec![at(from)];
            points.extend(
                sides
                    .iter()
                    .filter(|(_, _, start)| *start > from && *start < to)
                    .map(|(vertex, _, _)| *vertex),
            );
            points.push(at(to));
            dashes.push(points);
        }
        start += period;
    }
    dashes
}

/// Free space, in screen pixels, between a node moved out from under the inspector and the panel.
pub(crate) const REVEAL_GAP: f32 = 16.0;
/// How close to the left side of the view a node moved out from under the inspector may get.
pub(crate) const REVEAL_MARGIN: f32 = 8.0;

/// How far to scroll (`(dx, dy)`, screen pixels) so a node that the panel covers, wholly or in
/// part, ends up just left of the panel (`gap` away) with its vertical center on the panel's.
/// `None` when the node is clear of the panel. When the room left of the panel is narrower than
/// the node (a view in a narrow dock), the node goes `gap` below the panel instead, kept inside
/// the `view` horizontally. When neither fits, it goes left but never past `margin` from the
/// left side of the view: a node wider than the room shows its left edge. Both rects are on
/// screen, so the zoom is already in them.
pub(crate) fn reveal_beside(
    node: Rect,
    panel: Rect,
    view: Size,
    gap: f32,
    margin: f32,
) -> Option<(f32, f32)> {
    let covered = node.origin.x < panel.origin.x + panel.size.width
        && node.origin.x + node.size.width > panel.origin.x
        && node.origin.y < panel.origin.y + panel.size.height
        && node.origin.y + node.size.height > panel.origin.y;
    if !covered {
        return None;
    }
    let right = node.origin.x + node.size.width;
    let room_left = panel.origin.x - gap - margin;
    let below = panel.origin.y + panel.size.height + gap;
    if room_left < node.size.width && below + node.size.height <= view.height - margin {
        let dx = (view.width - margin - right)
            .min(0.0)
            .max(margin - node.origin.x);
        return Some((dx, below - node.origin.y));
    }
    let dx = (panel.origin.x - gap - right)
        .max(margin - node.origin.x)
        .min(0.0);
    let dy = (panel.origin.y + panel.size.height / 2.0) - (node.origin.y + node.size.height / 2.0);
    Some((dx, dy))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn pt(x: f32, y: f32) -> Point {
        Point { x, y }
    }

    fn placed(x: f32, y: f32, width: f32, height: f32) -> Rect {
        Rect {
            origin: pt(x, y),
            size: Size { width, height },
        }
    }

    const WIDE_VIEW: Size = Size {
        width: 1000.,
        height: 800.,
    };

    #[test]
    fn a_node_clear_of_the_panel_stays() {
        let panel = placed(700., 10., 280., 400.);
        for node in [
            placed(100., 100., 240., 88.),
            placed(460., 100., 240., 88.), // touches the panel's left side
            placed(800., 420., 240., 88.), // below it
            placed(800., -200., 240., 88.), // above it
        ] {
            assert_eq!(
                reveal_beside(node, panel, WIDE_VIEW, 16., 8.),
                None,
                "{node:?}"
            );
        }
    }

    #[test]
    fn a_covered_node_goes_left_of_the_panel_with_its_center_on_the_panel_s() {
        let panel = placed(700., 10., 280., 400.);
        let node = placed(800., 300., 240., 88.);
        let (dx, dy) = reveal_beside(node, panel, WIDE_VIEW, 16., 8.).unwrap();
        assert_eq!(node.origin.x + node.size.width + dx, 700. - 16.);
        assert_eq!(node.origin.y + node.size.height / 2. + dy, 10. + 200.);
        // Only partly covered counts too.
        let node = placed(600., 100., 240., 88.);
        let (dx, dy) = reveal_beside(node, panel, WIDE_VIEW, 16., 8.).unwrap();
        assert_eq!(node.origin.x + node.size.width + dx, 684.);
        assert_eq!(node.origin.y + node.size.height / 2. + dy, 210.);
    }

    #[test]
    fn without_room_on_the_left_the_node_goes_below_the_panel() {
        let view = Size {
            width: 480.,
            height: 900.,
        };
        let panel = placed(185., 51., 280., 405.);
        let node = placed(330., 100., 240., 88.);
        let (dx, dy) = reveal_beside(node, panel, view, 16., 8.).unwrap();
        assert_eq!(node.origin.y + dy, 51. + 405. + 16.);
        assert_eq!(node.origin.x + node.size.width + dx, 480. - 8., "inside the view");
        // A node inside the view keeps its place across.
        let node = placed(200., 100., 240., 88.);
        let (dx, _) = reveal_beside(node, panel, view, 16., 8.).unwrap();
        assert_eq!(dx, 0.);
    }

    #[test]
    fn the_node_never_goes_past_the_left_margin() {
        // No room below the panel either.
        let view = Size {
            width: 600.,
            height: 400.,
        };
        let panel = placed(300., 0., 280., 400.);
        let node = placed(350., 100., 500., 88.);
        let (dx, _) = reveal_beside(node, panel, view, 16., 8.).unwrap();
        assert_eq!(node.origin.x + dx, 8., "its left edge stays in view");
        // A node already left of the margin is not pushed right, under the panel.
        let node = placed(-50., 100., 400., 88.);
        let (dx, _) = reveal_beside(node, panel, view, 16., 8.).unwrap();
        assert_eq!(dx, 0.);
    }

    fn polyline_length(points: &[Point]) -> f32 {
        points
            .windows(2)
            .map(|pair| (pair[1].x - pair[0].x).hypot(pair[1].y - pair[0].y))
            .sum()
    }

    fn rect(width: f32, height: f32) -> Rect {
        Rect {
            origin: pt(10., 20.),
            size: Size { width, height },
        }
    }

    #[test]
    fn a_dashed_outline_covers_dash_over_period_of_the_loop() {
        // 100 by 50 with square corners is 300 around: 30 periods of 10, 6 of each lit.
        for phase in [0., 3., 7.5, 123.4, -4.] {
            let dashes = dashed_outline(&rect(100., 50.), 0., 6., 4., phase);
            let total: f32 = dashes.iter().map(|dash| polyline_length(dash)).sum();
            assert!((total - 180.).abs() < 0.01, "phase {phase}: {total}");
            assert!(dashes.iter().all(|dash| dash.len() >= 2));
        }
        // Rounded corners: dash/period of the sampled loop whatever the phase.
        let bounds = rect(240., 88.);
        let outline = rounded_outline(&bounds, 8.);
        let (last, first) = (outline[outline.len() - 1], outline[0]);
        let around = polyline_length(&outline) + (first.x - last.x).hypot(first.y - last.y);
        for phase in [0., 1., 5.5] {
            let dashes = dashed_outline(&bounds, 8., 6., 4., phase);
            let total: f32 = dashes.iter().map(|dash| polyline_length(dash)).sum();
            assert!((total - around * 0.6).abs() < 0.1, "{total} of {around}");
        }
    }

    #[test]
    fn the_phase_moves_the_dashes_along_the_loop_and_a_period_brings_them_back() {
        let bounds = rect(100., 50.);
        let dashes = |phase: f32| dashed_outline(&bounds, 0., 6., 4., phase);
        assert_ne!(dashes(0.), dashes(2.));
        assert_eq!(dashes(0.)[0][0], pt(10., 20.), "starts at the first corner");
        assert_eq!(dashes(2.)[0][0], pt(12., 20.), "moved 2 clockwise");
        let (zero, period) = (dashes(0.), dashes(10.));
        assert_eq!(zero.len(), period.len());
        for (a, b) in zero.iter().flatten().zip(period.iter().flatten()) {
            assert!((a.x - b.x).abs() < 0.01 && (a.y - b.y).abs() < 0.01);
        }
    }

    #[test]
    fn the_outline_is_a_closed_loop_and_the_dashes_lie_on_it() {
        let bounds = rect(100., 50.);
        let outline = rounded_outline(&bounds, 8.);
        assert_eq!(outline.len(), 4 * (CORNER_STEPS + 1));
        for point in &outline {
            assert!(point.x >= 10. - 0.01 && point.x <= 110.01, "{point:?}");
            assert!(point.y >= 20. - 0.01 && point.y <= 70.01, "{point:?}");
        }
        // Closed: the loop's last side runs from the last point back to the first, both on
        // the left edge.
        assert!((outline[0].x - 10.).abs() < 0.01);
        assert!((outline[outline.len() - 1].x - 10.).abs() < 0.01);
        for dash in dashed_outline(&bounds, 0., 6., 4., 3.) {
            for point in dash {
                let on_x = (point.x - 10.).abs() < 0.01 || (point.x - 110.).abs() < 0.01;
                let on_y = (point.y - 20.).abs() < 0.01 || (point.y - 70.).abs() < 0.01;
                assert!(on_x || on_y, "{point:?}");
            }
        }
    }

    #[test]
    fn a_dashed_outline_without_area_or_dash_is_empty() {
        assert!(dashed_outline(&rect(0., 50.), 8., 6., 4., 0.).is_empty());
        assert!(dashed_outline(&rect(50., 0.), 8., 6., 4., 0.).is_empty());
        assert!(dashed_outline(&rect(-5., -5.), 8., 6., 4., 0.).is_empty());
        assert!(dashed_outline(&rect(50., 50.), 8., 0., 4., 0.).is_empty());
        assert!(dashed_outline(&rect(50., 50.), 8., 6., 4., f32::NAN).is_empty());
        // A radius larger than the box is clamped, not a panic.
        assert!(!dashed_outline(&rect(10., 10.), 99., 6., 4., 0.).is_empty());
        assert!(rounded_outline(&Rect::default(), 8.).is_empty());
    }

    fn node(id: &str, x: f32, y: f32) -> Node {
        Node {
            id: id.into(),
            title: String::new(),
            agent: None,
            prompt: String::new(),
            x,
            y,
            color: None,
            background: None,
            icon: None,
            width: None,
            height: None,
            settings: Default::default(),
            coordinator: false,
            integrator: false,
            start: None,
        }
    }

    fn diagram(nodes: Vec<Node>) -> Diagram {
        Diagram {
            id: "d".into(),
            title: "d".into(),
            nodes,
            edges: Vec::new(),
            viewport: Viewport::default(),
            settings: Default::default(),
            created: None,
        }
    }

    fn view(x: f32, y: f32, zoom: f32) -> Viewport {
        Viewport { x, y, zoom }
    }

    fn rect_at(x: f32, y: f32) -> Rect {
        Rect {
            origin: pt(x, y),
            size: NODE_SIZE,
        }
    }

    #[test]
    fn screen_and_world_are_inverse() {
        let v = view(-130.5, 77.25, 1.7);
        let world = pt(311.0, -42.5);
        let back = to_world(&v, to_screen(&v, world));
        assert!((back.x - world.x).abs() < 1e-3 && (back.y - world.y).abs() < 1e-3);
        let screen = pt(12.0, 640.0);
        let back = to_screen(&v, to_world(&v, screen));
        assert!((back.x - screen.x).abs() < 1e-3 && (back.y - screen.y).abs() < 1e-3);
    }

    #[test]
    fn zooming_keeps_the_point_under_the_cursor_fixed() {
        let v = view(40.0, -25.0, 1.3);
        let anchor = pt(300.0, 200.0);
        let before = to_world(&v, anchor);
        let zoomed = zoom_at(&v, anchor, 1.5);
        assert!(zoomed.zoom > v.zoom);
        let after = to_world(&zoomed, anchor);
        assert!((before.x - after.x).abs() < 1e-3 && (before.y - after.y).abs() < 1e-3);
    }

    #[test]
    fn zoom_is_clamped() {
        let v = Viewport::default();
        let anchor = pt(10.0, 10.0);
        let big = zoom_at(&v, anchor, 1.0e6).zoom;
        let small = zoom_at(&v, anchor, 1.0e-6).zoom;
        assert!((0.2..=3.0).contains(&big) && big == 3.0);
        assert!((0.2..=3.0).contains(&small) && small == 0.2);
    }

    #[test]
    fn fit_shows_every_node_and_never_zooms_in_past_one() {
        let area = Size {
            width: 800.0,
            height: 600.0,
        };
        let one = fit(&[node("a", 10.0, 10.0)], area);
        assert!(one.zoom <= 1.0);

        let nodes = [node("a", -900.0, -300.0), node("b", 1200.0, 700.0)];
        let v = fit(&nodes, area);
        assert!(v.zoom < 1.0);
        for n in &nodes {
            let r = node_rect(n);
            let tl = to_screen(&v, r.origin);
            let br = to_screen(
                &v,
                pt(r.origin.x + r.size.width, r.origin.y + r.size.height),
            );
            assert!(tl.x >= 0.0 && tl.y >= 0.0, "{tl:?}");
            assert!(br.x <= area.width && br.y <= area.height, "{br:?}");
        }
    }

    #[test]
    fn fit_of_no_nodes_is_the_default_viewport() {
        let area = Size {
            width: 800.0,
            height: 600.0,
        };
        assert_eq!(fit(&[], area), Viewport::default());
    }

    #[test]
    fn fit_is_finite_for_a_zero_area() {
        let v = fit(
            &[node("a", 0.0, 0.0)],
            Size {
                width: 0.0,
                height: 0.0,
            },
        );
        assert!(v.x.is_finite() && v.y.is_finite() && v.zoom.is_finite());
    }

    #[test]
    fn the_node_drawn_last_wins_a_click_where_two_overlap() {
        let d = diagram(vec![node("under", 0.0, 0.0), node("over", 50.0, 20.0)]);
        let v = Viewport::default();
        assert_eq!(node_at(&d, &v, pt(100.0, 50.0)).as_deref(), Some("over"));
        assert_eq!(node_at(&d, &v, pt(10.0, 10.0)).as_deref(), Some("under"));
        assert_eq!(node_at(&d, &v, pt(900.0, 900.0)), None);
    }

    #[test]
    fn a_click_on_the_output_handle_is_not_a_click_on_the_node_body() {
        let d = diagram(vec![node("a", 0.0, 0.0)]);
        let v = view(20.0, 30.0, 1.0);
        let handle = pt(20.0 + NODE_SIZE.width, 30.0 + NODE_SIZE.height / 2.0);
        assert_eq!(output_handle_at(&d, &v, handle).as_deref(), Some("a"));
        assert_eq!(node_at(&d, &v, handle), None);
        assert_eq!(input_handle_at(&d, &v, handle), None);
        let body = pt(20.0 + 100.0, 30.0 + 20.0);
        assert_eq!(node_at(&d, &v, body).as_deref(), Some("a"));
        assert_eq!(output_handle_at(&d, &v, body), None);
    }

    #[test]
    fn a_node_is_drawn_at_its_own_size_or_the_default() {
        let mut n = node("a", 10.0, 20.0);
        assert_eq!(node_size(&n), NODE_SIZE);
        n.width = Some(300.0);
        n.height = Some(120.0);
        assert_eq!(
            node_rect(&n),
            Rect {
                origin: pt(10.0, 20.0),
                size: Size {
                    width: 300.0,
                    height: 120.0
                }
            }
        );
        n.width = Some(f32::NAN);
        n.height = Some(5000.0);
        assert_eq!(node_size(&n).width, NODE_SIZE.width);
        assert_eq!(node_size(&n).height, MAX_NODE_HEIGHT);
    }

    #[test]
    fn hit_tests_and_handles_follow_a_resized_node() {
        let mut big = node("a", 0.0, 0.0);
        big.width = Some(400.0);
        big.height = Some(200.0);
        let d = diagram(vec![big]);
        let v = Viewport::default();
        assert_eq!(node_at(&d, &v, pt(350.0, 150.0)).as_deref(), Some("a"));
        assert_eq!(node_at(&d, &v, pt(401.0, 150.0)), None);
        assert_eq!(
            output_handle_at(&d, &v, pt(400.0, 100.0)).as_deref(),
            Some("a")
        );
        assert_eq!(output_handle_at(&d, &v, pt(NODE_SIZE.width, 44.0)), None);
        let bounds = fit(
            &d.nodes,
            Size {
                width: 528.0,
                height: 328.0,
            },
        );
        assert_eq!(
            bounds.zoom, 1.0,
            "400 x 200 plus 64 px margins fits 528 x 328"
        );
    }

    #[test]
    fn the_grip_beats_the_body_in_the_bottom_right_corner_only() {
        let d = diagram(vec![node("a", 0.0, 0.0)]);
        let v = Viewport::default();
        let grip = |x: f32, y: f32| resize_grip_at(&d, &v, pt(x, y));
        assert_eq!(
            grip(NODE_SIZE.width - 3.0, NODE_SIZE.height - 3.0).as_deref(),
            Some("a")
        );
        assert_eq!(
            grip(NODE_SIZE.width - RESIZE_GRIP - 1.0, NODE_SIZE.height - 3.0),
            None
        );
        assert_eq!(
            grip(NODE_SIZE.width - 3.0, NODE_SIZE.height - RESIZE_GRIP - 1.0),
            None
        );
        assert_eq!(
            grip(NODE_SIZE.width + 3.0, NODE_SIZE.height - 3.0),
            None,
            "outside"
        );
        // The output handle at the right middle is not the grip.
        assert_eq!(grip(NODE_SIZE.width, NODE_SIZE.height / 2.0), None);
        // Zoomed out, the grip shrinks and stays clear of the handle.
        let far = view(0.0, 0.0, 0.2);
        let card = NODE_SIZE.height * 0.2;
        assert_eq!(
            resize_grip_at(&d, &far, pt(47.0, card - 1.0)).as_deref(),
            Some("a")
        );
        assert_eq!(resize_grip_at(&d, &far, pt(47.0, card / 2.0)), None);
    }

    #[test]
    fn the_pointer_at_an_edge_of_a_node_picks_that_side_and_only_that_side() {
        let d = diagram(vec![node("a", 0.0, 0.0)]);
        let v = Viewport::default();
        let middle = NODE_SIZE.height / 2.0;
        let zone = |x: f32, y: f32| handle_zone_at(&d, &v, pt(x, y));
        assert_eq!(zone(5.0, middle), Some(("a".into(), Position::Left)));
        assert_eq!(zone(-HANDLE_RADIUS, middle), Some(("a".into(), Position::Left)));
        assert_eq!(
            zone(NODE_SIZE.width - 5.0, middle),
            Some(("a".into(), Position::Right))
        );
        assert_eq!(
            zone(NODE_SIZE.width + HANDLE_RADIUS, 1.0),
            Some(("a".into(), Position::Right))
        );
        // The middle of the body, far from both edges, and outside the node, show nothing.
        assert_eq!(zone(NODE_SIZE.width / 2.0, middle), None);
        assert_eq!(zone(-HANDLE_RADIUS - 1.0, middle), None);
        // Below the bottom edge by more than a handle's radius.
        assert_eq!(zone(5.0, NODE_SIZE.height + HANDLE_RADIUS + 1.0), None);
    }

    #[test]
    fn the_pointer_at_the_top_or_bottom_edge_picks_that_side() {
        let d = diagram(vec![node("a", 0.0, 0.0)]);
        let v = Viewport::default();
        let (width, height) = (NODE_SIZE.width, NODE_SIZE.height);
        let zone = |x: f32, y: f32| handle_zone_at(&d, &v, pt(x, y));
        assert_eq!(zone(width / 2.0, 5.0), Some(("a".into(), Position::Top)));
        assert_eq!(zone(width / 2.0, HANDLE_ZONE), Some(("a".into(), Position::Top)));
        assert_eq!(
            zone(width / 2.0, -HANDLE_RADIUS),
            Some(("a".into(), Position::Top))
        );
        assert_eq!(zone(width / 2.0, -HANDLE_RADIUS - 1.0), None);
        assert_eq!(
            zone(width / 2.0, height - 5.0),
            Some(("a".into(), Position::Bottom))
        );
        assert_eq!(
            zone(width / 2.0, height + HANDLE_RADIUS),
            Some(("a".into(), Position::Bottom))
        );
        assert_eq!(zone(width / 2.0, height + HANDLE_RADIUS + 1.0), None);
        // Just past the left or right end of the top edge there is no top zone.
        assert_eq!(zone(-HANDLE_RADIUS - 1.0, 5.0), None);
        assert_eq!(zone(width + HANDLE_RADIUS + 1.0, 5.0), None);
        // The middle of the body shows nothing.
        assert_eq!(zone(width / 2.0, height / 2.0), None);
    }

    #[test]
    fn at_a_corner_the_nearer_edge_wins_and_the_resize_grip_keeps_its_corner() {
        let d = diagram(vec![node("a", 0.0, 0.0)]);
        let v = Viewport::default();
        let (width, height) = (NODE_SIZE.width, NODE_SIZE.height);
        let zone = |x: f32, y: f32| handle_zone_at(&d, &v, pt(x, y)).map(|(_, side)| side);
        // Top left: nearer the left edge, nearer the top edge, and equally near.
        assert_eq!(zone(3.0, 10.0), Some(Position::Left));
        assert_eq!(zone(10.0, 3.0), Some(Position::Top));
        assert_eq!(zone(5.0, 5.0), Some(Position::Left));
        // Top right and bottom left.
        assert_eq!(zone(width - 3.0, 10.0), Some(Position::Right));
        assert_eq!(zone(width - 10.0, 3.0), Some(Position::Top));
        assert_eq!(zone(3.0, height - 10.0), Some(Position::Left));
        assert_eq!(zone(10.0, height - 3.0), Some(Position::Bottom));
        // Bottom right: the grip is the corner, the handles start beside it.
        assert_eq!(zone(width - 3.0, height - 3.0), None);
        assert_eq!(zone(width - 3.0, height - RESIZE_GRIP - 1.0), Some(Position::Right));
        assert_eq!(zone(width - RESIZE_GRIP - 1.0, height - 3.0), Some(Position::Bottom));
    }

    #[test]
    fn every_handle_of_a_node_is_hit_and_none_is_the_body() {
        let d = diagram(vec![node("a", 0.0, 0.0), node("b", 600.0, 400.0)]);
        let v = view(30.0, 40.0, 1.5);
        let rect = node_rect(&d.nodes[0]);
        for side in [
            Position::Left,
            Position::Right,
            Position::Top,
            Position::Bottom,
        ] {
            let center = to_screen(&v, handle_point(&rect, side));
            assert_eq!(handle_at(&d, &v, center), Some(("a".into(), side)), "{side:?}");
            assert_eq!(node_at(&d, &v, center), None, "{side:?}");
            let almost = pt(center.x + HANDLE_RADIUS - 0.5, center.y);
            assert_eq!(handle_at(&d, &v, almost), Some(("a".into(), side)));
            let past = pt(center.x + HANDLE_RADIUS + 1.0, center.y);
            assert_ne!(handle_at(&d, &v, past).map(|(_, s)| s), Some(side));
        }
        // The body is neither.
        let body = to_screen(&v, pt(120.0, 44.0));
        assert_eq!(handle_at(&d, &v, body), None);
        assert_eq!(node_at(&d, &v, body).as_deref(), Some("a"));
    }

    #[test]
    fn a_drop_on_a_body_snaps_to_the_nearest_side_and_a_drop_on_a_handle_keeps_it() {
        let d = diagram(vec![node("a", 0.0, 0.0)]);
        let v = view(100.0, 50.0, 2.0);
        let drop = |x: f32, y: f32| drop_target_at(&d, &v, to_screen(&v, pt(x, y)));
        let side = |x: f32, y: f32| drop(x, y).map(|(_, side)| side);
        let (width, height) = (NODE_SIZE.width, NODE_SIZE.height);
        assert_eq!(side(30.0, 44.0), Some(Position::Left));
        assert_eq!(side(width - 30.0, 44.0), Some(Position::Right));
        assert_eq!(side(width / 2.0 + 30.0, 20.0), Some(Position::Top));
        assert_eq!(side(width / 2.0 - 30.0, height - 15.0), Some(Position::Bottom));
        // On a handle: that handle, whatever the nearest side of the body is.
        let top = handle_point(&node_rect(&d.nodes[0]), Position::Top);
        assert_eq!(side(top.x, top.y), Some(Position::Top));
        assert_eq!(drop(top.x, top.y).map(|(id, _)| id).as_deref(), Some("a"));
        // Outside every node.
        assert_eq!(drop(width + 100.0, 500.0), None);
    }

    #[test]
    fn handle_points_are_the_middles_of_the_four_sides() {
        let rect = Rect {
            origin: pt(10.0, 20.0),
            size: Size {
                width: 200.0,
                height: 80.0,
            },
        };
        assert_eq!(handle_point(&rect, Position::Left), pt(10.0, 60.0));
        assert_eq!(handle_point(&rect, Position::Right), pt(210.0, 60.0));
        assert_eq!(handle_point(&rect, Position::Top), pt(110.0, 20.0));
        assert_eq!(handle_point(&rect, Position::Bottom), pt(110.0, 100.0));
    }

    #[test]
    fn every_pair_of_sides_gives_a_curve_between_those_handles_leaving_and_arriving_outward() {
        let from = rect_at(0.0, 0.0);
        let to = rect_at(500.0, 300.0);
        let outward = |side: Position| match side {
            Position::Left => (-1.0, 0.0),
            Position::Right => (1.0, 0.0),
            Position::Top => (0.0, -1.0),
            Position::Bottom => (0.0, 1.0),
        };
        let sides = [
            Position::Left,
            Position::Right,
            Position::Top,
            Position::Bottom,
        ];
        let mut pairs = 0;
        for from_side in sides {
            for to_side in sides {
                let [start, control_a, control_b, end] =
                    sided_edge_curve(&from, from_side, &to, to_side);
                assert_eq!(start, handle_point(&from, from_side), "{from_side:?}");
                assert_eq!(end, handle_point(&to, to_side), "{to_side:?}");
                // The curve leaves the source along its outward direction, and the last stretch
                // runs into the target against its outward direction.
                let (ox, oy) = outward(from_side);
                let (dx, dy) = (control_a.x - start.x, control_a.y - start.y);
                assert!(dx * ox + dy * oy > 0.0, "{from_side:?}->{to_side:?} leaves wrongly");
                assert!(dx * oy == 0.0 && dy * ox == 0.0, "sideways: {dx} {dy}");
                let (ox, oy) = outward(to_side);
                let (dx, dy) = (control_b.x - end.x, control_b.y - end.y);
                assert!(dx * ox + dy * oy > 0.0, "{from_side:?}->{to_side:?} arrives wrongly");
                assert!(dx * oy == 0.0 && dy * ox == 0.0, "sideways: {dx} {dy}");
                pairs += 1;
            }
        }
        assert_eq!(pairs, 16);
    }

    #[test]
    fn a_bottom_to_top_edge_is_a_vertical_s_curve() {
        let from = rect_at(100.0, 0.0);
        let to = rect_at(100.0, 300.0);
        let [start, control_a, control_b, end] =
            sided_edge_curve(&from, Position::Bottom, &to, Position::Top);
        assert_eq!(start, pt(220.0, 88.0));
        assert_eq!(end, pt(220.0, 300.0));
        assert_eq!((control_a.x, control_b.x), (220.0, 220.0));
        // Both controls are half way: the curve leaves downward and arrives downward.
        assert!(start.y < control_a.y && control_a.y <= control_b.y && control_b.y < end.y);
    }

    #[test]
    fn an_edge_without_sides_leaves_by_the_right_and_arrives_at_the_left() {
        let mut edge = Edge {
            from: "a".into(),
            to: "b".into(),
            from_side: None,
            to_side: None,
            kind: orchestrator::EdgeKind::AfterSuccess,
            wait_minutes: None,
        };
        assert_eq!(edge_positions(&edge), (Position::Right, Position::Left));
        edge.from_side = Some(Side::Bottom);
        edge.to_side = Some(Side::Top);
        assert_eq!(edge_positions(&edge), (Position::Bottom, Position::Top));
        for position in [
            Position::Left,
            Position::Right,
            Position::Top,
            Position::Bottom,
        ] {
            assert_eq!(Position::from(Side::from(position)), position);
            assert_eq!(position.opposite().opposite(), position);
        }
    }

    #[test]
    fn the_input_handle_sits_on_the_left_edge_middle() {
        let d = diagram(vec![node("a", 0.0, 0.0)]);
        let v = Viewport::default();
        let handle = pt(0.0, NODE_SIZE.height / 2.0);
        assert_eq!(input_handle_at(&d, &v, handle).as_deref(), Some("a"));
        assert_eq!(node_at(&d, &v, handle), None);
    }

    /// The view's edge hit test, on the bezier this file draws (see [`crate::edge_paths`] for
    /// the routed case).
    #[test]
    fn a_click_near_an_edge_curve_hits_it_and_a_click_further_away_does_not() {
        let edge_at = |d: &Diagram, v: &Viewport, screen: Point| {
            crate::edge_paths::edge_at(&crate::edge_paths::edge_paths(d), v, screen)
        };
        let mut d = diagram(vec![node("a", 0.0, 0.0), node("b", 400.0, 100.0)]);
        d.edges.push(orchestrator::Edge {
            from: "a".into(),
            to: "b".into(),
            from_side: None,
            to_side: None,
            kind: orchestrator::EdgeKind::AfterSuccess,
            wait_minutes: None,
        });
        let edge = Some(d.edges[0].clone());
        let v = view(10.0, 20.0, 2.0);
        // The middle of the curve, as xyflow places an edge label.
        let [start, control_a, control_b, end] =
            edge_curve(&rect_at(0.0, 0.0), &rect_at(400.0, 100.0));
        let middle = bezier_path(start, Position::Right, end, Position::Left, EDGE_CURVATURE).label;
        assert_eq!((control_a, control_b), (pt(320.0, 44.0), pt(320.0, 144.0)));
        let on_curve = to_screen(&v, middle);
        assert_eq!(edge_at(&d, &v, on_curve), edge);
        let near = pt(on_curve.x, on_curve.y + EDGE_HIT_TOLERANCE - 1.0);
        assert_eq!(edge_at(&d, &v, near), edge);
        let away = pt(on_curve.x, on_curve.y + EDGE_HIT_TOLERANCE * 3.0);
        assert_eq!(edge_at(&d, &v, away), None);
        // Both ends of the curve, at the handles.
        assert_eq!(edge_at(&d, &v, to_screen(&v, start)), edge);
        assert_eq!(edge_at(&d, &v, to_screen(&v, end)), edge);
        // An edge to a node that is gone is not drawn, so it cannot be hit.
        d.nodes.pop();
        assert_eq!(edge_at(&d, &v, on_curve), None);
    }

    #[test]
    fn an_edge_between_nodes_in_the_same_column_still_has_finite_points() {
        let curve = edge_curve(&rect_at(100.0, 0.0), &rect_at(100.0, 200.0));
        for p in curve {
            assert!(p.x.is_finite() && p.y.is_finite(), "{p:?}");
        }
        assert_eq!(curve[0], pt(340.0, 44.0));
        assert_eq!(curve[3], pt(100.0, 244.0));
    }

    #[test]
    fn an_edge_runs_from_the_right_edge_to_the_left_edge() {
        let curve = edge_curve(&rect_at(0.0, 0.0), &rect_at(400.0, 100.0));
        assert_eq!(curve[0], pt(240.0, 44.0));
        assert_eq!(curve[3], pt(400.0, 144.0));
        assert_eq!(curve[1], pt(320.0, 44.0));
        assert_eq!(curve[2], pt(320.0, 144.0));
    }

    #[test]
    fn the_arrow_head_points_along_the_tangent() {
        let [tip, a, b] = arrow_head(pt(100.0, 50.0), pt(1.0, 0.0));
        assert_eq!(tip, pt(100.0, 50.0));
        assert!(a.x < tip.x && b.x < tip.x);
        assert!((a.y - 50.0).abs() > 1.0 && (a.y - 50.0 + (b.y - 50.0)).abs() < 1e-3);
        let [_, c, d] = arrow_head(pt(0.0, 0.0), pt(0.0, 0.0));
        assert!(c.x.is_finite() && d.y.is_finite());
    }

    fn close(actual: f32, expected: f64) -> bool {
        (f64::from(actual) - expected).abs() <= 1e-3 * expected.abs().max(1.0)
    }

    fn num(value: &Value) -> f32 {
        value.as_f64().expect("finite number") as f32
    }

    fn rect_of(value: &Value) -> Rect {
        Rect {
            origin: pt(num(&value["x"]), num(&value["y"])),
            size: Size {
                width: num(&value["width"]),
                height: num(&value["height"]),
            },
        }
    }

    fn view_of(value: &Value) -> Viewport {
        let t = value.as_array().expect("transform");
        view(num(&t[0]), num(&t[1]), num(&t[2]))
    }

    fn position_of(value: Option<&Value>, default: Position) -> Position {
        match value.and_then(Value::as_str) {
            None => default,
            Some("left") => Position::Left,
            Some("right") => Position::Right,
            Some("top") => Position::Top,
            Some("bottom") => Position::Bottom,
            Some(other) => panic!("unknown position {other}"),
        }
    }

    #[test]
    fn matches_the_xyflow_cases_recorded_from_the_typescript_original() {
        let mut checked = 0;
        for (index, line) in include_str!("../tests/xyflow_cases.jsonl")
            .lines()
            .enumerate()
        {
            let case: Value = serde_json::from_str(line).expect("valid json line");
            let args = case["args"].as_array().expect("args");
            let ok = &case["ok"];
            let name = case["fn"].as_str().expect("fn");
            let fail = |what: &str| panic!("line {}: {name} {what}: {line}", index + 1);
            match name {
                "getBoundsOfRects" => {
                    let got = bounds_of_rects(&rect_of(&args[0]), &rect_of(&args[1]));
                    let ok = rect_of(ok);
                    let pairs = [
                        (got.origin.x, ok.origin.x),
                        (got.origin.y, ok.origin.y),
                        (got.size.width, ok.size.width),
                        (got.size.height, ok.size.height),
                    ];
                    for (g, e) in pairs {
                        if !close(g, f64::from(e)) {
                            fail(&format!("got {got:?}"));
                        }
                    }
                }
                "rendererPointToPoint" => {
                    let got = to_screen(
                        &view_of(&args[1]),
                        pt(num(&args[0]["x"]), num(&args[0]["y"])),
                    );
                    if !close(got.x, ok["x"].as_f64().unwrap())
                        || !close(got.y, ok["y"].as_f64().unwrap())
                    {
                        fail(&format!("got {got:?}"));
                    }
                }
                "pointToRendererPoint" => {
                    let got = to_world(
                        &view_of(&args[1]),
                        pt(num(&args[0]["x"]), num(&args[0]["y"])),
                    );
                    if !close(got.x, ok["x"].as_f64().unwrap())
                        || !close(got.y, ok["y"].as_f64().unwrap())
                    {
                        fail(&format!("got {got:?}"));
                    }
                }
                "getViewportForBounds" => {
                    let f = |value: &Value| value.as_f64().expect("finite number");
                    let b = &args[0];
                    let got = viewport_for_bounds_f64(
                        [f(&b["x"]), f(&b["y"]), f(&b["width"]), f(&b["height"])],
                        f(&args[1]),
                        f(&args[2]),
                        f(&args[3]),
                        f(&args[4]),
                        f(&args[5]),
                    );
                    let expected = [f(&ok["x"]), f(&ok["y"]), f(&ok["zoom"])];
                    for (g, e) in got.iter().zip(expected) {
                        if (g - e).abs() > 1e-3 * e.abs().max(1.0) {
                            fail(&format!("got {got:?}"));
                        }
                    }
                }
                "getBezierPath" => {
                    let o = &args[0];
                    let got = bezier_path(
                        pt(num(&o["sourceX"]), num(&o["sourceY"])),
                        position_of(o.get("sourcePosition"), Position::Bottom),
                        pt(num(&o["targetX"]), num(&o["targetY"])),
                        position_of(o.get("targetPosition"), Position::Top),
                        o.get("curvature").map_or(0.25, num),
                    );
                    let c = ok.as_array().unwrap();
                    let (cx, cy) = (c[1].as_f64().unwrap(), c[2].as_f64().unwrap());
                    if !close(got.label.x, cx) || !close(got.label.y, cy) {
                        fail(&format!("label {:?}", got.label));
                    }
                    // `M{sx},{sy} C{ax},{ay} {bx},{by} {tx},{ty}`
                    let path = c[0].as_str().unwrap().replace(['M', 'C'], "");
                    let n: Vec<f64> = path
                        .split([',', ' '])
                        .map(|s| s.parse().expect("number in path"))
                        .collect();
                    let points = [got.start, got.control_a, got.control_b, got.end];
                    for (i, p) in points.iter().enumerate() {
                        if !close(p.x, n[i * 2]) || !close(p.y, n[i * 2 + 1]) {
                            fail(&format!("point {i} got {p:?}"));
                        }
                    }
                }
                other => panic!("unexpected case function {other}"),
            }
            checked += 1;
        }
        assert!(checked > 500, "only {checked} cases checked");
    }
}
