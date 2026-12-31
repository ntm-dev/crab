//! The tasks a run's coordinator added while it went: the run draws each as a node of its own
//! diagram (see [`orchestrator::Diagram::place_added`]). The canvas shows them beside the diagram
//! being edited, read only, and "Keep in workflow" copies them into it.

use crate::{
    edit::Selection,
    geometry::{Point, node_rect, to_world},
    view::DiagramView,
};
use collections::{HashMap, HashSet};
use gpui::{App, Context};
use orchestrator::{Diagram, Edge, EdgeKind, Node, Run};
use std::{collections::BTreeMap, path::PathBuf};

/// The nodes the coordinator of the run shown added, with the arrows into them, as that run drew
/// them. Only those the diagram has no node for: one kept already has its own card, and two cards
/// with one id could not be told apart.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct AddedNodes {
    pub(crate) nodes: Vec<Node>,
    pub(crate) edges: Vec<Edge>,
}

impl AddedNodes {
    /// Every node `run`'s coordinator added, from the run's own diagram, with the arrows into
    /// them. None for a run that drew no diagram.
    fn of(run: &Run) -> Self {
        let Some(drawn) = &run.diagram else {
            return Self::default();
        };
        let nodes: Vec<Node> = drawn
            .nodes
            .iter()
            .filter(|node| run.added_by.contains_key(&node.id))
            .cloned()
            .collect();
        Self::with_edges(nodes, drawn)
    }

    /// `nodes` and the arrows of `drawn` into them.
    fn with_edges(nodes: Vec<Node>, drawn: &Diagram) -> Self {
        let edges = drawn
            .edges
            .iter()
            .filter(|edge| nodes.iter().any(|node| node.id == edge.to))
            .cloned()
            .collect();
        Self { nodes, edges }
    }

    /// The ones `diagram` has no node for.
    fn missing_from(self, diagram: &Diagram) -> Self {
        let nodes: Vec<Node> = self
            .nodes
            .into_iter()
            .filter(|node| !diagram.nodes.iter().any(|other| other.id == node.id))
            .collect();
        let edges = self
            .edges
            .into_iter()
            .filter(|edge| nodes.iter().any(|node| node.id == edge.to))
            .collect();
        Self { nodes, edges }
    }
}

/// `id`, or when `taken` holds it, `id` with the first number from 2 that makes it free.
fn free_id(id: &str, taken: &HashSet<String>) -> String {
    if !taken.contains(id) {
        return id.to_string();
    }
    (2..)
        .map(|suffix| format!("{id}-{suffix}"))
        .find(|candidate| !taken.contains(candidate))
        .unwrap_or_else(|| id.to_string())
}

/// The added tasks of each run kept in the diagram in this session, by the run's file: the id
/// each copy got. An arrow from an added task that is not kept along follows only its own copy,
/// never a node of the diagram that happens to have its id.
pub(crate) type KeptIds = HashMap<Option<PathBuf>, HashMap<String, String>>;

/// Copies `kept` into `diagram` as ordinary nodes (never coordinators). A node whose id the
/// diagram uses gets a new one, and its arrows follow it.
///
/// `arrows` are the run's arrows into the tasks its coordinator added (`added_by`, task to
/// coordinator). One is copied when it waits for a success or an end, does not leave a
/// coordinator (it would make the task wait for the coordinator to end, the opposite of the
/// run), touches a node kept now, and each of its ends is in the diagram: a node kept now, the
/// copy of an added task kept earlier (`earlier`), or a node of the diagram the run ran.
/// Returns each kept task with the id its copy has in the diagram.
fn keep_into(
    diagram: &mut Diagram,
    kept: &[Node],
    arrows: &[Edge],
    added_by: &BTreeMap<String, String>,
    earlier: &HashMap<String, String>,
) -> Vec<(String, String)> {
    let mut taken: HashSet<String> = diagram.nodes.iter().map(|node| node.id.clone()).collect();
    let had = taken.clone();
    // A kept node whose id is free keeps it, before any other is renamed onto it.
    taken.extend(kept.iter().map(|node| node.id.clone()));
    let mut ids: HashMap<String, String> = HashMap::default();
    for node in kept {
        let id = if had.contains(&node.id) {
            let id = free_id(&node.id, &taken);
            taken.insert(id.clone());
            id
        } else {
            node.id.clone()
        };
        ids.insert(node.id.clone(), id);
    }
    let is_coordinator = |id: &str| {
        added_by.values().any(|coordinator| coordinator == id)
            || diagram
                .nodes
                .iter()
                .any(|node| node.id == id && node.coordinator)
    };
    // Where an end of an arrow of the run is in the diagram, if it is.
    let in_diagram = |id: &String| -> Option<String> {
        if let Some(kept) = ids.get(id) {
            Some(kept.clone())
        } else if added_by.contains_key(id) {
            earlier.get(id).filter(|copy| had.contains(*copy)).cloned()
        } else {
            had.contains(id).then(|| id.clone())
        }
    };
    let mut edges = Vec::new();
    for edge in arrows {
        if !matches!(edge.kind, EdgeKind::AfterSuccess | EdgeKind::AfterFinish)
            || is_coordinator(&edge.from)
            || !(ids.contains_key(&edge.from) || ids.contains_key(&edge.to))
        {
            continue;
        }
        let (Some(from), Some(to)) = (in_diagram(&edge.from), in_diagram(&edge.to)) else {
            continue;
        };
        let joined = |other: &Edge| other.from == from && other.to == to;
        if diagram.edges.iter().any(joined) || edges.iter().any(joined) {
            continue;
        }
        edges.push(Edge {
            from,
            to,
            ..edge.clone()
        });
    }
    let mut given = Vec::new();
    for node in kept {
        let id = ids[&node.id].clone();
        diagram.nodes.push(Node {
            id: id.clone(),
            coordinator: false,
            integrator: false,
            ..node.clone()
        });
        given.push((node.id.clone(), id));
    }
    diagram.edges.extend(edges);
    given
}

impl DiagramView {
    /// Reads again which nodes the run shown added. Empty while a past run is looked at: the
    /// diagram drawn then is that run's, which holds them already.
    pub(crate) fn sync_added_nodes(&mut self, cx: &App) {
        let added = match self.run_handle() {
            Some(handle) if !self.viewing() => {
                AddedNodes::of(handle.run(cx)).missing_from(&self.diagram)
            }
            _ => AddedNodes::default(),
        };
        if self.running.added != added {
            self.running.added = added;
        }
    }

    /// Whether node `id` is one the coordinator of the run shown added, so it can only be looked
    /// at. One kept in the diagram since is the diagram's own.
    pub(crate) fn is_added(&self, id: &str, cx: &App) -> bool {
        if self.viewing() {
            self.run_handle()
                .is_some_and(|handle| handle.run(cx).added_by.contains_key(id))
        } else {
            self.running.added.nodes.iter().any(|node| node.id == id)
        }
    }

    /// The topmost node the run shown added whose card is under `position` (view coordinates),
    /// edge to edge. It is drawn beneath the diagram's own nodes, so callers look for those
    /// first: where one is over it, that one is pressed, hovered, connected or opened. None
    /// while a past run is looked at.
    pub(crate) fn added_at(&self, position: Point) -> Option<String> {
        let world = to_world(&self.diagram.viewport, position);
        self.running
            .added
            .nodes
            .iter()
            .rev()
            .find(|node| {
                let rect = node_rect(node);
                world.x >= rect.origin.x
                    && world.x <= rect.origin.x + rect.size.width
                    && world.y >= rect.origin.y
                    && world.y <= rect.origin.y + rect.size.height
            })
            .map(|node| node.id.clone())
    }

    /// The nodes drawn on the canvas: the diagram drawn, then the ones the run shown added (drawn
    /// beneath it, see [`DiagramView::shown_diagram`]).
    pub(crate) fn canvas_nodes(&self) -> impl Iterator<Item = &Node> {
        self.drawn().nodes.iter().chain(&self.running.added.nodes)
    }

    /// The nodes "Keep in workflow" copies: those the coordinator of the run shown added. On the
    /// diagram being edited only those it has no node for, so a second press copies nothing
    /// again; from a past run looked at all of them, an id the diagram uses getting a new one.
    fn keepable(&self, cx: &App) -> AddedNodes {
        let Some(handle) = self.run_handle() else {
            return AddedNodes::default();
        };
        let added = AddedNodes::of(handle.run(cx));
        if self.viewing() {
            added
        } else {
            added.missing_from(&self.diagram)
        }
    }

    /// How many nodes "Keep in workflow" would copy.
    pub(crate) fn added_count(&self, cx: &App) -> usize {
        self.keepable(cx).nodes.len()
    }

    /// "Keep in workflow": copies the nodes `ids` (all of them with `None`) the coordinator of
    /// the run shown added into the diagram, as one undoable edit (see [`keep_into`]). From a
    /// past run looked at, editing comes back first. Kept alone, a node is selected.
    pub(crate) fn keep_added(&mut self, ids: Option<Vec<String>>, cx: &mut Context<Self>) {
        let Some(handle) = self.run_handle() else {
            return;
        };
        let key = handle.path().map(ToOwned::to_owned);
        let run = handle.run(cx);
        let mut kept = self.keepable(cx).nodes;
        if let Some(ids) = &ids {
            kept.retain(|node| ids.contains(&node.id));
        }
        if kept.is_empty() {
            return;
        }
        let arrows = AddedNodes::of(run).edges;
        let added_by = run.added_by.clone();
        let earlier = self.running.kept.get(&key).cloned().unwrap_or_default();
        // Read before: back to editing, the run shown is the one shown before.
        self.stop_viewing(cx);
        let given = self.edit(
            |diagram| keep_into(diagram, &kept, &arrows, &added_by, &earlier),
            cx,
        );
        self.running
            .kept
            .entry(key)
            .or_default()
            .extend(given.iter().cloned());
        self.sync_added_nodes(cx);
        if let [(_, id)] = given.as_slice() {
            self.select(Some(Selection::Node(id.clone())), cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        edit::Selection,
        results::DrawerTab,
        run::tests::FakeStarter,
        view::tests::{at, init, saved},
    };
    use agent_chat::RunHandle;
    use gpui::{Entity, Modifiers, MouseButton, TestAppContext, VisualTestContext};
    use orchestrator::{Diagram, EdgeKind, Run, TaskSpec};
    use std::rc::Rc;

    /// "plan" coordinates; "build" waits for it, "lint" for nothing.
    fn coordinated() -> Diagram {
        let mut diagram = Diagram::new("Release");
        let plan = diagram.add_node("Plan", 0., 0.);
        let lint = diagram.add_node("Lint", 0., 200.);
        let build = diagram.add_node("Build", 400., 200.);
        diagram.connect(&plan, &build).unwrap();
        for node in &mut diagram.nodes {
            node.prompt = format!("do {}", node.id);
            node.coordinator = node.id == plan;
        }
        assert_eq!((plan.as_str(), lint.as_str()), ("plan", "lint"));
        diagram
    }

    fn task(id: &str, depends_on: &[&str]) -> TaskSpec {
        TaskSpec {
            id: id.to_string(),
            agent: None,
            prompt: format!("do {id}"),
            depends_on: depends_on.iter().map(|id| id.to_string()).collect(),
            after: Vec::new(),
            retries: 0,
            coordinator: false,
            integrator: false,
            settings: Default::default(),
            start: None,
            waits: Default::default(),
        }
    }

    /// A run of `diagram` where "plan" runs and has added "x" ("Write tests", waiting for
    /// nothing) and "y" ("Check", waiting for "x" and "lint"), drawn on the run's own diagram.
    fn run_with_added(diagram: &Diagram) -> Run {
        let mut run = Run::new(diagram.to_workflow().unwrap()).unwrap();
        run.start("plan").unwrap();
        let mut drawn = diagram.clone();
        for (added, title) in [(task("x", &[]), "Write tests"), (task("y", &["x", "lint"]), "Check")] {
            run.add_task_by("plan", added.clone()).unwrap();
            drawn.place_added(&added, title, "plan");
        }
        run.diagram = Some(drawn);
        run
    }

    fn open(
        diagram: Diagram,
        run: Run,
        cx: &mut TestAppContext,
    ) -> (Entity<DiagramView>, tempfile::TempDir, &mut VisualTestContext) {
        init(cx);
        let (directory, store) = saved(&diagram);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        view.update(cx, |view, cx| {
            view.set_run_starter(Rc::new(FakeStarter::default()), cx);
            view.show_run(RunHandle::from_saved(run), cx);
        });
        cx.run_until_parked();
        (view, directory, cx)
    }

    /// The run of [`run_with_added`] looked at from the history, on a diagram that has gained a
    /// node "x" of its own since, whose id clashes with the run's "x".
    fn open_past_with_own_x(
        cx: &mut TestAppContext,
    ) -> (Entity<DiagramView>, tempfile::TempDir, &mut VisualTestContext) {
        let ran = coordinated();
        let run = run_with_added(&ran);
        let mut diagram = ran;
        assert_eq!(diagram.add_node("X", 0., 400.), "x");
        init(cx);
        let (directory, store) = saved(&diagram);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        view.update(cx, |view, cx| {
            view.set_run_starter(Rc::new(FakeStarter::default()), cx);
            let past = agent_chat::PastRun {
                handle: RunHandle::from_saved(run),
                started: std::time::SystemTime::now(),
            };
            view.show_past(past, cx);
        });
        cx.run_until_parked();
        assert!(view.read_with(cx, |view, _| view.viewing()));
        (view, directory, cx)
    }

    fn ids(view: &Entity<DiagramView>, cx: &mut VisualTestContext) -> Vec<String> {
        view.read_with(cx, |view, _| {
            view.diagram.nodes.iter().map(|node| node.id.clone()).collect()
        })
    }

    fn edges(view: &Entity<DiagramView>, cx: &mut VisualTestContext) -> Vec<(String, String, EdgeKind)> {
        view.read_with(cx, |view, _| {
            view.diagram
                .edges
                .iter()
                .map(|edge| (edge.from.clone(), edge.to.clone(), edge.kind.clone()))
                .collect()
        })
    }

    fn pair(from: &str, to: &str) -> (String, String, EdgeKind) {
        (from.to_string(), to.to_string(), EdgeKind::AfterSuccess)
    }

    #[gpui::test]
    async fn added_nodes_show_beside_the_diagram_while_it_runs(cx: &mut TestAppContext) {
        let diagram = coordinated();
        let (view, _directory, cx) = open(diagram.clone(), run_with_added(&diagram), cx);
        assert!(cx.debug_bounds("diagram-node-x").is_some());
        assert!(cx.debug_bounds("diagram-added-badge-x").is_some());
        assert!(cx.debug_bounds("diagram-added-badge-y").is_some());
        assert!(cx.debug_bounds("diagram-added-badge-plan").is_none());
        assert_eq!(ids(&view, cx), ["plan", "lint", "build"], "the diagram itself is unchanged");
        assert!(view.read_with(cx, |view, cx| view.is_added("x", cx) && !view.is_added("plan", cx)));
    }

    #[gpui::test]
    async fn an_added_node_can_be_selected_but_not_moved(cx: &mut TestAppContext) {
        let diagram = coordinated();
        let (view, _directory, cx) = open(diagram.clone(), run_with_added(&diagram), cx);
        let before = cx.debug_bounds("diagram-node-x").expect("drawn");
        let from = before.center();
        let none = Modifiers::none();
        cx.simulate_mouse_down(from, MouseButton::Left, none);
        cx.simulate_mouse_move(at(f32::from(from.x) + 120., f32::from(from.y) + 90.), MouseButton::Left, none);
        cx.simulate_mouse_up(at(f32::from(from.x) + 120., f32::from(from.y) + 90.), MouseButton::Left, none);
        cx.run_until_parked();

        assert_eq!(view.read_with(cx, |view, _| view.selected().map(str::to_string)), Some("x".into()));
        assert_eq!(cx.debug_bounds("diagram-node-x"), Some(before), "it stays where the run put it");
        assert_eq!(ids(&view, cx), ["plan", "lint", "build"]);
        let placed = view.read_with(cx, |view, cx| {
            let run = view.run_handle().unwrap().run(cx);
            let node = run.diagram.as_ref().unwrap().nodes.iter().find(|node| node.id == "x").unwrap();
            (node.x, node.y)
        });
        assert_eq!(placed, (320., 312.));
        // Nor can it be deleted.
        view.update(cx, |view, cx| view.delete_selection(cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("diagram-node-x").is_some());
    }

    #[gpui::test]
    async fn the_overview_offers_to_keep_the_added_tasks(cx: &mut TestAppContext) {
        let diagram = coordinated();
        let (view, _directory, cx) = open(diagram.clone(), run_with_added(&diagram), cx);
        view.update(cx, |view, cx| {
            view.toggle_drawer(cx);
            view.show_drawer_tab(DrawerTab::Overview, cx);
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("diagram-overview-added").is_some());
        let keep = cx.debug_bounds("diagram-keep-added").expect("the button");
        cx.simulate_click(keep.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(ids(&view, cx), ["plan", "lint", "build", "x", "y"]);
        // Kept, they are the diagram's own: no badge, and nothing is left to keep.
        assert!(cx.debug_bounds("diagram-added-badge-x").is_none());
        assert!(!view.read_with(cx, |view, cx| view.is_added("x", cx)));
        assert!(cx.debug_bounds("diagram-overview-added").is_none());
        view.update(cx, |view, cx| view.keep_added(None, cx));
        cx.run_until_parked();
        assert_eq!(ids(&view, cx), ["plan", "lint", "build", "x", "y"], "not kept twice");
    }

    #[gpui::test]
    async fn keeping_copies_the_nodes_and_their_arrows_but_not_the_coordinator_link(
        cx: &mut TestAppContext,
    ) {
        let diagram = coordinated();
        let (view, _directory, cx) = open(diagram.clone(), run_with_added(&diagram), cx);
        view.update(cx, |view, cx| view.keep_added(None, cx));
        cx.run_until_parked();

        assert_eq!(ids(&view, cx), ["plan", "lint", "build", "x", "y"]);
        let kept = view.read_with(cx, |view, _| {
            view.diagram
                .nodes
                .iter()
                .filter(|node| node.id == "x" || node.id == "y")
                .map(|node| (node.title.clone(), node.coordinator, node.x, node.y))
                .collect::<Vec<_>>()
        });
        assert_eq!(
            kept,
            [("Write tests".to_string(), false, 320., 312.), ("Check".to_string(), false, 640., 200.)]
        );
        assert_eq!(edges(&view, cx), [pair("plan", "build"), pair("x", "y"), pair("lint", "y")]);

        // One step back takes them all away again, and they show as the run's once more.
        view.update(cx, |view, cx| view.undo(cx));
        cx.run_until_parked();
        assert_eq!(ids(&view, cx), ["plan", "lint", "build"]);
        assert!(cx.debug_bounds("diagram-added-badge-y").is_some());

        // The inspector keeps one node only.
        view.update(cx, |view, cx| view.select(Some(Selection::Node("y".into())), cx));
        cx.run_until_parked();
        let keep = cx.debug_bounds("diagram-keep-node").expect("the inspector's button");
        cx.simulate_click(keep.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(ids(&view, cx), ["plan", "lint", "build", "y"]);
        assert_eq!(edges(&view, cx), [pair("plan", "build"), pair("lint", "y")], "x is not kept");

        // Kept afterwards, x is joined to the copy of y kept before.
        view.update(cx, |view, cx| view.keep_added(Some(vec!["x".into()]), cx));
        cx.run_until_parked();
        assert_eq!(
            edges(&view, cx),
            [pair("plan", "build"), pair("lint", "y"), pair("x", "y")]
        );
    }

    #[gpui::test]
    async fn a_diagram_node_over_an_added_card_wins_the_press(cx: &mut TestAppContext) {
        let ran = coordinated();
        let run = run_with_added(&ran);
        // A node of the diagram over part of the run's "x" (at 320, 312).
        let mut diagram = ran;
        assert_eq!(diagram.add_node("Over", 420., 342.), "over");
        let (view, _directory, cx) = open(diagram, run, cx);
        let over = |view: &Entity<DiagramView>, cx: &mut VisualTestContext| {
            view.read_with(cx, |view, _| {
                let node = view.diagram.nodes.iter().find(|node| node.id == "over").unwrap();
                (node.x, node.y)
            })
        };
        let selected = |view: &Entity<DiagramView>, cx: &mut VisualTestContext| {
            view.read_with(cx, |view, _| view.selected().map(str::to_string))
        };
        // The middle of where the two cards overlap, clear of the handles and the grip of "over".
        let overlap = |cx: &mut VisualTestContext| {
            let card = cx.debug_bounds("diagram-node-x").expect("drawn");
            let node = cx.debug_bounds("diagram-node-over").expect("drawn");
            at(
                (f32::from(node.left()) + f32::from(card.right())) / 2.,
                (f32::from(node.top()) + f32::from(card.bottom())) / 2.,
            )
        };
        let card = cx.debug_bounds("diagram-node-x").expect("drawn");
        let node = cx.debug_bounds("diagram-node-over").expect("drawn");
        // Part of "x" no node of the diagram is over.
        let free = at(
            (f32::from(card.left()) + f32::from(node.left())) / 2.,
            (f32::from(card.top()) + f32::from(node.top())) / 2.,
        );
        let none = Modifiers::none();
        let drag = |from: gpui::Point<gpui::Pixels>, cx: &mut VisualTestContext| {
            let to = at(f32::from(from.x) + 20., f32::from(from.y) + 10.);
            cx.simulate_mouse_down(from, MouseButton::Left, none);
            cx.simulate_mouse_move(to, MouseButton::Left, none);
            cx.simulate_mouse_up(to, MouseButton::Left, none);
            cx.run_until_parked();
        };

        // On its free part the added card is only selected: nothing moves or connects.
        drag(free, cx);
        assert_eq!(selected(&view, cx), Some("x".into()));
        assert_eq!(cx.debug_bounds("diagram-node-x"), Some(card), "it stays where the run put it");
        assert_eq!(over(&view, cx), (420., 342.));
        assert_eq!(edges(&view, cx), [pair("plan", "build")], "nor is anything connected");
        // A right click there opens no menu.
        cx.simulate_mouse_down(free, MouseButton::Right, none);
        cx.simulate_mouse_up(free, MouseButton::Right, none);
        cx.run_until_parked();
        assert!(view.read_with(cx, |view, _| view.editing.context_menu.is_none()));

        // Where they overlap, the node of the diagram, drawn on top, is moved or selected.
        view.update(cx, |view, cx| view.select(None, cx));
        drag(overlap(cx), cx);
        assert_eq!(selected(&view, cx), None);
        let clicked = overlap(cx);
        cx.simulate_click(clicked, none);
        cx.run_until_parked();
        assert_eq!(selected(&view, cx), Some("over".into()));
        assert_ne!(over(&view, cx), (420., 342.), "it was dragged");
        assert_eq!(cx.debug_bounds("diagram-node-x"), Some(card));
        // A right click there opens its menu.
        let at_overlap = overlap(cx);
        cx.simulate_mouse_down(at_overlap, MouseButton::Right, none);
        cx.simulate_mouse_up(at_overlap, MouseButton::Right, none);
        cx.run_until_parked();
        let target = view.read_with(cx, |view, _| {
            view.editing.context_menu.as_ref().map(|open| open.target.clone())
        });
        assert_eq!(target, Some(crate::context_menu::MenuTarget::Node("over".into())));
    }

    #[gpui::test]
    async fn keeping_one_task_alone_does_not_link_it_to_an_unrelated_node_with_the_same_id(
        cx: &mut TestAppContext,
    ) {
        let (view, _directory, cx) = open_past_with_own_x(cx);
        view.update(cx, |view, cx| view.keep_added(Some(vec!["y".into()]), cx));
        cx.run_until_parked();
        assert_eq!(ids(&view, cx), ["plan", "lint", "build", "x", "y"]);
        assert_eq!(
            edges(&view, cx),
            [pair("plan", "build"), pair("lint", "y")],
            "the diagram's own x is not the run's"
        );
    }

    #[gpui::test]
    async fn kept_nodes_get_new_ids_when_the_diagram_uses_theirs(cx: &mut TestAppContext) {
        let (view, _directory, cx) = open_past_with_own_x(cx);
        assert!(cx.debug_bounds("diagram-added-badge-x").is_some());

        view.update(cx, |view, cx| view.keep_added(Some(vec!["x".into(), "y".into()]), cx));
        cx.run_until_parked();
        assert!(!view.read_with(cx, |view, _| view.viewing()), "back to editing");
        assert_eq!(ids(&view, cx), ["plan", "lint", "build", "x", "x-2", "y"]);
        let titles = view.read_with(cx, |view, _| {
            view.diagram.nodes.iter().map(|node| node.title.clone()).collect::<Vec<_>>()
        });
        assert_eq!(titles[3..], ["X", "Write tests", "Check"]);
        assert_eq!(edges(&view, cx), [pair("plan", "build"), pair("x-2", "y"), pair("lint", "y")]);
    }

    #[gpui::test]
    async fn the_gantt_names_an_added_task_by_its_title(cx: &mut TestAppContext) {
        let diagram = coordinated();
        let (view, _directory, cx) = open(diagram.clone(), run_with_added(&diagram), cx);
        let titles = view.read_with(cx, |view, cx| {
            (view.task_title("x", cx), view.task_title("plan", cx), view.task_title("gone", cx))
        });
        assert_eq!(titles, ("Write tests".into(), "Plan".into(), "gone".into()));
    }
}
