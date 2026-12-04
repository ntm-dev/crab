//! A diagram is a workflow the user draws: boxes for tasks, arrows for "runs before". It keeps
//! where each box sits and how the canvas was scrolled, so it looks the same when reopened.
//! Nothing here touches the UI or the disk.

use crate::{TaskSpec, Workflow};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{
    sync::atomic::{AtomicU32, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

/// Width of a node as the diagram view draws it, in world units. [`Diagram::auto_layout`] spaces
/// columns by it.
pub const NODE_WIDTH: f32 = 240.;
/// Height of a node as the diagram view draws it, in world units. [`Diagram::auto_layout`] spaces
/// rows by it.
pub const NODE_HEIGHT: f32 = 88.;
/// What a run started from a diagram records as its [`crate::Run::source`]: `diagram:<id>`. The
/// app finds a diagram's latest run by it.
pub fn run_source(diagram_id: &str) -> String {
    format!("diagram:{diagram_id}")
}

const COLUMN_GAP: f32 = 80.;
const ROW_GAP: f32 = 24.;
const MARGIN: f32 = 20.;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Diagram {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub nodes: Vec<Node>,
    #[serde(default)]
    pub edges: Vec<Edge>,
    #[serde(default)]
    pub viewport: Viewport,
    #[serde(default, skip_serializing_if = "DiagramSettings::is_default")]
    pub settings: DiagramSettings,
}

/// How the whole diagram looks. Colors are `#rrggbb` strings (`#rrggbbaa` with an alpha); `None` means the theme's.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiagramSettings {
    /// Canvas background.
    pub background: Option<String>,
    /// Whether edges flow and running nodes glow.
    pub animation: bool,
    /// Color of nodes that have none of their own.
    pub node_color: Option<String>,
    /// Background of nodes that have none of their own.
    pub node_background: Option<String>,
}

impl Default for DiagramSettings {
    fn default() -> Self {
        Self {
            background: None,
            animation: true,
            node_color: None,
            node_background: None,
        }
    }
}

impl DiagramSettings {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// Smallest and largest size a node can be resized to, in world units.
pub const MIN_NODE_WIDTH: f32 = 160.;
pub const MIN_NODE_HEIGHT: f32 = 64.;
pub const MAX_NODE_WIDTH: f32 = 640.;
pub const MAX_NODE_HEIGHT: f32 = 400.;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Node {
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub x: f32,
    #[serde(default)]
    pub y: f32,
    /// `#rrggbb`; `None` means the diagram's default node color.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// `#rrggbb`; `None` means the diagram's default node background.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background: Option<String>,
    /// A key of the view's icon list; an unknown key shows no icon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// Size in world units; `None` means [`NODE_WIDTH`] / [`NODE_HEIGHT`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<f32>,
}

impl Node {
    /// Width and height in world units: the stored size, or the default for a part that is
    /// unset or out of the limits.
    pub fn size(&self) -> (f32, f32) {
        let pick = |stored: Option<f32>, default: f32, min: f32, max: f32| match stored {
            Some(value) if value.is_finite() => value.clamp(min, max),
            _ => default,
        };
        (
            pick(self.width, NODE_WIDTH, MIN_NODE_WIDTH, MAX_NODE_WIDTH),
            pick(self.height, NODE_HEIGHT, MIN_NODE_HEIGHT, MAX_NODE_HEIGHT),
        )
    }
}

/// Whether `color` is `#` and six hex digits, or eight when it has an alpha (`#rrggbbaa`).
pub fn is_valid_color(color: &str) -> bool {
    matches!(color.len(), 7 | 9)
        && color.starts_with('#')
        && color[1..].chars().all(|digit| digit.is_ascii_hexdigit())
}

fn clean_color(color: &mut Option<String>) {
    if color.as_deref().is_some_and(|text| !is_valid_color(text)) {
        *color = None;
    }
}

fn clean_size(size: &mut Option<f32>, min: f32, max: f32) {
    if size.is_some_and(|value| !value.is_finite() || value < min || value > max) {
        *size = None;
    }
}

/// A side of a node card, where an edge leaves or arrives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Left,
    Right,
    Top,
    Bottom,
}

/// `from` runs before `to`. The sides say where the arrow leaves `from` and arrives at `to`;
/// `None` is the usual route, out of the right side of `from` into the left side of `to`. Only
/// the drawing uses them: what runs after what is the pair `from`, `to`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edge {
    pub from: String,
    pub to: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_side: Option<Side>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_side: Option<Side>,
}

impl Edge {
    /// The side the arrow leaves `from` by, the default when unset.
    pub fn leaves_by(&self) -> Side {
        self.from_side.unwrap_or(Side::Right)
    }

    /// The side the arrow arrives at `to` by, the default when unset.
    pub fn arrives_at(&self) -> Side {
        self.to_side.unwrap_or(Side::Left)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Viewport {
    pub x: f32,
    pub y: f32,
    pub zoom: f32,
}

impl Default for Viewport {
    fn default() -> Self {
        Self {
            x: 0.,
            y: 0.,
            zoom: 1.,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagramError {
    UnknownNode,
    SelfLoop,
    Cycle,
    Duplicate,
}

impl std::fmt::Display for DiagramError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::UnknownNode => "the task does not exist",
            Self::SelfLoop => "a task cannot wait for itself",
            Self::Cycle => "that arrow would make tasks wait for each other",
            Self::Duplicate => "those tasks are already connected",
        })
    }
}

impl std::error::Error for DiagramError {}

/// Eight hex characters from the clock mixed with a counter, so two calls in the same instant
/// still differ.
pub(crate) fn generate_id() -> String {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    let mixed =
        (nanos as u32) ^ ((nanos >> 32) as u32).rotate_left(11) ^ count.wrapping_mul(0x9E37_79B9);
    format!("{mixed:08x}")
}

impl Diagram {
    pub fn new(title: &str) -> Diagram {
        Diagram {
            id: generate_id(),
            title: title.to_string(),
            nodes: Vec::new(),
            edges: Vec::new(),
            viewport: Viewport::default(),
            settings: DiagramSettings::default(),
        }
    }

    /// Drops what a hand-edited file can hold that the view cannot draw: colors that are not
    /// `#rrggbb`, and sizes that are not finite or are outside the resize limits. The dropped
    /// value falls back to the default.
    pub fn sanitize(&mut self) {
        clean_color(&mut self.settings.background);
        clean_color(&mut self.settings.node_color);
        clean_color(&mut self.settings.node_background);
        for node in &mut self.nodes {
            clean_color(&mut node.color);
            clean_color(&mut node.background);
            clean_size(&mut node.width, MIN_NODE_WIDTH, MAX_NODE_WIDTH);
            clean_size(&mut node.height, MIN_NODE_HEIGHT, MAX_NODE_HEIGHT);
        }
    }

    /// Adds a node and returns its id: the title as a slug, with a number when the slug is taken.
    pub fn add_node(&mut self, title: &str, x: f32, y: f32) -> String {
        let mut slug: String = title
            .trim()
            .chars()
            .map(|character| {
                if character.is_alphanumeric() {
                    character.to_lowercase().next().unwrap_or(character)
                } else {
                    '-'
                }
            })
            .collect();
        slug = slug
            .split('-')
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("-");
        if slug.is_empty() {
            slug = "task".to_string();
        }
        let mut id = slug.clone();
        let mut suffix = 2;
        while self.nodes.iter().any(|node| node.id == id) {
            id = format!("{slug}-{suffix}");
            suffix += 1;
        }
        self.nodes.push(Node {
            id: id.clone(),
            title: title.to_string(),
            agent: None,
            prompt: String::new(),
            x,
            y,
            color: None,
            background: None,
            icon: None,
            width: None,
            height: None,
        });
        id
    }

    pub fn remove_node(&mut self, id: &str) {
        self.nodes.retain(|node| node.id != id);
        self.edges.retain(|edge| edge.from != id && edge.to != id);
    }

    pub fn connect(&mut self, from: &str, to: &str) -> Result<(), DiagramError> {
        self.connect_sided(from, None, to, None)
    }

    /// [`Self::connect`] with the sides the arrow leaves and arrives by. A side that is the
    /// usual one (right out of `from`, left into `to`) is stored as `None`, so such an edge is
    /// the same as one made by [`Self::connect`] and saves no more than `from` and `to`. Two
    /// edges between the same pair are a duplicate whatever their sides.
    pub fn connect_sided(
        &mut self,
        from: &str,
        from_side: Option<Side>,
        to: &str,
        to_side: Option<Side>,
    ) -> Result<(), DiagramError> {
        self.check_connection(from, to)?;
        self.edges.push(Edge {
            from: from.to_string(),
            to: to.to_string(),
            from_side: from_side.filter(|side| *side != Side::Right),
            to_side: to_side.filter(|side| *side != Side::Left),
        });
        Ok(())
    }

    /// Why [`Self::connect`] would refuse an edge from `from` to `to`, without adding it.
    pub fn check_connection(&self, from: &str, to: &str) -> Result<(), DiagramError> {
        let known = |id: &str| self.nodes.iter().any(|node| node.id == id);
        if !known(from) || !known(to) {
            return Err(DiagramError::UnknownNode);
        }
        if from == to {
            return Err(DiagramError::SelfLoop);
        }
        if self
            .edges
            .iter()
            .any(|edge| edge.from == from && edge.to == to)
        {
            return Err(DiagramError::Duplicate);
        }
        if self.reaches(to, from) {
            return Err(DiagramError::Cycle);
        }
        Ok(())
    }

    pub fn disconnect(&mut self, from: &str, to: &str) {
        self.edges
            .retain(|edge| !(edge.from == from && edge.to == to));
    }

    /// Whether following arrows from `start` leads to `target`.
    fn reaches(&self, start: &str, target: &str) -> bool {
        let mut seen = vec![start];
        let mut index = 0;
        while let Some(&current) = seen.get(index) {
            index += 1;
            if current == target {
                return true;
            }
            for edge in &self.edges {
                if edge.from == current && !seen.contains(&edge.to.as_str()) {
                    seen.push(&edge.to);
                }
            }
        }
        false
    }

    /// The workflow without checking it, which is enough to find the layers.
    fn unchecked_workflow(&self) -> Workflow {
        Workflow {
            name: self.title.clone(),
            tasks: self
                .nodes
                .iter()
                .map(|node| TaskSpec {
                    id: node.id.clone(),
                    agent: node.agent.clone(),
                    prompt: node.prompt.clone(),
                    depends_on: self
                        .edges
                        .iter()
                        .filter(|edge| edge.to == node.id)
                        .map(|edge| edge.from.clone())
                        .collect(),
                    retries: 0,
                    coordinator: false,
                })
                .collect(),
        }
    }

    /// Every box has its own id, every arrow joins two existing boxes and no arrows form a loop
    /// (Kahn's algorithm). Two boxes with one id, from a file edited by hand, would both count
    /// down the arrows leaving that id, which could free a box that waits on a loop.
    fn arrows_are_sound(&self) -> bool {
        let known = |id: &str| self.nodes.iter().any(|node| node.id == id);
        let unique = self
            .nodes
            .iter()
            .enumerate()
            .all(|(index, node)| self.nodes[..index].iter().all(|other| other.id != node.id));
        if !unique
            || self
                .edges
                .iter()
                .any(|edge| !known(&edge.from) || !known(&edge.to))
        {
            return false;
        }
        let mut waiting: Vec<(&str, usize)> = self
            .nodes
            .iter()
            .map(|node| {
                let count = self.edges.iter().filter(|edge| edge.to == node.id).count();
                (node.id.as_str(), count)
            })
            .collect();
        let mut ready: Vec<&str> = waiting
            .iter()
            .filter(|(_, count)| *count == 0)
            .map(|(id, _)| *id)
            .collect();
        let mut done = 0;
        while let Some(id) = ready.pop() {
            done += 1;
            for edge in self.edges.iter().filter(|edge| edge.from == id) {
                // With unique ids a count never goes below zero; checked all the same.
                if let Some((_, count)) = waiting.iter_mut().find(|(other, _)| *other == edge.to)
                    && let Some(left) = count.checked_sub(1)
                {
                    *count = left;
                    if left == 0 {
                        ready.push(&edge.to);
                    }
                }
            }
        }
        done == self.nodes.len()
    }

    /// Fails when the diagram is not yet a runnable workflow, for example when it is empty or a
    /// box has no prompt.
    pub fn to_workflow(&self) -> Result<Workflow> {
        let workflow = self.unchecked_workflow();
        workflow.validate()?;
        Ok(workflow)
    }

    /// Puts every box in a column by how many boxes it waits for in a row. Boxes keep their order
    /// inside a column. Works while prompts are still empty: only the arrows matter.
    ///
    /// The diagram view's "Auto layout" does not call this: it uses Archify's placement,
    /// `orchestrator_ui::layout::place`, which this crate cannot depend on. This is the
    /// UI-free fallback, so the two can lay the same diagram out differently.
    pub fn auto_layout(&mut self) {
        // A file edited by hand can hold a loop or a dangling arrow, and `layers` would recurse
        // forever on a loop. Leave such a diagram as it is.
        if !self.arrows_are_sound() {
            return;
        }
        let workflow = self.unchecked_workflow();
        let mut positions = Vec::new();
        let mut x = MARGIN;
        for layer in workflow.layers() {
            let mut y = MARGIN;
            let mut column_width = 0f32;
            for id in layer {
                let (width, height) = self
                    .nodes
                    .iter()
                    .find(|node| node.id == id)
                    .map_or((NODE_WIDTH, NODE_HEIGHT), Node::size);
                positions.push((id.to_string(), x, y));
                y += height + ROW_GAP;
                column_width = column_width.max(width);
            }
            x += column_width + COLUMN_GAP;
        }
        for (id, x, y) in positions {
            if let Some(node) = self.nodes.iter_mut().find(|node| node.id == id) {
                node.x = x;
                node.y = y;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn diagram_with(titles: &[&str]) -> (Diagram, Vec<String>) {
        let mut diagram = Diagram::new("Test");
        let ids = titles
            .iter()
            .map(|title| diagram.add_node(title, 0., 0.))
            .collect();
        (diagram, ids)
    }

    #[test]
    fn connecting_a_node_to_itself_is_refused() {
        let (mut diagram, ids) = diagram_with(&["a"]);
        assert_eq!(
            diagram.connect(&ids[0], &ids[0]),
            Err(DiagramError::SelfLoop)
        );
    }

    #[test]
    fn an_edge_that_closes_a_loop_is_refused_and_not_added() {
        let (mut diagram, ids) = diagram_with(&["a", "b", "c"]);
        diagram.connect(&ids[0], &ids[1]).unwrap();
        diagram.connect(&ids[1], &ids[2]).unwrap();
        assert_eq!(diagram.connect(&ids[2], &ids[0]), Err(DiagramError::Cycle));
        assert_eq!(diagram.edges.len(), 2);
    }

    #[test]
    fn checking_a_connection_answers_like_connect_and_adds_nothing() {
        let (mut diagram, ids) = diagram_with(&["a", "b"]);
        assert_eq!(diagram.check_connection(&ids[0], &ids[1]), Ok(()));
        assert!(diagram.edges.is_empty());
        diagram.connect(&ids[0], &ids[1]).unwrap();
        assert_eq!(
            diagram.check_connection(&ids[1], &ids[0]),
            Err(DiagramError::Cycle)
        );
        assert_eq!(
            diagram.check_connection(&ids[0], &ids[1]),
            Err(DiagramError::Duplicate)
        );
        assert_eq!(
            diagram.check_connection(&ids[0], &ids[0]),
            Err(DiagramError::SelfLoop)
        );
        assert_eq!(
            diagram.check_connection(&ids[0], "missing"),
            Err(DiagramError::UnknownNode)
        );
        assert_eq!(diagram.edges.len(), 1);
    }

    #[test]
    fn the_same_edge_twice_is_refused() {
        let (mut diagram, ids) = diagram_with(&["a", "b"]);
        diagram.connect(&ids[0], &ids[1]).unwrap();
        assert_eq!(
            diagram.connect(&ids[0], &ids[1]),
            Err(DiagramError::Duplicate)
        );
        assert_eq!(diagram.edges.len(), 1);
    }

    #[test]
    fn connecting_an_unknown_node_is_refused() {
        let (mut diagram, ids) = diagram_with(&["a"]);
        assert_eq!(
            diagram.connect(&ids[0], "missing"),
            Err(DiagramError::UnknownNode)
        );
    }

    #[test]
    fn removing_a_node_removes_its_edges() {
        let (mut diagram, ids) = diagram_with(&["a", "b", "c"]);
        diagram.connect(&ids[0], &ids[1]).unwrap();
        diagram.connect(&ids[1], &ids[2]).unwrap();
        diagram.connect(&ids[0], &ids[2]).unwrap();
        diagram.remove_node(&ids[1]);
        assert_eq!(diagram.nodes.len(), 2);
        assert_eq!(
            diagram.edges,
            vec![Edge {
                from: ids[0].clone(),
                to: ids[2].clone(),
                from_side: None,
                to_side: None,
            }]
        );
    }

    #[test]
    fn node_ids_are_unique_even_when_titles_repeat() {
        let (diagram, ids) = diagram_with(&["Task", "Task", "Task"]);
        assert_eq!(diagram.nodes.len(), 3);
        let unique: std::collections::BTreeSet<_> = ids.iter().collect();
        assert_eq!(unique.len(), 3);
    }

    #[test]
    fn a_diagram_becomes_a_workflow_with_the_same_dependencies() {
        let (mut diagram, ids) = diagram_with(&["a", "b"]);
        diagram.nodes[0].prompt = "do a".into();
        diagram.nodes[1].prompt = "do b".into();
        diagram.nodes[1].agent = Some("codex".into());
        diagram.connect(&ids[0], &ids[1]).unwrap();
        let workflow = diagram.to_workflow().unwrap();
        assert_eq!(workflow.name, "Test");
        assert_eq!(workflow.tasks.len(), 2);
        assert_eq!(workflow.tasks[1].id, ids[1]);
        assert_eq!(workflow.tasks[1].depends_on, vec![ids[0].clone()]);
        assert_eq!(workflow.tasks[1].agent.as_deref(), Some("codex"));
        assert_eq!(workflow.tasks[1].prompt, "do b");
    }

    #[test]
    fn auto_layout_puts_each_layer_in_its_own_column() {
        let (mut diagram, ids) = diagram_with(&["a", "b", "c"]);
        diagram.connect(&ids[0], &ids[1]).unwrap();
        diagram.connect(&ids[0], &ids[2]).unwrap();
        diagram.auto_layout();
        let x = |index: usize| diagram.nodes[index].x;
        assert!(x(0) < x(1));
        assert_eq!(x(1), x(2));
        assert_ne!(diagram.nodes[1].y, diagram.nodes[2].y);
    }

    #[test]
    fn auto_layout_leaves_room_for_resized_nodes() {
        let (mut diagram, ids) = diagram_with(&["a", "b", "c"]);
        diagram.connect(&ids[0], &ids[1]).unwrap();
        diagram.connect(&ids[0], &ids[2]).unwrap();
        diagram.nodes[0].width = Some(500.);
        diagram.nodes[1].height = Some(300.);
        diagram.auto_layout();
        let nodes = &diagram.nodes;
        assert!(nodes[1].x >= nodes[0].x + 500., "next column clears the wide node");
        assert!(nodes[2].y >= nodes[1].y + 300., "next row clears the tall node");
    }

    #[test]
    fn auto_laid_out_nodes_do_not_overlap_at_the_size_the_view_draws_them() {
        // The diagram view draws every node 240 x 88 (`orchestrator_ui::NODE_SIZE`). Written out
        // here, not taken from the layout constants, so the test checks the layout against the
        // drawing.
        const DRAWN_WIDTH: f32 = 240.;
        const DRAWN_HEIGHT: f32 = 88.;
        // A diamond with a wide middle: one column holds three nodes, and two columns follow.
        let (mut diagram, ids) = diagram_with(&["start", "left", "middle", "right", "join", "end"]);
        for (from, to) in [(0, 1), (0, 2), (0, 3), (1, 4), (2, 4), (3, 4), (4, 5)] {
            diagram.connect(&ids[from], &ids[to]).unwrap();
        }
        diagram.auto_layout();

        let nodes = &diagram.nodes;
        let mut columns = std::collections::BTreeSet::new();
        for node in nodes {
            columns.insert(node.x.to_bits());
        }
        assert_eq!(columns.len(), 4, "one column per layer: {nodes:?}");
        for (index, a) in nodes.iter().enumerate() {
            for b in &nodes[index + 1..] {
                let apart_horizontally = a.x + DRAWN_WIDTH <= b.x || b.x + DRAWN_WIDTH <= a.x;
                let apart_vertically = a.y + DRAWN_HEIGHT <= b.y || b.y + DRAWN_HEIGHT <= a.y;
                assert!(
                    apart_horizontally || apart_vertically,
                    "{} at ({}, {}) overlaps {} at ({}, {})",
                    a.id,
                    a.x,
                    a.y,
                    b.id,
                    b.x,
                    b.y
                );
            }
        }
    }

    #[test]
    fn auto_layout_leaves_a_broken_diagram_alone() {
        let (mut diagram, ids) = diagram_with(&["a", "b", "c"]);
        let edge = |from: &str, to: &str| Edge {
            from: from.into(),
            to: to.into(),
            from_side: None,
            to_side: None,
        };
        for (index, node) in diagram.nodes.iter_mut().enumerate() {
            node.x = index as f32 * 7.;
            node.y = 3.;
        }
        let before = diagram.nodes.clone();
        diagram.edges = vec![edge(&ids[0], &ids[1]), edge(&ids[1], &ids[0])];
        diagram.auto_layout();
        assert_eq!(diagram.nodes, before);
        diagram.edges = vec![edge(&ids[2], &ids[2])];
        diagram.auto_layout();
        assert_eq!(diagram.nodes, before);
        diagram.edges = vec![edge(&ids[0], "missing")];
        diagram.auto_layout();
        assert_eq!(diagram.nodes, before);
    }

    /// A diagram as a hand-edited file can hold it: nodes with these ids (taken twice where they
    /// repeat) and these arrows, unchecked.
    fn hand_edited(ids: &[&str], edges: &[(&str, &str)]) -> Diagram {
        let mut diagram = Diagram::new("Hand edited");
        diagram.nodes = ids
            .iter()
            .enumerate()
            .map(|(index, id)| Node {
                id: id.to_string(),
                title: id.to_string(),
                agent: None,
                prompt: String::new(),
                x: index as f32 * 7.,
                y: 3.,
                color: None,
                background: None,
                icon: None,
                width: None,
                height: None,
            })
            .collect();
        diagram.edges = edges
            .iter()
            .map(|(from, to)| Edge {
                from: from.to_string(),
                to: to.to_string(),
                from_side: None,
                to_side: None,
            })
            .collect();
        diagram
    }

    #[test]
    fn duplicate_node_ids_are_not_sound_and_do_not_panic() {
        // The two "a" boxes both start out ready, so "a"'s arrow was counted down twice.
        let duplicate = hand_edited(&["a", "a", "b"], &[("a", "b")]);
        assert!(!duplicate.arrows_are_sound());

        // A count that stopped at zero instead of going below would free "d" and "e" twice and
        // make up for "b" and "c", which wait on each other.
        let freed_twice = hand_edited(
            &["a", "a", "d", "e", "b", "c"],
            &[("a", "d"), ("a", "e"), ("b", "c"), ("c", "b")],
        );
        assert!(!freed_twice.arrows_are_sound());

        // Counted down by both "a" boxes, "b" would look free although it waits on a loop with
        // "c", even with a count that never goes below zero.
        let hiding_a_loop =
            hand_edited(&["a", "a", "b", "c"], &[("a", "b"), ("c", "b"), ("b", "c")]);
        assert!(!hiding_a_loop.arrows_are_sound());

        let mut laid_out = duplicate.clone();
        laid_out.auto_layout();
        assert_eq!(laid_out.nodes, duplicate.nodes, "left as it is");
    }

    #[test]
    fn an_old_file_loads_with_default_appearance_and_writes_back_unchanged() {
        let old = r#"{"id":"d","title":"Old","nodes":[{"id":"a","title":"A","x":1.0,"y":2.0}]}"#;
        let diagram: Diagram = serde_json::from_str(old).unwrap();
        assert_eq!(diagram.settings, DiagramSettings::default());
        assert!(diagram.settings.animation);
        let node = &diagram.nodes[0];
        assert_eq!(
            (&node.color, &node.icon, node.width, node.height),
            (&None, &None, None, None)
        );
        let written = serde_json::to_string(&diagram).unwrap();
        for key in ["settings", "color", "icon", "width", "height"] {
            assert!(!written.contains(key), "{key} written: {written}");
        }
    }

    #[test]
    fn appearance_round_trips_and_partial_settings_keep_the_other_defaults() {
        let mut diagram = Diagram::new("Look");
        diagram.add_node("a", 0., 0.);
        diagram.settings.animation = false;
        diagram.settings.background = Some("#101820".into());
        diagram.nodes[0].width = Some(300.);
        diagram.nodes[0].icon = Some("chat".into());
        let back: Diagram =
            serde_json::from_str(&serde_json::to_string(&diagram).unwrap()).unwrap();
        assert_eq!(back, diagram);

        let partial: Diagram =
            serde_json::from_str(r##"{"id":"d","title":"T","settings":{"node_color":"#3b82f6"}}"##)
                .unwrap();
        assert!(partial.settings.animation);
        assert_eq!(partial.settings.node_color.as_deref(), Some("#3b82f6"));
    }

    #[test]
    fn sanitizing_drops_bad_colors_and_sizes_and_keeps_good_ones() {
        let mut diagram = Diagram::new("Bad");
        for title in ["a", "b", "c", "d"] {
            diagram.add_node(title, 0., 0.);
        }
        diagram.settings.background = Some("red".into());
        diagram.settings.node_color = Some("#abcdef".into());
        diagram.nodes[0].color = Some("#12345".into());
        diagram.nodes[1].color = Some("#GG0000".into());
        diagram.nodes[2].color = Some("#ff0072".into());
        diagram.nodes[0].width = Some(f32::NAN);
        diagram.nodes[0].height = Some(f32::INFINITY);
        diagram.nodes[1].width = Some(10.);
        diagram.nodes[1].height = Some(9000.);
        diagram.nodes[2].width = Some(300.);
        diagram.nodes[2].height = Some(MIN_NODE_HEIGHT);
        diagram.nodes[3].width = Some(-5.);
        diagram.sanitize();
        assert_eq!(diagram.settings.background, None);
        assert_eq!(diagram.settings.node_color.as_deref(), Some("#abcdef"));
        let nodes = &diagram.nodes;
        assert_eq!(
            (&nodes[0].color, nodes[0].width, nodes[0].height),
            (&None, None, None)
        );
        assert_eq!(
            (&nodes[1].color, nodes[1].width, nodes[1].height),
            (&None, None, None)
        );
        assert_eq!(nodes[2].color.as_deref(), Some("#ff0072"));
        assert_eq!(
            (nodes[2].width, nodes[2].height),
            (Some(300.), Some(MIN_NODE_HEIGHT))
        );
        assert_eq!(nodes[3].width, None);
    }

    #[test]
    fn a_node_background_round_trips_is_skipped_when_none_and_is_sanitized() {
        let mut diagram = Diagram::new("Back");
        diagram.add_node("a", 0., 0.);
        diagram.add_node("b", 0., 0.);
        let value = serde_json::to_value(&diagram).unwrap();
        assert!(value["nodes"][0].get("background").is_none());
        assert!(value.get("settings").is_none());

        diagram.nodes[0].background = Some("#101820".into());
        diagram.settings.node_background = Some("#202830".into());
        let back: Diagram =
            serde_json::from_str(&serde_json::to_string(&diagram).unwrap()).unwrap();
        assert_eq!(back, diagram);
        assert_eq!(back.nodes[0].background.as_deref(), Some("#101820"));
        assert_eq!(back.settings.node_background.as_deref(), Some("#202830"));
        let value = serde_json::to_value(&diagram).unwrap();
        assert!(value["nodes"][1].get("background").is_none());

        diagram.nodes[0].background = Some("blue".into());
        diagram.nodes[1].background = Some("#ff0072".into());
        diagram.settings.node_background = Some("#12345".into());
        diagram.sanitize();
        assert_eq!(diagram.nodes[0].background, None);
        assert_eq!(diagram.nodes[1].background.as_deref(), Some("#ff0072"));
        assert_eq!(diagram.settings.node_background, None);

        let old: Diagram = serde_json::from_str(
            r#"{"id":"d","title":"T","nodes":[{"id":"a"}],"settings":{"animation":false}}"#,
        )
        .unwrap();
        assert_eq!(old.nodes[0].background, None);
        assert_eq!(old.settings.node_background, None);
    }

    #[test]
    fn an_old_edge_has_no_sides_and_writes_none() {
        let old: Diagram = serde_json::from_str(
            r#"{"id":"d","title":"T","nodes":[{"id":"a"},{"id":"b"}],"edges":[{"from":"a","to":"b"}]}"#,
        )
        .unwrap();
        assert_eq!(old.edges[0].from_side, None);
        assert_eq!(old.edges[0].to_side, None);
        let written = serde_json::to_value(&old).unwrap();
        assert_eq!(written["edges"][0], serde_json::json!({"from": "a", "to": "b"}));
    }

    #[test]
    fn sides_are_saved_in_lowercase_and_read_back() {
        let mut diagram = Diagram::new("Sides");
        let a = diagram.add_node("a", 0., 0.);
        let b = diagram.add_node("b", 0., 200.);
        diagram
            .connect_sided(&a, Some(Side::Bottom), &b, Some(Side::Top))
            .unwrap();
        let written = serde_json::to_value(&diagram).unwrap();
        assert_eq!(
            written["edges"][0],
            serde_json::json!({"from": a, "to": b, "from_side": "bottom", "to_side": "top"})
        );
        let back: Diagram = serde_json::from_value(written).unwrap();
        assert_eq!(back, diagram);
        // One side alone is fine too.
        let half: Edge =
            serde_json::from_str(r#"{"from":"a","to":"b","to_side":"right"}"#).unwrap();
        assert_eq!((half.from_side, half.to_side), (None, Some(Side::Right)));
    }

    #[test]
    fn two_edges_between_the_same_pair_are_a_duplicate_whatever_their_sides() {
        let (mut diagram, ids) = diagram_with(&["a", "b"]);
        diagram
            .connect_sided(&ids[0], Some(Side::Bottom), &ids[1], Some(Side::Top))
            .unwrap();
        assert_eq!(diagram.connect(&ids[0], &ids[1]), Err(DiagramError::Duplicate));
        assert_eq!(
            diagram.connect_sided(&ids[0], Some(Side::Left), &ids[1], Some(Side::Right)),
            Err(DiagramError::Duplicate)
        );
        assert_eq!(diagram.edges.len(), 1);
        // The other direction would close a loop, as before.
        assert_eq!(
            diagram.connect_sided(&ids[1], Some(Side::Top), &ids[0], Some(Side::Bottom)),
            Err(DiagramError::Cycle)
        );
        // Disconnecting goes by the pair.
        diagram.disconnect(&ids[0], &ids[1]);
        assert!(diagram.edges.is_empty());
    }

    #[test]
    fn sides_do_not_change_the_workflow() {
        let (mut diagram, ids) = diagram_with(&["a", "b"]);
        diagram.nodes[0].prompt = "do a".into();
        diagram.nodes[1].prompt = "do b".into();
        diagram
            .connect_sided(&ids[0], Some(Side::Top), &ids[1], Some(Side::Bottom))
            .unwrap();
        let workflow = diagram.to_workflow().unwrap();
        assert_eq!(workflow.tasks[1].depends_on, vec![ids[0].clone()]);
    }

    #[test]
    fn colors_are_six_digits_or_eight_with_alpha() {
        for good in ["#ff0072", "#FF0072", "#ff007280", "#00000000"] {
            assert!(is_valid_color(good), "{good}");
        }
        for bad in ["", "#", "#fff", "#ff007", "#ff00728", "#ff0072801", "ff0072", "#gg0072"] {
            assert!(!is_valid_color(bad), "{bad}");
        }
        let mut diagram = Diagram::new("Alpha");
        diagram.settings.background = Some("#0f172a80".into());
        diagram.settings.node_color = Some("#0f172a8".into());
        diagram.sanitize();
        assert_eq!(diagram.settings.background.as_deref(), Some("#0f172a80"));
        assert_eq!(diagram.settings.node_color, None);
    }

    #[test]
    fn an_empty_diagram_converts_and_lays_out_without_panicking() {
        let mut diagram = Diagram::new("Empty");
        assert!(diagram.to_workflow().is_err());
        diagram.auto_layout();
        assert!(diagram.nodes.is_empty());
    }
}
