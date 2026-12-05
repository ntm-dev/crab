//! Changing a diagram from its view: adding a node at the middle of the view, dragging a node,
//! resizing it by the grip in its bottom right corner (drawn live, written once on release),
//! dragging from a handle on any side of a node to a handle (or the body) of another to connect
//! them, the sides being kept in the edge, selecting a node or
//! an edge, deleting the selection with `Delete` or `Backspace`, and undoing the last deleted
//! node with `Cmd-Z` (`Ctrl-Z` off macOS). Every change to the diagram goes through
//! [`DiagramView::edit`], the one place that redraws and saves it.

use crate::{
    appearance::OpenPicker,
    edge_paths::edge_at,
    geometry::{
        NODE_SIZE, Point, Position, Size, clamp_node_size, drop_target_at, handle_at,
        handle_zone_at, node_at, node_rect, node_size, resize_grip_at, sided_connection_curve,
        to_screen, to_world,
    },
    inspector::Inspector,
    interaction::CLICK_SLOP,
    view::DiagramView,
};
use gpui::{Bounds, Context, KeyDownEvent, Pixels, SharedString, Task, Window};
use i18n::t;
use orchestrator::{Diagram, DiagramError, Edge, Node, Viewport};
use std::{borrow::Cow, cell::Cell, rc::Rc, time::Duration};

/// How long a refused connection's message stays under the toolbar, unless the next press
/// clears it sooner.
pub(crate) const MESSAGE_TIMEOUT: Duration = Duration::from_secs(4);
/// The id a new node starts from; [`Diagram::add_node`] adds a number when it is taken.
const NEW_NODE_ID: &str = "task";

/// What is selected in a diagram: a node or an edge.
#[derive(Clone, Debug, PartialEq)]
pub enum Selection {
    Node(String),
    Edge(Edge),
}

/// A press of the left button that changes the diagram as the pointer moves.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Gesture {
    /// A press on a node's body: the node follows the pointer.
    MoveNode(NodeMove),
    /// A press on a handle, on side `side` of node `from`: a line follows the pointer
    /// (`cursor`, in view coordinates) until it is dropped on a handle or on a node.
    Connect {
        from: String,
        side: Position,
        cursor: Point,
    },
    /// A press on a node's resize grip: the node's size follows the pointer.
    ResizeNode(NodeResize),
}

/// A node being resized by its bottom right corner.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct NodeResize {
    pub(crate) id: String,
    pressed_at: Point,
    /// The node's size when the press began, in world units.
    start: Size,
    zoom: f32,
    /// Where the node's size is drawn while it is dragged, in world units. The diagram keeps the
    /// old size until the release, so a save made in between writes that one.
    live: Option<Size>,
}

impl NodeResize {
    /// The size with the pointer at `position`: the distance on screen divided by the zoom,
    /// kept within the resize limits.
    fn resized_to(&self, position: Point) -> Size {
        clamp_node_size(Size {
            width: self.start.width + (position.x - self.pressed_at.x) / self.zoom,
            height: self.start.height + (position.y - self.pressed_at.y) / self.zoom,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct NodeMove {
    id: String,
    pressed_at: Point,
    /// The node's position when the press began, in world units.
    start: Point,
    zoom: f32,
    moved: bool,
    /// Where the node is drawn while it is dragged, in world units. The diagram keeps the
    /// node's old position until the drop, so a save made in between writes that one.
    live: Option<Point>,
}

impl NodeMove {
    /// The node's position with the pointer at `position`. Until the pointer has moved past
    /// [`CLICK_SLOP`] the press is still a click and the node stays.
    fn moved_to(&mut self, position: Point) -> Option<Point> {
        let (dx, dy) = (
            position.x - self.pressed_at.x,
            position.y - self.pressed_at.y,
        );
        if !self.moved && dx.abs() + dy.abs() < CLICK_SLOP {
            return None;
        }
        self.moved = true;
        Some(dragged_position(
            self.start,
            self.pressed_at,
            position,
            self.zoom,
        ))
    }
}

/// Where a node that started at `start` (world units) ends up when the pointer moves from
/// `pressed_at` to `now` (screen pixels): the distance on screen divided by the zoom.
pub(crate) fn dragged_position(start: Point, pressed_at: Point, now: Point, zoom: f32) -> Point {
    Point {
        x: start.x + (now.x - pressed_at.x) / zoom,
        y: start.y + (now.y - pressed_at.y) / zoom,
    }
}

/// A node deleted from the diagram, with where it stood in the list and its edges, so it can
/// come back.
#[derive(Clone, Debug)]
struct Removed {
    index: usize,
    node: Node,
    edges: Vec<Edge>,
}

/// The editing state of a [`DiagramView`].
#[derive(Default)]
pub(crate) struct Editing {
    pub(crate) selection: Option<Selection>,
    pub(crate) gesture: Option<Gesture>,
    /// The node and side whose edge the pointer is at: only that edge shows its connection
    /// handle.
    pub(crate) hover: Option<(String, Position)>,
    /// The node whose resize grip the pointer is on.
    pub(crate) grip_hover: Option<String>,
    /// Whether the settings popover under the toolbar is open.
    pub(crate) settings_open: bool,
    /// The color picker that is open under a swatch of the settings or the inspector.
    pub(crate) picker: Option<OpenPicker>,
    /// The icon grid under the inspector's icon button, while it is open: where its button is,
    /// as last drawn (a press on it is not "outside" the grid). Never open with a color picker.
    pub(crate) icon_grid: Option<Rc<Cell<Bounds<Pixels>>>>,
    /// Why the last connection was refused, shown under the toolbar.
    message: Option<SharedString>,
    message_timeout: Option<Task<()>>,
    /// The last deleted node, for one level of undo.
    removed: Option<Removed>,
    /// The agents a node can be given, besides the default (none).
    pub(crate) agents: Vec<SharedString>,
    pub(crate) inspector: Option<Inspector>,
    /// The node the view still has to scroll clear of the inspector, once the panel has been
    /// laid out (see [`DiagramView::reveal_beside_inspector`]). Set when the selection changes,
    /// dropped by a drag.
    pub(crate) reveal: Option<String>,
}

/// Why [`Diagram::connect`] refused an edge, in words for the user.
pub(crate) fn connect_error_message(error: DiagramError) -> SharedString {
    match error {
        DiagramError::UnknownNode => t!("That task no longer exists."),
        DiagramError::SelfLoop => t!("A task cannot wait for itself."),
        DiagramError::Cycle => t!("That arrow would make tasks wait for each other."),
        DiagramError::Duplicate => t!("Those tasks are already connected."),
    }
}

/// "Task 1", "Task 2", …: the first number no node has as its title.
pub(crate) fn new_node_title(diagram: &Diagram) -> String {
    let title = |number: usize| t!("Task {number}", number = number).to_string();
    (1..)
        .map(title)
        .find(|candidate| diagram.nodes.iter().all(|node| node.title != *candidate))
        .unwrap_or_default()
}

/// Where a new node goes, in world units, so that its middle is the middle of a view of
/// `area` screen pixels.
pub(crate) fn new_node_origin(view: &Viewport, area: Size) -> Point {
    let middle = to_world(
        view,
        Point {
            x: area.width / 2.,
            y: area.height / 2.,
        },
    );
    Point {
        x: middle.x - NODE_SIZE.width / 2.,
        y: middle.y - NODE_SIZE.height / 2.,
    }
}

impl DiagramView {
    /// Every change to the diagram goes through here: it applies `change`, redraws, and saves
    /// once nothing has changed for a moment.
    pub(crate) fn edit<R>(
        &mut self,
        change: impl FnOnce(&mut Diagram) -> R,
        cx: &mut Context<Self>,
    ) -> R {
        let result = change(&mut self.diagram);
        self.schedule_save(cx);
        cx.notify();
        result
    }

    pub fn selection(&self) -> Option<&Selection> {
        self.editing.selection.as_ref()
    }

    /// The id of the selected node, if a node is selected.
    pub fn selected(&self) -> Option<&str> {
        match &self.editing.selection {
            Some(Selection::Node(id)) => Some(id),
            _ => None,
        }
    }

    pub(crate) fn select(&mut self, selection: Option<Selection>, cx: &mut Context<Self>) {
        if self.editing.selection != selection {
            self.editing.selection = selection;
            cx.notify();
        }
    }

    /// The agents the inspector offers, besides the default. Empty until the app passes in the
    /// enabled ones.
    pub fn set_agents(&mut self, agents: Vec<SharedString>, cx: &mut Context<Self>) {
        self.editing.agents = agents;
        cx.notify();
    }

    pub(crate) fn message(&self) -> Option<&SharedString> {
        self.editing.message.as_ref()
    }

    pub(crate) fn show_message(&mut self, message: SharedString, cx: &mut Context<Self>) {
        self.editing.message = Some(message);
        self.editing.message_timeout = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(MESSAGE_TIMEOUT).await;
            this.update(cx, |this, cx| this.clear_message(cx)).ok();
        }));
        cx.notify();
    }

    pub(crate) fn clear_message(&mut self, cx: &mut Context<Self>) {
        self.editing.message_timeout = None;
        if self.editing.message.take().is_some() {
            cx.notify();
        }
    }

    /// Adds a node in the middle of the view and selects it.
    pub(crate) fn add_node(&mut self, cx: &mut Context<Self>) {
        let area = self.bounds.get().size;
        let origin = new_node_origin(
            &self.diagram.viewport,
            Size {
                width: f32::from(area.width),
                height: f32::from(area.height),
            },
        );
        let title = new_node_title(&self.diagram);
        // The id comes from a fixed ASCII base; the title is the user's language.
        let id = self.edit(
            |diagram| {
                let id = diagram.add_node(NEW_NODE_ID, origin.x, origin.y);
                if let Some(node) = diagram.nodes.iter_mut().find(|node| node.id == id) {
                    node.title = title;
                }
                id
            },
            cx,
        );
        self.select(Some(Selection::Node(id)), cx);
    }

    /// Deletes a node and its edges. It can be brought back with [`Self::undo`].
    pub(crate) fn delete_node(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(index) = self.diagram.nodes.iter().position(|node| node.id == id) else {
            return;
        };
        let removed = self.edit(
            |diagram| {
                let node = diagram.nodes[index].clone();
                let edges = diagram
                    .edges
                    .iter()
                    .filter(|edge| edge.from == id || edge.to == id)
                    .cloned()
                    .collect();
                diagram.remove_node(id);
                Removed { index, node, edges }
            },
            cx,
        );
        self.editing.removed = Some(removed);
        if self.selected() == Some(id) {
            self.select(None, cx);
        }
    }

    /// Deletes the selected node (with its edges) or the selected edge.
    pub(crate) fn delete_selection(&mut self, cx: &mut Context<Self>) {
        match self.editing.selection.clone() {
            None => {}
            Some(Selection::Node(id)) => self.delete_node(&id, cx),
            Some(Selection::Edge(edge)) => {
                self.edit(|diagram| diagram.disconnect(&edge.from, &edge.to), cx);
                self.select(None, cx);
            }
        }
    }

    /// Brings back the last deleted node with the edges it had, as far as they still fit: an
    /// edge to a node deleted since, or one that would now close a loop, stays out. Nothing
    /// happens if a node added since took its id.
    pub(crate) fn undo(&mut self, cx: &mut Context<Self>) {
        let Some(Removed { index, node, edges }) = self.editing.removed.take() else {
            return;
        };
        if self.diagram.nodes.iter().any(|other| other.id == node.id) {
            return;
        }
        let id = node.id.clone();
        self.edit(
            |diagram| {
                let index = index.min(diagram.nodes.len());
                diagram.nodes.insert(index, node);
                for edge in edges {
                    // Refused edges stay out; see above.
                    diagram
                        .connect_sided(&edge.from, edge.from_side, &edge.to, edge.to_side)
                        .ok();
                }
            },
            cx,
        );
        self.select(Some(Selection::Node(id)), cx);
    }

    fn change_node(
        &mut self,
        id: &str,
        unchanged: impl Fn(&Node) -> bool,
        change: impl FnOnce(&mut Node),
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.diagram.nodes.iter().position(|node| node.id == id) else {
            return;
        };
        if unchanged(&self.diagram.nodes[index]) {
            return;
        }
        self.edit(
            |diagram| {
                if let Some(node) = diagram.nodes.get_mut(index) {
                    change(node);
                }
            },
            cx,
        );
    }

    pub(crate) fn set_node_title(&mut self, id: &str, title: String, cx: &mut Context<Self>) {
        self.change_node(
            id,
            |node| node.title == title,
            |node| node.title = title.clone(),
            cx,
        );
    }

    pub(crate) fn set_node_prompt(&mut self, id: &str, prompt: String, cx: &mut Context<Self>) {
        self.change_node(
            id,
            |node| node.prompt == prompt,
            |node| node.prompt = prompt.clone(),
            cx,
        );
    }

    pub(crate) fn set_node_agent(
        &mut self,
        id: &str,
        agent: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.change_node(
            id,
            |node| node.agent == agent,
            |node| node.agent = agent.clone(),
            cx,
        );
    }

    /// Gives a node its own color (`#rrggbb`), or back the diagram's default with `None`.
    pub(crate) fn set_node_color(
        &mut self,
        id: &str,
        color: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.change_node(
            id,
            |node| node.color == color,
            |node| node.color = color.clone(),
            cx,
        );
    }

    /// Gives a node its own background (`#rrggbb`), or back the diagram's default with `None`.
    pub(crate) fn set_node_background(
        &mut self,
        id: &str,
        background: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.change_node(
            id,
            |node| node.background == background,
            |node| node.background = background.clone(),
            cx,
        );
    }

    /// Gives a node an icon by its key (see [`crate::appearance::NODE_ICONS`]), or none.
    pub(crate) fn set_node_icon(&mut self, id: &str, icon: Option<String>, cx: &mut Context<Self>) {
        self.change_node(
            id,
            |node| node.icon == icon,
            |node| node.icon = icon.clone(),
            cx,
        );
    }

    /// A press of the left button at `position` (view coordinates). On an output handle it
    /// starts a connection, on a node's body it selects the node and starts moving it, and on
    /// an edge it selects the edge. Returns false for a press on the background.
    pub(crate) fn press_on_diagram(&mut self, position: Point, cx: &mut Context<Self>) -> bool {
        let view = self.diagram.viewport;
        if let Some((from, side)) = handle_at(&self.diagram, &view, position) {
            self.editing.gesture = Some(Gesture::Connect {
                from,
                side,
                cursor: position,
            });
            cx.notify();
            return true;
        }
        if let Some(id) = resize_grip_at(&self.diagram, &view, position)
            && let Some(node) = self.diagram.nodes.iter().find(|node| node.id == id)
        {
            self.editing.gesture = Some(Gesture::ResizeNode(NodeResize {
                id: id.clone(),
                pressed_at: position,
                start: node_size(node),
                zoom: view.zoom,
                live: None,
            }));
            self.select(Some(Selection::Node(id)), cx);
            return true;
        }
        if let Some(id) = node_at(&self.diagram, &view, position)
            && let Some(node) = self.diagram.nodes.iter().find(|node| node.id == id)
        {
            self.editing.gesture = Some(Gesture::MoveNode(NodeMove {
                id: id.clone(),
                pressed_at: position,
                start: Point {
                    x: node.x,
                    y: node.y,
                },
                zoom: view.zoom,
                moved: false,
                live: None,
            }));
            self.select(Some(Selection::Node(id)), cx);
            return true;
        }
        // The paths as last drawn: routing them again on every press would search the grid.
        let paths = self.edge_paths.paths(&self.diagram);
        if let Some(edge) = edge_at(&paths, &view, position) {
            self.editing.gesture = None;
            self.select(Some(Selection::Edge(edge)), cx);
            return true;
        }
        self.editing.gesture = None;
        false
    }

    /// Remembers which edge the pointer is at (`position` in view coordinates), redrawing only
    /// when it changed.
    pub(crate) fn hover_at(&mut self, position: Point, cx: &mut Context<Self>) {
        let hover = handle_zone_at(&self.diagram, &self.diagram.viewport, position);
        let grip = resize_grip_at(&self.diagram, &self.diagram.viewport, position);
        if hover != self.editing.hover || grip != self.editing.grip_hover {
            self.editing.hover = hover;
            self.editing.grip_hover = grip;
            cx.notify();
        }
    }

    /// Follows the pointer during a gesture. Returns false when there is none.
    pub(crate) fn drag_gesture(&mut self, position: Point, cx: &mut Context<Self>) -> bool {
        match &mut self.editing.gesture {
            None => false,
            Some(Gesture::Connect { cursor, .. }) => {
                *cursor = position;
                cx.notify();
                true
            }
            Some(Gesture::MoveNode(drag)) => {
                // Only drawn while dragging; written once, on release, by `end_gesture`.
                if let Some(moved) = drag.moved_to(position) {
                    drag.live = Some(moved);
                    self.editing.reveal = None;
                    cx.notify();
                }
                true
            }
            Some(Gesture::ResizeNode(resize)) => {
                // Only drawn while dragging; written once, on release, by `end_gesture`.
                resize.live = Some(resize.resized_to(position));
                self.editing.reveal = None;
                cx.notify();
                true
            }
        }
    }

    /// Ends a gesture where the pointer was released (`None` when the release was not seen).
    /// A moved node is saved where it was dropped. A connection dropped on an input handle is
    /// added, or refused with a message; dropped anywhere else it is cancelled.
    pub(crate) fn end_gesture(&mut self, position: Option<Point>, cx: &mut Context<Self>) {
        if self.editing.gesture.is_some() && self.editing.reveal.is_some() {
            // A press that only selected a node: the panel may now be scrolled clear of it.
            cx.notify();
        }
        match self.editing.gesture.take() {
            None => {}
            Some(Gesture::MoveNode(drag)) => {
                // A press that never moved only selected the node.
                let Some(dropped) = drag.live else {
                    return;
                };
                self.edit(
                    |diagram| {
                        if let Some(node) = diagram.nodes.iter_mut().find(|n| n.id == drag.id) {
                            node.x = dropped.x;
                            node.y = dropped.y;
                        }
                    },
                    cx,
                );
            }
            Some(Gesture::ResizeNode(resize)) => {
                // A press that never moved only selected the node.
                let Some(size) = resize.live else {
                    return;
                };
                self.edit(
                    |diagram| {
                        if let Some(node) = diagram.nodes.iter_mut().find(|n| n.id == resize.id) {
                            node.width = Some(size.width);
                            node.height = Some(size.height);
                        }
                    },
                    cx,
                );
            }
            Some(Gesture::Connect { from, side, .. }) => {
                let target = position.and_then(|position| {
                    drop_target_at(&self.diagram, &self.diagram.viewport, position)
                });
                match target {
                    // Refused: nothing changed, so nothing is drawn again or saved.
                    Some((to, to_side)) => match self.diagram.check_connection(&from, &to) {
                        Ok(()) => {
                            self.edit(
                                |diagram| {
                                    diagram.connect_sided(
                                        &from,
                                        Some(side.into()),
                                        &to,
                                        Some(to_side.into()),
                                    )
                                },
                                cx,
                            )
                            .ok();
                        }
                        Err(error) => self.show_message(connect_error_message(error), cx),
                    },
                    None => cx.notify(),
                }
            }
        }
    }

    /// The diagram as it is drawn: during a node drag the dragged node stands where the pointer
    /// put it, during a resize it has the size the pointer gave it, everywhere else this is the
    /// diagram itself.
    pub(crate) fn shown_diagram(&self) -> Cow<'_, Diagram> {
        match &self.editing.gesture {
            Some(Gesture::MoveNode(NodeMove {
                id,
                live: Some(live),
                ..
            })) => {
                let mut shown = self.diagram.clone();
                if let Some(node) = shown.nodes.iter_mut().find(|node| &node.id == id) {
                    node.x = live.x;
                    node.y = live.y;
                }
                Cow::Owned(shown)
            }
            Some(Gesture::ResizeNode(NodeResize {
                id,
                live: Some(live),
                ..
            })) => {
                let mut shown = self.diagram.clone();
                if let Some(node) = shown.nodes.iter_mut().find(|node| &node.id == id) {
                    node.width = Some(live.width);
                    node.height = Some(live.height);
                }
                Cow::Owned(shown)
            }
            _ => Cow::Borrowed(&self.diagram),
        }
    }

    /// The line from the handle a connection is dragged from to the pointer, in view
    /// coordinates. It arrives at the side the drop would land on, else across from where it
    /// left.
    pub(crate) fn connection_preview(&self) -> Option<[Point; 4]> {
        let Some(Gesture::Connect { from, side, cursor }) = &self.editing.gesture else {
            return None;
        };
        let view = self.diagram.viewport;
        let node = self.diagram.nodes.iter().find(|node| &node.id == from)?;
        let end_side = drop_target_at(&self.diagram, &view, *cursor)
            .map_or(side.opposite(), |(_, side)| side);
        let curve = sided_connection_curve(
            &node_rect(node),
            *side,
            to_world(&view, *cursor),
            end_side,
        );
        Some(curve.map(|world| to_screen(&view, world)))
    }

    /// `Delete` or `Backspace` deletes the selection, `Cmd-Z` (`Ctrl-Z` off macOS) undoes the
    /// last deletion. Only while the diagram itself has focus, so typing in the inspector is
    /// left alone.
    pub(crate) fn key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.focus_handle.is_focused(window) {
            return;
        }
        let keystroke = &event.keystroke;
        let modifiers = keystroke.modifiers;
        match keystroke.key.as_str() {
            // The picker closes first; the settings it was opened from stay until the next one.
            "escape" if !modifiers.modified() && self.editing.icon_grid.is_some() => {
                self.close_icon_grid(cx)
            }
            "escape" if !modifiers.modified() && self.editing.picker.is_some() => {
                self.close_picker(cx)
            }
            "escape" if !modifiers.modified() && self.editing.settings_open => {
                self.close_settings(cx)
            }
            "backspace" | "delete" if !modifiers.modified() => self.delete_selection(cx),
            "z" if modifiers.secondary() && !modifiers.shift && !modifiers.alt => self.undo(cx),
            _ => return,
        }
        cx.stop_propagation();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        geometry::to_world,
        interaction::SAVE_DELAY,
        view::tests::{BACKGROUND, at, init, saved, two_nodes},
    };
    use gpui::{
        AppContext as _, Entity, Modifiers, MouseButton, TestAppContext, VisualTestContext, px,
    };
    use orchestrator::{
        DiagramStore, MAX_NODE_HEIGHT, MAX_NODE_WIDTH, MIN_NODE_HEIGHT, MIN_NODE_WIDTH, Side,
    };

    fn pt(x: f32, y: f32) -> Point {
        Point { x, y }
    }

    /// Opens `diagram`, saved in a fresh directory, in a window. Returns the view, the window
    /// and a store on the same directory to read the disk with.
    fn open(
        diagram: Diagram,
        cx: &mut TestAppContext,
    ) -> (
        Entity<DiagramView>,
        &mut VisualTestContext,
        DiagramStore,
        tempfile::TempDir,
    ) {
        let (directory, store) = saved(&diagram);
        let disk = DiagramStore::new(directory.path().to_path_buf());
        init(cx);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        cx.run_until_parked();
        (view, cx, disk, directory)
    }

    fn diagram_of(view: &Entity<DiagramView>, cx: &mut VisualTestContext) -> Diagram {
        view.read_with(cx, |view, _| view.diagram.clone())
    }

    fn wait_for_save(cx: &mut VisualTestContext) {
        cx.executor().advance_clock(SAVE_DELAY);
        cx.run_until_parked();
    }

    /// Presses at `from`, moves to each of `through` with the button held, and releases at the
    /// last point.
    fn drag(from: (f32, f32), through: &[(f32, f32)], cx: &mut VisualTestContext) {
        let none = Modifiers::none();
        cx.simulate_mouse_down(at(from.0, from.1), MouseButton::Left, none);
        let mut last = from;
        for &point in through {
            cx.simulate_mouse_move(at(point.0, point.1), MouseButton::Left, none);
            last = point;
        }
        cx.simulate_mouse_up(at(last.0, last.1), MouseButton::Left, none);
        cx.run_until_parked();
    }

    /// The undo shortcut of the platform the tests run on.
    fn undo_keystroke() -> &'static str {
        if cfg!(target_os = "macos") {
            "cmd-z"
        } else {
            "ctrl-z"
        }
    }

    /// "plan" at the origin and "build" to its lower right, not connected, drawn at zoom 1
    /// shifted by (50, 50) so no handle sits on the window's edge.
    fn unconnected() -> Diagram {
        let mut diagram = Diagram::new("Connect");
        diagram.add_node("Plan", 0., 0.);
        diagram.add_node("Build", 400., 200.);
        diagram.viewport = Viewport {
            x: 50.,
            y: 50.,
            zoom: 1.,
        };
        diagram
    }

    /// The screen point of a node's output (right) or input (left) handle at zoom 1, for a
    /// diagram shifted by (50, 50).
    fn handle(diagram: &Diagram, id: &str, output: bool) -> (f32, f32) {
        let node = diagram.nodes.iter().find(|node| node.id == id).unwrap();
        let x = if output {
            node.x + NODE_SIZE.width
        } else {
            node.x
        };
        (x + 50., node.y + NODE_SIZE.height / 2. + 50.)
    }

    #[gpui::test]
    async fn adding_a_node_places_it_at_the_center_of_the_view_and_saves(cx: &mut TestAppContext) {
        let diagram = Diagram::new("Empty");
        let id = diagram.id.clone();
        let (view, cx, disk, _directory) = open(diagram, cx);
        let shifted = Viewport {
            x: 120.,
            y: -40.,
            zoom: 2.,
        };
        view.update(cx, |view, cx| view.set_viewport(shifted, cx));
        cx.run_until_parked();

        // The toolbar is there even before the diagram has a node.
        let button = cx.debug_bounds("diagram-add-node").expect("the add button");
        cx.simulate_click(button.center(), Modifiers::none());
        cx.run_until_parked();

        let shown = diagram_of(&view, cx);
        assert_eq!(shown.nodes.len(), 1);
        let node = &shown.nodes[0];
        let area = view.read_with(cx, |view, _| view.bounds.get().size);
        assert!(area.width > px(0.), "the view was drawn");
        let middle = to_world(
            &shifted,
            pt(f32::from(area.width) / 2., f32::from(area.height) / 2.),
        );
        assert!(
            (node.x + NODE_SIZE.width / 2. - middle.x).abs() < 1e-3,
            "{node:?} around {middle:?}"
        );
        assert!(
            (node.y + NODE_SIZE.height / 2. - middle.y).abs() < 1e-3,
            "{node:?} around {middle:?}"
        );
        assert_eq!(node.title, "Task 1");
        assert_eq!(
            view.read_with(cx, |view, _| view.selected().map(str::to_string)),
            Some(node.id.clone())
        );

        wait_for_save(cx);
        assert_eq!(disk.load(&id).unwrap().nodes, shown.nodes);
    }

    #[gpui::test]
    async fn a_node_being_dragged_is_drawn_moved_but_saved_where_it_was_until_dropped(
        cx: &mut TestAppContext,
    ) {
        let mut diagram = two_nodes();
        diagram.viewport = Viewport {
            x: 0.,
            y: 0.,
            zoom: 2.,
        };
        let id = diagram.id.clone();
        let (view, cx, disk, _directory) = open(diagram, cx);
        let none = Modifiers::none();
        let plan = |diagram: &Diagram| (diagram.nodes[0].x, diagram.nodes[0].y);

        // A scroll just before the drag leaves a save pending; it fires while "plan" is held.
        let (x, y) = BACKGROUND;
        cx.simulate_event(crate::view::tests::scroll(at(x, y), 10., 0., none));
        cx.executor().advance_clock(SAVE_DELAY / 5);
        // "plan" now covers (10, 0) to (490, 176) on screen.
        cx.simulate_mouse_down(at(110., 40.), MouseButton::Left, none);
        cx.simulate_mouse_move(at(140., 60.), MouseButton::Left, none);
        cx.simulate_mouse_move(at(170., 80.), MouseButton::Left, none);
        cx.run_until_parked();

        assert_eq!(plan(&diagram_of(&view, cx)), (0., 0.), "not written yet");
        let card = cx.debug_bounds("diagram-node-plan").expect("plan is drawn");
        // Moved by (60, 40) / 2 = (30, 20) world units, drawn at zoom 2 from x = 10.
        assert_eq!((card.origin.x, card.origin.y), (px(70.), px(40.)));

        cx.executor().advance_clock(SAVE_DELAY);
        cx.run_until_parked();
        assert_eq!(view.read_with(cx, |view, _| view.saves()), 1);
        let on_disk = disk.load(&id).unwrap();
        assert_eq!(on_disk.viewport.x, 10., "the pending save ran mid-drag");
        assert_eq!(
            plan(&on_disk),
            (0., 0.),
            "it wrote where plan was before the drag"
        );

        cx.simulate_mouse_up(at(170., 80.), MouseButton::Left, none);
        cx.run_until_parked();
        assert_eq!(plan(&diagram_of(&view, cx)), (30., 20.));
        wait_for_save(cx);
        assert_eq!(plan(&disk.load(&id).unwrap()), (30., 20.));
    }

    #[gpui::test]
    fn closing_the_view_mid_drag_writes_the_node_where_it_was(cx: &mut TestAppContext) {
        init(cx);
        let diagram = two_nodes();
        let id = diagram.id.clone();
        let (directory, store) = saved(&diagram);
        let view = cx.new(|cx| DiagramView::new(diagram, store, cx));
        view.update(cx, |view, cx| {
            // A pan leaves a save pending, then "plan" is pressed and dragged.
            view.set_viewport(
                Viewport {
                    x: 5.,
                    y: 0.,
                    zoom: 1.,
                },
                cx,
            );
            assert!(view.press_on_diagram(pt(100., 40.), cx));
            assert!(view.drag_gesture(pt(160., 90.), cx));
        });
        drop(view);
        cx.update(|_| {});
        cx.run_until_parked();
        let on_disk = DiagramStore::new(directory.path().to_path_buf())
            .load(&id)
            .unwrap();
        assert_eq!(on_disk.viewport.x, 5.);
        assert_eq!((on_disk.nodes[0].x, on_disk.nodes[0].y), (0., 0.));
    }

    #[gpui::test]
    async fn dragging_a_node_moves_it_by_the_drag_distance_divided_by_zoom(
        cx: &mut TestAppContext,
    ) {
        let mut diagram = two_nodes();
        diagram.viewport = Viewport {
            x: 0.,
            y: 0.,
            zoom: 2.,
        };
        let id = diagram.id.clone();
        let (view, cx, disk, _directory) = open(diagram, cx);

        // "plan" covers (0, 0) to (480, 176) on screen; press inside it, away from its handles.
        drag((100., 40.), &[(130., 60.), (160., 80.)], cx);

        let shown = diagram_of(&view, cx);
        assert_eq!((shown.nodes[0].x, shown.nodes[0].y), (30., 20.));
        assert_eq!((shown.nodes[1].x, shown.nodes[1].y), (400., 200.));
        assert_eq!(
            view.read_with(cx, |view, _| view.viewport()),
            Viewport {
                x: 0.,
                y: 0.,
                zoom: 2.
            },
            "dragging a node does not pan"
        );
        assert_eq!(
            view.read_with(cx, |view, _| view.selected().map(str::to_string))
                .as_deref(),
            Some("plan")
        );
        wait_for_save(cx);
        let on_disk = disk.load(&id).unwrap();
        assert_eq!((on_disk.nodes[0].x, on_disk.nodes[0].y), (30., 20.));

        // A press that does not move selects without moving.
        cx.simulate_click(at(900., 440.), Modifiers::none());
        assert_eq!(
            view.read_with(cx, |view, _| view.selected().map(str::to_string))
                .as_deref(),
            Some("build")
        );
        let shown = diagram_of(&view, cx);
        assert_eq!((shown.nodes[1].x, shown.nodes[1].y), (400., 200.));
    }

    fn plan_size(diagram: &Diagram) -> (Option<f32>, Option<f32>) {
        (diagram.nodes[0].width, diagram.nodes[0].height)
    }

    #[gpui::test]
    async fn dragging_the_corner_grip_resizes_the_node_and_saves_once_on_release(
        cx: &mut TestAppContext,
    ) {
        let mut diagram = two_nodes();
        diagram.viewport = Viewport {
            x: 0.,
            y: 0.,
            zoom: 2.,
        };
        let id = diagram.id.clone();
        let (view, cx, disk, _directory) = open(diagram, cx);
        let none = Modifiers::none();

        // "plan" covers (0, 0) to (480, 176) on screen at zoom 2: its grip is at the corner.
        cx.simulate_mouse_move(at(470., 166.), None, none);
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("diagram-resize-plan").is_some(),
            "grip on hover"
        );
        assert!(cx.debug_bounds("diagram-resize-build").is_none());

        cx.simulate_mouse_down(at(470., 166.), MouseButton::Left, none);
        cx.simulate_mouse_move(at(530., 196.), MouseButton::Left, none);
        cx.run_until_parked();
        // Drawn at the new size, kept at the old one on the diagram until the release.
        assert_eq!(plan_size(&diagram_of(&view, cx)), (None, None));
        let card = cx.debug_bounds("diagram-node-plan").unwrap();
        assert_eq!((card.size.width, card.size.height), (px(540.), px(206.)));
        let shown = view.read_with(cx, |view, _| view.shown_diagram().into_owned());
        let paths = crate::edge_paths::edge_paths(&shown);
        match &paths[0].1 {
            crate::edge_paths::EdgePath::Bezier([start, ..]) => {
                assert_eq!(*start, pt(270., 51.5), "the edge leaves the resized card")
            }
            other => panic!("{other:?}"),
        }
        cx.executor().advance_clock(SAVE_DELAY);
        cx.run_until_parked();
        assert_eq!(plan_size(&disk.load(&id).unwrap()), (None, None));

        cx.simulate_mouse_up(at(530., 196.), MouseButton::Left, none);
        cx.run_until_parked();
        // (60, 30) screen pixels is (30, 15) world units at zoom 2.
        assert_eq!(plan_size(&diagram_of(&view, cx)), (Some(270.), Some(103.)));
        assert_eq!(
            view.read_with(cx, |view, _| view.selected().map(str::to_string))
                .as_deref(),
            Some("plan")
        );
        wait_for_save(cx);
        assert_eq!(
            plan_size(&disk.load(&id).unwrap()),
            (Some(270.), Some(103.))
        );
    }

    #[gpui::test]
    async fn a_resize_is_clamped_to_the_limits(cx: &mut TestAppContext) {
        let diagram = two_nodes();
        let (view, cx, _disk, _directory) = open(diagram, cx);

        drag((233., 81.), &[(-500., -500.)], cx);
        assert_eq!(
            plan_size(&diagram_of(&view, cx)),
            (Some(MIN_NODE_WIDTH), Some(MIN_NODE_HEIGHT))
        );

        // The grip moved with the corner.
        let corner = (MIN_NODE_WIDTH - 7., MIN_NODE_HEIGHT - 7.);
        drag(corner, &[(5000., 5000.)], cx);
        assert_eq!(
            plan_size(&diagram_of(&view, cx)),
            (Some(MAX_NODE_WIDTH), Some(MAX_NODE_HEIGHT))
        );
    }

    #[gpui::test]
    async fn pressing_the_grip_without_moving_selects_without_resizing(cx: &mut TestAppContext) {
        let (view, cx, _disk, _directory) = open(two_nodes(), cx);
        cx.simulate_click(at(233., 81.), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(plan_size(&diagram_of(&view, cx)), (None, None));
        assert_eq!(
            view.read_with(cx, |view, _| view.selected().map(str::to_string))
                .as_deref(),
            Some("plan")
        );
        assert!(
            cx.debug_bounds("diagram-resize-plan").is_some(),
            "selected shows its grip"
        );
    }

    #[gpui::test]
    async fn a_viewport_save_does_not_put_back_a_size_another_view_saved(cx: &mut TestAppContext) {
        let diagram = two_nodes();
        let id = diagram.id.clone();
        let (view, cx, disk, directory) = open(diagram, cx);
        // Another window resized "plan" on disk.
        DiagramStore::new(directory.path().to_path_buf())
            .update(&id, |on_disk| on_disk.nodes[0].width = Some(333.))
            .unwrap();

        view.update(cx, |view, cx| {
            view.set_viewport(
                Viewport {
                    x: 9.,
                    y: 9.,
                    zoom: 1.,
                },
                cx,
            )
        });
        wait_for_save(cx);

        let on_disk = disk.load(&id).unwrap();
        assert_eq!(on_disk.viewport.x, 9.);
        assert_eq!(on_disk.nodes[0].width, Some(333.));
    }

    #[gpui::test]
    async fn dragging_from_an_output_handle_to_an_input_handle_adds_an_edge(
        cx: &mut TestAppContext,
    ) {
        let diagram = unconnected();
        let id = diagram.id.clone();
        let from = handle(&diagram, "plan", true);
        let to = handle(&diagram, "build", false);
        let (view, cx, disk, _directory) = open(diagram, cx);
        let none = Modifiers::none();

        cx.simulate_mouse_down(at(from.0, from.1), MouseButton::Left, none);
        cx.simulate_mouse_move(at(400., 200.), MouseButton::Left, none);
        let preview = view.read_with(cx, |view, _| view.connection_preview());
        let [start, _, _, end] = preview.expect("a line follows the pointer");
        assert_eq!((start, end), (pt(from.0, from.1), pt(400., 200.)));
        cx.simulate_mouse_move(at(to.0, to.1), MouseButton::Left, none);
        cx.simulate_mouse_up(at(to.0, to.1), MouseButton::Left, none);
        cx.run_until_parked();

        let shown = diagram_of(&view, cx);
        assert_eq!(
            shown.edges,
            vec![Edge {
                from: "plan".into(),
                to: "build".into(),
                from_side: None,
                to_side: None,
            }]
        );
        assert_eq!(
            view.read_with(cx, |view, _| view.connection_preview()),
            None
        );
        assert_eq!(shown.viewport, unconnected().viewport, "no pan");
        wait_for_save(cx);
        assert_eq!(disk.load(&id).unwrap().edges, shown.edges);
    }

    #[gpui::test]
    async fn a_handle_shows_only_at_the_edge_the_pointer_is_at(cx: &mut TestAppContext) {
        let diagram = unconnected();
        let out = handle(&diagram, "plan", true);
        let (view, cx, _disk, _directory) = open(diagram, cx);
        let none = Modifiers::none();
        fn shown(cx: &mut VisualTestContext, name: &'static str) -> bool {
            cx.debug_bounds(name).is_some()
        }

        cx.run_until_parked();
        assert!(!shown(cx, "diagram-handle-plan-out"));
        assert!(!shown(cx, "diagram-handle-plan-in"));

        // The right edge shows the output handle, and only that one, centered on the edge.
        cx.simulate_mouse_move(at(out.0 - 6., out.1), None, none);
        cx.run_until_parked();
        assert!(shown(cx, "diagram-handle-plan-out"));
        assert!(!shown(cx, "diagram-handle-plan-in"));
        assert!(!shown(cx, "diagram-handle-build-in"));
        let bounds = cx.debug_bounds("diagram-handle-plan-out").unwrap();
        let origin = view.read_with(cx, |view, _| view.bounds.get().origin);
        assert_eq!(
            bounds.center() - origin,
            gpui::point(px(out.0), px(out.1))
        );

        // The middle of the body shows none.
        cx.simulate_mouse_move(at(out.0 - 120., out.1), None, none);
        cx.run_until_parked();
        assert!(!shown(cx, "diagram-handle-plan-out"));

        // While a connection is dragged, every node that can receive it shows its input.
        cx.simulate_mouse_down(at(out.0, out.1), MouseButton::Left, none);
        cx.simulate_mouse_move(at(BACKGROUND.0, BACKGROUND.1), MouseButton::Left, none);
        cx.run_until_parked();
        assert!(shown(cx, "diagram-handle-plan-out"));
        assert!(shown(cx, "diagram-handle-build-in"));
        assert!(!shown(cx, "diagram-handle-plan-in"));
        cx.simulate_mouse_up(at(BACKGROUND.0, BACKGROUND.1), MouseButton::Left, none);
    }

    /// Two nodes one above the other, shifted by (50, 50) like [`unconnected`].
    fn stacked() -> Diagram {
        let mut diagram = Diagram::new("Stacked");
        diagram.add_node("Plan", 100., 0.);
        diagram.add_node("Build", 100., 300.);
        diagram.viewport = Viewport {
            x: 50.,
            y: 50.,
            zoom: 1.,
        };
        diagram
    }

    /// The screen point of the handle on `side` of a node, for a diagram shifted by (50, 50) at
    /// zoom 1.
    fn side_handle(diagram: &Diagram, id: &str, side: Position) -> (f32, f32) {
        let node = diagram.nodes.iter().find(|node| node.id == id).unwrap();
        let at = crate::geometry::handle_point(&node_rect(node), side);
        (at.x + 50., at.y + 50.)
    }

    fn sided(from: &str, from_side: Option<Side>, to: &str, to_side: Option<Side>) -> Edge {
        Edge {
            from: from.into(),
            to: to.into(),
            from_side,
            to_side,
        }
    }

    #[gpui::test]
    async fn connecting_a_bottom_handle_to_a_top_handle_stores_the_sides_and_draws_a_vertical_curve(
        cx: &mut TestAppContext,
    ) {
        let diagram = stacked();
        let id = diagram.id.clone();
        let from = side_handle(&diagram, "plan", Position::Bottom);
        let to = side_handle(&diagram, "build", Position::Top);
        let (view, cx, disk, _directory) = open(diagram, cx);

        drag(from, &[(from.0 + 40., from.1 + 80.), to], cx);

        let shown = diagram_of(&view, cx);
        assert_eq!(
            shown.edges,
            vec![sided("plan", Some(Side::Bottom), "build", Some(Side::Top))]
        );
        assert_eq!(
            view.read_with(cx, |view, _| view.connection_preview()),
            None
        );
        let paths = crate::edge_paths::edge_paths(&shown);
        let [(_, crate::edge_paths::EdgePath::Bezier([start, control_a, control_b, end]))] =
            paths.as_slice()
        else {
            panic!("not a bezier: {paths:?}");
        };
        assert_eq!((start.x, end.x), (220., 220.), "straight down the middle");
        assert_eq!((start.y, end.y), (88., 300.));
        assert!(control_a.x == 220. && control_b.x == 220.);
        // The drawn line is hit where it runs, between the two cards.
        cx.simulate_click(at(220. + 50., 194. + 50.), Modifiers::none());
        assert_eq!(
            view.read_with(cx, |view, _| view.selection().cloned()),
            Some(Selection::Edge(shown.edges[0].clone()))
        );
        wait_for_save(cx);
        assert_eq!(disk.load(&id).unwrap().edges, shown.edges);
    }

    #[gpui::test]
    async fn any_handle_can_start_a_connection_and_any_handle_can_receive_it(
        cx: &mut TestAppContext,
    ) {
        let diagram = stacked();
        let from = side_handle(&diagram, "plan", Position::Left);
        let to = side_handle(&diagram, "build", Position::Right);
        let (view, cx, _disk, _directory) = open(diagram, cx);

        drag(from, &[(from.0 - 60., from.1 + 100.), to], cx);

        assert_eq!(
            diagram_of(&view, cx).edges,
            vec![sided("plan", Some(Side::Left), "build", Some(Side::Right))]
        );
    }

    #[gpui::test]
    async fn the_usual_sides_are_stored_as_none(cx: &mut TestAppContext) {
        let diagram = unconnected();
        let from = handle(&diagram, "plan", true);
        let to = handle(&diagram, "build", false);
        let (view, cx, _disk, _directory) = open(diagram, cx);

        drag(from, &[(300., 150.), to], cx);

        assert_eq!(
            diagram_of(&view, cx).edges,
            vec![sided("plan", None, "build", None)],
            "right to left saves no sides"
        );
    }

    #[gpui::test]
    async fn dropping_on_the_body_of_a_node_snaps_to_its_nearest_side(cx: &mut TestAppContext) {
        let diagram = stacked();
        let from = side_handle(&diagram, "plan", Position::Bottom);
        let (view, cx, _disk, _directory) = open(diagram, cx);
        // Build stands at (100, 300), 240 x 88, shifted by (50, 50): a point near its top edge.
        let near_top = (150. + 120. + 30., 350. + 12.);

        drag(from, &[(from.0 + 20., from.1 + 60.), near_top], cx);

        assert_eq!(
            diagram_of(&view, cx).edges,
            vec![sided("plan", Some(Side::Bottom), "build", Some(Side::Top))]
        );
    }

    #[gpui::test]
    async fn the_preview_arrives_at_the_side_it_would_land_on(cx: &mut TestAppContext) {
        let diagram = stacked();
        let from = side_handle(&diagram, "plan", Position::Bottom);
        let top = side_handle(&diagram, "build", Position::Top);
        let (view, cx, _disk, _directory) = open(diagram, cx);
        let none = Modifiers::none();

        cx.simulate_mouse_down(at(from.0, from.1), MouseButton::Left, none);
        // Over empty space the curve arrives across from where it left: from above.
        cx.simulate_mouse_move(at(700., 250.), MouseButton::Left, none);
        let [start, _, control_b, end] = view
            .read_with(cx, |view, _| view.connection_preview())
            .expect("a preview");
        assert_eq!(start, pt(from.0, from.1));
        assert!(control_b.y < end.y, "arrives from above");
        // Over the top handle of another node: the same.
        cx.simulate_mouse_move(at(top.0, top.1), MouseButton::Left, none);
        let [_, control_a, control_b, end] = view
            .read_with(cx, |view, _| view.connection_preview())
            .unwrap();
        assert_eq!(end, pt(top.0, top.1));
        assert!(control_a.y > from.1 && control_b.y < end.y);
        cx.simulate_mouse_up(at(top.0, top.1), MouseButton::Left, none);
    }

    #[gpui::test]
    async fn two_edges_between_the_same_pair_are_refused_whatever_the_sides(
        cx: &mut TestAppContext,
    ) {
        let mut diagram = stacked();
        diagram
            .connect_sided("plan", Some(Side::Bottom), "build", Some(Side::Top))
            .unwrap();
        let from = side_handle(&diagram, "plan", Position::Left);
        let to = side_handle(&diagram, "build", Position::Left);
        let (view, cx, _disk, _directory) = open(diagram, cx);

        drag(from, &[(from.0 - 60., from.1 + 100.), to], cx);

        assert_eq!(diagram_of(&view, cx).edges.len(), 1, "no second edge");
        assert_eq!(
            view.read_with(cx, |view, _| view.message().cloned())
                .as_deref(),
            Some("Those tasks are already connected.")
        );
    }

    #[gpui::test]
    async fn a_handle_shows_at_each_side_the_pointer_is_at(cx: &mut TestAppContext) {
        let diagram = stacked();
        let (view, cx, _disk, _directory) = open(diagram.clone(), cx);
        let none = Modifiers::none();
        let origin = view.read_with(cx, |view, _| view.bounds.get().origin);
        let names = [
            (Position::Top, "diagram-handle-plan-top", (0., 6.)),
            (Position::Bottom, "diagram-handle-plan-bottom", (0., -6.)),
            (Position::Left, "diagram-handle-plan-in", (6., 0.)),
            (Position::Right, "diagram-handle-plan-out", (-6., 0.)),
        ];
        for (side, name, inward) in names {
            let center = side_handle(&diagram, "plan", side);
            cx.simulate_mouse_move(at(center.0 + inward.0, center.1 + inward.1), None, none);
            cx.run_until_parked();
            for (_, other, _) in names {
                assert_eq!(
                    cx.debug_bounds(other).is_some(),
                    other == name,
                    "{name}: {other}"
                );
            }
            let bounds = cx.debug_bounds(name).unwrap();
            assert_eq!(
                bounds.center() - origin,
                gpui::point(px(center.0), px(center.1)),
                "{name} is centered on its side"
            );
        }
    }

    #[gpui::test]
    async fn while_connecting_every_other_node_shows_all_four_handles(cx: &mut TestAppContext) {
        let diagram = stacked();
        let from = side_handle(&diagram, "plan", Position::Bottom);
        let (_view, cx, _disk, _directory) = open(diagram, cx);
        let none = Modifiers::none();
        let shown = |cx: &mut VisualTestContext, name: &str| cx.debug_bounds(name.to_string().leak()).is_some();

        cx.simulate_mouse_down(at(from.0, from.1), MouseButton::Left, none);
        cx.simulate_mouse_move(at(700., 250.), MouseButton::Left, none);
        cx.run_until_parked();
        // The node it comes from shows the handle it left by, the other node all four.
        assert!(shown(cx, "diagram-handle-plan-bottom"));
        for other in ["top", "in", "out"] {
            assert!(!shown(cx, &format!("diagram-handle-plan-{other}")), "{other}");
        }
        for side in ["top", "bottom", "in", "out"] {
            assert!(shown(cx, &format!("diagram-handle-build-{side}")), "{side}");
        }
        cx.simulate_mouse_up(at(700., 250.), MouseButton::Left, none);
        cx.run_until_parked();
        assert!(!shown(cx, "diagram-handle-build-top"));
    }

    #[gpui::test]
    async fn handles_follow_a_resized_and_a_moved_node(cx: &mut TestAppContext) {
        let diagram = stacked();
        let (view, cx, _disk, _directory) = open(diagram, cx);
        let none = Modifiers::none();
        view.update(cx, |view, cx| {
            view.edit(
                |diagram| {
                    let node = &mut diagram.nodes[0];
                    node.width = Some(400.);
                    node.height = Some(160.);
                    node.x = 20.;
                    node.y = 30.;
                },
                cx,
            )
        });
        cx.run_until_parked();
        let origin = view.read_with(cx, |view, _| view.bounds.get().origin);
        let moved = view.read_with(cx, |view, _| view.diagram.clone());
        for (side, name, inward) in [
            (Position::Bottom, "diagram-handle-plan-bottom", (0., -6.)),
            (Position::Right, "diagram-handle-plan-out", (-6., 0.)),
            (Position::Top, "diagram-handle-plan-top", (0., 6.)),
        ] {
            let center = side_handle(&moved, "plan", side);
            cx.simulate_mouse_move(at(center.0 + inward.0, center.1 + inward.1), None, none);
            cx.run_until_parked();
            let bounds = cx.debug_bounds(name).expect(name);
            assert_eq!(
                bounds.center() - origin,
                gpui::point(px(center.0), px(center.1)),
                "{name}"
            );
        }
        // The bottom handle of the 400 x 160 node sits at (20 + 200, 30 + 160).
        assert_eq!(
            side_handle(&moved, "plan", Position::Bottom),
            (220. + 50., 190. + 50.)
        );
    }

    #[gpui::test]
    async fn a_selected_edge_with_sides_is_deleted_and_a_deleted_node_comes_back_with_its_sides(
        cx: &mut TestAppContext,
    ) {
        let mut diagram = stacked();
        diagram
            .connect_sided("plan", Some(Side::Bottom), "build", Some(Side::Top))
            .unwrap();
        let edge = diagram.edges[0].clone();
        let (view, cx, _disk, _directory) = open(diagram, cx);

        cx.simulate_click(at(220. + 50., 194. + 50.), Modifiers::none());
        assert_eq!(
            view.read_with(cx, |view, _| view.selection().cloned()),
            Some(Selection::Edge(edge.clone()))
        );
        cx.simulate_keystrokes("delete");
        cx.run_until_parked();
        assert!(diagram_of(&view, cx).edges.is_empty());

        // Delete the other end's node, and undo: the edge that had sides comes back with them.
        view.update(cx, |view, cx| {
            view.edit(
                |diagram| {
                    diagram
                        .connect_sided("plan", Some(Side::Bottom), "build", Some(Side::Top))
                        .unwrap()
                },
                cx,
            )
        });
        cx.simulate_click(at(150. + 120., 350. + 44.), Modifiers::none());
        cx.simulate_keystrokes("backspace");
        cx.run_until_parked();
        assert!(diagram_of(&view, cx).edges.is_empty());
        cx.simulate_keystrokes(undo_keystroke());
        cx.run_until_parked();
        assert_eq!(diagram_of(&view, cx).edges, vec![edge]);
    }

    #[gpui::test]
    async fn dropping_a_connection_on_empty_space_adds_nothing(cx: &mut TestAppContext) {
        let diagram = unconnected();
        let from = handle(&diagram, "plan", true);
        let (view, cx, _disk, _directory) = open(diagram, cx);
        let (x, y) = BACKGROUND;

        drag(from, &[(x, y)], cx);

        let shown = diagram_of(&view, cx);
        assert!(shown.edges.is_empty(), "{:?}", shown.edges);
        assert_eq!(
            view.read_with(cx, |view, _| view.connection_preview()),
            None
        );
        assert_eq!(view.read_with(cx, |view, _| view.message().cloned()), None);
        assert_eq!(shown.viewport, unconnected().viewport, "no pan");
    }

    #[gpui::test]
    async fn a_connection_that_would_close_a_loop_is_refused_with_a_message(
        cx: &mut TestAppContext,
    ) {
        let mut diagram = unconnected();
        diagram.connect("plan", "build").unwrap();
        let from = handle(&diagram, "build", true);
        let to = handle(&diagram, "plan", false);
        let (view, cx, _disk, _directory) = open(diagram, cx);

        drag(from, &[(300., 150.), to], cx);

        assert_eq!(diagram_of(&view, cx).edges.len(), 1, "no edge was added");
        let message = view.read_with(cx, |view, _| view.message().cloned());
        assert_eq!(
            message.as_deref(),
            Some("That arrow would make tasks wait for each other.")
        );
        assert!(
            cx.debug_bounds("diagram-connect-message").is_some(),
            "the message is drawn"
        );

        // It goes away by itself.
        cx.executor().advance_clock(MESSAGE_TIMEOUT);
        cx.run_until_parked();
        assert_eq!(view.read_with(cx, |view, _| view.message().cloned()), None);
        assert!(cx.debug_bounds("diagram-connect-message").is_none());

        // A connection onto its own node is refused too, and the next press clears it.
        let own_input = handle(&diagram_of(&view, cx), "build", false);
        drag(from, &[own_input], cx);
        assert_eq!(diagram_of(&view, cx).edges.len(), 1);
        assert_eq!(
            view.read_with(cx, |view, _| view.message().cloned())
                .as_deref(),
            Some("A task cannot wait for itself.")
        );
        let (x, y) = BACKGROUND;
        cx.simulate_click(at(x, y), Modifiers::none());
        assert_eq!(view.read_with(cx, |view, _| view.message().cloned()), None);
    }

    /// "a" → "b" → "c", with "b" in the middle of the view.
    fn chain() -> Diagram {
        let mut diagram = Diagram::new("Chain");
        diagram.add_node("A", 0., 0.);
        diagram.add_node("B", 400., 0.);
        diagram.add_node("C", 800., 0.);
        diagram.connect("a", "b").unwrap();
        diagram.connect("b", "c").unwrap();
        diagram
    }

    #[gpui::test]
    async fn deleting_the_selected_node_removes_it_and_its_edges(cx: &mut TestAppContext) {
        let diagram = chain();
        let id = diagram.id.clone();
        let (view, cx, disk, _directory) = open(diagram, cx);

        cx.simulate_click(at(500., 30.), Modifiers::none());
        assert_eq!(
            view.read_with(cx, |view, _| view.selected().map(str::to_string))
                .as_deref(),
            Some("b")
        );
        cx.simulate_keystrokes("backspace");
        cx.run_until_parked();

        let shown = diagram_of(&view, cx);
        let ids: Vec<&str> = shown.nodes.iter().map(|node| node.id.as_str()).collect();
        assert_eq!(ids, ["a", "c"]);
        assert!(shown.edges.is_empty(), "{:?}", shown.edges);
        assert_eq!(
            view.read_with(cx, |view, _| view.selection().cloned()),
            None
        );
        wait_for_save(cx);
        let on_disk = disk.load(&id).unwrap();
        assert_eq!((on_disk.nodes.len(), on_disk.edges.len()), (2, 0));
    }

    #[gpui::test]
    async fn clicking_an_edge_selects_it_and_delete_removes_only_that_edge(
        cx: &mut TestAppContext,
    ) {
        let diagram = chain();
        let (view, cx, _disk, _directory) = open(diagram, cx);

        // The edge from "a" to "b" runs straight across y = 44 between x = 240 and x = 400.
        cx.simulate_click(at(320., 44.), Modifiers::none());
        assert_eq!(
            view.read_with(cx, |view, _| view.selection().cloned()),
            Some(Selection::Edge(Edge {
                from: "a".into(),
                to: "b".into(),
                from_side: None,
                to_side: None,
            }))
        );
        assert!(view.read_with(cx, |view, _| view.selected().is_none()));
        cx.simulate_keystrokes("delete");
        cx.run_until_parked();

        let shown = diagram_of(&view, cx);
        assert_eq!(shown.nodes.len(), 3);
        assert_eq!(
            shown.edges,
            vec![Edge {
                from: "b".into(),
                to: "c".into(),
                from_side: None,
                to_side: None,
            }]
        );
    }

    #[gpui::test]
    async fn undo_restores_the_last_removed_node(cx: &mut TestAppContext) {
        let diagram = chain();
        let before = diagram.clone();
        let (view, cx, _disk, _directory) = open(diagram, cx);

        cx.simulate_click(at(500., 30.), Modifiers::none());
        cx.simulate_keystrokes("backspace");
        cx.run_until_parked();
        assert_eq!(diagram_of(&view, cx).nodes.len(), 2);

        cx.simulate_keystrokes(undo_keystroke());
        cx.run_until_parked();
        let shown = diagram_of(&view, cx);
        assert_eq!(shown.nodes, before.nodes, "back in its place");
        let mut edges = shown.edges;
        edges.sort_by(|a, b| (&a.from, &a.to).cmp(&(&b.from, &b.to)));
        assert_eq!(edges, before.edges, "with its edges");
        assert_eq!(
            view.read_with(cx, |view, _| view.selected().map(str::to_string))
                .as_deref(),
            Some("b")
        );

        // Only one level: a second undo changes nothing.
        cx.simulate_keystrokes(undo_keystroke());
        cx.run_until_parked();
        assert_eq!(diagram_of(&view, cx).nodes.len(), 3);
    }

    #[test]
    fn a_dragged_node_moves_by_the_screen_distance_divided_by_the_zoom() {
        let moved = dragged_position(pt(10., 20.), pt(100., 100.), pt(160., 70.), 2.);
        assert_eq!(moved, pt(40., 5.));
        let mut drag = NodeMove {
            id: "a".into(),
            pressed_at: pt(100., 100.),
            start: pt(10., 20.),
            zoom: 0.5,
            moved: false,
            live: None,
        };
        assert_eq!(drag.moved_to(pt(101., 101.)), None, "within the click slop");
        assert_eq!(drag.moved_to(pt(110., 100.)), Some(pt(30., 20.)));
    }

    #[test]
    fn a_new_node_is_centered_in_the_view_and_gets_an_unused_title() {
        let view = Viewport {
            x: 100.,
            y: 50.,
            zoom: 2.,
        };
        let area = Size {
            width: 800.,
            height: 600.,
        };
        let origin = new_node_origin(&view, area);
        let middle = to_screen(
            &view,
            pt(
                origin.x + NODE_SIZE.width / 2.,
                origin.y + NODE_SIZE.height / 2.,
            ),
        );
        assert_eq!(middle, pt(400., 300.));

        let mut diagram = Diagram::new("Titles");
        assert_eq!(new_node_title(&diagram), "Task 1");
        diagram.add_node("Task 1", 0., 0.);
        diagram.add_node("Task 3", 0., 0.);
        assert_eq!(new_node_title(&diagram), "Task 2");
    }

    #[test]
    fn every_refused_connection_has_its_own_message() {
        let messages: std::collections::BTreeSet<SharedString> = [
            DiagramError::UnknownNode,
            DiagramError::SelfLoop,
            DiagramError::Cycle,
            DiagramError::Duplicate,
        ]
        .into_iter()
        .map(connect_error_message)
        .collect();
        assert_eq!(messages.len(), 4);
    }
}
