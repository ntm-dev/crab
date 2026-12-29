//! Where the view puts nodes and edges with Archify's placement and routing (see
//! [`crate::layout`]). An edge is drawn as xyflow's bezier from the output handle to the input
//! handle (see [`crate::geometry`]); only when that curve runs through a third card does it take
//! Archify's orthogonal route around the cards, if there is one. Drawing and the edge hit test
//! both read [`edge_paths`], so a click lands on the line that is drawn.

use crate::{
    edit::Selection,
    geometry::{
        ARROW_LENGTH, EDGE_HIT_SEGMENTS, EDGE_HIT_TOLERANCE, Point, Position, Rect, arrow_head,
        cubic_point, distance_to_segment, edge_positions, node_rect, node_size, sided_edge_curve,
        to_screen,
    },
    layout,
    style::{
        EDGE_DASH, EDGE_DASH_GAP, EDGE_LOOP_DASH, EDGE_LOOP_GAP, EDGE_ORIGIN_DASH, EDGE_ORIGIN_GAP,
    },
};
use orchestrator::{Diagram, Edge, Viewport};
use std::rc::Rc;

/// The line an edge is drawn along.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum EdgePath {
    /// xyflow's cubic bezier: start, two control points, end.
    Bezier([Point; 4]),
    /// Archify's orthogonal route, from the output handle to the input handle.
    Polyline(Vec<Point>),
}

impl EdgePath {
    fn map(&self, f: impl Fn(Point) -> Point) -> EdgePath {
        match self {
            EdgePath::Bezier(curve) => EdgePath::Bezier(curve.map(f)),
            EdgePath::Polyline(points) => {
                EdgePath::Polyline(points.iter().copied().map(f).collect())
            }
        }
    }

    fn reversed(&self) -> EdgePath {
        match self {
            EdgePath::Bezier([start, control_a, control_b, end]) => {
                EdgePath::Bezier([*end, *control_b, *control_a, *start])
            }
            EdgePath::Polyline(points) => {
                EdgePath::Polyline(points.iter().rev().copied().collect())
            }
        }
    }

    /// The path as straight pieces: the bezier cut into [`EDGE_HIT_SEGMENTS`], or the polyline.
    pub(crate) fn pieces(&self) -> Vec<Point> {
        match self {
            EdgePath::Bezier(curve) => (0..=EDGE_HIT_SEGMENTS)
                .map(|step| cubic_point(*curve, step as f32 / EDGE_HIT_SEGMENTS as f32))
                .collect(),
            EdgePath::Polyline(points) => points.clone(),
        }
    }

    /// The end of the path and the direction it arrives in. For a bezier that is the direction of
    /// the last stretch as long as the arrowhead, not the tangent at the very end: a curve that
    /// bends sharply into a handle would otherwise get an arrowhead that points away from the
    /// line drawn under it.
    fn arrival(&self) -> Option<(Point, Point)> {
        let (before, end) = match self {
            EdgePath::Bezier(curve) => {
                let end = curve[3];
                let steps = EDGE_HIT_SEGMENTS * 4;
                let before = (1..=steps)
                    .map(|step| cubic_point(*curve, 1. - step as f32 / steps as f32))
                    .find(|p| (end.x - p.x).hypot(end.y - p.y) >= ARROW_LENGTH)
                    .unwrap_or(curve[2]);
                (before, end)
            }
            EdgePath::Polyline(points) => match points.as_slice() {
                [.., before, end] => (*before, *end),
                _ => return None,
            },
        };
        Some((
            end,
            Point {
                x: end.x - before.x,
                y: end.y - before.y,
            },
        ))
    }
}

/// Whether the segment from `a` to `b` runs through the inside of `rect` (touching its border
/// does not count).
pub(crate) fn segment_enters(a: Point, b: Point, rect: &Rect) -> bool {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let (mut enter, mut leave) = (0_f32, 1_f32);
    let sides = [
        (-dx, a.x - rect.origin.x),
        (dx, rect.origin.x + rect.size.width - a.x),
        (-dy, a.y - rect.origin.y),
        (dy, rect.origin.y + rect.size.height - a.y),
    ];
    for (direction, room) in sides {
        if direction == 0. {
            if room <= 0. {
                return false;
            }
        } else if direction < 0. {
            enter = enter.max(room / direction);
        } else {
            leave = leave.min(room / direction);
        }
    }
    enter < leave
}

/// The least room between two cards for an arrow out of the right of one into the left of the
/// other. With less, it would double back behind the cards.
const SIDE_ROOM: f32 = 24.;

/// The sides an edge is drawn from and to: those it was given, else out of the right into the
/// left as long as the next card is on the right. Around a card that is under, over or to the
/// left of the one before, that arrow would loop behind both, so it takes the facing sides.
fn drawn_sides(edge: &Edge, from: &Rect, to: &Rect) -> (Position, Position) {
    let sides = edge_positions(edge);
    let has_own_sides = edge.from_side.is_some() || edge.to_side.is_some();
    let right = to.origin.x - (from.origin.x + from.size.width);
    if has_own_sides || edge.kind.is_loop() || right >= SIDE_ROOM {
        return sides;
    }
    let left = from.origin.x - (to.origin.x + to.size.width);
    let below = to.origin.y - (from.origin.y + from.size.height);
    let above = from.origin.y - (to.origin.y + to.size.height);
    let facing = [
        (below, (Position::Bottom, Position::Top)),
        (above, (Position::Top, Position::Bottom)),
        (left, (Position::Left, Position::Right)),
    ];
    facing
        .into_iter()
        .filter(|(room, _)| *room > 0.)
        .max_by(|(a, _), (b, _)| a.total_cmp(b))
        .map_or(sides, |(_, facing)| facing)
}

/// The path of every edge whose two nodes exist, in world units, in the order of the edges.
pub(crate) fn edge_paths(diagram: &Diagram) -> Vec<(Edge, EdgePath)> {
    let rects: Vec<(&str, Rect)> = diagram
        .nodes
        .iter()
        .map(|node| (node.id.as_str(), node_rect(node)))
        .collect();
    let rect_of = |id: &str| rects.iter().find(|(node, _)| *node == id).map(|(_, r)| *r);
    diagram
        .edges
        .iter()
        .filter_map(|edge| {
            let (from, to) = (rect_of(&edge.from)?, rect_of(&edge.to)?);
            let sides = drawn_sides(edge, &from, &to);
            let curve = sided_edge_curve(&from, sides.0, &to, sides.1);
            let is_other = |id: &str| id != edge.from && id != edge.to;
            // `route` gives up past its limit, so the bezier is all there can be.
            let other_count = rects.iter().filter(|(id, _)| is_other(id)).count();
            if other_count > layout::ROUTE_MAXIMUM_OTHER_CARDS {
                return Some((edge.clone(), EdgePath::Bezier(curve)));
            }
            let others: Vec<Rect> = rects
                .iter()
                .filter(|(id, _)| is_other(id))
                .map(|(_, rect)| *rect)
                .collect();
            // A loop goes back past its own two cards, which would cover it too.
            let own: &[Rect] = if edge.kind.is_loop() {
                &[from, to]
            } else {
                &[]
            };
            let blocked = EdgePath::Bezier(curve).pieces().windows(2).any(|piece| {
                others
                    .iter()
                    .chain(own)
                    .any(|r| segment_enters(piece[0], piece[1], r))
            });
            let path = match blocked
                .then(|| layout::route_sided((&from, &to), sides, &others))
                .flatten()
            {
                Some(points) => EdgePath::Polyline(points),
                None => EdgePath::Bezier(curve),
            };
            Some((edge.clone(), path))
        })
        .collect()
}

/// The topmost edge (the last one in the list) whose drawn path passes within
/// [`EDGE_HIT_TOLERANCE`] screen pixels of `screen`. `paths` are those of [`edge_paths`], in
/// world units; the view passes the ones it drew, from its [`EdgePathCache`]. An edge to a
/// missing node has no path, so it cannot be hit.
pub(crate) fn edge_at(paths: &[(Edge, EdgePath)], view: &Viewport, screen: Point) -> Option<Edge> {
    paths
        .iter()
        .rev()
        .find(|(_, path)| {
            path.map(|world| to_screen(view, world))
                .pieces()
                .windows(2)
                .any(|piece| distance_to_segment(screen, piece[0], piece[1]) <= EDGE_HIT_TOLERANCE)
        })
        .map(|(edge, _)| edge.clone())
}

/// The paths of the last diagram drawn, worked out again only when a node moves or an edge
/// changes: routing searches a grid, too much to repeat on every frame.
#[derive(Default)]
pub(crate) struct EdgePathCache {
    nodes: Vec<(String, Rect)>,
    edges: Vec<Edge>,
    paths: Rc<[(Edge, EdgePath)]>,
}

impl EdgePathCache {
    pub(crate) fn paths(&mut self, diagram: &Diagram) -> Rc<[(Edge, EdgePath)]> {
        let same_nodes = self.nodes.len() == diagram.nodes.len()
            && self
                .nodes
                .iter()
                .zip(&diagram.nodes)
                .all(|((id, rect), node)| *id == node.id && *rect == node_rect(node));
        if !same_nodes || self.edges != diagram.edges {
            self.nodes = diagram
                .nodes
                .iter()
                .map(|node| (node.id.clone(), node_rect(node)))
                .collect();
            self.edges = diagram.edges.clone();
            self.paths = edge_paths(diagram).into();
        }
        self.paths.clone()
    }
}

/// An edge in screen coordinates: its path and the triangle of its arrowhead.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct EdgeShape {
    pub path: EdgePath,
    pub arrow: [Point; 3],
    pub selected: bool,
    /// Whether the task the arrow points to is running: dots travel along it.
    pub active: bool,
    /// Dash and gap, in world units, of an arrow that is not the default kind; `None`: solid.
    pub dash: Option<(f32, f32)>,
    /// Whether the task the edge leaves failed, so the run won't go along it: drawn dashed in
    /// the error color.
    pub failed: bool,
    /// Whether the edge joins the coordinator and a task it added, rather than being part of the
    /// diagram: drawn dotted, and light while nothing travels along it.
    pub origin: bool,
}

/// Which way the arrow between the coordinator and a task it added points.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OriginDirection {
    /// The task was given out and has not ended.
    ToTask,
    /// The task ended, so its result went back to the coordinator.
    BackToCoordinator,
}

/// The point `fraction` (0 to 1) of the way along the polyline `points`, measured by length.
pub(crate) fn point_along(points: &[Point], fraction: f32) -> Option<Point> {
    let length = |a: Point, b: Point| (b.x - a.x).hypot(b.y - a.y);
    let total: f32 = points.windows(2).map(|p| length(p[0], p[1])).sum();
    if total.is_nan() || total <= 0. {
        return points.first().copied();
    }
    let mut left = fraction.clamp(0., 1.) * total;
    for piece in points.windows(2) {
        let piece_length = length(piece[0], piece[1]);
        if left <= piece_length && piece_length > 0. {
            let t = left / piece_length;
            return Some(Point {
                x: piece[0].x + (piece[1].x - piece[0].x) * t,
                y: piece[0].y + (piece[1].y - piece[0].y) * t,
            });
        }
        left -= piece_length;
    }
    points.last().copied()
}

/// The shapes of `paths`. Computed in world units and then mapped to the screen, so the
/// arrowhead scales with the zoom like the rest of the diagram. `origin_direction` tells the
/// arrows between the coordinator and a task it added, and which way each points now.
pub(crate) fn edge_shapes(
    paths: &[(Edge, EdgePath)],
    view: &Viewport,
    selection: Option<&Selection>,
    is_active: &dyn Fn(&Edge) -> bool,
    has_failed: &dyn Fn(&str) -> bool,
    origin_direction: &dyn Fn(&Edge) -> Option<OriginDirection>,
) -> Vec<EdgeShape> {
    paths
        .iter()
        .filter_map(|(edge, path)| {
            let direction = origin_direction(edge);
            let origin = direction.is_some();
            let path = match direction {
                Some(OriginDirection::BackToCoordinator) => path.reversed(),
                Some(OriginDirection::ToTask) | None => path.clone(),
            };
            let (end, tangent) = path.arrival()?;
            // An arrow "after it ends, even if it failed" still leads on from a failed task.
            let failed = !origin
                && !matches!(edge.kind, orchestrator::EdgeKind::AfterFinish)
                && has_failed(&edge.from);
            Some(EdgeShape {
                path: path.map(|world| to_screen(view, world)),
                arrow: arrow_head(end, tangent).map(|world| to_screen(view, world)),
                selected: selection == Some(&Selection::Edge(edge.clone())),
                active: is_active(edge),
                dash: match edge.kind {
                    _ if origin => Some((EDGE_ORIGIN_DASH, EDGE_ORIGIN_GAP)),
                    _ if failed => Some((EDGE_DASH, EDGE_DASH_GAP)),
                    orchestrator::EdgeKind::AfterSuccess => None,
                    orchestrator::EdgeKind::AfterFinish => Some((EDGE_DASH, EDGE_DASH_GAP)),
                    orchestrator::EdgeKind::Loop { .. } => Some((EDGE_LOOP_DASH, EDGE_LOOP_GAP)),
                },
                failed,
                origin,
            })
        })
        .collect()
}

/// Archify's placement of every node, for "Auto layout": columns from left to right, loops
/// included, nodes lined up as the diagram's settings say. Every edge goes back to the default
/// sides, out of the right into the left: sides picked for where the nodes were would send the
/// arrows around the cards in the new columns.
pub(crate) fn auto_place(diagram: &mut Diagram) {
    // A loop goes back from right to left: it leaves and arrives by the bottom, under the cards
    // it runs again, and is left out of the ranking so it does not turn the columns around.
    for edge in &mut diagram.edges {
        let back = edge.kind.is_loop().then_some(orchestrator::Side::Bottom);
        edge.from_side = back;
        edge.to_side = back;
    }
    let nodes: Vec<(String, crate::geometry::Size)> = diagram
        .nodes
        .iter()
        .map(|node| (node.id.clone(), node_size(node)))
        .collect();
    let edges: Vec<(String, String)> = diagram
        .forward_edges()
        .map(|edge| (edge.from.clone(), edge.to.clone()))
        .collect();
    let placed = layout::place_aligned(&nodes, &edges, diagram.settings.layout_align);
    for (node, (_, at)) in diagram.nodes.iter_mut().zip(placed) {
        node.x = at.x;
        node.y = at.y;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::edge_curve;
    use orchestrator::{Node, Side};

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

    fn edge(from: &str, to: &str) -> Edge {
        Edge {
            from: from.into(),
            to: to.into(),
            from_side: None,
            to_side: None,
            kind: orchestrator::EdgeKind::AfterSuccess,
            wait_minutes: None,
        }
    }

    fn sided_edge(from: &str, from_side: Side, to: &str, to_side: Side) -> Edge {
        Edge {
            from_side: Some(from_side),
            to_side: Some(to_side),
            ..edge(from, to)
        }
    }

    fn diagram(nodes: Vec<Node>, edges: Vec<Edge>) -> Diagram {
        Diagram {
            id: "d".into(),
            title: "d".into(),
            nodes,
            edges,
            viewport: Viewport::default(),
            settings: Default::default(),
            created: None,
        }
    }

    /// `a` and `c` in a row with `b` between them, on the line from `a` to `c`.
    fn blocked() -> Diagram {
        diagram(
            vec![node("a", 0., 0.), node("b", 400., 0.), node("c", 800., 0.)],
            vec![edge("a", "c")],
        )
    }

    #[test]
    fn an_edge_clear_of_other_cards_keeps_its_bezier() {
        let d = diagram(
            vec![
                node("a", 0., 0.),
                node("b", 400., 300.),
                node("c", 800., 0.),
            ],
            vec![edge("a", "c")],
        );
        let paths = edge_paths(&d);
        let curve = edge_curve(&node_rect(&d.nodes[0]), &node_rect(&d.nodes[2]));
        assert_eq!(paths, vec![(edge("a", "c"), EdgePath::Bezier(curve))]);
    }

    #[test]
    fn an_edge_takes_the_facing_sides_of_cards_that_are_not_left_to_right() {
        use Position::{Bottom, Left, Right, Top};
        let from = node_rect(&node("a", 400., 400.));
        let sides = |edge: &Edge, x: f32, y: f32| {
            drawn_sides(edge, &from, &node_rect(&node("b", x, y)))
        };
        let plain = edge("a", "b");
        for (x, y, expected) in [
            (760., 400., (Right, Left)),
            (760., 900., (Right, Left)),
            (400., 600., (Bottom, Top)),
            (540., 600., (Bottom, Top)),
            (300., 700., (Bottom, Top)),
            (400., 200., (Top, Bottom)),
            (0., 420., (Left, Right)),
            // One card on the other: no sides face each other.
            (420., 420., (Right, Left)),
        ] {
            assert_eq!(sides(&plain, x, y), expected, "to ({x}, {y})");
        }

        let given = sided_edge("a", Side::Top, "b", Side::Bottom);
        assert_eq!(sides(&given, 400., 600.), (Top, Bottom), "sides it was given");
        let back = Edge {
            kind: orchestrator::EdgeKind::Loop {
                rounds: 3,
                stop_when: String::new(),
            },
            ..edge("a", "b")
        };
        assert_eq!(sides(&back, 0., 420.), (Right, Left), "a loop");
    }

    #[test]
    fn an_edge_behind_a_third_card_is_routed_around_it() {
        let d = blocked();
        let paths = edge_paths(&d);
        let [(_, EdgePath::Polyline(points))] = paths.as_slice() else {
            panic!("not routed: {paths:?}");
        };
        let middle = node_rect(&d.nodes[1]);
        assert!(points.len() > 2, "{points:?}");
        assert!(
            points
                .windows(2)
                .all(|piece| !segment_enters(piece[0], piece[1], &middle)),
            "{points:?}"
        );
        assert_eq!(points.first(), Some(&Point { x: 240., y: 44. }));
        assert_eq!(points.last(), Some(&Point { x: 800., y: 44. }));
        // The arrow still arrives from the left, at the input handle.
        let shapes = edge_shapes(&edge_paths(&d), &Viewport::default(), None, &|_| false, &|_| false, &|_| None);
        assert_eq!(shapes[0].arrow[0], Point { x: 800., y: 44. });
        assert!(shapes[0].arrow[1].x < 800.);
    }

    #[test]
    fn the_arrowhead_of_a_steep_bezier_points_along_the_line_drawn_into_the_handle() {
        // Steep: 90 across, 184 up, as in a master with two sub tasks above and below.
        let curve = [
            Point { x: 0., y: 184. },
            Point { x: 45., y: 184. },
            Point { x: 45., y: 0. },
            Point { x: 90., y: 0. },
        ];
        let (end, tangent) = EdgePath::Bezier(curve).arrival().unwrap();
        assert_eq!(end, curve[3]);
        // The last stretch rises: the end tangent alone would be exactly horizontal.
        assert!(tangent.y < -1., "{tangent:?}");
        assert!(tangent.x > 0., "{tangent:?}");
    }

    #[test]
    fn point_along_measures_by_length() {
        let line = [
            Point { x: 0., y: 0. },
            Point { x: 10., y: 0. },
            Point { x: 10., y: 30. },
        ];
        assert_eq!(point_along(&line, 0.), Some(Point { x: 0., y: 0. }));
        assert_eq!(point_along(&line, 0.25), Some(Point { x: 10., y: 0. }));
        assert_eq!(point_along(&line, 0.5), Some(Point { x: 10., y: 10. }));
        assert_eq!(point_along(&line, 1.), Some(Point { x: 10., y: 30. }));
        assert_eq!(point_along(&[], 0.5), None);
    }

    #[test]
    fn a_click_on_a_routed_edge_hits_it_and_one_where_the_bezier_would_be_does_not() {
        let d = blocked();
        let view = Viewport {
            x: 15.,
            y: -20.,
            zoom: 1.5,
        };
        let paths = edge_paths(&d);
        let [(_, EdgePath::Polyline(points))] = paths.as_slice() else {
            panic!("not routed: {paths:?}");
        };
        // The middle of the longest stretch of the route, which runs above or below `b`.
        let (a, b) = points
            .windows(2)
            .map(|piece| (piece[0], piece[1]))
            .max_by(|x, y| {
                let length = |(a, b): &(Point, Point)| (b.x - a.x).abs() + (b.y - a.y).abs();
                length(x).total_cmp(&length(y))
            })
            .expect("a segment");
        let on_route = to_screen(
            &view,
            Point {
                x: (a.x + b.x) / 2.,
                y: (a.y + b.y) / 2.,
            },
        );
        assert_eq!(edge_at(&paths, &view, on_route), Some(edge("a", "c")));
        // The straight bezier from `a` to `c` runs at y = 44 through `b`; it is not drawn.
        let undrawn = to_screen(&view, Point { x: 520., y: 44. });
        assert_eq!(edge_at(&paths, &view, undrawn), None);
        // A bezier that is drawn is still hit along its curve.
        let clear = diagram(
            vec![node("a", 0., 0.), node("c", 800., 0.)],
            vec![edge("a", "c")],
        );
        assert_eq!(
            edge_at(&edge_paths(&clear), &view, undrawn),
            Some(edge("a", "c"))
        );
    }

    #[test]
    fn past_the_route_limit_a_blocked_edge_stays_a_bezier_as_route_would_leave_it() {
        // `b` blocks `a` to `c`; the rest sit far below, out of the way.
        let with_others = |count: usize| {
            let mut d = blocked();
            for index in 1..count {
                d.nodes
                    .push(node(&format!("far{index}"), index as f32 * 300., 2000.));
            }
            d
        };
        let at_limit = with_others(layout::ROUTE_MAXIMUM_OTHER_CARDS);
        assert!(matches!(edge_paths(&at_limit)[0].1, EdgePath::Polyline(_)));

        let past = with_others(layout::ROUTE_MAXIMUM_OTHER_CARDS + 1);
        let curve = edge_curve(&node_rect(&past.nodes[0]), &node_rect(&past.nodes[2]));
        assert_eq!(edge_paths(&past)[0].1, EdgePath::Bezier(curve));
        // The same answer the search itself gives with that many cards.
        let others: Vec<Rect> = past
            .nodes
            .iter()
            .skip(1)
            .filter(|n| n.id != "c")
            .map(node_rect)
            .collect();
        assert_eq!(others.len(), layout::ROUTE_MAXIMUM_OTHER_CARDS + 1);
        let ends = (node_rect(&past.nodes[0]), node_rect(&past.nodes[2]));
        assert_eq!(layout::route((&ends.0, &ends.1), &others), None);
    }

    #[test]
    fn the_cache_follows_a_moved_node() {
        let mut d = blocked();
        let mut cache = EdgePathCache::default();
        assert!(matches!(cache.paths(&d)[0].1, EdgePath::Polyline(_)));
        d.nodes[1].y = 400.;
        assert!(matches!(cache.paths(&d)[0].1, EdgePath::Bezier(_)));
    }

    #[test]
    fn a_bottom_to_top_edge_is_a_vertical_s_curve_and_its_arrow_points_down() {
        let d = diagram(
            vec![node("a", 100., 0.), node("b", 100., 300.)],
            vec![sided_edge("a", Side::Bottom, "b", Side::Top)],
        );
        let paths = edge_paths(&d);
        let [(_, EdgePath::Bezier([start, control_a, control_b, end]))] = paths.as_slice() else {
            panic!("not a bezier: {paths:?}");
        };
        assert_eq!((*start, *end), (Point { x: 220., y: 88. }, Point { x: 220., y: 300. }));
        assert_eq!((control_a.x, control_b.x), (220., 220.));
        assert!(control_a.y > start.y && control_b.y < end.y);
        let shapes = edge_shapes(&paths, &Viewport::default(), None, &|_| false, &|_| false, &|_| None);
        assert_eq!(shapes[0].arrow[0], Point { x: 220., y: 300. });
        assert!(shapes[0].arrow[1].y < 300. && shapes[0].arrow[2].y < 300.);
        // A click on the middle of the line selects it.
        let middle = Point { x: 220., y: 194. };
        assert_eq!(edge_at(&paths, &Viewport::default(), middle), Some(d.edges[0].clone()));
    }

    #[test]
    fn the_arrow_points_into_the_side_the_edge_arrives_at() {
        let arrow_for = |to_side: Side| {
            let d = diagram(
                vec![node("a", 0., 0.), node("b", 600., 300.)],
                vec![sided_edge("a", Side::Right, "b", to_side)],
            );
            let shape = edge_shapes(&edge_paths(&d), &Viewport::default(), None, &|_| false, &|_| false, &|_| None);
            shape[0].arrow
        };
        let [tip, base_a, base_b] = arrow_for(Side::Left);
        assert!(base_a.x < tip.x && base_b.x < tip.x, "from the left");
        let [tip, base_a, base_b] = arrow_for(Side::Right);
        assert!(base_a.x > tip.x && base_b.x > tip.x, "from the right");
        let [tip, base_a, base_b] = arrow_for(Side::Top);
        assert!(base_a.y < tip.y && base_b.y < tip.y, "from above");
        let [tip, base_a, base_b] = arrow_for(Side::Bottom);
        assert!(base_a.y > tip.y && base_b.y > tip.y, "from below");
    }

    #[test]
    fn the_arrows_a_failed_task_blocks_are_dashed_and_failed() {
        let mut d = diagram(
            vec![node("a", 0., 0.), node("b", 400., 0.), node("c", 400., 300.)],
            vec![edge("a", "b"), edge("a", "c"), edge("b", "c")],
        );
        d.edges[1].kind = orchestrator::EdgeKind::AfterFinish;
        let shapes = edge_shapes(
            &edge_paths(&d),
            &Viewport::default(),
            None,
            &|_| false,
            &|id| id == "a",
            &|_| None,
        );
        let marks: Vec<_> = shapes.iter().map(|s| (s.failed, s.dash)).collect();
        assert_eq!(
            marks,
            [
                (true, Some((EDGE_DASH, EDGE_DASH_GAP))),
                // "Even if it failed": the next task still runs.
                (false, Some((EDGE_DASH, EDGE_DASH_GAP))),
                (false, None),
            ]
        );
    }

    #[test]
    fn the_arrow_into_an_added_task_from_its_coordinator_is_light_and_dotted() {
        // "lead" coordinates and added "x"; "a" waits for "lead" to end, as the user drew it.
        let mut d = diagram(
            vec![node("lead", 0., 0.), node("x", 400., 0.), node("a", 400., 300.)],
            vec![edge("lead", "x"), edge("lead", "a")],
        );
        for edge in &mut d.edges {
            edge.kind = orchestrator::EdgeKind::AfterFinish;
        }
        let paths = edge_paths(&d);
        let shapes_when = |direction: OriginDirection| {
            edge_shapes(
                &paths,
                &Viewport::default(),
                None,
                &|_| true,
                &|_| false,
                &|edge| (edge.from == "lead" && edge.to == "x").then_some(direction),
            )
        };
        let given = shapes_when(OriginDirection::ToTask);
        let marks: Vec<_> = given.iter().map(|s| (s.origin, s.dash)).collect();
        assert_eq!(
            marks,
            [
                (true, Some((EDGE_ORIGIN_DASH, EDGE_ORIGIN_GAP))),
                (false, Some((EDGE_DASH, EDGE_DASH_GAP))),
            ]
        );
        assert_ne!((EDGE_ORIGIN_DASH, EDGE_ORIGIN_GAP), (EDGE_DASH, EDGE_DASH_GAP));

        // Once "x" has ended its arrow leads back to "lead"; the one to "a" stays as it was.
        let returned = shapes_when(OriginDirection::BackToCoordinator);
        let tip = |shape: &EdgeShape| shape.path.pieces().last().copied();
        let tail = |shape: &EdgeShape| shape.path.pieces().first().copied();
        assert_eq!(tip(&given[0]), tail(&returned[0]));
        assert_eq!(tail(&given[0]), tip(&returned[0]));
        assert_ne!(given[0].arrow, returned[0].arrow);
        assert_eq!(given[1], returned[1]);
    }

    #[test]
    fn a_routed_edge_starts_and_ends_at_the_chosen_handles() {
        // `b` stands on the straight line from the bottom of `a` to the top of `c`.
        let d = diagram(
            vec![node("a", 0., 0.), node("b", 0., 300.), node("c", 0., 600.)],
            vec![sided_edge("a", Side::Bottom, "c", Side::Top)],
        );
        let paths = edge_paths(&d);
        let [(_, EdgePath::Polyline(points))] = paths.as_slice() else {
            panic!("not routed: {paths:?}");
        };
        assert_eq!(points.first(), Some(&Point { x: 120., y: 88. }));
        assert_eq!(points.last(), Some(&Point { x: 120., y: 600. }));
        let middle = node_rect(&d.nodes[1]);
        assert!(
            points
                .windows(2)
                .all(|piece| !segment_enters(piece[0], piece[1], &middle)),
            "{points:?}"
        );
        let shapes = edge_shapes(&paths, &Viewport::default(), None, &|_| false, &|_| false, &|_| None);
        assert_eq!(shapes[0].arrow[0], Point { x: 120., y: 600. });
        assert!(shapes[0].arrow[1].y < 600., "arrives from above");
    }

    #[test]
    fn an_edge_without_sides_is_drawn_as_before_and_one_with_the_usual_sides_the_same() {
        let nodes = vec![node("a", 0., 0.), node("b", 400., 100.)];
        let plain = edge_paths(&diagram(nodes.clone(), vec![edge("a", "b")]));
        let explicit = edge_paths(&diagram(
            nodes.clone(),
            vec![sided_edge("a", Side::Right, "b", Side::Left)],
        ));
        assert_eq!(plain[0].1, explicit[0].1);
        let curve = edge_curve(&node_rect(&nodes[0]), &node_rect(&nodes[1]));
        assert_eq!(plain[0].1, EdgePath::Bezier(curve));
    }

    #[test]
    fn the_cache_follows_a_resized_node_and_a_changed_side() {
        let mut d = diagram(
            vec![node("a", 0., 0.), node("b", 400., 100.)],
            vec![edge("a", "b")],
        );
        let mut cache = EdgePathCache::default();
        let before = cache.paths(&d)[0].1.clone();
        d.nodes[0].width = Some(300.);
        let after = cache.paths(&d)[0].1.clone();
        assert_ne!(before, after, "the edge leaves the wider card's right side");
        d.edges[0].from_side = Some(Side::Bottom);
        let sided = cache.paths(&d)[0].1.clone();
        assert_ne!(after, sided);
    }

    #[test]
    fn auto_place_keeps_a_loop_arrow_out_of_the_columns_and_under_the_cards() {
        let mut back = edge("c", "a");
        back.kind = orchestrator::EdgeKind::new_loop();
        let mut d = diagram(
            vec![node("c", 9., 9.), node("b", 9., 9.), node("a", 9., 9.)],
            vec![edge("a", "b"), edge("b", "c"), back],
        );
        auto_place(&mut d);
        let x = |id: &str| d.nodes.iter().find(|node| node.id == id).unwrap().x;
        assert!(x("a") < x("b") && x("b") < x("c"), "the loop does not rank");
        assert_eq!(d.edges[2].from_side, Some(orchestrator::Side::Bottom));
        assert_eq!(d.edges[2].to_side, Some(orchestrator::Side::Bottom));
        assert_eq!(d.edges[0].from_side, None);
    }

    #[test]
    fn a_loop_arrow_stays_clear_of_every_card() {
        for sides in [Some(Side::Bottom), Some(Side::Top), None] {
            for (from, to) in [("b", "a"), ("c", "a")] {
                let mut back = edge(from, to);
                back.kind = orchestrator::EdgeKind::new_loop();
                back.from_side = sides;
                back.to_side = sides;
                let d = diagram(
                    vec![node("a", 0., 0.), node("b", 332., 0.), node("c", 664., 40.)],
                    vec![back],
                );
                let pieces = edge_paths(&d)[0].1.pieces();
                for card in d.nodes.iter().map(node_rect) {
                    assert!(
                        pieces
                            .windows(2)
                            .all(|piece| !segment_enters(piece[0], piece[1], &card)),
                        "{sides:?} {from}->{to}: {pieces:?} runs through {card:?}"
                    );
                }
                // Well away from the cards in the middle, not along their edges.
                let middle = pieces[pieces.len() / 2];
                let bottom = 40. + node_rect(&d.nodes[0]).size.height;
                assert!(
                    sides.is_none() || middle.y > bottom || middle.y < -30.,
                    "{sides:?} {from}->{to}: {middle:?}"
                );
            }
        }
    }

    #[test]
    fn auto_place_lays_out_a_loop_left_to_right_without_overlap() {
        // Loaded from a file edited by hand: `connect` would refuse the closing edge.
        let mut d = diagram(
            vec![node("a", 9., 9.), node("b", 9., 9.), node("c", 9., 9.)],
            vec![edge("a", "b"), edge("b", "c"), edge("c", "a")],
        );
        auto_place(&mut d);
        let rects: Vec<Rect> = d.nodes.iter().map(node_rect).collect();
        assert!(rects[0].origin.x < rects[1].origin.x && rects[1].origin.x < rects[2].origin.x);
        for (index, a) in rects.iter().enumerate() {
            for b in &rects[index + 1..] {
                assert!(
                    a.origin.x + a.size.width <= b.origin.x
                        || b.origin.x + b.size.width <= a.origin.x
                        || a.origin.y + a.size.height <= b.origin.y
                        || b.origin.y + b.size.height <= a.origin.y,
                    "{a:?} {b:?}"
                );
            }
        }
    }

    #[test]
    fn auto_place_puts_every_edge_back_on_the_default_sides() {
        let mut d = diagram(
            vec![node("a", 0., 0.), node("b", 0., 300.), node("c", 0., 600.)],
            vec![
                sided_edge("a", Side::Bottom, "b", Side::Top),
                sided_edge("c", Side::Top, "b", Side::Bottom),
            ],
        );
        auto_place(&mut d);
        assert_eq!(d.edges, vec![edge("a", "b"), edge("c", "b")]);
    }

    #[test]
    fn auto_place_lines_nodes_and_groups_up_by_the_chosen_edge() {
        use orchestrator::LayoutAlign;

        for (align, anchor) in [
            (LayoutAlign::Top, 0.),
            (LayoutAlign::Center, 0.5),
            (LayoutAlign::Bottom, 1.),
        ] {
            let mut tall = node("b", 0., 0.);
            tall.height = Some(240.);
            // `c` is a group of its own, placed beside the group of `a` and `b`.
            let mut d = diagram(
                vec![node("a", 0., 0.), tall, node("c", 0., 0.)],
                vec![edge("a", "b")],
            );
            d.settings.layout_align = align;
            auto_place(&mut d);
            let lines: Vec<f32> = d
                .nodes
                .iter()
                .map(|node| {
                    let rect = node_rect(node);
                    rect.origin.y + rect.size.height * anchor
                })
                .collect();
            assert!(
                lines.iter().all(|line| (line - lines[0]).abs() < 0.01),
                "{align:?}: {lines:?}"
            );
        }
    }
}
