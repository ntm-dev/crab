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
}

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
}

/// `from` runs before `to`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edge {
    pub from: String,
    pub to: String,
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
        });
        id
    }

    pub fn remove_node(&mut self, id: &str) {
        self.nodes.retain(|node| node.id != id);
        self.edges.retain(|edge| edge.from != id && edge.to != id);
    }

    pub fn connect(&mut self, from: &str, to: &str) -> Result<(), DiagramError> {
        self.check_connection(from, to)?;
        self.edges.push(Edge {
            from: from.to_string(),
            to: to.to_string(),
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
        for (column, layer) in workflow.layers().iter().enumerate() {
            for (row, id) in layer.iter().enumerate() {
                positions.push((
                    id.to_string(),
                    MARGIN + column as f32 * (NODE_WIDTH + COLUMN_GAP),
                    MARGIN + row as f32 * (NODE_HEIGHT + ROW_GAP),
                ));
            }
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
                to: ids[2].clone()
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
            })
            .collect();
        diagram.edges = edges
            .iter()
            .map(|(from, to)| Edge {
                from: from.to_string(),
                to: to.to_string(),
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
    fn an_empty_diagram_converts_and_lays_out_without_panicking() {
        let mut diagram = Diagram::new("Empty");
        assert!(diagram.to_workflow().is_err());
        diagram.auto_layout();
        assert!(diagram.nodes.is_empty());
    }
}
