// Derived from Archify (Apache-2.0, Copyright (c) 2026 tt-a1i (Archify), Copyright (c) 2025
// Cocoon AI), https://github.com/tt-a1i/archify commit 3dccf81688933b5a019b2487c806ccf2c54e840b:
// archify/renderers/shared/route-quality.mjs (`shortestOrthogonalGridRoute`, `MinHeap`) and
// archify/renderers/shared/geometry.mjs (`segmentIntersectsRect`, `normalizeRoutePoints`).
// Changed: ported to Rust without avoided segments, frame borders, the `accept` callback and
// metrics. See the crate's NOTICE.

//! Archify's obstacle grid search on `f64`: the shortest orthogonal path between two endpoints
//! over the lines just outside every obstacle, where each bend costs extra.

/// Archify's tolerance for "on the line" and "the same point".
const EPSILON: f64 = 0.0001;
/// How far outside an obstacle (beyond its clearance) its grid lines run.
const GRID_LINE_OFFSET: f64 = 1.;
/// Searches with the dense coordinates once the coalesced ones found nothing.
const ATTEMPTS: usize = 2;

/// The side of a card an endpoint leaves or enters through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
    Top,
    Bottom,
}

impl Side {
    fn outward(self) -> [f64; 2] {
        match self {
            Side::Left => [-1., 0.],
            Side::Right => [1., 0.],
            Side::Top => [0., -1.],
            Side::Bottom => [0., 1.],
        }
    }
}

/// What `shortestOrthogonalGridRoute` takes, without its avoided segments, frame borders,
/// `accept` callback and metrics. Obstacles are `[x, y, width, height]`.
#[derive(Clone, Debug, PartialEq)]
pub struct GridRequest {
    pub start: [f64; 2],
    pub end: [f64; 2],
    /// Points whose coordinates become grid lines; Archify passes `[start, end]`.
    pub points: Vec<[f64; 2]>,
    pub obstacles: Vec<[f64; 4]>,
    pub from_side: Side,
    pub to_side: Side,
    /// How far the path keeps from every obstacle.
    pub clearance: f64,
    /// More obstacles than this and there is no search.
    pub maximum_obstacle_count: f64,
    /// How far the path runs straight out of `start` and into `end`.
    pub endpoint_stub: f64,
    /// The most grid points both attempts may visit together (may be infinite).
    pub maximum_grid_nodes: f64,
    /// Grid lines closer than this are merged, so every turn is at least this long.
    pub minimum_segment: f64,
    /// What a bend costs, in pixels of length.
    pub bend_penalty: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GridRoute {
    /// From `start` to `end`, without repeated or collinear points.
    pub points: Vec<[f64; 2]>,
    /// The total length, or `None` when a segment is not horizontal or vertical.
    pub length: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Direction {
    Right,
    Left,
    Down,
    Up,
}

impl Direction {
    fn of([dx, dy]: [f64; 2]) -> Direction {
        if dx > 0. {
            Direction::Right
        } else if dx < 0. {
            Direction::Left
        } else if dy > 0. {
            Direction::Down
        } else {
            Direction::Up
        }
    }

    fn opposite(self) -> Direction {
        match self {
            Direction::Right => Direction::Left,
            Direction::Left => Direction::Right,
            Direction::Down => Direction::Up,
            Direction::Up => Direction::Down,
        }
    }

    fn slot(self) -> usize {
        match self {
            Direction::Right => 0,
            Direction::Left => 1,
            Direction::Down => 2,
            Direction::Up => 3,
        }
    }
}

const DIRECTIONS: usize = 4;

/// Archify's binary heap, kept as it is: its order among equal distances picks between paths of
/// the same cost.
struct MinHeap {
    entries: Vec<(usize, f64)>,
}

impl MinHeap {
    fn push(&mut self, key: usize, distance: f64) {
        let entry = (key, distance);
        self.entries.push(entry);
        let mut index = self.entries.len() - 1;
        while index > 0 {
            let parent = (index - 1) / 2;
            if self.entries[parent].1 <= distance {
                break;
            }
            self.entries[index] = self.entries[parent];
            index = parent;
        }
        self.entries[index] = entry;
    }

    fn pop(&mut self) -> Option<(usize, f64)> {
        let first = *self.entries.first()?;
        let last = self.entries.pop()?;
        if self.entries.is_empty() {
            return Some(first);
        }
        let mut index = 0;
        loop {
            let left = index * 2 + 1;
            let right = left + 1;
            if left >= self.entries.len() {
                break;
            }
            let child =
                if right < self.entries.len() && self.entries[right].1 < self.entries[left].1 {
                    right
                } else {
                    left
                };
            if self.entries[child].1 >= last.1 {
                break;
            }
            self.entries[index] = self.entries[child];
            index = child;
        }
        self.entries[index] = last;
        Some(first)
    }
}

fn move_outward(point: [f64; 2], side: Side, distance: f64) -> [f64; 2] {
    let [dx, dy] = side.outward();
    [point[0] + dx * distance, point[1] + dy * distance]
}

fn point_blocked(point: [f64; 2], obstacles: &[[f64; 4]]) -> bool {
    obstacles.iter().any(|&[x, y, width, height]| {
        point[0] >= x && point[0] <= x + width && point[1] >= y && point[1] <= y + height
    })
}

fn segment_blocked(start: [f64; 2], end: [f64; 2], obstacles: &[[f64; 4]]) -> bool {
    let (min_x, max_x) = (start[0].min(end[0]), start[0].max(end[0]));
    let (min_y, max_y) = (start[1].min(end[1]), start[1].max(end[1]));
    obstacles.iter().any(|&rect @ [x, y, width, height]| {
        let apart = max_x < x.min(x + width) - EPSILON
            || min_x > x.max(x + width) + EPSILON
            || max_y < y.min(y + height) - EPSILON
            || min_y > y.max(y + height) + EPSILON;
        !apart && segment_intersects_rect(start, end, rect)
    })
}

/// `segmentIntersectsRect` with no gap.
fn segment_intersects_rect(a: [f64; 2], b: [f64; 2], [x, y, width, height]: [f64; 4]) -> bool {
    let (x1, y1, x2, y2) = (x, y, x + width, y + height);
    let in_box = |p: [f64; 2]| p[0] >= x1 && p[0] <= x2 && p[1] >= y1 && p[1] <= y2;
    if in_box(a) || in_box(b) {
        return true;
    }
    segments_intersect(a, b, [x1, y1], [x2, y1])
        || segments_intersect(a, b, [x2, y1], [x2, y2])
        || segments_intersect(a, b, [x2, y2], [x1, y2])
        || segments_intersect(a, b, [x1, y2], [x1, y1])
}

fn segments_intersect(a: [f64; 2], b: [f64; 2], c: [f64; 2], d: [f64; 2]) -> bool {
    let o1 = orientation(a, b, c);
    let o2 = orientation(a, b, d);
    let o3 = orientation(c, d, a);
    let o4 = orientation(c, d, b);
    if (o1 == 0 && on_segment(a, c, b))
        || (o2 == 0 && on_segment(a, d, b))
        || (o3 == 0 && on_segment(c, a, d))
        || (o4 == 0 && on_segment(c, b, d))
    {
        return true;
    }
    o1 != o2 && o3 != o4
}

fn orientation(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> u8 {
    let value = (b[1] - a[1]) * (c[0] - b[0]) - (b[0] - a[0]) * (c[1] - b[1]);
    if value.abs() < EPSILON {
        0
    } else if value > 0. {
        1
    } else {
        2
    }
}

fn on_segment(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> bool {
    b[0] <= a[0].max(c[0])
        && b[0] >= a[0].min(c[0])
        && b[1] <= a[1].max(c[1])
        && b[1] >= a[1].min(c[1])
}

fn cross_product(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> f64 {
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}

fn collinear_forward(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> bool {
    if cross_product(a, b, c).abs() > EPSILON {
        return false;
    }
    (b[0] - a[0]) * (c[0] - b[0]) + (b[1] - a[1]) * (c[1] - b[1]) >= -EPSILON
}

/// `normalizeRoutePoints`: drops points that are not finite, repeat the previous one, or lie on
/// the way from the point before.
fn normalize_route_points(points: impl IntoIterator<Item = [f64; 2]>) -> Vec<[f64; 2]> {
    let mut normalized: Vec<[f64; 2]> = Vec::new();
    for point in points {
        if !point[0].is_finite() || !point[1].is_finite() {
            continue;
        }
        if let Some(previous) = normalized.last()
            && (point[0] - previous[0]).abs() <= EPSILON
            && (point[1] - previous[1]).abs() <= EPSILON
        {
            continue;
        }
        while let [.., a, b] = normalized[..]
            && collinear_forward(a, b, point)
        {
            normalized.pop();
        }
        normalized.push(point);
    }
    normalized
}

fn orthogonal_length(points: &[[f64; 2]]) -> Option<f64> {
    let mut total = 0.;
    for pair in points.windows(2) {
        let ([x1, y1], [x2, y2]) = (pair[0], pair[1]);
        if x1 != x2 && y1 != y2 {
            return None;
        }
        total += (x2 - x1).abs() + (y2 - y1).abs();
    }
    Some(total)
}

/// The distinct values, smallest first, as a JavaScript `Set` of numbers sorted by `a - b`.
fn distinct_sorted(mut values: Vec<f64>) -> Vec<f64> {
    values.sort_by(f64::total_cmp);
    values.dedup_by(|a, b| a == b || (a.is_nan() && b.is_nan()));
    values
}

/// Merges grid lines closer than `minimum` while keeping the endpoint lines in `keep`. The dense
/// variant (`fill_gaps`) compares with the last line kept instead of the last line seen, and keeps
/// lines near an endpoint line out.
fn coalesce(sorted: &[f64], keep: [f64; 2], fill_gaps: bool, minimum: f64) -> Vec<f64> {
    let kept = |value: f64| value == keep[0] || value == keep[1];
    if !fill_gaps {
        return sorted
            .iter()
            .enumerate()
            .filter(|&(index, &value)| {
                index == 0 || kept(value) || value - sorted[index - 1] >= minimum
            })
            .map(|(_, &value)| value)
            .collect();
    }
    let mut retained: Vec<f64> = Vec::new();
    for &value in sorted {
        let spaced = retained.last().is_none_or(|&last| value - last >= minimum)
            && keep
                .iter()
                .all(|endpoint| (value - endpoint).abs() >= minimum);
        if kept(value) || spaced {
            retained.push(value);
        }
    }
    retained
}

/// `shortestOrthogonalGridRoute`. `None` when there are more obstacles than allowed, the grid
/// would exceed its budget, an endpoint stub lies inside an obstacle, or no path exists.
pub fn grid_route(request: &GridRequest) -> Option<GridRoute> {
    let start_stub = move_outward(request.start, request.from_side, request.endpoint_stub);
    let end_stub = move_outward(request.end, request.to_side, request.endpoint_stub);
    let clearance = request.clearance;
    let expanded: Vec<[f64; 4]> = request
        .obstacles
        .iter()
        .filter(|rect| rect.iter().all(|value| value.is_finite()))
        .map(|&[x, y, width, height]| {
            [
                x - clearance,
                y - clearance,
                width + clearance * 2.,
                height + clearance * 2.,
            ]
        })
        .collect();
    if expanded.len() as f64 > request.maximum_obstacle_count {
        return None;
    }

    let mut xs = vec![start_stub[0], end_stub[0]];
    let mut ys = vec![start_stub[1], end_stub[1]];
    xs.extend(request.points.iter().map(|point| point[0]));
    ys.extend(request.points.iter().map(|point| point[1]));
    for &[x, y, width, height] in &expanded {
        xs.extend([x - GRID_LINE_OFFSET, x + width + GRID_LINE_OFFSET]);
        ys.extend([y - GRID_LINE_OFFSET, y + height + GRID_LINE_OFFSET]);
    }
    let (xs, ys) = (distinct_sorted(xs), distinct_sorted(ys));

    let mut remaining_grid_nodes = request.maximum_grid_nodes;
    for attempt in 0..ATTEMPTS {
        let fill_gaps = attempt > 0;
        let ordered_x = coalesce(
            &xs,
            [start_stub[0], end_stub[0]],
            fill_gaps,
            request.minimum_segment,
        );
        let ordered_y = coalesce(
            &ys,
            [start_stub[1], end_stub[1]],
            fill_gaps,
            request.minimum_segment,
        );
        let candidate_node_count = (ordered_x.len() * ordered_y.len()) as f64;
        if candidate_node_count > remaining_grid_nodes {
            return None;
        }
        remaining_grid_nodes -= candidate_node_count;
        match search(
            request, &expanded, &ordered_x, &ordered_y, start_stub, end_stub,
        ) {
            Search::Found(route) => return Some(route),
            Search::Blocked => return None,
            Search::NoRoute => {}
        }
    }
    None
}

enum Search {
    Found(GridRoute),
    /// An endpoint stub is inside an obstacle, or the path could not be read back: give up.
    Blocked,
    /// Nothing reaches the end on this grid: a denser one may.
    NoRoute,
}

/// One attempt of the search on the grid of `ordered_x` by `ordered_y`.
fn search(
    request: &GridRequest,
    expanded: &[[f64; 4]],
    ordered_x: &[f64],
    ordered_y: &[f64],
    start_stub: [f64; 2],
    end_stub: [f64; 2],
) -> Search {
    let rows = ordered_y.len();
    // The grid points outside every obstacle, numbered column by column.
    let mut node_at: Vec<Option<usize>> = vec![None; ordered_x.len() * rows];
    let mut points: Vec<[f64; 2]> = Vec::new();
    for (column, &x) in ordered_x.iter().enumerate() {
        for (row, &y) in ordered_y.iter().enumerate() {
            if !point_blocked([x, y], expanded) {
                node_at[column * rows + row] = Some(points.len());
                points.push([x, y]);
            }
        }
    }
    let find = |[x, y]: [f64; 2]| {
        let column = ordered_x.iter().position(|&value| value == x)?;
        let row = ordered_y.iter().position(|&value| value == y)?;
        node_at[column * rows + row]
    };
    let (Some(source), Some(target)) = (find(start_stub), find(end_stub)) else {
        return Search::Blocked;
    };

    let mut adjacency: Vec<Vec<(usize, f64, Direction)>> = vec![Vec::new(); points.len()];
    let mut connect_line = |line: Vec<usize>, forward: Direction| {
        for pair in line.windows(2) {
            let (left, right) = (pair[0], pair[1]);
            let (a, b) = (points[left], points[right]);
            if segment_blocked(a, b, expanded) {
                continue;
            }
            let distance = (b[0] - a[0]).abs() + (b[1] - a[1]).abs();
            adjacency[left].push((right, distance, forward));
            adjacency[right].push((left, distance, forward.opposite()));
        }
    };
    for row in 0..rows {
        let line = (0..ordered_x.len())
            .filter_map(|column| node_at[column * rows + row])
            .collect();
        connect_line(line, Direction::Right);
    }
    for column in 0..ordered_x.len() {
        let line = (0..rows)
            .filter_map(|row| node_at[column * rows + row])
            .collect();
        connect_line(line, Direction::Down);
    }

    // The state is a grid point and the direction it was reached in, so a bend costs extra and
    // a reversal is never taken.
    let state = |node: usize, direction: Direction| node * DIRECTIONS + direction.slot();
    let direction_of_state = |key: usize| match key % DIRECTIONS {
        0 => Direction::Right,
        1 => Direction::Left,
        2 => Direction::Down,
        _ => Direction::Up,
    };
    let source_axis = Direction::of(request.from_side.outward());
    let target_axis = Direction::of(request.to_side.outward()).opposite();
    let source_state = state(source, source_axis);
    let bend_penalty = request.bend_penalty;
    let mut distances = vec![f64::INFINITY; points.len() * DIRECTIONS];
    let mut previous: Vec<Option<usize>> = vec![None; points.len() * DIRECTIONS];
    distances[source_state] = 0.;
    let mut queue = MinHeap {
        entries: Vec::new(),
    };
    queue.push(source_state, 0.);
    let mut target_state: Option<(usize, f64)> = None;
    while let Some((current, current_distance)) = queue.pop() {
        if current_distance != distances[current] {
            continue;
        }
        let (current_node, current_axis) = (current / DIRECTIONS, direction_of_state(current));
        if current_node == target {
            // The end stub is outside the graph: never reverse back onto it.
            if current_axis == target_axis.opposite() {
                continue;
            }
            let bend = if current_axis == target_axis {
                0.
            } else {
                bend_penalty
            };
            let arrival = current_distance + bend;
            if target_state.is_none_or(|(_, best)| arrival < best) {
                target_state = Some((current, arrival));
            }
            if current_axis == target_axis || bend_penalty == 0. {
                break;
            }
            continue;
        }
        if target_state.is_some_and(|(_, best)| current_distance >= best) {
            break;
        }
        for &(neighbor, weight, axis) in &adjacency[current_node] {
            if axis == current_axis.opposite() {
                continue;
            }
            let bend = if axis == current_axis {
                0.
            } else {
                bend_penalty
            };
            let candidate = current_distance + weight + bend;
            let neighbor_state = state(neighbor, axis);
            if candidate >= distances[neighbor_state] {
                continue;
            }
            distances[neighbor_state] = candidate;
            previous[neighbor_state] = Some(current);
            queue.push(neighbor_state, candidate);
        }
    }
    let Some((target_key, _)) = target_state else {
        return Search::NoRoute;
    };

    // Each predecessor was set from a shorter distance, so the walk back ends; the bound only
    // guards against a broken chain.
    let mut reversed: Vec<usize> = Vec::new();
    let mut key = Some(target_key);
    while let Some(current) = key {
        if reversed.len() > distances.len() {
            return Search::Blocked;
        }
        reversed.push(current / DIRECTIONS);
        if current == source_state {
            break;
        }
        key = previous[current];
    }
    if reversed.last() != Some(&source) {
        return Search::Blocked;
    }
    let route_points = normalize_route_points(
        std::iter::once(request.start)
            .chain(reversed.iter().rev().map(|&node| points[node]))
            .chain(std::iter::once(request.end)),
    );
    let length = orthogonal_length(&route_points);
    Search::Found(GridRoute {
        points: route_points,
        length,
    })
}
