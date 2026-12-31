//! A diagram is a workflow the user draws: boxes for tasks, arrows for "runs before". It keeps
//! where each box sits and how the canvas was scrolled, so it looks the same when reopened.
//! Nothing here touches the UI or the disk.

use crate::{TaskSettings, TaskSpec, Workflow};
use anyhow::{Context as _, Result};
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
    /// When the diagram was made, in seconds since the Unix epoch: its file's own times change
    /// with every save. A diagram saved before this was recorded has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created: Option<u64>,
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
    /// Which edge of the nodes the view's "Auto layout" lines up.
    pub layout_align: LayoutAlign,
    /// Whether the subagents the agents of a run start are drawn beside their nodes.
    pub show_subagents: bool,
}

impl Default for DiagramSettings {
    fn default() -> Self {
        Self {
            background: None,
            animation: true,
            node_color: None,
            node_background: None,
            layout_align: LayoutAlign::default(),
            show_subagents: true,
        }
    }
}

/// How the view's "Auto layout" lines nodes of different heights up: the nodes along a path,
/// and the groups of connected nodes placed side by side, share their top edge, their middle or
/// their bottom edge.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LayoutAlign {
    Top,
    #[default]
    Center,
    Bottom,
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
    /// How the task's chat runs on [`Self::agent`]: model, effort, permission, options.
    #[serde(default, skip_serializing_if = "TaskSettings::is_empty")]
    pub settings: TaskSettings,
    /// The task is the run's coordinator (see [`TaskSpec::coordinator`]). At most one per diagram.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub coordinator: bool,
    /// The task is the run's integrator (see [`TaskSpec::integrator`]): it waits for every other
    /// node. At most one per diagram.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub integrator: bool,
    /// When the task starts (see [`TaskSpec::start`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<crate::TaskStart>,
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
    /// When `to` may start; saved only when it is not the default.
    #[serde(default, skip_serializing_if = "EdgeKind::is_default")]
    pub kind: EdgeKind,
    /// Minutes to wait once `from` has ended before `to` starts. A loop has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_minutes: Option<u32>,
}

/// What an arrow asks of the task it leaves before the task it points to starts.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeKind {
    /// `from` must succeed: if it fails, `to` never starts.
    #[default]
    AfterSuccess,
    /// `from` must end, done or failed; `to` is told about a failure.
    AfterFinish,
    /// An arrow back: `to` already runs before `from`, and when `from` is done the tasks from
    /// `to` through `from` run again (see [`crate::Loop`]). Not something `to` waits for.
    Loop {
        #[serde(default = "crate::default_loop_rounds")]
        rounds: u32,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        stop_when: String,
    },
}

impl EdgeKind {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// A new loop: [`crate::DEFAULT_LOOP_ROUNDS`] rounds and no stop words.
    pub fn new_loop() -> Self {
        Self::Loop {
            rounds: crate::DEFAULT_LOOP_ROUNDS,
            stop_when: String::new(),
        }
    }

    pub fn is_loop(&self) -> bool {
        matches!(self, Self::Loop { .. })
    }
}

impl Edge {
    /// Whether this is the arrow from `from` to `to`. An arrow is known by its two ends alone:
    /// there is at most one between a pair, whatever its sides and kind.
    pub fn joins(&self, from: &str, to: &str) -> bool {
        self.from == from && self.to == to
    }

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

/// The part of an exported workflow file that is about the drawing. What runs a workflow file
/// ignores it.
#[derive(Serialize, Deserialize)]
struct LookFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    diagram: Option<Look>,
}

#[derive(Serialize, Deserialize)]
struct Look {
    #[serde(default, skip_serializing_if = "DiagramSettings::is_default")]
    settings: DiagramSettings,
    #[serde(rename = "node", default)]
    nodes: Vec<NodeLook>,
    #[serde(rename = "arrow", default, skip_serializing_if = "Vec::is_empty")]
    arrows: Vec<ArrowLook>,
}

/// What a [`Node`] has that its task does not.
#[derive(Serialize, Deserialize)]
struct NodeLook {
    id: String,
    title: Option<String>,
    x: Option<f32>,
    y: Option<f32>,
    color: Option<String>,
    background: Option<String>,
    icon: Option<String>,
    width: Option<f32>,
    height: Option<f32>,
}

/// An [`Edge`] that was drawn, and its sides.
#[derive(Serialize, Deserialize)]
struct ArrowLook {
    from: String,
    to: String,
    from_side: Option<Side>,
    to_side: Option<Side>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagramError {
    UnknownNode,
    SelfLoop,
    Cycle,
    Duplicate,
    /// A loop already goes back from that task.
    SecondLoop,
}

impl std::fmt::Display for DiagramError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::UnknownNode => "the task does not exist",
            Self::SelfLoop => "a task cannot wait for itself",
            Self::Cycle => "that arrow would make tasks wait for each other",
            Self::Duplicate => "those tasks are already connected",
            Self::SecondLoop => "a loop already goes back from that task",
        })
    }
}

impl std::error::Error for DiagramError {}

/// Eight hex characters from the clock mixed with a counter, so two calls in the same instant
/// still differ.
fn now_in_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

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
            created: Some(now_in_seconds()),
        }
    }

    /// A copy of this diagram under a new id and `title`, made now. Its runs stay with this one.
    pub fn duplicate(&self, title: &str) -> Diagram {
        Diagram {
            id: generate_id(),
            title: title.to_string(),
            created: Some(now_in_seconds()),
            ..self.clone()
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
            settings: TaskSettings::default(),
            coordinator: false,
            integrator: false,
            start: None,
        });
        id
    }

    pub fn remove_node(&mut self, id: &str) {
        self.nodes.retain(|node| node.id != id);
        self.edges.retain(|edge| edge.from != id && edge.to != id);
        self.drop_loops_going_nowhere();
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
            kind: EdgeKind::default(),
            wait_minutes: None,
        });
        Ok(())
    }

    /// What an arrow drawn from `from` to `to` would be: an ordinary one, or a loop when `from`
    /// already runs after `to` (an arrow back). Refused like [`Self::check_connection`], except
    /// for an arrow back, which is refused only when a loop already goes back from `from`.
    pub fn check_arrow(&self, from: &str, to: &str) -> Result<EdgeKind, DiagramError> {
        match self.check_connection(from, to) {
            Ok(()) => Ok(EdgeKind::default()),
            Err(DiagramError::Cycle) => {
                if self
                    .edges
                    .iter()
                    .any(|edge| edge.from == from && edge.kind.is_loop())
                {
                    Err(DiagramError::SecondLoop)
                } else {
                    Ok(EdgeKind::new_loop())
                }
            }
            Err(error) => Err(error),
        }
    }

    /// [`Self::connect_sided`] that makes an arrow back a loop (see [`Self::check_arrow`]).
    /// Returns the kind of the new arrow.
    pub fn draw_arrow(
        &mut self,
        from: &str,
        from_side: Option<Side>,
        to: &str,
        to_side: Option<Side>,
    ) -> Result<EdgeKind, DiagramError> {
        let kind = self.check_arrow(from, to)?;
        let mut from_side = from_side.filter(|side| *side != Side::Right);
        let mut to_side = to_side.filter(|side| *side != Side::Left);
        // From the usual handles a loop would run back through the cards: it goes under them.
        if kind.is_loop() && from_side.is_none() && to_side.is_none() {
            from_side = Some(Side::Bottom);
            to_side = Some(Side::Bottom);
        }
        self.edges.push(Edge {
            from: from.to_string(),
            to: to.to_string(),
            from_side,
            to_side,
            kind: kind.clone(),
            wait_minutes: None,
        });
        Ok(kind)
    }

    /// Sets when the arrow from `from` to `to` lets `to` start, or how its loop repeats. A loop
    /// stays a loop and an ordinary arrow stays ordinary. Returns whether the arrow took `kind`.
    pub fn set_edge_kind(&mut self, from: &str, to: &str, kind: EdgeKind) -> bool {
        match self.edges.iter_mut().find(|edge| edge.joins(from, to)) {
            Some(edge) if edge.kind.is_loop() == kind.is_loop() => {
                edge.kind = kind;
                true
            }
            _ => false,
        }
    }

    /// Sets how many minutes `to` waits once `from` has ended; `None` is not at all. Returns
    /// whether there is such an arrow, a loop aside.
    pub fn set_edge_wait(&mut self, from: &str, to: &str, minutes: Option<u32>) -> bool {
        match self.edges.iter_mut().find(|edge| edge.joins(from, to)) {
            Some(edge) if !edge.kind.is_loop() => {
                edge.wait_minutes = minutes;
                true
            }
            _ => false,
        }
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

    /// Removes the arrow from `from` to `to`, and the loops it leaves going nowhere (their last
    /// task no longer runs after their first).
    pub fn disconnect(&mut self, from: &str, to: &str) {
        self.edges
            .retain(|edge| !(edge.from == from && edge.to == to));
        self.drop_loops_going_nowhere();
    }

    fn drop_loops_going_nowhere(&mut self) {
        let nowhere: Vec<(String, String)> = self
            .edges
            .iter()
            .filter(|edge| edge.kind.is_loop() && !self.reaches(&edge.to, &edge.from))
            .map(|edge| (edge.from.clone(), edge.to.clone()))
            .collect();
        self.edges
            .retain(|edge| !nowhere.iter().any(|(from, to)| edge.joins(from, to)));
    }

    /// Whether following arrows from `start` leads to `target`. Loops are not followed: they do
    /// not make a task wait.
    fn reaches(&self, start: &str, target: &str) -> bool {
        let mut seen = vec![start];
        let mut index = 0;
        while let Some(&current) = seen.get(index) {
            index += 1;
            if current == target {
                return true;
            }
            for edge in self.forward_edges() {
                if edge.from == current && !seen.contains(&edge.to.as_str()) {
                    seen.push(&edge.to);
                }
            }
        }
        false
    }

    /// How many nodes start on a timer: their own, or that of an arrow into them.
    pub fn timed_nodes(&self) -> usize {
        self.nodes
            .iter()
            .filter(|node| {
                node.start.is_some()
                    || self
                        .forward_edges()
                        .any(|edge| edge.to == node.id && edge.wait_minutes.is_some())
            })
            .count()
    }

    /// The arrows that make a task wait: all but the loops.
    pub fn forward_edges(&self) -> impl Iterator<Item = &Edge> {
        self.edges.iter().filter(|edge| !edge.kind.is_loop())
    }

    /// Where the arrows of `kind` into `id` come from, in the order of the arrows.
    fn sources_of(&self, id: &str, kind: EdgeKind) -> Vec<String> {
        self.edges
            .iter()
            .filter(|edge| edge.to == id && edge.kind == kind)
            .map(|edge| edge.from.clone())
            .collect()
    }

    /// The workflow without checking it, which is enough to find the layers.
    fn unchecked_workflow(&self) -> Workflow {
        let mut tasks: Vec<TaskSpec> = self
            .nodes
            .iter()
            .map(|node| TaskSpec {
                id: node.id.clone(),
                agent: node.agent.clone(),
                prompt: node.prompt.clone(),
                depends_on: self.sources_of(&node.id, EdgeKind::AfterSuccess),
                after: self.sources_of(&node.id, EdgeKind::AfterFinish),
                retries: 0,
                coordinator: node.coordinator,
                integrator: node.integrator,
                settings: node.settings.clone(),
                start: node.start,
                waits: self
                    .forward_edges()
                    .filter(|edge| edge.to == node.id)
                    .filter_map(|edge| Some((edge.from.clone(), edge.wait_minutes?)))
                    .collect(),
            })
            .collect();
        let ids: Vec<String> = tasks.iter().map(|task| task.id.clone()).collect();
        for task in tasks.iter_mut().filter(|task| task.integrator) {
            let waited: Vec<String> = ids
                .iter()
                .filter(|id| **id != task.id && !task.waits_for().any(|waited| waited == *id))
                .cloned()
                .collect();
            task.after.extend(waited);
        }
        Workflow {
            name: self.title.clone(),
            tasks,
            loops: self
                .edges
                .iter()
                .filter_map(|edge| match &edge.kind {
                    EdgeKind::Loop { rounds, stop_when } => Some(crate::Loop {
                        from: edge.from.clone(),
                        to: edge.to.clone(),
                        rounds: *rounds,
                        stop_when: stop_when.clone(),
                    }),
                    _ => None,
                })
                .collect(),
        }
    }

    /// Every box has its own id, every arrow joins two existing boxes and no arrows other than
    /// [`EdgeKind::Loop`]s form a loop (Kahn's algorithm). Two boxes with one id, from a file edited by hand, would both count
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
                let count = self.forward_edges().filter(|edge| edge.to == node.id).count();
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
            for edge in self.forward_edges().filter(|edge| edge.from == id) {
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

    /// The diagram of a workflow: a box per task, titled by its id, an arrow from each task it
    /// waits for (`depends_on` after success, `after` after finish) and a loop arrow per loop.
    /// The boxes are all at the origin: the caller lays them out. Fails when the workflow does
    /// not [`Workflow::validate`].
    pub fn from_workflow(workflow: &Workflow) -> Result<Diagram> {
        workflow.validate()?;
        let mut diagram = Diagram::new(&workflow.name);
        for task in &workflow.tasks {
            diagram.nodes.push(Node {
                id: task.id.clone(),
                title: task.id.clone(),
                agent: task.agent.clone(),
                prompt: task.prompt.clone(),
                x: 0.,
                y: 0.,
                color: None,
                background: None,
                icon: None,
                width: None,
                height: None,
                settings: task.settings.clone(),
                coordinator: task.coordinator,
                integrator: task.integrator,
                start: task.start,
            });
        }
        let wait = |from: &String, to: &str| {
            let task = workflow.tasks.iter().find(|task| task.id == to)?;
            task.waits.get(from).copied()
        };
        let arrow = |diagram: &mut Diagram, from: &String, to: &str, kind: EdgeKind| {
            // There is at most one arrow between a pair: a task listed in both `depends_on` and
            // `after` keeps the stricter one, which comes first.
            if !diagram.edges.iter().any(|edge| edge.joins(from, to)) {
                diagram.edges.push(Edge {
                    from: from.clone(),
                    to: to.to_string(),
                    from_side: None,
                    to_side: None,
                    wait_minutes: wait(from, to).filter(|_| !kind.is_loop()),
                    kind,
                });
            }
        };
        for task in &workflow.tasks {
            for from in &task.depends_on {
                arrow(&mut diagram, from, &task.id, EdgeKind::AfterSuccess);
            }
            for from in &task.after {
                arrow(&mut diagram, from, &task.id, EdgeKind::AfterFinish);
            }
        }
        for repeat in &workflow.loops {
            arrow(
                &mut diagram,
                &repeat.from,
                &repeat.to,
                EdgeKind::Loop {
                    rounds: repeat.rounds(),
                    stop_when: repeat.stop_when.clone(),
                },
            );
        }
        Ok(diagram)
    }

    /// The diagram as a workflow file ([`Workflow::parse`] reads it) that also says how the
    /// diagram looks, for [`Self::from_toml`]. Fails when the diagram is not a runnable workflow
    /// (see [`Self::to_workflow`]).
    pub fn to_toml(&self) -> Result<String> {
        let workflow = toml::to_string_pretty(&self.to_workflow()?)?;
        let look = toml::to_string_pretty(&LookFile {
            diagram: Some(Look {
                settings: self.settings.clone(),
                nodes: self
                    .nodes
                    .iter()
                    .map(|node| NodeLook {
                        id: node.id.clone(),
                        title: Some(node.title.clone()),
                        x: Some(node.x),
                        y: Some(node.y),
                        color: node.color.clone(),
                        background: node.background.clone(),
                        icon: node.icon.clone(),
                        width: node.width,
                        height: node.height,
                    })
                    .collect(),
                arrows: self
                    .edges
                    .iter()
                    .map(|edge| ArrowLook {
                        from: edge.from.clone(),
                        to: edge.to.clone(),
                        from_side: edge.from_side,
                        to_side: edge.to_side,
                    })
                    .collect(),
            }),
        })?;
        Ok(format!("{workflow}\n{look}"))
    }

    /// The diagram of a workflow file, and whether the file says where every node sits: if not,
    /// the caller lays them out. Fails when the file is not a valid workflow.
    pub fn from_toml(source: &str) -> Result<(Diagram, bool)> {
        let mut diagram = Self::from_workflow(&Workflow::parse(source)?)?;
        let file: LookFile =
            toml::from_str(source).context("how the diagram looks is not valid")?;
        let Some(look) = file.diagram else {
            return Ok((diagram, false));
        };
        diagram.settings = look.settings;
        let mut all_placed = true;
        for node in &mut diagram.nodes {
            let Some(look) = look.nodes.iter().find(|look| look.id == node.id) else {
                all_placed = false;
                continue;
            };
            if let Some(title) = &look.title {
                node.title = title.clone();
            }
            match (look.x, look.y) {
                (Some(x), Some(y)) if x.is_finite() && y.is_finite() => {
                    node.x = x;
                    node.y = y;
                }
                _ => all_placed = false,
            }
            node.color = look.color.clone();
            node.background = look.background.clone();
            node.icon = look.icon.clone();
            node.width = look.width;
            node.height = look.height;
        }
        let integrator = diagram
            .nodes
            .iter()
            .find(|node| node.integrator)
            .map(|node| node.id.clone());
        diagram.edges.retain_mut(|edge| {
            if let Some(arrow) = look
                .arrows
                .iter()
                .find(|arrow| edge.joins(&arrow.from, &arrow.to))
            {
                edge.from_side = arrow.from_side;
                edge.to_side = arrow.to_side;
                return true;
            }
            // The integrator's task lists every other task, but only some of them were drawn as
            // arrows; `to_workflow` adds the others back.
            !(edge.kind == EdgeKind::AfterFinish
                && edge.wait_minutes.is_none()
                && integrator.as_ref() == Some(&edge.to))
        });
        diagram.sanitize();
        Ok((diagram, all_placed))
    }

    /// Draws a task the coordinator added while the run goes: a node one column right of the
    /// right-most box it waits for (of `coordinator` when it waits for none), below every box in
    /// that column, with an arrow from each box it waits for. A task that waits for nothing gets
    /// a light arrow from `coordinator` instead, which only shows where it came from.
    pub fn place_added(&mut self, task: &TaskSpec, title: &str, coordinator: &str) {
        if self.nodes.iter().any(|node| node.id == task.id) {
            return;
        }
        let anchors: Vec<&str> = if task.depends_on.is_empty() {
            vec![coordinator]
        } else {
            task.depends_on.iter().map(String::as_str).collect()
        };
        let anchors: Vec<&Node> = self
            .nodes
            .iter()
            .filter(|node| anchors.contains(&node.id.as_str()))
            .collect();
        let x = anchors
            .iter()
            .map(|node| node.x + node.size().0)
            .reduce(f32::max)
            .map_or(MARGIN, |right| right + COLUMN_GAP);
        let mut y = anchors
            .iter()
            .map(|node| node.y)
            .reduce(f32::min)
            .unwrap_or(MARGIN);
        let right = x + NODE_WIDTH;
        for node in &self.nodes {
            let (width, height) = node.size();
            if node.x < right && node.x + width > x {
                y = y.max(node.y + height + ROW_GAP);
            }
        }
        // Out of the bottom when the task is lower: the arrow turns back to the coordinator once
        // the task ends, and its head would sit on the arrows leaving the right side.
        let coordinator_side = anchors
            .iter()
            .all(|node| node.y + node.size().1 <= y)
            .then_some(Side::Bottom);
        self.nodes.push(Node {
            id: task.id.clone(),
            title: title.to_string(),
            agent: task.agent.clone(),
            prompt: task.prompt.clone(),
            x,
            y,
            color: None,
            background: None,
            icon: None,
            width: None,
            height: None,
            settings: task.settings.clone(),
            coordinator: false,
            integrator: false,
            start: task.start,
        });
        let edge = |from: &str, kind: EdgeKind| Edge {
            from: from.to_string(),
            to: task.id.clone(),
            from_side: None,
            to_side: None,
            kind,
            wait_minutes: task.waits.get(from).copied(),
        };
        if task.depends_on.is_empty() {
            self.edges.push(Edge {
                from_side: coordinator_side,
                ..edge(coordinator, EdgeKind::AfterFinish)
            });
        }
        for dependency in &task.depends_on {
            self.edges.push(edge(dependency, EdgeKind::AfterSuccess));
        }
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
    fn a_coordinator_node_becomes_a_coordinator_task() {
        let (mut diagram, ids) = diagram_with(&["lead", "work"]);
        for node in &mut diagram.nodes {
            node.prompt = "p".into();
        }
        diagram.nodes[0].coordinator = true;
        diagram.connect(&ids[0], &ids[1]).unwrap();
        let workflow = diagram.to_workflow().unwrap();
        assert!(workflow.tasks[0].coordinator);
        assert!(!workflow.tasks[1].coordinator);
        assert_eq!(workflow.coordinator(), Some("lead"));

        // Only a coordinator is saved, so old files stay as they were.
        assert!(serde_json::to_string(&diagram.nodes[0]).unwrap().contains("\"coordinator\":true"));
        assert!(!serde_json::to_string(&diagram.nodes[1]).unwrap().contains("coordinator"));
    }

    #[test]
    fn an_integrator_node_waits_for_every_other_node() {
        let (mut diagram, ids) = diagram_with(&["one", "two", "gather"]);
        for node in &mut diagram.nodes {
            node.prompt = "p".into();
        }
        diagram.nodes[2].integrator = true;
        diagram.connect(&ids[0], &ids[2]).unwrap();
        let workflow = diagram.to_workflow().unwrap();
        let gather = &workflow.tasks[2];
        assert!(gather.integrator);
        assert_eq!(gather.depends_on, [ids[0].clone()], "its own arrow stays as it is");
        assert_eq!(gather.after, [ids[1].clone()], "and it waits for the rest too");
        assert!(workflow.tasks[0].after.is_empty() && workflow.tasks[1].after.is_empty());
        assert!(
            !serde_json::to_string(&diagram.nodes[0]).unwrap().contains("integrator"),
            "only an integrator is saved, so old files stay as they were"
        );
    }

    #[test]
    fn an_integrator_that_cannot_run_last_is_refused() {
        let (mut diagram, ids) = diagram_with(&["a", "b"]);
        for node in &mut diagram.nodes {
            node.prompt = "p".into();
            node.integrator = true;
        }
        let error = diagram.to_workflow().unwrap_err().to_string();
        assert!(error.contains("only one task can integrate"), "{error}");

        diagram.nodes[1].integrator = false;
        diagram.nodes[0].coordinator = true;
        let error = diagram.to_workflow().unwrap_err().to_string();
        assert!(error.contains("the coordinator cannot be the integrator"), "{error}");

        diagram.nodes[0].coordinator = false;
        diagram.connect(&ids[0], &ids[1]).unwrap();
        let error = diagram.to_workflow().unwrap_err().to_string();
        assert!(error.contains("no task can wait for"), "{error}");
    }

    #[test]
    fn a_diagram_with_two_coordinators_is_refused() {
        let (mut diagram, _) = diagram_with(&["a", "b"]);
        for node in &mut diagram.nodes {
            node.prompt = "p".into();
            node.coordinator = true;
        }
        let error = diagram.to_workflow().unwrap_err().to_string();
        assert!(error.contains("only one task can coordinate"), "{error}");
    }

    #[test]
    fn a_coordinator_in_a_loop_is_refused() {
        let (mut diagram, ids) = diagram_with(&["a", "b"]);
        for node in &mut diagram.nodes {
            node.prompt = "p".into();
        }
        diagram.connect(&ids[0], &ids[1]).unwrap();
        diagram.draw_arrow(&ids[1], None, &ids[0], None).unwrap();
        assert!(diagram.to_workflow().is_ok());
        diagram.nodes[1].coordinator = true;
        let error = diagram.to_workflow().unwrap_err().to_string();
        assert!(error.contains("the coordinator cannot be inside a loop"), "{error}");
    }

    #[test]
    fn an_added_node_goes_right_of_what_it_waits_for_without_overlapping() {
        let mut diagram = Diagram::new("Test");
        let lead = diagram.add_node("lead", 0., 0.);
        let a = diagram.add_node("a", 0., 200.);
        let b = diagram.add_node("b", 400., 0.);
        let added = |id: &str, depends_on: &[&str]| TaskSpec {
            id: id.into(),
            agent: Some("claude".into()),
            prompt: "do it".into(),
            depends_on: depends_on.iter().map(|id| id.to_string()).collect(),
            after: Vec::new(),
            retries: 0,
            coordinator: false,
            integrator: false,
            settings: Default::default(),
            start: None,
            waits: Default::default(),
        };

        diagram.place_added(&added("one", &[&a, &b]), "One", &lead);
        diagram.place_added(&added("two", &[&a, &b]), "Two", &lead);
        diagram.place_added(&added("three", &[]), "Three", &lead);

        let node = |id: &str| diagram.nodes.iter().find(|node| node.id == id).unwrap();
        let one = node("one");
        assert!(one.x > 400. + NODE_WIDTH, "right of both: {}", one.x);
        assert_eq!((one.title.as_str(), one.agent.as_deref(), one.prompt.as_str()), ("One", Some("claude"), "do it"));
        assert!(node("two").y >= one.y + NODE_HEIGHT + ROW_GAP, "below the first");
        assert_eq!(node("two").x, one.x);
        assert!(node("three").x >= NODE_WIDTH, "right of the coordinator");
        assert!(!node("one").coordinator);

        for (index, first) in diagram.nodes.iter().enumerate() {
            for second in &diagram.nodes[index + 1..] {
                let apart = first.x + first.size().0 <= second.x
                    || second.x + second.size().0 <= first.x
                    || first.y + first.size().1 <= second.y
                    || second.y + second.size().1 <= first.y;
                assert!(apart, "{} overlaps {}", first.id, second.id);
            }
        }

        let kind_of = |from: &str, to: &str| {
            diagram
                .edges
                .iter()
                .find(|edge| edge.from == from && edge.to == to)
                .map(|edge| edge.kind.clone())
        };
        assert_eq!(kind_of(&a, "one"), Some(EdgeKind::AfterSuccess));
        assert_eq!(kind_of(&b, "one"), Some(EdgeKind::AfterSuccess));
        assert_eq!(kind_of(&lead, "one"), None);
        assert_eq!(kind_of(&lead, "three"), Some(EdgeKind::AfterFinish));
        let given = diagram.edges.iter().find(|edge| edge.to == "three").unwrap();
        assert_eq!(given.from_side, Some(Side::Bottom), "clear of the arrows on the right");
    }

    #[test]
    fn an_arrow_set_to_run_after_a_failure_too_becomes_an_after() {
        let (mut diagram, ids) = diagram_with(&["a", "b", "c"]);
        for (from, to) in [(0, 2), (1, 2)] {
            diagram.connect(&ids[from], &ids[to]).unwrap();
            diagram.nodes[from].prompt = "p".into();
        }
        diagram.nodes[2].prompt = "p".into();
        assert!(diagram.set_edge_kind(&ids[1], &ids[2], EdgeKind::AfterFinish));
        assert!(!diagram.set_edge_kind(&ids[2], &ids[0], EdgeKind::AfterFinish));

        let workflow = diagram.to_workflow().unwrap();
        let c = &workflow.tasks[2];
        assert_eq!(c.depends_on, [ids[0].clone()]);
        assert_eq!(c.after, [ids[1].clone()]);

        // Only a kind that is not the default is saved, so old files stay as they were.
        let text = serde_json::to_string(&diagram.edges).unwrap();
        assert_eq!(text.matches("\"kind\":\"after_finish\"").count(), 1, "{text}");
        assert_eq!(text.matches("kind").count(), 1, "{text}");
        let back: Vec<Edge> = serde_json::from_str(&text).unwrap();
        assert_eq!(back, diagram.edges);
    }

    #[test]
    fn an_arrow_drawn_back_becomes_a_loop() {
        let (mut diagram, ids) = diagram_with(&["a", "b", "c", "d"]);
        for node in &mut diagram.nodes {
            node.prompt = "p".into();
        }
        diagram.connect(&ids[0], &ids[1]).unwrap();
        diagram.connect(&ids[1], &ids[2]).unwrap();
        assert_eq!(diagram.check_arrow(&ids[0], &ids[3]), Ok(EdgeKind::default()));
        assert_eq!(
            diagram.draw_arrow(&ids[2], None, &ids[0], None),
            Ok(EdgeKind::new_loop())
        );
        assert_eq!(
            diagram.check_arrow(&ids[2], &ids[1]),
            Err(DiagramError::SecondLoop),
            "one loop back from a task"
        );
        assert_eq!(diagram.check_arrow(&ids[2], &ids[2]), Err(DiagramError::SelfLoop));
        // The loop makes no task wait: arrows forward still go on, layout still works.
        assert_eq!(diagram.check_arrow(&ids[2], &ids[3]), Ok(EdgeKind::default()));
        diagram.connect(&ids[2], &ids[3]).unwrap();
        diagram.auto_layout();
        assert!(diagram.nodes[0].x < diagram.nodes[1].x);
        assert!(diagram.nodes[2].x < diagram.nodes[3].x);

        // A loop stays a loop; its rounds and stop words are set through its kind.
        assert!(!diagram.set_edge_kind(&ids[2], &ids[0], EdgeKind::AfterSuccess));
        assert!(!diagram.set_edge_kind(&ids[0], &ids[1], EdgeKind::new_loop()));
        let settings = EdgeKind::Loop {
            rounds: 4,
            stop_when: "DONE".into(),
        };
        assert!(diagram.set_edge_kind(&ids[2], &ids[0], settings));

        let workflow = diagram.to_workflow().unwrap();
        assert_eq!(
            workflow.loops,
            [crate::Loop {
                from: ids[2].clone(),
                to: ids[0].clone(),
                rounds: 4,
                stop_when: "DONE".into(),
            }]
        );
        assert!(workflow.tasks[0].depends_on.is_empty(), "a loop is not waited for");
        let text = serde_json::to_string(&diagram.edges).unwrap();
        let back: Vec<Edge> = serde_json::from_str(&text).unwrap();
        assert_eq!(back, diagram.edges);
        assert_eq!(back[2].from_side, Some(Side::Bottom), "a loop goes under the cards");

        // Taking away the way forward takes the loop with it.
        diagram.disconnect(&ids[1], &ids[2]);
        assert!(diagram.edges.iter().all(|edge| !edge.kind.is_loop()));
        assert!(diagram.to_workflow().unwrap().loops.is_empty());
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
                kind: EdgeKind::AfterSuccess,
                wait_minutes: None,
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
    fn a_workflow_becomes_a_diagram_and_back() {
        let source = r#"
name = "Ship it"

[[task]]
id = "api"
agent = "codex"
prompt = "Write the endpoint"

[[task]]
id = "ui"
prompt = "Write the form"
depends_on = ["api"]

[[task]]
id = "review"
prompt = "Review"
depends_on = ["ui"]
after = ["api"]

[[loop]]
from = "review"
to = "ui"
rounds = 4
stop_when = "LGTM"
"#;
        let workflow = Workflow::parse(source).unwrap();
        let diagram = Diagram::from_workflow(&workflow).unwrap();
        assert_eq!(diagram.title, "Ship it");
        assert_eq!(diagram.nodes.len(), 3);
        assert_eq!(diagram.nodes[0].agent.as_deref(), Some("codex"));
        assert_eq!(diagram.nodes[1].prompt, "Write the form");
        assert!(diagram.edges.iter().any(|edge| edge.joins("api", "ui")));
        assert!(diagram.edges.iter().any(|edge| edge.joins("ui", "review")));
        assert!(diagram.edges.iter().any(|edge| edge.joins("api", "review")
            && edge.kind == EdgeKind::AfterFinish));
        assert!(diagram.edges.iter().any(|edge| edge.joins("review", "ui")
            && edge.kind
                == EdgeKind::Loop {
                    rounds: 4,
                    stop_when: "LGTM".into()
                }));
        assert_eq!(diagram.to_workflow().unwrap(), workflow);
    }

    #[test]
    fn an_exported_diagram_comes_back_as_it_was() {
        let (mut diagram, ids) = diagram_with(&["Plan", "Build", "Review", "Gather"]);
        let [plan, build, review, gather] = &ids[..] else {
            panic!("four nodes");
        };
        diagram.title = "Ship \"it\"".into();
        diagram.settings.animation = false;
        diagram.settings.background = Some("#101820".into());
        diagram.settings.layout_align = LayoutAlign::Top;
        for (index, node) in diagram.nodes.iter_mut().enumerate() {
            node.title = format!("Bước {index}: làm việc");
            node.prompt = "First line\n\n  - a \"quoted\" '''word''' and \"\"\"more\"\"\"\n\\n C:\\dir\ttab\r\nend\n".into();
            node.x = index as f32 * 300.3 - 50.;
            node.y = index as f32 * 40.7;
        }
        diagram.nodes[0].start = crate::TimeOfDay::parse("09:30").map(crate::TaskStart::At);
        diagram.nodes[0].coordinator = true;
        diagram.nodes[1].start = Some(crate::TaskStart::AfterMinutes(10));
        diagram.nodes[1].agent = Some("opencode".into());
        diagram.nodes[1].settings = TaskSettings {
            model: Some("gpt".into()),
            effort: Some("high".into()),
            permission: Some("full_access".into()),
            options: [("agent".to_string(), "build".to_string())].into(),
        };
        diagram.nodes[2].color = Some("#ff0072".into());
        diagram.nodes[2].background = Some("#ff007280".into());
        diagram.nodes[2].icon = Some("chat".into());
        diagram.nodes[2].width = Some(320.5);
        diagram.nodes[2].height = Some(100.);
        diagram.nodes[3].integrator = true;
        diagram
            .connect_sided(plan, Some(Side::Bottom), build, Some(Side::Top))
            .unwrap();
        diagram.set_edge_wait(plan, build, Some(60));
        diagram.connect(build, review).unwrap();
        diagram.connect(review, gather).unwrap();
        diagram.connect(build, gather).unwrap();
        diagram.set_edge_kind(build, gather, EdgeKind::AfterFinish);
        diagram
            .draw_arrow(review, Some(Side::Bottom), build, Some(Side::Bottom))
            .unwrap();
        diagram.set_edge_kind(
            review,
            build,
            EdgeKind::Loop {
                rounds: 4,
                stop_when: "LGTM".into(),
            },
        );

        let exported = diagram.to_toml().unwrap();
        assert_eq!(
            Workflow::parse(&exported).unwrap(),
            diagram.to_workflow().unwrap(),
            "it runs as a workflow file"
        );
        let (back, all_placed) = Diagram::from_toml(&exported).unwrap();
        assert!(all_placed);
        assert_ne!(back.id, diagram.id);
        assert_eq!(back.title, diagram.title);
        assert_eq!(back.settings, diagram.settings);
        assert_eq!(back.nodes, diagram.nodes);
        let sorted = |diagram: &Diagram| {
            let mut edges = diagram.edges.clone();
            edges.sort_by(|a, b| (&a.from, &a.to).cmp(&(&b.from, &b.to)));
            edges
        };
        assert_eq!(
            sorted(&back),
            sorted(&diagram),
            "no arrow from the plan to the integrator, which was not drawn"
        );
        assert_eq!(back.to_workflow().unwrap(), Workflow::parse(&exported).unwrap());
    }

    #[test]
    fn a_task_added_to_an_exported_file_leaves_the_layout_to_the_caller() {
        let (mut diagram, _) = diagram_with(&["Plan"]);
        diagram.nodes[0].prompt = "plan it".into();
        let exported = diagram.to_toml().unwrap();
        let longer = format!("{exported}\n[[task]]\nid = \"more\"\nprompt = \"p\"\n");
        let (longer, all_placed) = Diagram::from_toml(&longer).unwrap();
        assert!(!all_placed);
        assert_eq!(longer.nodes[0].title, "Plan");
        assert_eq!(longer.nodes[1].title, "more");
    }

    #[test]
    fn a_diagram_that_cannot_run_is_not_exported() {
        let (diagram, _) = diagram_with(&["Plan"]);
        assert!(diagram.to_toml().is_err(), "it has no prompt");
        assert!(Diagram::new("Empty").to_toml().is_err());
    }

    #[test]
    fn a_workflow_that_is_not_valid_does_not_become_a_diagram() {
        let workflow = Workflow {
            name: "Empty".into(),
            tasks: Vec::new(),
            loops: Vec::new(),
        };
        assert!(Diagram::from_workflow(&workflow).is_err());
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
            kind: EdgeKind::AfterSuccess,
            wait_minutes: None,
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
                settings: TaskSettings::default(),
                coordinator: false,
                integrator: false,
                start: None,
            })
            .collect();
        diagram.edges = edges
            .iter()
            .map(|(from, to)| Edge {
                from: from.to_string(),
                to: to.to_string(),
                from_side: None,
                to_side: None,
                kind: EdgeKind::AfterSuccess,
                wait_minutes: None,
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
    fn when_a_node_starts_goes_to_its_task_and_back() {
        let (mut diagram, _) = diagram_with(&["Plan"]);
        diagram.nodes[0].prompt = "plan it".into();
        assert!(!serde_json::to_string(&diagram.nodes[0]).unwrap().contains("start"));
        let start = crate::TimeOfDay::parse("09:30").map(crate::TaskStart::At);
        diagram.nodes[0].start = start;
        let back: Diagram =
            serde_json::from_str(&serde_json::to_string(&diagram).unwrap()).unwrap();
        assert_eq!(back, diagram);
        let workflow = diagram.to_workflow().unwrap();
        assert_eq!(workflow.tasks[0].start, start);
        assert_eq!(Diagram::from_workflow(&workflow).unwrap().nodes[0].start, start);
    }

    #[test]
    fn the_wait_of_an_arrow_goes_to_the_task_it_points_to_and_back() {
        let (mut diagram, ids) = diagram_with(&["Plan", "Build"]);
        for node in &mut diagram.nodes {
            node.prompt = "do it".into();
        }
        let (plan, build) = (ids[0].as_str(), ids[1].as_str());
        diagram.connect(plan, build).unwrap();
        assert!(!serde_json::to_string(&diagram).unwrap().contains("wait"));
        assert!(diagram.set_edge_wait(plan, build, Some(60)));
        assert!(!diagram.set_edge_wait(build, plan, Some(60)), "no such arrow");
        // It stays when the arrow is given another kind.
        assert!(diagram.set_edge_kind(plan, build, EdgeKind::AfterFinish));
        let saved: Diagram =
            serde_json::from_str(&serde_json::to_string(&diagram).unwrap()).unwrap();
        assert_eq!(saved, diagram);
        let workflow = diagram.to_workflow().unwrap();
        assert_eq!(workflow.tasks[1].waits, [(plan.to_string(), 60)].into());
        let back = Diagram::from_workflow(&workflow).unwrap();
        assert_eq!(back.edges[0].wait_minutes, Some(60));

        diagram.draw_arrow(build, None, plan, None).unwrap();
        assert!(!diagram.set_edge_wait(build, plan, Some(60)), "a loop has no wait");
    }

    #[test]
    fn how_a_node_runs_is_saved_and_handed_to_its_task() {
        let (mut diagram, ids) = diagram_with(&["Plan"]);
        diagram.nodes[0].prompt = "plan it".into();
        diagram.nodes[0].agent = Some("opencode".into());
        diagram.nodes[0].settings = TaskSettings {
            model: Some("gpt".into()),
            effort: Some("high".into()),
            permission: Some("full_access".into()),
            options: [("agent".to_string(), "build".to_string())].into(),
        };
        let back: Diagram =
            serde_json::from_str(&serde_json::to_string(&diagram).unwrap()).unwrap();
        assert_eq!(back, diagram);
        let task = &diagram.to_workflow().unwrap().tasks[0];
        assert_eq!(task.id, ids[0]);
        assert_eq!(task.settings, diagram.nodes[0].settings);
        // A run saved before tasks had settings still loads.
        let old: TaskSpec = serde_json::from_str(r#"{"id":"a","prompt":"p"}"#).unwrap();
        assert!(old.settings.is_empty());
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

    #[test]
    fn layout_alignment_is_saved_by_name_and_is_center_in_older_files() {
        let older: DiagramSettings = serde_json::from_str(r#"{"animation":false}"#).unwrap();
        assert_eq!(older.layout_align, LayoutAlign::Center);
        let settings = DiagramSettings {
            layout_align: LayoutAlign::Bottom,
            ..DiagramSettings::default()
        };
        let json = serde_json::to_value(&settings).unwrap();
        assert_eq!(json["layout_align"], "bottom");
    }
}
