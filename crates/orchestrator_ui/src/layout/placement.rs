// Derived from Archify (Apache-2.0, Copyright (c) 2026 tt-a1i (Archify), Copyright (c) 2025
// Cocoon AI), https://github.com/tt-a1i/archify commit 3dccf81688933b5a019b2487c806ccf2c54e840b:
// archify/renderers/architecture/automatic-placement.mjs (`automaticComponentPositions`,
// `directedRelationships`, `membersOf`, `forwardOrder`, `layOutIsland`, `layOutSiblings`,
// `idealPositions`). Changed: ported to Rust and reduced to unpinned, unframed cards on a
// canvas with no edge. See the crate's NOTICE.

//! Archify's layered placement on `f64`, as `automaticComponentPositions` runs it for cards
//! without pins, frames, labels, edge sides or variants on a canvas with no edge: every island
//! of connected cards is laid out in columns by its longest path from a root, and the islands
//! are packed in rows, largest first.

use std::collections::{HashMap, HashSet};

/// Space around the whole layout (`canvasMargin`).
const CANVAS_MARGIN: f64 = 48.;
/// Space between two columns of an island (`horizontalGap`).
const HORIZONTAL_GAP: f64 = 92.;
/// Space between two cards of a column (`verticalGap`).
const VERTICAL_GAP: f64 = 96.;
/// Space between two islands (`islandGap`).
const ISLAND_GAP: f64 = 72.;
/// Islands start a new row past this width, unless the largest island alone is wider.
const ROW_LIMIT: f64 = 1000.;
/// The largest width or height a card is laid out with. Bigger sizes, which only a corrupt file
/// holds, are cut to it so sums of sizes and gaps stay finite.
const MAX_CARD_EXTENT: f64 = 1_000_000.;

/// A card's width or height as it is laid out: a size that is not a finite number, or is
/// negative, counts as 0, and one past [`MAX_CARD_EXTENT`] as that. Archify would place such cards
/// at NaN; this keeps every position finite and every comparison a total order. Real sizes pass
/// through unchanged.
fn extent(size: f64) -> f64 {
    if size.is_nan() {
        0.
    } else {
        size.clamp(0., MAX_CARD_EXTENT)
    }
}

/// The order of two preferred positions as JavaScript's `a - b` gives it for finite numbers
/// (`-0` and `0` tie), and a total order whatever the values.
fn by_position(a: f64, b: f64) -> std::cmp::Ordering {
    (a + 0.).total_cmp(&(b + 0.))
}

struct Card {
    /// The card's position in the input, which breaks ties.
    index: usize,
    width: f64,
    height: f64,
    x: f64,
    y: f64,
}

/// A relationship between two different cards, by their slots.
#[derive(Clone, Copy)]
struct Link {
    from: usize,
    to: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Visit {
    New,
    Active,
    Finished,
}

/// Which point of a card's height, and of an island's, lines up: 0 for the top edge, 0.5 for the
/// middle, 1 for the bottom edge.
#[derive(Clone, Copy)]
pub struct Anchors {
    /// Cards along the spine of an island, and a card against its predecessors.
    pub cards: f64,
    /// Islands in one row.
    pub islands: f64,
    /// Whether the cards of a column that want the same height as the spine (siblings fanning
    /// out of one card) line up as one stack, by `cards`: with 0.5 the middle sibling sits on the
    /// spine, with 1 the last one. Archify puts the spine card on the line and the others below.
    pub stack_siblings: bool,
}

/// Archify's own: cards by their middle, islands by their top.
pub const ARCHIFY_ANCHORS: Anchors = Anchors {
    cards: 0.5,
    islands: 0.,
    stack_siblings: false,
};

/// How close two preferred heights are to count as the same, in world units.
const SAME_LEVEL: f64 = 0.5;

/// The cards of one island and the extent of their layout.
struct IslandLayout {
    items: Vec<usize>,
    width: f64,
    height: f64,
}

/// Where each card goes, as `[x, y]` in the order of `cards`. `cards` holds an id and a
/// `[width, height]`; `links` holds pairs of ids. A link to an unknown id or from a card to itself
/// is ignored. An id that repeats takes the size and position of its last copy, as a JavaScript
/// `Map` keyed by id would. Sizes go through [`extent`], so any input gives finite positions.
/// With [`ARCHIFY_ANCHORS`] the cards go where Archify puts them.
pub fn component_positions(
    cards: &[(&str, [f64; 2])],
    links: &[(&str, &str)],
    anchors: Anchors,
) -> Vec<[f64; 2]> {
    let mut slots: Vec<Card> = Vec::new();
    let mut slot_of: HashMap<&str, usize> = HashMap::new();
    for (index, (id, [width, height])) in cards.iter().enumerate() {
        let card = Card {
            index,
            width: extent(*width),
            height: extent(*height),
            x: 0.,
            y: 0.,
        };
        match slot_of.get(id) {
            Some(&slot) => slots[slot] = card,
            None => {
                slot_of.insert(id, slots.len());
                slots.push(card);
            }
        }
    }
    if slots.is_empty() {
        return Vec::new();
    }

    let mut items: Vec<usize> = (0..slots.len()).collect();
    items.sort_by_key(|&slot| slots[slot].index);
    let edges: Vec<Link> = links
        .iter()
        .filter_map(|(from, to)| {
            let from = *slot_of.get(from)?;
            let to = *slot_of.get(to)?;
            (from != to).then_some(Link { from, to })
        })
        .collect();

    lay_out_siblings(&mut slots, &items, &edges, anchors);
    for card in &mut slots {
        card.x += CANVAS_MARGIN;
        card.y += CANVAS_MARGIN;
    }

    cards
        .iter()
        .map(|(id, _)| {
            slot_of
                .get(id)
                .map_or([0., 0.], |&slot| [slots[slot].x, slots[slot].y])
        })
        .collect()
}

/// `layOutSiblings` for a horizontal layout: each island in columns, then the islands in rows.
fn lay_out_siblings(cards: &mut [Card], items: &[usize], edges: &[Link], anchors: Anchors) {
    // `directedRelationships`: the first link between two cards, in either direction, ranks them.
    let mut pairs: Vec<usize> = Vec::new();
    let mut seen_pairs: HashSet<(usize, usize)> = HashSet::new();
    for (position, edge) in edges.iter().enumerate() {
        let (a, b) = (cards[edge.from].index, cards[edge.to].index);
        if seen_pairs.insert((a.min(b), a.max(b))) {
            pairs.push(position);
        }
    }
    let mut outgoing: Vec<Vec<usize>> = vec![Vec::new(); cards.len()];
    let mut incoming: Vec<Vec<usize>> = vec![Vec::new(); cards.len()];
    let mut neighbors: Vec<Vec<usize>> = vec![Vec::new(); cards.len()];
    for &position in &pairs {
        let Link { from, to } = edges[position];
        outgoing[from].push(position);
        incoming[to].push(position);
        neighbors[from].push(to);
        neighbors[to].push(from);
    }

    let mut layouts: Vec<IslandLayout> = members_of(items, &neighbors, cards.len())
        .into_iter()
        .map(|group| {
            let (layout, top) =
                lay_out_island(cards, group, edges, &incoming, &outgoing, anchors);
            for &item in &layout.items {
                cards[item].y -= top;
            }
            layout
        })
        .collect();
    // Stable, as JavaScript's sort: islands of the same size keep their order.
    layouts.sort_by_key(|layout| std::cmp::Reverse(layout.items.len()));

    let row_limit = layouts
        .first()
        .map_or(ROW_LIMIT, |first| ROW_LIMIT.max(first.width));
    // An island's place in its row depends on the row's height, known once the row is full.
    let mut origins: Vec<(f64, usize)> = Vec::with_capacity(layouts.len());
    let mut row_heights: Vec<f64> = Vec::new();
    let (mut x, mut row_height) = (0., 0_f64);
    for layout in &layouts {
        if x > 0. && x + layout.width > row_limit {
            row_heights.push(row_height);
            x = 0.;
            row_height = 0.;
        }
        origins.push((x, row_heights.len()));
        row_height = row_height.max(layout.height);
        x += layout.width + ISLAND_GAP;
    }
    row_heights.push(row_height);
    let mut row_tops = Vec::with_capacity(row_heights.len());
    let mut y = 0.;
    for height in &row_heights {
        row_tops.push(y);
        y += height + ISLAND_GAP;
    }
    for (layout, (x, row)) in layouts.iter().zip(origins) {
        let y = row_tops[row] + (row_heights[row] - layout.height) * anchors.islands;
        for &item in &layout.items {
            cards[item].x += x;
            cards[item].y += y;
        }
    }
}

/// `membersOf`: the connected groups of `items`, each in breadth-first order from its first item.
fn members_of(items: &[usize], neighbors: &[Vec<usize>], slots: usize) -> Vec<Vec<usize>> {
    let mut seen = vec![false; slots];
    let mut groups = Vec::new();
    for &item in items {
        if seen[item] {
            continue;
        }
        seen[item] = true;
        let mut group = vec![item];
        let mut next = 0;
        while let Some(&current) = group.get(next) {
            next += 1;
            for &neighbor in &neighbors[current] {
                if !seen[neighbor] {
                    seen[neighbor] = true;
                    group.push(neighbor);
                }
            }
        }
        groups.push(group);
    }
    groups
}

/// `forwardOrder`: a depth-first walk from the roots, then from every card left. Returns the
/// cards in reverse finishing order and which links return to an active ancestor (they close a
/// loop and do not rank). It keeps its own stack, so a long loop cannot exhaust the thread's.
fn forward_order(
    items: &[usize],
    edges: &[Link],
    incoming: &[Vec<usize>],
    outgoing: &[Vec<usize>],
    slots: usize,
) -> (Vec<usize>, Vec<bool>) {
    let roots = items.iter().filter(|&&item| incoming[item].is_empty());
    let mut state = vec![Visit::New; slots];
    let mut backward = vec![false; edges.len()];
    let mut finished = Vec::new();
    for &root in roots.chain(items) {
        if state[root] != Visit::New {
            continue;
        }
        state[root] = Visit::Active;
        let mut stack: Vec<(usize, usize)> = vec![(root, 0)];
        while let Some(frame) = stack.last_mut() {
            let (item, next) = *frame;
            let Some(&edge) = outgoing[item].get(next) else {
                state[item] = Visit::Finished;
                finished.push(item);
                stack.pop();
                continue;
            };
            frame.1 += 1;
            let to = edges[edge].to;
            if state[to] == Visit::Active {
                backward[edge] = true;
            }
            if state[to] != Visit::New {
                continue;
            }
            state[to] = Visit::Active;
            stack.push((to, 0));
        }
    }
    finished.reverse();
    (finished, backward)
}

/// `layOutIsland` for a horizontal island: each card goes one column right of its furthest
/// ranked predecessor; the longest path (the spine) runs along `y = 0` and every other card sits
/// level with the middle of its predecessors, pushed apart to keep [`VERTICAL_GAP`]. Returns the
/// layout and the top of its cards. `anchors.cards` is the point of each card's height that lines
/// up (Archify's is the middle, 0.5); see [`Anchors::stack_siblings`] for the cards beside the
/// spine.
fn lay_out_island(
    cards: &mut [Card],
    items: Vec<usize>,
    edges: &[Link],
    incoming: &[Vec<usize>],
    outgoing: &[Vec<usize>],
    anchors: Anchors,
) -> (IslandLayout, f64) {
    let alignment = anchors.cards;
    let slots = cards.len();
    let (order, backward) = forward_order(&items, edges, incoming, outgoing, slots);
    let mut parents: Vec<Vec<usize>> = vec![Vec::new(); slots];
    let mut rank: Vec<Option<usize>> = vec![None; slots];
    let mut path_weight = vec![0_usize; slots];
    let mut predecessor: Vec<Option<usize>> = vec![None; slots];
    let mut columns: Vec<Vec<usize>> = Vec::new();
    let mut last: Option<usize> = None;
    for &item in &order {
        let (mut column, mut weight) = (0, 0);
        parents[item] = incoming[item]
            .iter()
            .copied()
            .filter(|&edge| !backward[edge])
            .collect();
        for &edge in &parents[item] {
            let from = edges[edge].from;
            let Some(from_rank) = rank[from] else {
                continue;
            };
            let (next_column, next_weight) = (from_rank + 1, path_weight[from] + 1);
            if next_column > column || (next_column == column && next_weight > weight) {
                column = next_column;
                weight = next_weight;
                predecessor[item] = Some(from);
            }
        }
        rank[item] = Some(column);
        path_weight[item] = weight;
        if columns.len() <= column {
            columns.resize_with(column + 1, Vec::new);
        }
        columns[column].push(item);
        let further = last.is_none_or(|last| {
            let last_rank = rank[last].unwrap_or(0);
            column > last_rank || (column == last_rank && weight > path_weight[last])
        });
        if further {
            last = Some(item);
        }
    }

    // Each step goes to a lower rank, so the walk ends.
    let mut spine = vec![false; slots];
    let mut on_spine = last;
    while let Some(item) = on_spine {
        if spine[item] {
            break;
        }
        spine[item] = true;
        on_spine = predecessor[item];
    }

    let mut preferred = vec![0_f64; slots];
    let (mut column_x, mut right) = (0_f64, 0_f64);
    for column in &mut columns {
        let mut column_width = 0_f64;
        for &item in column.iter() {
            column_width = column_width.max(cards[item].width);
            let predecessors = &parents[item];
            let desired_y = if predecessors.is_empty() {
                0.
            } else {
                predecessors.iter().fold(0., |sum, &edge| {
                    let from = &cards[edges[edge].from];
                    sum + from.y + from.height * alignment
                }) / predecessors.len() as f64
            };
            preferred[item] = if spine[item] { 0. } else { desired_y };
        }
        column.sort_by(|&a, &b| {
            by_position(preferred[a], preferred[b]).then(cards[a].index.cmp(&cards[b].index))
        });

        let anchor_index = column.iter().position(|&item| spine[item]).unwrap_or(0);
        let anchor = column[anchor_index];
        // The anchor alone, or with its siblings as one stack lined up by `alignment`.
        let (first, last) = if anchors.stack_siblings {
            let level = preferred[anchor];
            let same = |item: usize| (preferred[item] - level).abs() <= SAME_LEVEL;
            let mut first = anchor_index;
            while first > 0 && same(column[first - 1]) {
                first -= 1;
            }
            let mut last = anchor_index;
            while last + 1 < column.len() && same(column[last + 1]) {
                last += 1;
            }
            (first, last)
        } else {
            (anchor_index, anchor_index)
        };
        let stack_height = column[first..=last]
            .iter()
            .map(|&item| cards[item].height)
            .sum::<f64>()
            + VERTICAL_GAP * (last - first) as f64;
        let mut stack_y = preferred[anchor] - stack_height * alignment;
        for &item in &column[first..=last] {
            cards[item].y = stack_y;
            stack_y += cards[item].height + VERTICAL_GAP;
        }
        for i in last + 1..column.len() {
            let (previous, item) = (column[i - 1], column[i]);
            cards[item].y = (cards[previous].y + cards[previous].height + VERTICAL_GAP)
                .max(preferred[item] - cards[item].height * alignment);
        }
        for i in (0..first).rev() {
            let (next, item) = (column[i + 1], column[i]);
            cards[item].y = (cards[next].y - cards[item].height - VERTICAL_GAP)
                .min(preferred[item] - cards[item].height * alignment);
        }
        for &item in column.iter() {
            cards[item].x = column_x + (column_width - cards[item].width) / 2.;
        }
        right = column_x + column_width;
        column_x = right + HORIZONTAL_GAP;
    }

    let (mut top, mut bottom) = (f64::INFINITY, f64::NEG_INFINITY);
    for &item in &items {
        top = top.min(cards[item].y);
        bottom = bottom.max(cards[item].y + cards[item].height);
    }
    (
        IslandLayout {
            items,
            width: right,
            height: bottom - top,
        },
        top,
    )
}
