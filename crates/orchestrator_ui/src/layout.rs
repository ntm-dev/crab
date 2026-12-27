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
use orchestrator::LayoutAlign;

pub use routing::{GridRequest, GridRoute, Side, grid_route};

/// How far a route stays from the cards where there is room, so that it does not look like part
/// of a card's border.
const ROUTE_ROOMY_CLEARANCE: f64 = 14.;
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
    place_with(nodes, edges, placement::ARCHIFY_ANCHORS)
}

/// [`place`], with the cards along a path and the islands of connected cards in a row lined up
/// by `align` instead of Archify's choice (cards by their middle, islands by their top). Cards
/// that fan out of one card line up as a stack: with 1 → 2, 3, 4 → 5, `Center` puts 1, 3 and 5 on
/// one line with 2 above 3 and 4 below it, and `Bottom` puts the bottoms of 1, 4 and 5 on one line
/// with 2 and 3 above 4.
pub fn place_aligned(
    nodes: &[(String, Size)],
    edges: &[(String, String)],
    align: LayoutAlign,
) -> Vec<(String, Point)> {
    let anchor = match align {
        LayoutAlign::Top => 0.,
        LayoutAlign::Center => 0.5,
        LayoutAlign::Bottom => 1.,
    };
    place_with(
        nodes,
        edges,
        placement::Anchors {
            cards: anchor,
            islands: anchor,
            stack_siblings: true,
        },
    )
}

fn place_with(
    nodes: &[(String, Size)],
    edges: &[(String, String)],
    anchors: placement::Anchors,
) -> Vec<(String, Point)> {
    let cards: Vec<(&str, [f64; 2])> = nodes
        .iter()
        .map(|(id, size)| (id.as_str(), [f64::from(size.width), f64::from(size.height)]))
        .collect();
    let links: Vec<(&str, &str)> = edges
        .iter()
        .map(|(from, to)| (from.as_str(), to.as_str()))
        .collect();
    placement::component_positions(&cards, &links, anchors)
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
    route_with_clearance(
        edge,
        (Position::Right, Position::Left),
        obstacles,
        ROUTE_CLEARANCE,
    )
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
/// the polyline starts and ends at those handle points. Where there is room it stays further from
/// the cards than Archify's.
pub fn route_sided(
    edge: (&Rect, &Rect),
    sides: (Position, Position),
    obstacles: &[Rect],
) -> Option<Vec<Point>> {
    route_with_clearance(edge, sides, obstacles, ROUTE_ROOMY_CLEARANCE)
        .or_else(|| route_with_clearance(edge, sides, obstacles, ROUTE_CLEARANCE))
}

fn route_with_clearance(
    edge: (&Rect, &Rect),
    sides: (Position, Position),
    obstacles: &[Rect],
    clearance: f64,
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
        clearance,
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

#[cfg(test)]
mod tests {
    use super::*;

    /// 1 → 2, 3, 4 → 5, the ends and the middle cards of different heights, laid out by `align`:
    /// each card's top and bottom, by name.
    fn fan(align: LayoutAlign) -> impl Fn(&str) -> (f32, f32) {
        let height = |id: &str| match id {
            "n1" => 60.,
            "n5" => 100.,
            _ => 80.,
        };
        let nodes: Vec<(String, Size)> = ["n1", "n2", "n3", "n4", "n5"]
            .iter()
            .map(|id| {
                (
                    id.to_string(),
                    Size {
                        width: 200.,
                        height: height(id),
                    },
                )
            })
            .collect();
        let edges: Vec<(String, String)> = [
            ("n1", "n2"),
            ("n1", "n3"),
            ("n1", "n4"),
            ("n2", "n5"),
            ("n3", "n5"),
            ("n4", "n5"),
        ]
        .iter()
        .map(|(from, to)| (from.to_string(), to.to_string()))
        .collect();
        let placed = place_aligned(&nodes, &edges, align);
        move |id: &str| {
            let (_, at) = placed.iter().find(|(placed, _)| placed == id).unwrap();
            (at.y, at.y + height(id))
        }
    }

    fn assert_level(a: f32, b: f32, what: &str) {
        assert!((a - b).abs() < 0.01, "{what}: {a} != {b}");
    }

    #[test]
    fn center_puts_the_middle_sibling_on_the_line_through_both_ends() {
        let card = fan(LayoutAlign::Center);
        let middle = |id: &str| {
            let (top, bottom) = card(id);
            (top + bottom) / 2.
        };
        assert_level(middle("n1"), middle("n3"), "1 and 3");
        assert_level(middle("n5"), middle("n3"), "5 and 3");
        assert!(card("n2").1 < card("n3").0, "2 above 3");
        assert!(card("n4").0 > card("n3").1, "4 below 3");
    }

    #[test]
    fn bottom_puts_the_last_sibling_on_the_line_through_both_ends() {
        let card = fan(LayoutAlign::Bottom);
        assert_level(card("n1").1, card("n4").1, "1 and 4");
        assert_level(card("n5").1, card("n4").1, "5 and 4");
        assert!(card("n3").1 < card("n4").0, "3 above 4");
        assert!(card("n2").1 < card("n3").0, "2 above 3");
    }

    #[test]
    fn top_puts_the_first_sibling_on_the_line_through_both_ends() {
        let card = fan(LayoutAlign::Top);
        assert_level(card("n1").0, card("n2").0, "1 and 2");
        assert_level(card("n5").0, card("n2").0, "5 and 2");
        assert!(card("n3").0 > card("n2").1, "3 below 2");
        assert!(card("n4").0 > card("n3").1, "4 below 3");
    }
}
