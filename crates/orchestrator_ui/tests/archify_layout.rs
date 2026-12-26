//! Archify's automatic placement and orthogonal edge routing (see `src/layout.rs` and the crate's
//! `NOTICE`), checked against cases recorded from the JavaScript original and against the
//! properties the diagram view relies on.
//!
//! `archify_layout_cases.jsonl` was recorded with `rust-anything record` running the Archify
//! JavaScript at commit 3dccf81688933b5a019b2487c806ccf2c54e840b, through a small wrapper that
//! calls `automaticComponentPositions` with `meta.viewBox = [1e6, 1e6]` and
//! `shortestOrthogonalGridRoute` with the architecture router's values. Only the realistic
//! inputs (graphs and cards like the view's) were kept. The wrapper and the recording tooling are
//! not kept in the repository.

use orchestrator_ui::{
    NODE_SIZE, Point, Rect, Size,
    layout::{GridRequest, GridRoute, Side, grid_route, place, route},
};
use serde_json::Value;

fn size(width: f32, height: f32) -> Size {
    Size { width, height }
}

fn rect(x: f32, y: f32, size: Size) -> Rect {
    Rect {
        origin: Point { x, y },
        size,
    }
}

fn nodes(ids: &[&str]) -> Vec<(String, Size)> {
    ids.iter().map(|id| (id.to_string(), NODE_SIZE)).collect()
}

fn edges(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(from, to)| (from.to_string(), to.to_string()))
        .collect()
}

/// A seeded generator, so the property tests see the same graphs on every run.
struct Seeded(u64);

impl Seeded {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0 >> 33
    }

    fn below(&mut self, limit: u64) -> u64 {
        self.next() % limit.max(1)
    }
}

/// Random graphs with cycles, self loops, repeated and dangling edges and cards of mixed sizes.
fn random_graphs() -> Vec<(Vec<(String, Size)>, Vec<(String, String)>)> {
    let mut seeded = Seeded(11);
    (0..200)
        .map(|_| {
            let count = seeded.below(16) as usize;
            let nodes: Vec<(String, Size)> = (0..count)
                .map(|index| {
                    let size = if seeded.below(4) == 0 {
                        size(
                            40. + seeded.below(300) as f32,
                            20. + seeded.below(150) as f32,
                        )
                    } else {
                        NODE_SIZE
                    };
                    (format!("n{index}"), size)
                })
                .collect();
            let edges = (0..seeded.below(2 * count as u64 + 1))
                .map(|_| {
                    let from = seeded.below(count as u64 + 1);
                    let to = seeded.below(count as u64 + 1);
                    (format!("n{from}"), format!("n{to}"))
                })
                .collect();
            (nodes, edges)
        })
        .collect()
}

fn overlaps(a: &Rect, b: &Rect) -> bool {
    a.origin.x < b.origin.x + b.size.width
        && b.origin.x < a.origin.x + a.size.width
        && a.origin.y < b.origin.y + b.size.height
        && b.origin.y < a.origin.y + a.size.height
}

/// Whether the segment from `a` to `b` touches the inside of `rect`. Route segments are
/// horizontal or vertical, so one interval test per axis decides it.
fn segment_enters(a: Point, b: Point, rect: &Rect) -> bool {
    let (left, right) = (a.x.min(b.x), a.x.max(b.x));
    let (top, bottom) = (a.y.min(b.y), a.y.max(b.y));
    left < rect.origin.x + rect.size.width
        && right > rect.origin.x
        && top < rect.origin.y + rect.size.height
        && bottom > rect.origin.y
}

fn assert_route_avoids(points: &[Point], from: &Rect, to: &Rect, obstacles: &[Rect]) {
    let start = Point {
        x: from.origin.x + from.size.width,
        y: from.origin.y + from.size.height / 2.,
    };
    let end = Point {
        x: to.origin.x,
        y: to.origin.y + to.size.height / 2.,
    };
    assert_eq!(points.first(), Some(&start), "starts at the output handle");
    assert_eq!(points.last(), Some(&end), "ends at the input handle");
    for pair in points.windows(2) {
        assert!(
            pair[0].x == pair[1].x || pair[0].y == pair[1].y,
            "orthogonal: {points:?}"
        );
        for obstacle in obstacles {
            assert!(
                !segment_enters(pair[0], pair[1], obstacle),
                "{pair:?} crosses {obstacle:?} in {points:?}"
            );
        }
    }
}

#[test]
fn placed_nodes_never_overlap() {
    let mut graphs = random_graphs();
    graphs.push((
        nodes(&["a", "b", "c", "d"]),
        edges(&[("a", "b"), ("a", "c"), ("b", "d"), ("c", "d"), ("d", "a")]),
    ));
    for (nodes, edges) in graphs {
        let placed = place(&nodes, &edges);
        assert_eq!(placed.len(), nodes.len());
        let rects: Vec<Rect> = placed
            .iter()
            .zip(&nodes)
            .map(|((id, at), (node, size))| {
                assert_eq!(id, node);
                assert!(at.x.is_finite() && at.y.is_finite(), "{at:?}");
                rect(at.x, at.y, *size)
            })
            .collect();
        for (index, a) in rects.iter().enumerate() {
            for b in &rects[index + 1..] {
                assert!(
                    !overlaps(a, b),
                    "{a:?} overlaps {b:?} in {nodes:?} {edges:?}"
                );
            }
        }
    }
}

#[test]
fn an_acyclic_diagram_reads_left_to_right() {
    let nodes = nodes(&["plan", "build", "test", "docs", "ship"]);
    let edges = edges(&[
        ("plan", "build"),
        ("plan", "docs"),
        ("build", "test"),
        ("test", "ship"),
        ("docs", "ship"),
    ]);
    let placed = place(&nodes, &edges);
    let x_of = |id: &str| {
        placed
            .iter()
            .find(|(placed, _)| placed == id)
            .map(|(_, at)| at.x)
    };
    for (from, to) in &edges {
        assert!(x_of(from) < x_of(to), "{from} before {to}: {placed:?}");
    }
}

#[test]
fn placing_a_diagram_with_cycles_finishes() {
    // A file edited by hand can hold loops, and a long one must not exhaust the stack.
    let ids: Vec<String> = (0..3000).map(|index| format!("n{index}")).collect();
    let nodes: Vec<(String, Size)> = ids.iter().map(|id| (id.clone(), NODE_SIZE)).collect();
    let mut edges: Vec<(String, String)> = ids
        .iter()
        .zip(ids.iter().cycle().skip(1))
        .map(|(from, to)| (from.clone(), to.clone()))
        .collect();
    edges.push((ids[10].clone(), ids[5].clone()));
    let placed = place(&nodes, &edges);
    assert_eq!(placed.len(), nodes.len());
    assert!(
        placed
            .iter()
            .all(|(_, at)| at.x.is_finite() && at.y.is_finite())
    );
}

#[test]
fn an_edge_route_does_not_cross_a_third_node() {
    let from = rect(0., 0., NODE_SIZE);
    let to = rect(664., 0., NODE_SIZE);
    let between = rect(332., -10., size(240., 120.));
    let points = route((&from, &to), &[between]).expect("a way around the middle card");
    assert!(points.len() > 2, "{points:?}");
    assert_route_avoids(&points, &from, &to, &[between]);

    // Cards that `place` put down, with every edge routed around the other cards.
    let mut routed = 0;
    for (nodes, edges) in random_graphs() {
        let placed = place(&nodes, &edges);
        let rect_of = |id: &str| {
            placed
                .iter()
                .zip(&nodes)
                .find(|((placed, _), _)| placed == id)
                .map(|((_, at), (_, size))| rect(at.x, at.y, *size))
        };
        for (a, b) in &edges {
            let (Some(from), Some(to)) = (rect_of(a), rect_of(b)) else {
                continue;
            };
            if a == b {
                continue;
            }
            let others: Vec<Rect> = placed
                .iter()
                .zip(&nodes)
                .filter(|((id, _), _)| id != a && id != b)
                .map(|((_, at), (_, size))| rect(at.x, at.y, *size))
                .collect();
            if let Some(points) = route((&from, &to), &others) {
                assert_route_avoids(&points, &from, &to, &others);
                routed += 1;
            }
        }
    }
    assert!(routed > 300, "only {routed} edges routed");
}

#[test]
fn placing_one_node_and_zero_nodes_is_fine() {
    assert_eq!(place(&[], &[]), Vec::new());
    assert_eq!(place(&[], &edges(&[("a", "b")])), Vec::new());
    let one = place(
        &nodes(&["only"]),
        &edges(&[("only", "only"), ("only", "gone")]),
    );
    assert_eq!(one.len(), 1);
    assert_eq!(one[0].0, "only");
    assert!(one[0].1.x.is_finite() && one[0].1.y.is_finite());
}

#[test]
fn placing_cards_of_any_size_does_not_panic_and_stays_finite() {
    let odd = [
        size(f32::NAN, 88.),
        size(240., f32::NAN),
        size(f32::NAN, f32::NAN),
        size(f32::INFINITY, 88.),
        size(240., f32::NEG_INFINITY),
        size(0., 0.),
        size(-50., -20.),
        size(f32::MAX, f32::MAX),
        // 1e308 does not fit an f32: it is infinite here, like any size from a corrupt file.
        size(1e308_f64 as f32, 1e308_f64 as f32),
    ];
    // A fan-out and a fan-in with a loop, so several cards share a column and get sorted.
    let ids: Vec<String> = (0..24).map(|index| format!("n{index}")).collect();
    let mut links: Vec<(String, String)> = (1..23)
        .map(|index| (ids[0].clone(), ids[index].clone()))
        .chain((1..23).map(|index| (ids[index].clone(), ids[23].clone())))
        .collect();
    links.push((ids[23].clone(), ids[0].clone()));
    for odd_size in odd {
        for every in [1, 2, 3] {
            let nodes: Vec<(String, Size)> = ids
                .iter()
                .enumerate()
                .map(|(index, id)| {
                    let size = if index % every == 0 {
                        odd_size
                    } else {
                        NODE_SIZE
                    };
                    (id.clone(), size)
                })
                .collect();
            let placed = place(&nodes, &links);
            assert_eq!(placed.len(), nodes.len());
            for (_, at) in &placed {
                assert!(
                    at.x.is_finite() && at.y.is_finite(),
                    "{odd_size:?}: {placed:?}"
                );
            }
            assert_eq!(
                place(&nodes, &links),
                placed,
                "deterministic for {odd_size:?}"
            );
        }
    }

    // A repeated id takes the last copy's size and place, and every copy reports it.
    let repeated = vec![
        ("a".to_string(), size(f32::NAN, 10.)),
        ("b".to_string(), NODE_SIZE),
        ("a".to_string(), NODE_SIZE),
    ];
    let placed = place(&repeated, &edges(&[("a", "b"), ("b", "a")]));
    assert_eq!(placed.len(), 3);
    assert_eq!(placed[0].1, placed[2].1);
    assert!(
        placed
            .iter()
            .all(|(_, at)| at.x.is_finite() && at.y.is_finite())
    );
    assert_eq!(place(&repeated, &edges(&[("a", "b"), ("b", "a")])), placed);
}

#[test]
fn routing_around_cards_of_any_size_does_not_panic() {
    let from = rect(0., 0., NODE_SIZE);
    let to = rect(664., 0., NODE_SIZE);
    for odd in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::MAX, 0.] {
        let obstacles = [
            rect(332., -10., size(odd, 120.)),
            rect(odd, 0., NODE_SIZE),
            rect(400., 300., size(240., odd)),
        ];
        let _ = route((&from, &to), &obstacles);
        let _ = route((&rect(odd, 0., NODE_SIZE), &to), &obstacles);
        let _ = route((&from, &rect(0., odd, NODE_SIZE)), &[]);
    }
}

#[test]
fn placement_is_deterministic() {
    for (nodes, edges) in random_graphs() {
        assert_eq!(place(&nodes, &edges), place(&nodes, &edges));
    }
}

fn number(value: &Value) -> f64 {
    value.as_f64().expect("a finite number")
}

fn close(actual: f64, expected: f64) -> bool {
    (actual - expected).abs() <= 1e-3 * expected.abs().max(1.)
}

fn rect_from(value: &Value) -> Rect {
    let [x, y, width, height] = [0, 1, 2, 3].map(|index| number(&value[index]) as f32);
    rect(x, y, size(width, height))
}

fn same_points(actual: &[Point], expected: &Value) -> bool {
    let expected = expected.as_array().expect("points");
    actual.len() == expected.len()
        && actual.iter().zip(expected).all(|(point, value)| {
            close(f64::from(point.x), number(&value[0]))
                && close(f64::from(point.y), number(&value[1]))
        })
}

fn side(value: &Value) -> Side {
    match value.as_str() {
        Some("left") => Side::Left,
        Some("right") => Side::Right,
        Some("top") => Side::Top,
        Some("bottom") => Side::Bottom,
        other => panic!("unknown side {other:?}"),
    }
}

fn pair(value: &Value) -> [f64; 2] {
    [number(&value[0]), number(&value[1])]
}

/// The request as `shortestOrthogonalGridRoute` reads it, with its defaults for absent options.
fn grid_request(value: &Value) -> GridRequest {
    let clearance = number(&value["clearance"]);
    let optional = |key: &str, default: f64| value.get(key).map_or(default, number);
    GridRequest {
        start: pair(&value["start"]),
        end: pair(&value["end"]),
        points: value["points"]
            .as_array()
            .expect("points")
            .iter()
            .map(pair)
            .collect(),
        obstacles: value["obstacles"]
            .as_array()
            .expect("obstacles")
            .iter()
            .map(|rect| {
                [
                    number(&rect["x"]),
                    number(&rect["y"]),
                    number(&rect["width"]),
                    number(&rect["height"]),
                ]
            })
            .collect(),
        from_side: side(&value["fromSide"]),
        to_side: side(&value["toSide"]),
        clearance,
        maximum_obstacle_count: number(&value["maximumObstacleCount"]),
        endpoint_stub: optional("endpointStubPx", clearance + 2.),
        maximum_grid_nodes: optional("maximumGridNodes", f64::INFINITY),
        minimum_segment: optional("minimumSegmentPx", 8.),
        bend_penalty: optional("bendPenaltyPx", 0.),
    }
}

fn same_grid_route(actual: Option<&GridRoute>, expected: &Value) -> bool {
    match (actual, expected) {
        (None, Value::Null) => true,
        (Some(actual), Value::Object(_)) => {
            let points = expected["points"].as_array().expect("points");
            actual.points.len() == points.len()
                && actual.points.iter().zip(points).all(|(point, value)| {
                    close(point[0], number(&value[0])) && close(point[1], number(&value[1]))
                })
                && match (actual.length, &expected["length"]) {
                    (None, Value::Null) => true,
                    (Some(length), value) => value.as_f64().is_some_and(|e| close(length, e)),
                    _ => false,
                }
        }
        _ => false,
    }
}

#[test]
fn matches_the_archify_cases_recorded_from_the_javascript_original() {
    let mut placed = 0;
    let mut routed = 0;
    let mut unrouted = 0;
    let mut searched = 0;
    let mut unsearched = 0;
    for (index, line) in include_str!("archify_layout_cases.jsonl")
        .lines()
        .enumerate()
    {
        let case: Value = serde_json::from_str(line).expect("a JSON line");
        let args = case["args"].as_array().expect("args");
        let expected = &case["ok"];
        let name = case["fn"].as_str().expect("fn");
        let fail = |got: &dyn std::fmt::Debug| -> ! {
            panic!("line {}: {name} got {got:?}, recorded {line}", index + 1)
        };
        match name {
            "place" => {
                let nodes: Vec<(String, Size)> = args[0]
                    .as_array()
                    .expect("nodes")
                    .iter()
                    .map(|node| {
                        let [width, height] = pair(&node[1]).map(|value| value as f32);
                        (
                            node[0].as_str().expect("id").to_string(),
                            size(width, height),
                        )
                    })
                    .collect();
                let edges: Vec<(String, String)> = args[1]
                    .as_array()
                    .expect("edges")
                    .iter()
                    .map(|edge| {
                        let end = |at: usize| edge[at].as_str().expect("id").to_string();
                        (end(0), end(1))
                    })
                    .collect();
                let got = place(&nodes, &edges);
                let expected = expected.as_array().expect("positions");
                let matches = got.len() == expected.len()
                    && got.iter().zip(expected).all(|((id, at), value)| {
                        value[0].as_str() == Some(id.as_str())
                            && close(f64::from(at.x), number(&value[1][0]))
                            && close(f64::from(at.y), number(&value[1][1]))
                    });
                if !matches {
                    fail(&got);
                }
                placed += 1;
            }
            "route" => {
                let obstacles: Vec<Rect> = args[2]
                    .as_array()
                    .expect("obstacles")
                    .iter()
                    .map(rect_from)
                    .collect();
                let got = route((&rect_from(&args[0]), &rect_from(&args[1])), &obstacles);
                let matches = match (&got, expected) {
                    (None, Value::Null) => true,
                    (Some(points), expected) if expected.is_array() => {
                        same_points(points, expected)
                    }
                    _ => false,
                };
                if !matches {
                    fail(&got);
                }
                if got.is_some() {
                    routed += 1;
                } else {
                    unrouted += 1;
                }
            }
            "gridRoute" => {
                let got = grid_route(&grid_request(&args[0]));
                if !same_grid_route(got.as_ref(), expected) {
                    fail(&got);
                }
                if got.is_some() {
                    searched += 1;
                } else {
                    unsearched += 1;
                }
            }
            other => panic!("unexpected case function {other}"),
        }
    }
    // Each function, and each of its outcomes, must stay covered.
    assert!(placed >= 300, "only {placed} place cases");
    assert!(routed >= 400, "only {routed} routed cases");
    assert!(unrouted >= 50, "only {unrouted} unrouted cases");
    assert!(
        searched >= 120,
        "only {searched} gridRoute cases with a route"
    );
    assert!(
        unsearched >= 50,
        "only {unsearched} gridRoute cases without one"
    );
}
