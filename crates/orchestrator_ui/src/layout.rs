// Derived from Archify (Apache-2.0, Copyright (c) 2026 tt-a1i (Archify), Copyright (c) 2025
// Cocoon AI), https://github.com/tt-a1i/archify commit 3dccf81688933b5a019b2487c806ccf2c54e840b:
// `automaticComponentPositions` (archify/renderers/architecture/automatic-placement.mjs) and
// `shortestOrthogonalGridRoute` (archify/renderers/shared/route-quality.mjs). Changed: ported
// to Rust, reduced to the paths the diagram view reaches. See the crate's NOTICE.

//! Archify's automatic placement and edge routing. [`place`] lays cards out in columns from left
//! to right, and [`route`] finds an orthogonal path between two cards around the others.
//!
//! [`place`] is `automaticComponentPositions` on a canvas with no edge, for cards without pins,
//! frames, labels or edge sides, which the diagram view never has: the layered placement
//! (`forwardOrder`, `layOutIsland`, `layOutSiblings`). Archify's parallel paths, frame
//! attachments, alternative island layouts, pinned cards and the top-to-bottom fallback for wide
//! drafts are not ported. [`route`] is `shortestOrthogonalGridRoute` with the values Archify's
//! architecture router passes it; its avoided segments, frame borders, `accept` callback and
//! metrics are not ported.

mod placement;
mod routing;

use crate::geometry::{Point, Position, Rect, Size};

pub use routing::{GridRequest, GridRoute, Side, grid_route};

/// The obstacle grid search as Archify's architecture router runs it.
const ROUTE_CLEARANCE: f64 = 2.;
const ROUTE_MAXIMUM_OBSTACLES: f64 = 80.;
/// The most cards besides its two ends that [`route`] searches around (the two ends count as
/// obstacles too). With more, it returns `None`.
pub const ROUTE_MAXIMUM_OTHER_CARDS: usize = 78;
const ROUTE_ENDPOINT_STUB: f64 = 24.;
const ROUTE_MAXIMUM_GRID_NODES: f64 = 4096.;
const ROUTE_MINIMUM_SEGMENT: f64 = 16.;
const ROUTE_BEND_PENALTY: f64 = 48.;

/// Where each card goes, in the order of `nodes`, with no two cards overlapping. An edge runs
/// from the left column to the right one, except where it closes a loop. Edges between cards
/// that are not in `nodes`, and an edge from a card to itself, are ignored. Ids should be
/// unique; when one repeats, every copy gets the place of the last. A width or height that is not
/// a finite number or is negative is laid out as 0, and one past a million as a million, so every
/// position is finite.
pub fn place(nodes: &[(String, Size)], edges: &[(String, String)]) -> Vec<(String, Point)> {
    let cards: Vec<(&str, [f64; 2])> = nodes
        .iter()
        .map(|(id, size)| (id.as_str(), [f64::from(size.width), f64::from(size.height)]))
        .collect();
    let links: Vec<(&str, &str)> = edges
        .iter()
        .map(|(from, to)| (from.as_str(), to.as_str()))
        .collect();
    placement::component_positions(&cards, &links)
        .into_iter()
        .zip(nodes)
        .map(|([x, y], (id, _))| {
            (
                id.clone(),
                Point {
                    x: x as f32,
                    y: y as f32,
                },
            )
        })
        .collect()
}

/// An orthogonal polyline from the right middle of `edge.0` (its output handle) to the left
/// middle of `edge.1` (its input handle) that keeps clear of both cards and every obstacle.
/// `None` when there is no such path, or more than 78 obstacles to search around.
pub fn route(edge: (&Rect, &Rect), obstacles: &[Rect]) -> Option<Vec<Point>> {
    route_sided(edge, (Position::Right, Position::Left), obstacles)
}

fn routing_side(position: Position) -> Side {
    match position {
        Position::Left => Side::Left,
        Position::Right => Side::Right,
        Position::Top => Side::Top,
        Position::Bottom => Side::Bottom,
    }
}

/// [`route`] between the handles on the sides `sides.0` of `edge.0` and `sides.1` of `edge.1`:
/// the polyline starts and ends at those handle points.
pub fn route_sided(
    edge: (&Rect, &Rect),
    sides: (Position, Position),
    obstacles: &[Rect],
) -> Option<Vec<Point>> {
    let (from, to) = edge;
    let bounds = |rect: &Rect| {
        [
            rect.origin.x,
            rect.origin.y,
            rect.size.width,
            rect.size.height,
        ]
        .map(f64::from)
    };
    // The middle of a side, worked out in `f64` as Archify does.
    let handle = |rect: &Rect, side: Position| {
        let [x, y, width, height] = bounds(rect);
        match side {
            Position::Left => [x, y + height / 2.],
            Position::Right => [x + width, y + height / 2.],
            Position::Top => [x + width / 2., y],
            Position::Bottom => [x + width / 2., y + height],
        }
    };
    let start = handle(from, sides.0);
    let end = handle(to, sides.1);
    let request = GridRequest {
        start,
        end,
        points: vec![start, end],
        obstacles: [bounds(from), bounds(to)]
            .into_iter()
            .chain(obstacles.iter().map(bounds))
            .collect(),
        from_side: routing_side(sides.0),
        to_side: routing_side(sides.1),
        clearance: ROUTE_CLEARANCE,
        maximum_obstacle_count: ROUTE_MAXIMUM_OBSTACLES,
        endpoint_stub: ROUTE_ENDPOINT_STUB,
        maximum_grid_nodes: ROUTE_MAXIMUM_GRID_NODES,
        minimum_segment: ROUTE_MINIMUM_SEGMENT,
        bend_penalty: ROUTE_BEND_PENALTY,
    };
    let found = grid_route(&request)?;
    Some(
        found
            .points
            .into_iter()
            .map(|[x, y]| Point {
                x: x as f32,
                y: y as f32,
            })
            .collect(),
    )
}
