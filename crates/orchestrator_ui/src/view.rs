//! A diagram opened as a tab in the editor area: a dot grid that follows the viewport, edges as
//! bezier curves (routed around cards in the way, see [`crate::edge_paths`]) with an arrowhead,
//! nodes as cards with an input handle on the left and an output
//! handle on the right, the zoom controls in the bottom left corner and a toolbar with the
//! inspector under it in the top right (see [`crate::toolbar`]). Scrolling and dragging the
//! background pan, `Cmd`-scrolling and pinching zoom (see [`crate::interaction`]); nodes and
//! edges are added, moved, selected and deleted in [`crate::edit`]. The diagram is saved once it
//! has stayed still for a moment. The look follows xyflow; see [`crate::style`].

use crate::{
    MAX_ZOOM, MIN_ZOOM,
    appearance::{card_colors, node_background, node_color, node_icon, palette_with},
    edge_paths::{
        self, EdgePath, EdgePathCache, EdgeShape, OriginDirection, auto_place, edge_shapes,
    },
    edit::{Editing, Gesture, Selection},
    events::{self, ChangeKind, DiagramEvents},
    geometry::{self, HANDLE_RADIUS, Position, Rect, Size, fit, node_rect, to_screen},
    interaction::{Pan, SAVE_DELAY, ZOOM_STEP},
    minimap::MinimapView as _,
    run::{
        NODE_BADGE_GAP, NODE_BADGE_INSET, NODE_MARK_INSET, NODE_MARK_SIZE,
        NODE_STATUS_BORDER_WIDTH, NodeRun, Running, card_border, render_corner_mark,
        render_run_badges,
    },
    start_time::wait_label,
    style::{
        CONTROL_BUTTON_SIZE, CONTROL_SEPARATOR_WIDTH, CONTROLS_MARGIN, DOT_DIAMETER, DOT_GAP,
        EDGE_ORIGIN_OPACITY, EDGE_SELECTED_STROKE_WIDTH, EDGE_STROKE_WIDTH, HANDLE_BORDER_WIDTH,
        HANDLE_DIAMETER, MIN_DOT_SPACING, NODE_CORNER_RADIUS, NODE_ICON_SIZE, NODE_ICON_TILE,
        NODE_ICON_TILE_BORDER_WIDTH, NODE_PADDING, NODE_RUNNING_DASH, NODE_RUNNING_DASH_SPEED,
        NODE_RUNNING_GAP, NODE_SELECTED_BORDER_WIDTH, NODE_TEXT_GAP, NodeText, Palette,
    },
};
use gpui::{
    App, BorderStyle, Bounds, Context, CursorStyle, DispatchPhase, Entity, EventEmitter,
    FocusHandle, Focusable, FontWeight, Hsla, IntoElement, MouseButton, MouseMoveEvent, MouseUpEvent,
    PathBuilder, Pixels, Render, Subscription, Task, WeakEntity, Window, canvas, fill, outline,
    point, size,
};
use i18n::t;
use orchestrator::{
    Diagram, DiagramSettings, DiagramStore, Edge, MAX_NODE_HEIGHT, MAX_NODE_WIDTH, MIN_NODE_HEIGHT,
    MIN_NODE_WIDTH, Node, Viewport,
};
use std::{cell::Cell, rc::Rc, sync::Arc};
use ui::{Tooltip, prelude::*, rems_from_px};
use util::ResultExt as _;
use workspace::{
    ItemNavHistory, Toast, Workspace, WorkspaceId,
    item::{Item, ItemEvent},
    notifications::NotificationId,
};

/// Width, in world units, of the box that centers the pill on an arrow that waits.
const ARROW_WAIT_ROOM: f32 = 200.;

/// Where a node stands in a run (see [`crate::run`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeStatus {
    Idle,
    Blocked,
    Ready,
    Running,
    Paused,
    Done,
    Failed,
}

/// A theme color for a [`NodeBadge`].
pub type BadgeColor = Color;

/// A short label shown on a node card, such as a token count or a warning.
#[derive(Clone, Debug, PartialEq)]
pub struct NodeBadge {
    pub label: SharedString,
    pub color: BadgeColor,
}

pub fn node_status_color(status: NodeStatus, cx: &App) -> Hsla {
    let theme = cx.theme();
    match status {
        NodeStatus::Idle => theme.colors().border,
        NodeStatus::Blocked => theme.colors().text_muted,
        NodeStatus::Ready | NodeStatus::Paused => theme.status().warning,
        NodeStatus::Running => theme.status().info,
        NodeStatus::Done => theme.status().success,
        NodeStatus::Failed => theme.status().error,
    }
}

/// A node as it is drawn: its screen bounds inside the view and its title.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct NodeCard {
    pub id: String,
    pub title: SharedString,
    /// The prompt, with its line breaks (see [`prompt_text`]); empty when there is none.
    pub subtitle: SharedString,
    pub icon: Option<IconName>,
    /// The node's own color, else the diagram's default; `None` is the theme's.
    pub color: Option<Hsla>,
    /// The node's own background, else the diagram's default; `None` is the theme's.
    pub background: Option<Hsla>,
    /// The node coordinates a run: its card carries a badge.
    pub coordinator: bool,
    /// The node integrates a run, running last: its card carries a badge.
    pub integrator: bool,
    /// The run's coordinator added the node: its card carries a badge and a muted background.
    /// Set where the cards are drawn, which can read the run (see [`DiagramView::is_added`]).
    pub added: bool,
    /// It is not a node but a subagent of one: its card carries a badge and a muted background
    /// (see [`crate::subagent_nodes`]).
    pub subagent: bool,
    /// The node starts after a wait or at a set time: its card carries a clock.
    pub timed: bool,
    pub bounds: Rect,
}

/// A prompt as a card shows it: its lines as written, without the spaces they end in (or the
/// first one starts with), the blank lines before and after them, or more than one blank line in
/// a row.
pub(crate) fn prompt_text(prompt: &str) -> SharedString {
    let mut lines: Vec<&str> = Vec::new();
    for line in prompt.lines().map(str::trim_end) {
        let blank = line.trim_start().is_empty();
        if blank && lines.last().is_none_or(|last| last.is_empty()) {
            continue;
        }
        lines.push(if blank { "" } else { line });
    }
    while lines.last().is_some_and(|last| last.is_empty()) {
        lines.pop();
    }
    SharedString::from(lines.join("\n").trim_start().to_string())
}

/// The cards of every node, in drawing order (the last one on top).
pub(crate) fn node_cards(diagram: &Diagram, view: &Viewport) -> Vec<NodeCard> {
    diagram
        .nodes
        .iter()
        .map(|node| {
            let world = node_rect(node);
            NodeCard {
                id: node.id.clone(),
                title: display_title(&node.title),
                subtitle: prompt_text(&node.prompt),
                icon: node.icon.as_deref().and_then(node_icon),
                color: node_color(node, &diagram.settings),
                background: node_background(node, &diagram.settings),
                coordinator: node.coordinator,
                integrator: node.integrator,
                added: false,
                subagent: false,
                timed: node.start.is_some(),
                bounds: Rect {
                    origin: to_screen(view, world.origin),
                    size: Size {
                        width: world.size.width * view.zoom,
                        height: world.size.height * view.zoom,
                    },
                },
            }
        })
        .collect()
}

/// A saved viewport that cannot be drawn (a zoom that is not a positive number, or a pan that
/// is not finite) becomes the default; a zoom out of range is clamped.
fn sanitize_viewport(view: Viewport) -> Viewport {
    if !view.x.is_finite() || !view.y.is_finite() || !view.zoom.is_finite() || view.zoom <= 0. {
        return Viewport::default();
    }
    Viewport {
        zoom: view.zoom.clamp(MIN_ZOOM, MAX_ZOOM),
        ..view
    }
}

/// A node position that is not finite moves to 0 on that axis. A file edited by hand can hold
/// 1e39, which serde_json reads as an `f32` infinity; it could not be drawn, and a save would
/// write it as `null`, which no longer loads.
fn sanitize_nodes(nodes: &mut [Node]) {
    for node in nodes {
        if !node.x.is_finite() {
            node.x = 0.;
        }
        if !node.y.is_finite() {
            node.y = 0.;
        }
    }
}

pub(crate) fn display_title(title: &str) -> SharedString {
    if title.trim().is_empty() {
        t!("Untitled")
    } else {
        SharedString::from(title.to_string())
    }
}

pub(crate) fn empty_hint() -> SharedString {
    t!("This agent workflow has no tasks yet.")
}

fn save_error_message(error: &anyhow::Error) -> SharedString {
    t!(
        "Couldn't save the agent workflow: {error}",
        error = format!("{error:#}")
    )
}

/// The parts of a diagram a view owns (viewport, nodes, edges) as the view last read them from
/// disk or wrote them there. Whatever differs from them is a change of the view's own that is
/// not saved yet.
#[derive(Clone, Debug, Default, PartialEq)]
struct Written {
    viewport: Viewport,
    nodes: Vec<Node>,
    edges: Vec<Edge>,
    settings: DiagramSettings,
}

impl Written {
    fn of(diagram: &Diagram) -> Self {
        Self {
            viewport: diagram.viewport,
            nodes: diagram.nodes.clone(),
            edges: diagram.edges.clone(),
            settings: diagram.settings.clone(),
        }
    }
}

/// What a save writes: only the parts the view changed since it last read or wrote them. A pan
/// or a zoom writes the viewport alone, so it never puts back nodes that another view of the
/// same diagram (in another window) saved in the meantime.
#[derive(Clone, Debug, Default, PartialEq)]
struct Unsaved {
    viewport: Option<Viewport>,
    nodes_and_edges: Option<(Vec<Node>, Vec<Edge>)>,
    settings: Option<DiagramSettings>,
}

impl Unsaved {
    fn is_empty(&self) -> bool {
        self.viewport.is_none() && self.nodes_and_edges.is_none() && self.settings.is_none()
    }
}

/// Writes the parts of a diagram the view changed (see [`Unsaved`]) and returns the title on
/// disk. The title is not the view's: the panel renames through the store while the tab keeps
/// the copy it opened with. [`DiagramStore::update`] reads and writes under the store's lock, so
/// a rename or another view's save cannot slip in between. A diagram whose file is gone, deleted
/// from the panel, is not written back.
fn write_owned_fields(store: &DiagramStore, id: &str, unsaved: &Unsaved) -> anyhow::Result<String> {
    let updated = store.update(id, |on_disk| {
        if let Some(viewport) = unsaved.viewport {
            on_disk.viewport = viewport;
        }
        if let Some((nodes, edges)) = &unsaved.nodes_and_edges {
            on_disk.nodes = nodes.clone();
            on_disk.edges = edges.clone();
        }
        if let Some(settings) = &unsaved.settings {
            on_disk.settings = settings.clone();
        }
    })?;
    Ok(updated.title)
}

pub struct DiagramView {
    pub(crate) diagram: Diagram,
    /// Shared with the background task that writes the diagram.
    pub(crate) store: Arc<DiagramStore>,
    pub(crate) focus_handle: FocusHandle,
    /// Shows a toast when a save fails, and starts runs. Unset until the view is added to a
    /// workspace.
    pub(crate) workspace: Option<WeakEntity<Workspace>>,
    nav_history: Option<ItemNavHistory>,
    /// The run shown on the nodes, and how a new one starts (see [`crate::run`]).
    pub(crate) running: Running,
    /// The selection, the gesture under way, the inspector and the rest of [`crate::edit`].
    pub(crate) editing: Editing,
    /// A press of the left button on the background, until it is released. Driven by the
    /// pointer handlers in [`crate::interaction`].
    pub(crate) pan: Option<Pan>,
    /// Where the diagram was last drawn, in window coordinates. Pointer events arrive in window
    /// coordinates; hit tests and zoom anchors need them inside the view.
    pub(crate) bounds: Rc<Cell<Bounds<Pixels>>>,
    /// The edges' paths, routed again only when the drawn diagram changes.
    pub(crate) edge_paths: EdgePathCache,
    /// The save waiting for the diagram to stay still for [`SAVE_DELAY`]. Each change replaces
    /// it, which drops (cancels) the one before.
    pending_save: Option<Task<()>>,
    /// The owned parts as last read or written. Closing the view or quitting writes whatever
    /// differs from them at once, including a change whose save failed.
    written: Written,
    _flush_on_quit: Subscription,
    /// Follows a rename or a delete of this diagram made from the panel.
    _changes: Subscription,
    #[cfg(test)]
    saves: usize,
}

/// Whether the error is a diagram file that is not there (deleted from the panel).
fn is_missing(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    })
}

impl DiagramView {
    pub fn new(mut diagram: Diagram, store: DiagramStore, cx: &mut Context<Self>) -> Self {
        diagram.viewport = sanitize_viewport(diagram.viewport);
        diagram.sanitize();
        sanitize_nodes(&mut diagram.nodes);
        Self {
            written: Written::of(&diagram),
            diagram,
            store: Arc::new(store),
            focus_handle: cx.focus_handle(),
            workspace: None,
            nav_history: None,
            running: Running::default(),
            editing: Editing::default(),
            pan: None,
            bounds: Rc::default(),
            edge_paths: EdgePathCache::default(),
            pending_save: None,
            _flush_on_quit: cx.on_app_quit(|view, _| {
                view.flush_pending_save();
                async {}
            }),
            // A view's own saves come back here too; it skips them.
            _changes: events::subscribe(cx, |view: &mut Self, event, cx| {
                if event.id == view.diagram.id && event.emitter != Some(cx.entity_id()) {
                    view.follow(event.kind, cx);
                }
            }),
            #[cfg(test)]
            saves: 0,
        }
    }

    /// The parts the view changed and has not written yet.
    fn unsaved(&self) -> Unsaved {
        let diagram = &self.diagram;
        Unsaved {
            viewport: (diagram.viewport != self.written.viewport).then_some(diagram.viewport),
            nodes_and_edges: self
                .has_unsaved_nodes()
                .then(|| (diagram.nodes.clone(), diagram.edges.clone())),
            settings: self
                .has_unsaved_settings()
                .then(|| diagram.settings.clone()),
        }
    }

    fn has_unsaved_settings(&self) -> bool {
        self.diagram.settings != self.written.settings
    }

    fn has_unsaved_nodes(&self) -> bool {
        self.diagram.nodes != self.written.nodes || self.diagram.edges != self.written.edges
    }

    fn mark_written(&mut self, written: Unsaved) {
        if let Some(viewport) = written.viewport {
            self.written.viewport = viewport;
        }
        if let Some((nodes, edges)) = written.nodes_and_edges {
            self.written.nodes = nodes;
            self.written.edges = edges;
        }
        if let Some(settings) = written.settings {
            self.written.settings = settings;
        }
    }

    /// Writes what the view changed and has not saved yet right away, on this thread. Runs when
    /// the view goes away (its tab closed) or the app quits, when a waiting save would be
    /// dropped, or a failed one lost. A failure is logged: there is no view left to show it.
    fn flush_pending_save(&mut self) {
        self.pending_save = None;
        let unsaved = self.unsaved();
        if unsaved.is_empty() {
            return;
        }
        match write_owned_fields(&self.store, &self.diagram.id, &unsaved) {
            Ok(_) => self.mark_written(unsaved),
            Err(error) if is_missing(&error) => {}
            Err(error) => {
                Err::<(), _>(error).log_err();
            }
        }
    }

    /// Follows a change made elsewhere: by the panel, or by another view of this diagram (in
    /// another window). A rename takes the title on disk. A delete drops the waiting save and
    /// closes the tab. Another view's save hands its nodes and edges over, see
    /// [`Self::take_saved_nodes`].
    fn follow(&mut self, kind: ChangeKind, cx: &mut Context<Self>) {
        match kind {
            ChangeKind::Renamed => {
                if let Some(title) = self.store.load(&self.diagram.id).log_err().map(|d| d.title)
                    && title != self.diagram.title
                {
                    self.diagram.title = title;
                    cx.emit(ItemEvent::UpdateTab);
                    cx.notify();
                }
            }
            ChangeKind::Deleted => {
                self.pending_save = None;
                // Nothing is left to save it to.
                self.written = Written::of(&self.diagram);
                cx.emit(ItemEvent::CloseItem);
            }
            ChangeKind::Saved => {
                self.take_saved_nodes(cx);
                self.take_saved_settings(cx);
            }
            ChangeKind::Scheduled => self.load_schedule(cx),
            ChangeKind::Created => {}
        }
    }

    /// Another view of this diagram saved it: a view with no settings change of its own waiting
    /// takes the settings on disk, as [`Self::take_saved_nodes`] does for nodes and edges. A
    /// view with one keeps its settings, and its save replaces the other view's.
    fn take_saved_settings(&mut self, cx: &mut Context<Self>) {
        if self.has_unsaved_settings() {
            return;
        }
        let Some(on_disk) = self.store.load(&self.diagram.id).log_err() else {
            return;
        };
        if on_disk.settings == self.diagram.settings {
            return;
        }
        self.diagram.settings = on_disk.settings.clone();
        self.written.settings = on_disk.settings;
        cx.notify();
    }

    /// Another view of this diagram saved it. A view with no node or edge change of its own
    /// waiting takes the nodes and edges on disk, so its next save cannot write back the ones it
    /// opened with. A view with such a change keeps its nodes and edges, and its save replaces
    /// the other view's: between two views, the last one to save nodes and edges wins, as a
    /// whole (the save still goes through [`DiagramStore::update`], so the title and the other
    /// view's viewport stay). The viewport is never taken: each view keeps its own.
    fn take_saved_nodes(&mut self, cx: &mut Context<Self>) {
        if self.has_unsaved_nodes() {
            return;
        }
        let Some(on_disk) = self.store.load(&self.diagram.id).log_err() else {
            return;
        };
        let (mut nodes, edges) = (on_disk.nodes, on_disk.edges);
        sanitize_nodes(&mut nodes);
        if nodes == self.diagram.nodes && edges == self.diagram.edges {
            return;
        }
        let selected_before = self
            .selected()
            .and_then(|id| self.diagram.nodes.iter().find(|node| node.id == id))
            .cloned();
        self.diagram.nodes = nodes.clone();
        self.diagram.edges = edges.clone();
        self.written.nodes = nodes;
        self.written.edges = edges;
        if self.viewing() {
            // The selection is of the past run's diagram, which does not change.
            cx.notify();
            return;
        }
        match self.editing.selection.clone() {
            Some(Selection::Node(id)) => {
                let now = self.diagram.nodes.iter().find(|node| node.id == id);
                if now.is_none() {
                    self.select(None, cx);
                } else if now != selected_before.as_ref() {
                    // The inspector shows the node as it was; it is made again from the new one.
                    self.editing.inspector = None;
                }
            }
            Some(Selection::Edge(edge)) if !crate::edit::has_edge(&self.diagram, &edge) => {
                self.select(None, cx);
            }
            Some(Selection::Edge(_)) | None => {}
        }
        cx.notify();
    }

    pub fn diagram_id(&self) -> &str {
        &self.diagram.id
    }

    pub fn viewport(&self) -> Viewport {
        self.diagram.viewport
    }

    /// The cards as drawn, with a node being dragged where the pointer has it.
    pub(crate) fn node_cards(&self) -> Vec<NodeCard> {
        node_cards(&self.shown_diagram(), &self.diagram.viewport)
    }

    /// The ids of the nodes whose task is running in the run shown.
    pub(crate) fn running_ids(&self, cx: &App) -> Vec<String> {
        self.canvas_nodes()
            .filter(|node| {
                self.node_run(&node.id, cx)
                    .is_some_and(|run| run.status == NodeStatus::Running)
            })
            .map(|node| node.id.clone())
            .collect()
    }

    /// The cards of the running nodes: their border is dashed, moving or, when animation is off,
    /// still. Each with the node's color, if it or the diagram set one.
    pub(crate) fn running_cards(&self, cx: &App) -> Vec<(Rect, Option<Hsla>)> {
        let running = self.running_ids(cx);
        self.node_cards()
            .iter()
            .filter(|card| running.contains(&card.id))
            .map(|card| (card.bounds, card.color))
            .collect()
    }

    /// The cards that glow: the running ones, unless the diagram's animation is off.
    pub(crate) fn glowing_cards(&self, cx: &App) -> Vec<(Rect, Option<Hsla>)> {
        if !self.drawn().settings.animation {
            return Vec::new();
        }
        self.running_cards(cx)
    }

    /// Whether the next frame must be asked for: something glows or flows, and neither the
    /// diagram nor the system turned animation off.
    pub(crate) fn wants_animation_frames(&self, cx: &App) -> bool {
        !self.glowing_cards(cx).is_empty() && !cx.reduce_motion()
    }

    /// Shows every node and subagent, zoomed in at most to 1. A diagram without nodes, or a view
    /// that has not been drawn yet, gets a finite viewport too.
    pub fn fit_to_window(&mut self, cx: &mut Context<Self>) {
        // Nodes moved just now have their subagents elsewhere than last drawn.
        self.sync_subagents(cx);
        let area = self.bounds.get().size;
        let nodes: Vec<Node> = self
            .canvas_nodes()
            .chain(self.subagent_nodes())
            .cloned()
            .collect();
        let viewport = fit(
            &nodes,
            Size {
                width: f32::from(area.width),
                height: f32::from(area.height),
            },
        );
        self.set_viewport(viewport, cx);
    }

    /// Lays the nodes out in columns by dependency with Archify's placement (see
    /// [`crate::layout`]), shows them all and saves the new positions.
    pub(crate) fn auto_layout(&mut self, cx: &mut Context<Self>) {
        self.edit(auto_place, cx);
        self.fit_to_window(cx);
    }

    /// Chooses how auto layout lines nodes up and lays them out at once, in one edit.
    pub(crate) fn line_up(&mut self, align: orchestrator::LayoutAlign, cx: &mut Context<Self>) {
        self.edit(
            |diagram| {
                diagram.settings.layout_align = align;
                auto_place(diagram);
            },
            cx,
        );
        self.fit_to_window(cx);
    }

    /// Every viewport change goes through here: it is normalised (a zoom of 0 or NaN would make
    /// [`geometry::to_world`] divide by it), drawn, and saved once it stays still.
    pub(crate) fn set_viewport(&mut self, viewport: Viewport, cx: &mut Context<Self>) {
        let viewport = sanitize_viewport(viewport);
        if viewport == self.diagram.viewport {
            return;
        }
        self.diagram.viewport = viewport;
        // A past run looked at is drawn through the same viewport.
        if let Some(viewing) = self.running.viewing.as_mut() {
            viewing.diagram.viewport = viewport;
        }
        self.schedule_save(cx);
        cx.notify();
    }

    /// Writes the diagram once nothing has changed for [`SAVE_DELAY`]. Each call restarts the
    /// wait. Called only by [`Self::set_viewport`] and [`Self::edit`].
    pub(crate) fn schedule_save(&mut self, cx: &mut Context<Self>) {
        self.pending_save = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DELAY).await;
            let Ok((store, id, unsaved)) = this.read_with(cx, |this, _| {
                (this.store.clone(), this.diagram.id.clone(), this.unsaved())
            }) else {
                return;
            };
            if unsaved.is_empty() {
                return;
            }
            let written = unsaved.clone();
            let saved = cx
                .background_spawn(async move { write_owned_fields(&store, &id, &unsaved) })
                .await;
            this.update(cx, |this, cx| this.finish_save(written, saved, cx))
                .ok();
        }));
    }

    /// A failed save leaves its changes unsaved, so closing the view or quitting tries again.
    fn finish_save(
        &mut self,
        written: Unsaved,
        saved: anyhow::Result<String>,
        cx: &mut Context<Self>,
    ) {
        self.pending_save = None;
        match saved {
            Ok(title) => {
                self.mark_written(written);
                #[cfg(test)]
                {
                    self.saves += 1;
                }
                if title != self.diagram.title {
                    self.diagram.title = title;
                    cx.emit(ItemEvent::UpdateTab);
                    cx.notify();
                }
                DiagramEvents::emit(
                    &self.diagram.id,
                    ChangeKind::Saved,
                    Some(cx.entity_id()),
                    cx,
                );
            }
            // Deleted from the panel: the tab is closing, there is nothing to report.
            Err(error) if is_missing(&error) => {}
            Err(error) => {
                let message = save_error_message(&error);
                if let Some(workspace) = self.workspace.as_ref().and_then(WeakEntity::upgrade) {
                    workspace.update(cx, |workspace, cx| {
                        workspace.show_toast(
                            Toast::new(NotificationId::unique::<Self>(), message.to_string())
                                .autohide(),
                            cx,
                        )
                    });
                }
                Err::<(), _>(error).log_err();
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn saves(&self) -> usize {
        self.saves
    }
}

impl Drop for DiagramView {
    fn drop(&mut self) {
        self.flush_pending_save();
    }
}

impl EventEmitter<ItemEvent> for DiagramView {}

impl Focusable for DiagramView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Item for DiagramView {
    type Event = ItemEvent;

    fn to_item_events(event: &ItemEvent, f: &mut dyn FnMut(ItemEvent)) {
        f(*event)
    }

    fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
        display_title(&self.diagram.title)
    }

    fn tab_icon(&self, _: &Window, _: &App) -> Option<Icon> {
        Some(Icon::new(IconName::ActivityWorkflow))
    }

    fn added_to_workspace(
        &mut self,
        workspace: &mut Workspace,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
        let workspace = Some(workspace.weak_handle());
        if self.workspace != workspace {
            self.workspace = workspace;
            // It opens files in the workspace it was made with; the next frame makes it again.
            self.running.activity = None;
        }
    }

    fn set_nav_history(&mut self, history: ItemNavHistory, _: &mut Window, _: &mut Context<Self>) {
        self.nav_history = Some(history);
    }

    fn deactivated(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(history) = &mut self.nav_history {
            history.push::<()>(None, None, cx);
        }
    }

    fn can_move_to_window(&self) -> bool {
        true
    }

    fn move_to_window(
        &mut self,
        _: Option<WorkspaceId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Option<Entity<Self>>> {
        self.pan = None;
        self.editing.gesture = None;
        self.editing.icon_grid = None;
        self.editing.picker = None;
        self.editing.context_menu = None;
        // Editors only work in the window they were made in. The next frame makes these again
        // from the diagram, which has all that was typed in them.
        self.editing.inspector = None;
        self.editing.loop_field = None;
        self.editing.wait_field = None;
        self.remake_schedule_fields(window, cx);
        self.remake_drawer_fields(window, cx);
        Task::ready(Some(cx.entity()))
    }
}

fn pixels(point: geometry::Point) -> gpui::Point<Pixels> {
    gpui::point(px(point.x), px(point.y))
}

/// Dots on every multiple of [`DOT_GAP`] in world units, so the grid moves with the viewport.
pub(crate) fn paint_dots(bounds: Bounds<Pixels>, view: &Viewport, color: Hsla, window: &mut Window) {
    let spacing = DOT_GAP * view.zoom;
    if spacing < MIN_DOT_SPACING {
        return;
    }
    let diameter = DOT_DIAMETER * view.zoom;
    let radius = diameter / 2.;
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    let mut y = view.y.rem_euclid(spacing);
    while y <= height + radius {
        let mut x = view.x.rem_euclid(spacing);
        while x <= width + radius {
            let origin = bounds.origin + point(px(x - radius), px(y - radius));
            window.paint_quad(
                fill(Bounds::new(origin, size(px(diameter), px(diameter))), color)
                    .corner_radii(px(radius)),
            );
            x += spacing;
        }
        y += spacing;
    }
}

/// Dots travelling along an edge into a running task, and how many of them.
const FLOW_DOTS: usize = 3;
const FLOW_DOT_DIAMETER: f32 = 6.;
/// Laps of the whole edge per second.
const FLOW_SPEED: f32 = 0.6;
/// The rings spreading out of a running card: how many at a time, how many leave per second,
/// how far they get, and how wide and opaque each one starts, fading to nothing on the way.
const RIPPLES: usize = 3;
const RIPPLE_SPEED: f32 = 0.6;
const RIPPLE_REACH: f32 = 12.;
const RIPPLE_WIDTH: f32 = 3.;
const RIPPLE_OPACITY: f32 = 0.7;

/// The clock of the animations, in seconds since the first frame drawn.
#[derive(Clone, Copy)]
pub(crate) struct Motion {
    phase: f32,
    /// Whether dots flow along the edges into running tasks. Off when the diagram's animation
    /// setting is off.
    flow: bool,
}

impl Motion {
    pub(crate) fn now(flow: bool) -> Self {
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        Self {
            flow,
            phase: START
                .get_or_init(std::time::Instant::now)
                .elapsed()
                .as_secs_f32(),
        }
    }
}

/// The edges, the selected one in the accent color, the glow of the cards that are running, and
/// the line of a connection being dragged (`preview`, in view coordinates).
pub(crate) fn paint_edges(
    bounds: Bounds<Pixels>,
    edges: &[EdgeShape],
    running_cards: &[(Rect, Option<Hsla>)],
    preview: Option<[geometry::Point; 4]>,
    zoom: f32,
    palette: &Palette,
    motion: Motion,
    window: &mut Window,
) {
    let at = |point: geometry::Point| bounds.origin + pixels(point);
    let stroke = |path: &EdgePath,
                  width: f32,
                  color: Hsla,
                  dash: Option<(f32, f32)>,
                  window: &mut Window| {
        let mut line = PathBuilder::stroke(px(width * zoom));
        if let Some((dash, gap)) = dash {
            line = line.dash_array(&[px(dash * zoom), px(gap * zoom)]);
        }
        match path {
            EdgePath::Bezier([start, control_a, control_b, end]) => {
                line.move_to(at(*start));
                line.cubic_bezier_to(at(*end), at(*control_a), at(*control_b));
            }
            EdgePath::Polyline(points) => {
                let mut points = points.iter();
                if let Some(start) = points.next() {
                    line.move_to(at(*start));
                }
                for point in points {
                    line.line_to(at(*point));
                }
            }
        }
        if let Ok(path) = line.build() {
            window.paint_path(path, color);
        }
    };
    for edge in edges {
        let (color, width) = if edge.selected || edge.active {
            (palette.edge_selected, EDGE_SELECTED_STROKE_WIDTH)
        } else if edge.failed {
            (palette.edge_failed, EDGE_STROKE_WIDTH)
        } else if edge.origin {
            (palette.edge.opacity(EDGE_ORIGIN_OPACITY), EDGE_STROKE_WIDTH)
        } else {
            (palette.edge, EDGE_STROKE_WIDTH)
        };
        stroke(&edge.path, width, color, edge.dash, window);
        let mut arrow = PathBuilder::fill();
        arrow.add_polygon(&edge.arrow.map(at), true);
        if let Ok(path) = arrow.build() {
            window.paint_path(path, color);
        }
        if edge.active && motion.flow {
            // Dots flowing from the source to the target, like xyflow's animated edges.
            let pieces = edge.path.pieces();
            let radius = FLOW_DOT_DIAMETER * zoom / 2.;
            for dot in 0..FLOW_DOTS {
                let fraction = (motion.phase * FLOW_SPEED + dot as f32 / FLOW_DOTS as f32).fract();
                if let Some(center) = edge_paths::point_along(&pieces, fraction) {
                    let origin = at(center) - gpui::point(px(radius), px(radius));
                    window.paint_quad(
                        fill(
                            Bounds::new(origin, size(px(radius * 2.), px(radius * 2.))),
                            palette.flow_dot,
                        )
                        .corner_radii(px(radius)),
                    );
                }
            }
        }
    }
    for (card, color) in running_cards {
        let color = color.unwrap_or(palette.flow_dot);
        for ripple in 0..RIPPLES {
            let travelled = (motion.phase * RIPPLE_SPEED + ripple as f32 / RIPPLES as f32).fract();
            let left = 1. - travelled;
            let grow = RIPPLE_REACH * travelled * zoom;
            let outer = Bounds::new(
                at(card.origin) - gpui::point(px(grow), px(grow)),
                size(
                    px(card.size.width + grow * 2.),
                    px(card.size.height + grow * 2.),
                ),
            );
            window.paint_quad(
                outline(
                    outer,
                    color.opacity(RIPPLE_OPACITY * left * left),
                    BorderStyle::Solid,
                )
                .corner_radii(px(NODE_CORNER_RADIUS * zoom + grow))
                .border_widths(px(RIPPLE_WIDTH * left * zoom)),
            );
        }
    }
    if let Some(curve) = preview {
        stroke(
            &EdgePath::Bezier(curve),
            EDGE_SELECTED_STROKE_WIDTH,
            palette.edge_selected,
            None,
            window,
        );
    }
}

/// The dashed border of the running cards, in each one's color or else the "Running" color,
/// drawn over them: the dashes travel clockwise at [`NODE_RUNNING_DASH_SPEED`] while `moving`,
/// else they stand still.
pub(crate) fn paint_running_borders(
    bounds: Bounds<Pixels>,
    cards: &[(Rect, Option<Hsla>)],
    zoom: f32,
    moving: bool,
    palette: &Palette,
    window: &mut Window,
) {
    let width = NODE_STATUS_BORDER_WIDTH * zoom;
    let phase = if moving {
        Motion::now(true).phase * NODE_RUNNING_DASH_SPEED * zoom
    } else {
        0.
    };
    for (card, color) in cards {
        let color = color.unwrap_or(palette.flow_dot);
        // The stroke is centered on the line, so the line is half a width inside the card.
        let inset = width / 2.;
        let line = Rect {
            origin: geometry::Point {
                x: card.origin.x + inset,
                y: card.origin.y + inset,
            },
            size: Size {
                width: card.size.width - width,
                height: card.size.height - width,
            },
        };
        let radius = (NODE_CORNER_RADIUS * zoom - inset).max(0.);
        for dash in geometry::dashed_outline(
            &line,
            radius,
            NODE_RUNNING_DASH * zoom,
            NODE_RUNNING_GAP * zoom,
            phase,
        ) {
            let mut points = dash.iter();
            let mut path = PathBuilder::stroke(px(width));
            if let Some(start) = points.next() {
                path.move_to(bounds.origin + pixels(*start));
            }
            for point in points {
                path.line_to(bounds.origin + pixels(*point));
            }
            if let Ok(path) = path.build() {
                window.paint_path(path, color);
            }
        }
    }
}

/// A round connection handle centered on one side of a card, drawn over the diagram (not inside
/// the card) at the point the hit tests use. Any handle starts a connection and receives one.
/// `active` is the handle the pointer is on or that a connection being dragged would land on.
/// The hover tooltip says what it is for.
fn render_handle(
    card: &NodeCard,
    zoom: f32,
    palette: &Palette,
    position: Position,
    active: bool,
) -> impl IntoElement {
    let hit = HANDLE_RADIUS * 2.;
    let diameter = HANDLE_DIAMETER * zoom * if active { 1.4 } else { 1. };
    let center = geometry::handle_point(
        &Rect {
            origin: card.bounds.origin,
            size: card.bounds.size,
        },
        position,
    );
    let (center_x, center_y) = (center.x, center.y);
    let (fill, border) = if active {
        (palette.flow_dot, palette.flow_dot)
    } else {
        (palette.handle_fill, palette.handle_border)
    };
    let tooltip: SharedString = t!("Drag to connect: the task you drop on runs after this one");
    let id = format!(
        "diagram-handle-{}-{}",
        card.id,
        match position {
            Position::Right => "out",
            Position::Left => "in",
            Position::Top => "top",
            Position::Bottom => "bottom",
        }
    );
    div()
        .id(SharedString::from(id.clone()))
        .debug_selector(move || id)
        .absolute()
        .left(px(center_x - hit / 2.))
        .top(px(center_y - hit / 2.))
        .size(px(hit))
        .flex()
        .items_center()
        .justify_center()
        .tooltip(Tooltip::text(tooltip))
        .child(
            div()
                .size(px(diameter))
                .rounded_full()
                .bg(fill)
                .border(px(HANDLE_BORDER_WIDTH * zoom))
                .border_color(border),
        )
}

/// Whether `card` was resized taller than a new node. A card of the default height or less
/// centers its icon and text; a taller one keeps them at the top, the icon level with the title,
/// and its prompt spans the card's whole width below them.
fn is_tall(card: &NodeCard, zoom: f32) -> bool {
    card.bounds.size.height / zoom > geometry::NODE_SIZE.height + 0.5
}

/// The height a card has for its text, in world units.
fn text_room(card: &NodeCard, zoom: f32) -> f32 {
    let border = NODE_SELECTED_BORDER_WIDTH.max(NODE_STATUS_BORDER_WIDTH);
    card.bounds.size.height / zoom - 2. * (NODE_PADDING + border)
}

/// How many of `lines` lines `line_height` high fit in `room`: a hair more than they take, so
/// that rounding does not drop one that fits exactly.
fn lines_in(room: f32, line_height: f32) -> usize {
    // A negative or NaN count casts to 0.
    ((room + 0.01) / line_height).floor() as usize
}

/// The font of a node's title.
fn title_font(cx: &App) -> gpui::Font {
    gpui::Font {
        weight: FontWeight::BOLD,
        ..theme::theme_settings(cx).ui_font(cx).clone()
    }
}

/// How many lines the title of `card` may take: two when they fit in it, as they do not in a
/// small card with a large font.
fn title_line_limit(card: &NodeCard, zoom: f32, text: &NodeText) -> usize {
    lines_in(text_room(card, zoom), text.title_line).clamp(1, 2)
}

/// How many lines the title of `card` takes. `mark_room` is kept free on its right.
fn title_line_count(
    card: &NodeCard,
    zoom: f32,
    mark_room: f32,
    text: &NodeText,
    cx: &App,
) -> usize {
    let tile = if card.icon.is_some() {
        NODE_ICON_TILE + NODE_PADDING
    } else {
        0.
    };
    let border = NODE_SELECTED_BORDER_WIDTH.max(NODE_STATUS_BORDER_WIDTH);
    // A little narrower than laid out: a title near the limit counts as two lines, so the
    // prompt stays inside the card.
    let width =
        card.bounds.size.width / zoom - 2. * (NODE_PADDING + border) - tile - mark_room - 2.;
    let mut wrapper = cx.text_system().line_wrapper(title_font(cx), px(text.title));
    let fragments = [gpui::LineFragment::text(&card.title)];
    let lines = wrapper.wrap_line(&fragments, px(width.max(1.))).count() + 1;
    lines.min(title_line_limit(card, zoom, text))
}

/// The size, in world units, at which a card shows all of its title (up to the two lines a title
/// gets) and its whole prompt. It grows down before it grows across: it keeps `width` (the
/// card's width now), or narrows to its longest line, and is as tall as the text wrapped at that
/// width. Only text too tall for the tallest card widens it, as little as it takes. Kept within
/// the resize limits, so a long prompt is still cut.
pub(crate) fn fitting_size(
    title: &str,
    prompt: &str,
    has_icon: bool,
    width: f32,
    window: &Window,
    cx: &App,
) -> geometry::Size {
    // The prompt as the card draws it, line breaks and all.
    let prompt = prompt_text(prompt);
    let prompt = prompt.as_ref();
    let text = NodeText::of(cx);
    let (title_style, prompt_style) = (
        (title_font(cx), px(text.title)),
        (theme::theme_settings(cx).ui_font(cx).clone(), px(text.small)),
    );
    // The width of the longest line, as it would be drawn on one line.
    let natural_width = |content: &str, (font, size): &(gpui::Font, Pixels)| -> f32 {
        content
            .lines()
            .map(|line| {
                let run = gpui::TextRun {
                    len: line.len(),
                    font: font.clone(),
                    color: gpui::black(),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                f32::from(
                    window
                        .text_system()
                        .shape_line(line.to_string().into(), *size, &[run], None)
                        .width,
                )
            })
            .fold(0., f32::max)
    };
    // How many lines `content` wraps to at `width`.
    let line_count = |content: &str, (font, size): &(gpui::Font, Pixels), width: f32| -> usize {
        let mut wrapper = cx.text_system().line_wrapper(font.clone(), *size);
        content
            .lines()
            .map(|line| {
                let fragments = [gpui::LineFragment::text(line)];
                wrapper.wrap_line(&fragments, px(width)).count() + 1
            })
            .sum()
    };
    let border = NODE_SELECTED_BORDER_WIDTH.max(NODE_STATUS_BORDER_WIDTH);
    let chrome = 2. * (NODE_PADDING + border);
    let tile = if has_icon {
        NODE_ICON_TILE + NODE_PADDING
    } else {
        0.
    };
    // A few pixels of slack: the measure and the layout round differently.
    const SLACK: f32 = 4.;
    // As wide as the longest line of the title or the prompt: wider shows nothing more.
    let widest = ((natural_width(title, &title_style) + tile)
        .max(natural_width(prompt, &prompt_style))
        + chrome
        + SLACK)
        .clamp(MIN_NODE_WIDTH, MAX_NODE_WIDTH);
    // The height the text takes at `width`, and whether the title gets by on two lines.
    let measure = |width: f32| -> (f32, bool) {
        let text_width = width - chrome - SLACK;
        let title_lines = line_count(title, &title_style, text_width - tile);
        let mut above = title_lines.clamp(1, 2) as f32 * text.title_line;
        if has_icon {
            above = above.max(NODE_ICON_TILE);
        }
        let prompt_lines = if prompt.is_empty() {
            0
        } else {
            line_count(prompt, &prompt_style, text_width)
        };
        let mut height = chrome + above + SLACK;
        if prompt_lines > 0 {
            height += NODE_TEXT_GAP + prompt_lines as f32 * text.small_line;
        }
        (height, title_lines <= 2)
    };
    let fits = |width: f32| {
        let (height, title_fits) = measure(width);
        height <= MAX_NODE_HEIGHT && title_fits
    };
    let mut width = width.clamp(MIN_NODE_WIDTH, widest);
    if !fits(width) {
        // The narrowest width it fits at, between the one it has and the widest it needs.
        let (mut narrow, mut wide) = (width, widest);
        while wide - narrow > 1. {
            let middle = (narrow + wide) / 2.;
            if fits(middle) {
                wide = middle;
            } else {
                narrow = middle;
            }
        }
        width = wide.ceil().min(widest);
    }
    geometry::Size {
        width,
        height: measure(width).0.clamp(MIN_NODE_HEIGHT, MAX_NODE_HEIGHT),
    }
}

/// How many lines of the prompt fit beside the icon tile, under the title, in a tall card.
fn prompt_lines_beside_tile(title_lines: usize, text: &NodeText) -> usize {
    let room = NODE_ICON_TILE - title_lines as f32 * text.title_line - NODE_TEXT_GAP;
    lines_in(room, text.small_line)
}

/// `prompt` cut after the first `lines` lines it takes at `wrap_width` in the card's prompt
/// font, counting each of its own lines and the lines each wraps to: the part beside the icon
/// tile, and the rest, which goes under the tile. All of it is the first part when it fits.
fn split_prompt(
    prompt: &SharedString,
    wrap_width: Pixels,
    font_size: Pixels,
    lines: usize,
    cx: &App,
) -> (SharedString, SharedString) {
    let cut_at = |ix: usize| match (prompt.get(..ix), prompt.get(ix..)) {
        (Some(beside), Some(below)) => (
            SharedString::from(beside.trim_end().to_string()),
            SharedString::from(below.trim_start().to_string()),
        ),
        _ => (SharedString::default(), prompt.clone()),
    };
    if lines == 0 {
        return (SharedString::default(), prompt.clone());
    }
    let font = theme::theme_settings(cx).ui_font(cx).clone();
    let mut wrapper = cx.text_system().line_wrapper(font, font_size);
    // The wrapper does not break at a line break, so each line of the prompt wraps on its own.
    let (mut taken, mut start) = (0, 0);
    for line in prompt.split('\n') {
        let fragments = [gpui::LineFragment::text(line)];
        let breaks: Vec<usize> = wrapper
            .wrap_line(&fragments, wrap_width)
            .map(|boundary| boundary.ix)
            .collect();
        let room = lines - taken;
        if breaks.len() >= room {
            return cut_at(start + breaks[room - 1]);
        }
        taken += breaks.len() + 1;
        start += line.len() + 1;
        if taken == lines {
            return cut_at(start.min(prompt.len()));
        }
    }
    (prompt.clone(), SharedString::default())
}

/// How many lines of the prompt fit in `card`: under the title beside the icon tile, or, in a
/// tall card, under the tile and the title. At least one, unless a title of two lines leaves no
/// room for it. `below` is the room, in world units, kept free at the bottom for the run's
/// badges.
fn prompt_line_count(
    card: &NodeCard,
    zoom: f32,
    below: f32,
    title_lines: usize,
    text: &NodeText,
) -> usize {
    let mut above = title_lines as f32 * text.title_line;
    if card.icon.is_some() && is_tall(card, zoom) {
        above = above.max(NODE_ICON_TILE);
    }
    let room = text_room(card, zoom) - below - above - NODE_TEXT_GAP;
    let least = if title_lines > 1 { 0 } else { 1 };
    lines_in(room, text.small_line).max(least)
}

/// The pointer over a node: an open hand ("you can drag this"), a closed one while a node is
/// being dragged.
pub(crate) fn card_cursor(gesture: &Option<Gesture>) -> CursorStyle {
    match gesture {
        Some(Gesture::MoveNode(_)) => CursorStyle::ClosedHand,
        _ => CursorStyle::OpenHand,
    }
}

impl DiagramView {
    /// The pointer over the nodes: a closed hand over the whole view while it is dragged by its
    /// background, else [`card_cursor`]. A node of a past run looked at cannot move: a click
    /// only shows it in the inspector, so it shows a pointing hand.
    pub(crate) fn grab_cursor(&self) -> CursorStyle {
        if self.pan.is_some_and(|pan| !pan.is_click()) {
            CursorStyle::ClosedHand
        } else if self.viewing() {
            CursorStyle::PointingHand
        } else {
            card_cursor(&self.editing.gesture)
        }
    }
}

pub(crate) fn render_card(
    card: &NodeCard,
    zoom: f32,
    selected: bool,
    run: Option<&NodeRun>,
    palette: &Palette,
    cx: &App,
) -> Div {
    let status = run.map(|run| run.status);
    let node_text = NodeText::of(cx);
    // The title keeps clear of the mark in the top right corner of a finished task.
    let has_mark = matches!(status, Some(NodeStatus::Done | NodeStatus::Failed));
    let mark_room = if has_mark {
        (NODE_MARK_INSET + NODE_MARK_SIZE + 2. * NODE_TEXT_GAP - NODE_PADDING).max(0.)
    } else {
        0.
    };
    let title_lines = title_line_count(card, zoom, mark_room, &node_text, cx);
    let colors = card_colors(card, palette);
    // The node's color is the border of a card at rest; a selection or a run status wins.
    let (mut border_color, border_width) = card_border(selected, status, colors.border, cx);
    if status == Some(NodeStatus::Running) {
        // A running card's border is the dashes [`paint_running_borders`] draws over it.
        border_color = gpui::transparent_black();
    }
    let border_width = border_width * zoom;
    let tile = card.icon.map(|icon| {
        div()
            .debug_selector(|| format!("diagram-node-icon-{}", card.id))
            .flex_none()
            .size(px(NODE_ICON_TILE * zoom))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(NODE_CORNER_RADIUS * zoom))
            .border(px(NODE_ICON_TILE_BORDER_WIDTH * zoom))
            .border_color(colors.tile_border)
            .bg(colors.tile_background)
            .child(
                Icon::new(icon)
                    .size(IconSize::Custom(rems_from_px(NODE_ICON_SIZE * zoom)))
                    .color(Color::Custom(colors.icon)),
            )
    });
    let prompt = |text: SharedString, lines: usize, selector: String| {
        // On a single line the prompt's own lines run on, so the ellipsis says more follows.
        let text = if lines <= 1 && text.contains('\n') {
            SharedString::from(
                text.lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .collect::<Vec<_>>()
                    .join(" "),
            )
        } else {
            text
        };
        (!text.is_empty() && lines > 0).then(|| {
            div()
                .debug_selector(move || selector)
                .w_full()
                // Shrinks, and clips, should the title take more room than `prompt_line_count`
                // guessed.
                .min_h_0()
                .overflow_hidden()
                .line_clamp(lines)
                .text_ellipsis()
                .text_size(px(node_text.small * zoom))
                .line_height(px(node_text.small_line * zoom))
                .text_color(palette.node_muted)
                .child(text)
        })
    };
    let tall = is_tall(card, zoom);
    let beside_lines = prompt_lines_beside_tile(title_lines, &node_text);
    // In a tall card the prompt starts beside the tile, under the title, and goes on under the
    // tile across the whole card.
    let (beside, below) = if tall && card.icon.is_some() && beside_lines > 0 {
        // A little narrower than laid out, so the part beside the tile is never cut short.
        let width = card.bounds.size.width
            - 2. * border_width
            - zoom * (3. * NODE_PADDING + NODE_ICON_TILE + 2.);
        split_prompt(
            &card.subtitle,
            px(width),
            px(node_text.small * zoom),
            beside_lines,
            cx,
        )
    } else {
        (SharedString::default(), card.subtitle.clone())
    };
    let beside = prompt(
        beside,
        beside_lines.max(1),
        format!("diagram-node-prompt-beside-{}", card.id),
    );
    // The badges sit in the bottom padding; what they need beyond it is kept free of text.
    let badge_room = if run.is_some_and(|run| !run.badges.is_empty()) {
        (NODE_BADGE_INSET + node_text.small_line - NODE_PADDING + NODE_TEXT_GAP).max(0.)
    } else {
        0.
    };
    let subtitle = prompt(
        below,
        prompt_line_count(card, zoom, badge_room, title_lines, &node_text),
        format!("diagram-node-prompt-{}", card.id),
    );
    let title = div()
        .debug_selector(|| format!("diagram-node-title-{}", card.id))
        .flex_none()
        .w_full()
        .pr(px(mark_room * zoom))
        .overflow_hidden()
        .line_clamp(title_line_limit(card, zoom, &node_text))
        .text_ellipsis()
        .font_weight(FontWeight::BOLD)
        .text_size(px(node_text.title * zoom))
        .line_height(px(node_text.title_line * zoom))
        .text_color(palette.node_text)
        .child(card.title.clone());
    let card_div = div()
        .debug_selector(|| format!("diagram-node-{}", card.id))
        .absolute()
        .left(px(card.bounds.origin.x))
        .top(px(card.bounds.origin.y))
        .w(px(card.bounds.size.width))
        .h(px(card.bounds.size.height))
        .p(px(NODE_PADDING * zoom))
        .pb(px((NODE_PADDING + badge_room) * zoom))
        .rounded(px(NODE_CORNER_RADIUS * zoom))
        .border(px(border_width))
        .border_color(border_color)
        .bg(colors.background);
    let card_div = if tall {
        card_div
            .flex()
            .flex_col()
            .gap(px(NODE_TEXT_GAP * zoom))
            .child(
                h_flex()
                    .flex_none()
                    .w_full()
                    .items_start()
                    .gap(px(NODE_PADDING * zoom))
                    .children(tile)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(NODE_TEXT_GAP * zoom))
                            .child(title)
                            .children(beside),
                    ),
            )
            .children(subtitle)
    } else {
        card_div
            .flex()
            .items_center()
            .gap(px(NODE_PADDING * zoom))
            .children(tile)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .max_h_full()
                    .gap(px(NODE_TEXT_GAP * zoom))
                    .child(title)
                    .children(subtitle),
            )
    };
    card_div
        .children(run.and_then(|run| render_corner_mark(&card.id, run, zoom, cx)))
        .children(run.map(|run| render_run_badges(&card.id, run, zoom, cx)))
}

/// The badges on the top left of a card's border: what the node is to the run (its coordinator,
/// its integrator, a node the coordinator added or a subagent, never two of them), then a clock
/// when it is timed. They are not children of the card, whose border, and the dashes of a running
/// one, are painted over its children: the canvas draws them after both.
pub(crate) fn render_card_badges(
    card: &NodeCard,
    zoom: f32,
    text: &NodeText,
    palette: &Palette,
) -> Option<Div> {
    let badge = |name: &str, height: f32| {
        let selector = format!("diagram-{name}-badge-{}", card.id);
        div()
            .debug_selector(move || selector)
            .flex_none()
            .h(px(height))
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .bg(palette.controls_background)
            .border(px(CONTROL_SEPARATOR_WIDTH))
            .border_color(palette.controls_separator)
    };
    let size = NODE_MARK_SIZE * zoom;
    let mark = |name: &str, icon: IconName| {
        badge(name, size).w(px(size)).child(
            Icon::new(icon)
                .size(IconSize::Custom(rems_from_px(size * 0.7)))
                .color(Color::Accent),
        )
    };
    let role = if card.coordinator {
        Some(mark("coordinator", IconName::Sparkle))
    } else if card.integrator {
        Some(mark("integrator", IconName::Combine))
    } else if card.subagent {
        Some(mark("subagent", IconName::AgentBot))
    } else if card.added {
        let height = text.small_line * zoom;
        Some(
            badge("added", height)
                .px(px(NODE_BADGE_GAP * zoom))
                .text_size(px(text.small * zoom))
                .text_color(palette.node_muted)
                .whitespace_nowrap()
                .child(t!("Added by coordinator")),
        )
    } else {
        None
    };
    let clock = card.timed.then(|| mark("timed", IconName::Clock));
    (role.is_some() || clock.is_some()).then(|| {
        div()
            .absolute()
            .left(px(card.bounds.origin.x + NODE_MARK_INSET * zoom))
            .top(px(card.bounds.origin.y - size / 2.))
            .h(px(size))
            .flex()
            .items_center()
            .gap(px(NODE_BADGE_GAP * zoom))
            .children(role)
            .children(clock)
    })
}

/// How long the arrow `edge` waits, on a pill over the middle of its `path` (in world units).
fn render_arrow_wait(
    edge: &Edge,
    path: &EdgePath,
    view: &Viewport,
    text: &NodeText,
    palette: &Palette,
) -> Option<Div> {
    let minutes = edge.wait_minutes.filter(|_| !edge.kind.is_loop())?;
    let middle = to_screen(view, edge_paths::point_along(&path.pieces(), 0.5)?);
    let zoom = view.zoom;
    let selector = format!("diagram-arrow-wait-{}-{}", edge.from, edge.to);
    let height = NODE_MARK_SIZE * zoom;
    let pill = div()
        .debug_selector(move || selector)
        .flex_none()
        .h(px(height))
        .px(px(NODE_BADGE_GAP * zoom))
        .flex()
        .items_center()
        .gap(px(NODE_BADGE_GAP / 2. * zoom))
        .rounded_full()
        .bg(palette.controls_background)
        .border(px(CONTROL_SEPARATOR_WIDTH))
        .border_color(palette.controls_separator)
        .text_size(px(text.small * zoom))
        .text_color(palette.node_text)
        .whitespace_nowrap()
        .child(
            Icon::new(IconName::Clock)
                .size(IconSize::Custom(rems_from_px(height * 0.7)))
                .color(Color::Accent),
        )
        .child(wait_label(minutes));
    // The pill is as wide as its text: a wider box around the point centers it.
    let room = ARROW_WAIT_ROOM * zoom;
    Some(
        div()
            .absolute()
            .left(px(middle.x - room / 2.))
            .top(px(middle.y - height / 2.))
            .w(px(room))
            .h(px(height))
            .flex()
            .justify_center()
            .child(pill),
    )
}

/// The square grip in the bottom right corner of a card that resizes it, drawn over the diagram
/// (not inside the card) where [`geometry::resize_grip_at`] hit tests.
fn render_resize_grip(card: &NodeCard, palette: &Palette) -> impl IntoElement {
    let grip = geometry::resize_grip_bounds(card.bounds.origin, card.bounds.size);
    let id = format!("diagram-resize-{}", card.id);
    div()
        .id(SharedString::from(id.clone()))
        .debug_selector(move || id)
        .absolute()
        .left(px(grip.origin.x))
        .top(px(grip.origin.y))
        .size(px(grip.size.width))
        .cursor_nwse_resize()
        .rounded_sm()
        .bg(palette.handle_fill)
        .border_1()
        .border_color(palette.handle_border)
}

/// Zoom in, zoom out and fit, as in xyflow's `Controls`. The panel occludes the diagram, so a
/// press on it neither pans nor clears the selection.
pub(crate) fn render_controls<V: 'static>(
    palette: &Palette,
    zoom_by: fn(&mut V, f32, &mut Context<V>),
    fit: fn(&mut V, &mut Context<V>),
    cx: &mut Context<V>,
) -> Div {
    let button = |id: &'static str,
                  icon: IconName,
                  last: bool,
                  cx: &mut Context<V>,
                  action: Box<dyn Fn(&mut V, &mut Context<V>)>| {
        div()
            .id(id)
            .debug_selector(move || id.into())
            .size(px(CONTROL_BUTTON_SIZE))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(|style| style.bg(palette.controls_hover))
            .when(!last, |button| {
                button
                    .border_b(px(CONTROL_SEPARATOR_WIDTH))
                    .border_color(palette.controls_separator)
            })
            .on_click(cx.listener(move |view, _, _, cx| action(view, cx)))
            .child(Icon::new(icon).size(IconSize::XSmall))
    };
    v_flex()
        .absolute()
        .left(px(CONTROLS_MARGIN))
        .bottom(px(CONTROLS_MARGIN))
        .occlude()
        .bg(palette.controls_background)
        .border(px(CONTROL_SEPARATOR_WIDTH))
        .border_color(palette.controls_separator)
        .child(button(
            "diagram-zoom-in",
            IconName::Plus,
            false,
            cx,
            Box::new(move |view, cx| zoom_by(view, ZOOM_STEP, cx)),
        ))
        .child(button(
            "diagram-zoom-out",
            IconName::Dash,
            false,
            cx,
            Box::new(move |view, cx| zoom_by(view, 1. / ZOOM_STEP, cx)),
        ))
        .child(button(
            "diagram-fit",
            IconName::Maximize,
            true,
            cx,
            Box::new(fit),
        ))
}

impl Render for DiagramView {
    /// The diagram, under it the results drawer while it is open, and beside both the sidebar
    /// with the settings or an inspector: the diagram shrinks to make room, so what floats over
    /// it stays in sight.
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_added_nodes(cx);
        self.sync_drawer(window, cx);
        self.sync_run_files(cx);
        self.sync_result_markdown(cx);
        self.sync_activity(cx);
        self.sync_subagents(cx);
        self.sync_sidebar();
        let diagram = self.render_diagram(window, cx);
        let palette = palette_with(&self.drawn().settings, Palette::from_theme(cx));
        let drawer = self.render_drawer(&palette, window, cx);
        let sidebar = self.render_sidebar(&palette, window, cx);
        div()
            .key_context("DiagramView")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::key_down))
            .flex()
            .size_full()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(diagram)
                    .children(drawer),
            )
            .children(sidebar)
    }
}

impl DiagramView {
    fn render_diagram(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        self.sync_inspector(window, cx);
        self.sync_schedule(window, cx);
        self.sync_loop_field(window, cx);
        self.sync_wait_field(window, cx);
        self.sync_follow(cx);
        self.sync_changed_files(cx);
        self.sync_feed(window, cx);
        self.sync_clock(cx);
        let palette = palette_with(&self.drawn().settings, Palette::from_theme(cx));
        let root = div()
            .w_full()
            .flex_1()
            .min_h_0()
            .relative()
            .overflow_hidden()
            .bg(palette.background)
            .on_mouse_down(MouseButton::Right, cx.listener(Self::open_context_menu))
            .children(self.render_context_menu());
        if self.viewing() {
            // Nothing can be added while a past run is looked at.
            self.editing.ask_coordinator = None;
        }
        let ask_coordinator = self.render_ask_coordinator(&palette, cx);
        if self.drawn().nodes.is_empty() {
            // Measured here too, so "Add node" knows where the middle of the view is.
            let drawn_at = self.bounds.clone();
            let measure = canvas(move |bounds, _, _| drawn_at.set(bounds), |_, _, _, _| {})
                .absolute()
                .size_full();
            // "Add node" over the hint, where the eye goes; the toolbar leaves it out.
            let add_node = (!self.viewing()).then(|| {
                div()
                    .debug_selector(|| "diagram-empty-add-node".into())
                    .child(
                        Button::new("diagram-empty-add-node", t!("Add node"))
                            .style(ButtonStyle::Filled)
                            .start_icon(Icon::new(IconName::Plus).size(IconSize::Small))
                            .on_click(cx.listener(|view, _, _, cx| view.add_node(cx))),
                    )
            });
            return root
                .child(measure)
                .child(
                    v_flex()
                        .size_full()
                        .items_center()
                        .justify_center()
                        .gap_2()
                        .children(add_node)
                        .child(
                            div()
                                .debug_selector(|| "diagram-empty-hint".into())
                                .child(Label::new(empty_hint()).color(Color::Muted)),
                        ),
                )
                .child(self.render_side(&palette, cx))
                .children(ask_coordinator);
        }

        let view = self.diagram.viewport;
        let mut cache = std::mem::take(&mut self.edge_paths);
        let paths = cache.paths(&self.shown_diagram());
        self.edge_paths = cache;
        let running_ids = self.running_ids(cx);
        let failed_ids: Vec<String> = self
            .canvas_nodes()
            .filter(|node| {
                self.node_run(&node.id, cx)
                    .is_some_and(|run| run.status == NodeStatus::Failed)
            })
            .map(|node| node.id.clone())
            .collect();
        // The light arrows between the coordinator and the tasks it added, as the run drew them
        // (see [`orchestrator::Diagram::place_added`]): coordinator, task, and which way it points.
        let origins: Vec<(String, String, OriginDirection)> = self
            .run_handle()
            .map(|handle| {
                let run = handle.run(cx);
                run.added_by
                    .iter()
                    .filter(|(task, _)| self.is_added(task, cx))
                    .map(|(task, coordinator)| {
                        let ended = run.states.get(task).is_some_and(|state| {
                            matches!(
                                state.status,
                                orchestrator::Status::Done | orchestrator::Status::Failed
                            )
                        });
                        let direction = if ended {
                            OriginDirection::BackToCoordinator
                        } else {
                            OriginDirection::ToTask
                        };
                        (coordinator.clone(), task.clone(), direction)
                    })
                    .collect()
            })
            .unwrap_or_default();
        let origin_direction = |edge: &Edge| {
            if !matches!(edge.kind, orchestrator::EdgeKind::AfterFinish) {
                return None;
            }
            origins
                .iter()
                .find(|(from, to, _)| *from == edge.from && *to == edge.to)
                .map(|(_, _, direction)| *direction)
        };
        let mut edges = edge_shapes(
            &paths,
            &view,
            self.selection(),
            &|edge| {
                let target = match origin_direction(edge) {
                    Some(OriginDirection::BackToCoordinator) => &edge.from,
                    Some(OriginDirection::ToTask) | None => &edge.to,
                };
                // Nothing came back along a loop yet while its first round runs.
                let goes_round = !edge.kind.is_loop()
                    || self.run_handle().is_some_and(|handle| {
                        handle
                            .run(cx)
                            .loop_feedback(&edge.to)
                            .is_some_and(|(from, ..)| from == edge.from)
                    });
                goes_round && running_ids.contains(target)
            },
            &|id| failed_ids.iter().any(|failed| failed == id),
            &origin_direction,
        );
        let mut running_cards = self.glowing_cards(cx);
        let mut animating = self.wants_animation_frames(cx);
        let (subagent_dashes, subagent_cards, subagent_badges) =
            match self.render_subagents(&view, &palette, cx) {
                Some(layer) => {
                    edges.extend(layer.edges);
                    // One can go on in the background after its task has ended.
                    if self.drawn().settings.animation && !layer.running.is_empty() {
                        running_cards.extend(layer.running.iter().copied());
                        animating = !cx.reduce_motion();
                    }
                    (layer.running, layer.cards, layer.badges)
                }
                None => Default::default(),
            };
        // The nodes the run added are drawn beneath the diagram's own, their running borders
        // too (see [`Self::shown_diagram`]).
        let beneath = |id: &str| self.running.added.nodes.iter().any(|node| node.id == id);
        let (added_dashes, dashed_cards): (Vec<_>, Vec<_>) = self
            .node_cards()
            .into_iter()
            .filter(|card| running_ids.contains(&card.id))
            .partition(|card| beneath(&card.id));
        let (added_dashes, dashed_cards): (Vec<_>, Vec<_>) = (
            added_dashes
                .into_iter()
                .map(|card| (card.bounds, card.color))
                .collect(),
            dashed_cards
                .into_iter()
                .map(|card| (card.bounds, card.color))
                .collect(),
        );
        let flow = self.drawn().settings.animation;
        let preview = self.connection_preview();
        let drawn_at = self.bounds.clone();
        let this = cx.entity().downgrade();
        let background = canvas(
            move |bounds, _, _| drawn_at.set(bounds),
            move |bounds, _, window, _| {
                paint_dots(bounds, &view, palette.dot, window);
                paint_edges(
                    bounds,
                    &edges,
                    &running_cards,
                    preview,
                    view.zoom,
                    &palette,
                    Motion::now(flow),
                    window,
                );
                if animating {
                    window.request_animation_frame();
                }
                // A pan follows the pointer and ends on release even outside the view.
                let moving = this.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble {
                        moving.update(cx, |view, cx| view.drag(event, cx)).ok();
                    }
                });
                let releasing = this.clone();
                window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble && event.button == MouseButton::Left {
                        releasing
                            .update(cx, |view, cx| view.release(event.position, cx))
                            .ok();
                    }
                });
            },
        )
        .size_full();
        let zoom = view.zoom;
        let borders = |cards: Vec<(Rect, Option<Hsla>)>| {
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _| {
                    paint_running_borders(bounds, &cards, zoom, animating, &palette, window)
                },
            )
            .absolute()
            .size_full()
        };
        let subagent_borders = borders(subagent_dashes);
        let added_borders = borders(added_dashes);
        let running_borders = borders(dashed_cards);
        let node_text = NodeText::of(cx);
        let arrow_waits: Vec<Div> = paths
            .iter()
            .filter_map(|(edge, path)| render_arrow_wait(edge, path, &view, &node_text, &palette))
            .collect();
        let card_cursor = self.grab_cursor();
        let mut added_badges = Vec::new();
        let mut badges = Vec::new();
        let (added_cards, cards): (Vec<_>, Vec<_>) = self
            .node_cards()
            .iter()
            .map(|card| {
                let selected = self.selected() == Some(card.id.as_str());
                let run = self
                    .node_run(&card.id, cx)
                    .or_else(|| self.planned_start(&card.id));
                let card = NodeCard {
                    added: self.is_added(&card.id, cx),
                    ..card.clone()
                };
                // A node the run added is only picked, as in a past run looked at.
                let cursor = if card.added && card_cursor != CursorStyle::ClosedHand {
                    CursorStyle::PointingHand
                } else {
                    card_cursor
                };
                let rendered = render_card(&card, view.zoom, selected, run.as_ref(), &palette, cx)
                    .cursor(cursor);
                let beneath = beneath(&card.id);
                let badge = render_card_badges(&card, view.zoom, &node_text, &palette);
                if beneath {
                    added_badges.extend(badge);
                } else {
                    badges.extend(badge);
                }
                (beneath, rendered)
            })
            .partition(|(beneath, _)| *beneath);
        let added_cards: Vec<Div> = added_cards.into_iter().map(|(_, card)| card).collect();
        let cards: Vec<Div> = cards.into_iter().map(|(_, card)| card).collect();
        // Handles show only where they can be used: at the edge the pointer is at, or, while a
        // connection is dragged, on the node it comes from and on every node it could land on.
        let connecting_from = match &self.editing.gesture {
            Some(Gesture::Connect { from, side, .. }) => Some((from.as_str(), *side)),
            _ => None,
        };
        // The handle a connection being dragged would land on: the one under the pointer.
        let landing = match &self.editing.gesture {
            Some(Gesture::Connect { cursor, .. }) => {
                geometry::handle_at(&self.diagram, &view, *cursor)
            }
            _ => None,
        };
        let hover = match &self.editing.gesture {
            Some(Gesture::MoveNode(_) | Gesture::ResizeNode(_)) => None,
            _ => self.editing.hover.clone(),
        };
        // The grip shows on the selected node, on the one the pointer is in the corner of, and
        // on the one being resized.
        let resizing = match &self.editing.gesture {
            Some(Gesture::ResizeNode(resize)) => Some(resize.id.as_str()),
            _ => None,
        };
        let grip_cards = self.node_cards();
        let grips: Vec<_> = grip_cards
            .iter()
            .filter(|card| !self.viewing() && !self.is_added(&card.id, cx))
            .filter(|card| {
                resizing == Some(card.id.as_str())
                    || (resizing.is_none()
                        && (self.selected() == Some(card.id.as_str())
                            || self.editing.grip_hover.as_deref() == Some(card.id.as_str())))
            })
            .map(|card| render_resize_grip(card, &palette))
            .collect();
        let all_cards = self.node_cards();
        let handles: Vec<_> = all_cards
            .iter()
            // Nothing connects to or from a node the run added.
            .filter(|card| !self.is_added(&card.id, cx))
            .flat_map(|card| {
                // Which sides of this card show a handle, and which of them is highlighted.
                let shown: Vec<(Position, bool)> = match connecting_from {
                    Some((from, side)) if card.id == from => vec![(side, true)],
                    Some(_) => [
                        Position::Left,
                        Position::Right,
                        Position::Top,
                        Position::Bottom,
                    ]
                    .into_iter()
                    .map(|side| (side, landing == Some((card.id.clone(), side))))
                    .collect(),
                    None => hover
                        .iter()
                        .filter(|(id, _)| *id == card.id)
                        .map(|(_, side)| (*side, false))
                        .collect(),
                };
                shown
                    .into_iter()
                    .map(|(side, active)| render_handle(card, view.zoom, &palette, side, active))
                    .collect::<Vec<_>>()
            })
            .collect();

        // While a node is dragged the pointer can outrun its card for a frame: the whole view
        // keeps the closed hand too, as it does while the view itself is dragged.
        let root = if card_cursor == CursorStyle::ClosedHand {
            root.cursor(CursorStyle::ClosedHand)
        } else {
            root
        };
        root.on_mouse_down(MouseButton::Left, cx.listener(Self::press))
            .on_scroll_wheel(cx.listener(Self::scroll))
            .on_pinch(cx.listener(|this, event, _, cx| this.pinch(event, cx)))
            .child(
                div()
                    .debug_selector(|| "diagram-canvas".into())
                    .absolute()
                    .size_full()
                    .child(background),
            )
            .children(arrow_waits)
            .children(subagent_cards)
            .child(subagent_borders)
            .children(subagent_badges)
            .children(added_cards)
            .child(added_borders)
            .children(added_badges)
            .children(cards)
            .child(running_borders)
            .children(badges)
            .children(handles)
            .children(grips)
            .child(render_controls(
                &palette,
                Self::zoom_by,
                Self::fit_to_window,
                cx,
            ))
            .children(self.render_feed(&palette, cx))
            .children(self.render_run_status(&palette, cx))
            .children(self.render_minimap(&palette, cx))
            .child(self.render_side(&palette, cx))
            .children(ask_coordinator)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use gpui::{Modifiers, TestAppContext, VisualTestContext};
    use std::path::PathBuf;

    pub(crate) fn init(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings = settings::SettingsStore::test(cx);
            cx.set_global(settings);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });
    }

    /// A store on a directory that does not exist. Nothing is ever written there: a save first
    /// loads the diagram's file, which is missing.
    fn store() -> DiagramStore {
        DiagramStore::new(PathBuf::from("diagrams-these-tests-never-write"))
    }

    fn open(
        diagram: Diagram,
        cx: &mut TestAppContext,
    ) -> (Entity<DiagramView>, &mut VisualTestContext) {
        init(cx);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store(), cx));
        cx.run_until_parked();
        (view, cx)
    }

    #[gpui::test]
    async fn an_empty_diagram_renders_a_hint_instead_of_a_canvas(cx: &mut TestAppContext) {
        let (_, cx) = open(Diagram::new("Empty"), cx);

        assert!(
            cx.debug_bounds("diagram-empty-hint").is_some(),
            "the hint is drawn"
        );
        assert!(
            cx.debug_bounds("diagram-canvas").is_none(),
            "no canvas is drawn"
        );
        assert_eq!(
            empty_hint().as_ref(),
            "This agent workflow has no tasks yet."
        );

        // "Add node" sits over the hint; the toolbar has nothing to run, add, fit or lay out.
        let add = cx
            .debug_bounds("diagram-empty-add-node")
            .expect("the add button");
        let hint = cx.debug_bounds("diagram-empty-hint").unwrap();
        assert!(add.bottom() <= hint.top(), "{add:?} over {hint:?}");
        for hidden in [
            "diagram-run",
            "diagram-add-node",
            "diagram-fit-view",
            "diagram-auto-layout",
        ] {
            assert!(cx.debug_bounds(hidden).is_none(), "{hidden} is hidden");
        }
        assert!(cx.debug_bounds("diagram-settings-button").is_some());
    }

    #[gpui::test]
    async fn a_diagram_with_three_nodes_renders_three_cards_with_their_titles(
        cx: &mut TestAppContext,
    ) {
        let mut diagram = Diagram::new("Release");
        let plan = diagram.add_node("Plan", 0., 0.);
        let build = diagram.add_node("Build", 300., 0.);
        let ship = diagram.add_node("Ship", 600., 120.);
        diagram.connect(&plan, &build).unwrap();
        diagram.connect(&build, &ship).unwrap();
        let (view, cx) = open(diagram, cx);

        let cards = view.read_with(cx, |view, _| view.node_cards());
        let titles: Vec<&str> = cards.iter().map(|card| card.title.as_ref()).collect();
        assert_eq!(titles, ["Plan", "Build", "Ship"]);
        assert_eq!(
            cards
                .iter()
                .map(|card| card.id.as_str())
                .collect::<Vec<_>>(),
            ["plan", "build", "ship"]
        );

        assert!(
            cx.debug_bounds("diagram-canvas").is_some(),
            "the canvas is drawn"
        );
        assert!(cx.debug_bounds("diagram-empty-hint").is_none(), "no hint");
        for selector in [
            "diagram-node-plan",
            "diagram-node-build",
            "diagram-node-ship",
        ] {
            let bounds = cx
                .debug_bounds(selector)
                .unwrap_or_else(|| panic!("{selector} is drawn"));
            assert_eq!(bounds.size.width, px(240.), "{selector}");
            assert_eq!(bounds.size.height, px(88.), "{selector}");
        }
        let ship = cx.debug_bounds("diagram-node-ship").unwrap();
        assert_eq!((ship.origin.x, ship.origin.y), (px(600.), px(120.)));
    }

    #[gpui::test]
    fn the_tab_shows_the_diagram_title(cx: &mut TestAppContext) {
        init(cx);
        let view = cx.new(|cx| DiagramView::new(Diagram::new("Nightly release"), store(), cx));

        let title = view.read_with(cx, |view, cx| view.tab_content_text(0, cx));

        assert_eq!(title.as_ref(), "Nightly release");
    }

    #[gpui::test]
    fn a_corrupt_viewport_is_replaced_by_the_default(cx: &mut TestAppContext) {
        init(cx);
        let opened_with = |viewport: Viewport, cx: &mut TestAppContext| {
            let mut diagram = Diagram::new("Corrupt");
            diagram.viewport = viewport;
            let view = cx.new(|cx| DiagramView::new(diagram, store(), cx));
            view.read_with(cx, |view, _| view.viewport())
        };
        let at = |x: f32, y: f32, zoom: f32| Viewport { x, y, zoom };

        for zoom in [0., -1., f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(
                opened_with(at(5., 7., zoom), cx),
                Viewport::default(),
                "zoom {zoom}"
            );
        }
        for (x, y) in [(f32::NAN, 7.), (5., f32::INFINITY)] {
            assert_eq!(
                opened_with(at(x, y, 1.5), cx),
                Viewport::default(),
                "pan {x}, {y}"
            );
        }
        assert_eq!(opened_with(at(5., 7., 10.), cx), at(5., 7., 3.));
        assert_eq!(opened_with(at(5., 7., 0.05), cx), at(5., 7., 0.2));
        assert_eq!(opened_with(at(5., 7., 1.5), cx), at(5., 7., 1.5));
    }

    #[gpui::test]
    fn a_corrupt_viewport_applied_to_an_open_view_is_normalised(cx: &mut TestAppContext) {
        init(cx);
        let view = cx.new(|cx| DiagramView::new(Diagram::new("Open"), store(), cx));
        let applied = |viewport: Viewport, cx: &mut TestAppContext| {
            view.update(cx, |view, cx| {
                view.set_viewport(viewport, cx);
                view.viewport()
            })
        };
        let at = |x: f32, y: f32, zoom: f32| Viewport { x, y, zoom };

        for zoom in [0., f32::NAN, f32::INFINITY] {
            assert_eq!(applied(at(5., 7., zoom), cx), Viewport::default(), "{zoom}");
        }
        assert_eq!(applied(at(f32::NAN, 7., 1.), cx), Viewport::default());
        assert_eq!(applied(at(5., 7., 10.), cx), at(5., 7., MAX_ZOOM));
        assert_eq!(applied(at(5., 7., 0.01), cx), at(5., 7., MIN_ZOOM));
    }

    #[gpui::test]
    fn a_node_at_a_position_that_is_not_finite_opens_at_the_origin_and_saves_cleanly(
        cx: &mut TestAppContext,
    ) {
        init(cx);
        let directory = tempfile::tempdir().unwrap();
        let store = DiagramStore::new(directory.path().to_path_buf());
        // serde_json reads 1e39 as an f32 infinity, and would write it back as `null`, which
        // no longer loads.
        std::fs::write(
            directory.path().join("far.json"),
            r#"{"id": "far", "title": "Far", "nodes": [
                {"id": "a", "x": 1e39, "y": -1e39},
                {"id": "b", "x": 5, "y": 6}
            ]}"#,
        )
        .unwrap();
        let mut diagram = store.load("far").unwrap();
        assert!(diagram.nodes[0].x.is_infinite());
        diagram.nodes[1].y = f32::NAN;

        let view = cx.new(|cx| DiagramView::new(diagram, store, cx));
        let positions = |cx: &mut TestAppContext| {
            view.read_with(cx, |view, _| {
                view.diagram
                    .nodes
                    .iter()
                    .map(|node| (node.x, node.y))
                    .collect::<Vec<_>>()
            })
        };
        assert_eq!(positions(cx), [(0., 0.), (5., 0.)]);

        view.update(cx, |view, cx| {
            view.edit(|diagram| diagram.add_node("C", 10., 10.), cx)
        });
        settle(cx);
        let reloaded = on_disk(&directory, "far");
        assert_eq!(reloaded.nodes.len(), 3);
        assert_eq!((reloaded.nodes[0].x, reloaded.nodes[0].y), (0., 0.));
    }

    #[test]
    fn the_drawn_node_size_is_the_size_auto_layout_spaces_for() {
        assert_eq!(geometry::NODE_SIZE.width, orchestrator::diagram::NODE_WIDTH);
        assert_eq!(
            geometry::NODE_SIZE.height,
            orchestrator::diagram::NODE_HEIGHT
        );
    }

    /// A store in a fresh directory, holding `diagram`, for tests that let a save happen.
    pub(crate) fn saved(diagram: &Diagram) -> (tempfile::TempDir, DiagramStore) {
        let directory = tempfile::tempdir().unwrap();
        let store = DiagramStore::new(directory.path().to_path_buf());
        store.save(diagram).unwrap();
        (directory, store)
    }

    /// "plan" at the origin and "build" to its lower right, both drawn at zoom 1.
    pub(crate) fn two_nodes() -> Diagram {
        let mut diagram = Diagram::new("Interaction");
        let plan = diagram.add_node("Plan", 0., 0.);
        let build = diagram.add_node("Build", 400., 200.);
        diagram.connect(&plan, &build).unwrap();
        diagram
    }

    pub(crate) fn at(x: f32, y: f32) -> gpui::Point<Pixels> {
        point(px(x), px(y))
    }

    /// A point on the background, away from every node and the controls.
    pub(crate) const BACKGROUND: (f32, f32) = (300., 400.);

    pub(crate) fn scroll(
        position: gpui::Point<Pixels>,
        dx: f32,
        dy: f32,
        modifiers: gpui::Modifiers,
    ) -> gpui::ScrollWheelEvent {
        gpui::ScrollWheelEvent {
            position,
            delta: gpui::ScrollDelta::Pixels(point(px(dx), px(dy))),
            modifiers,
            ..Default::default()
        }
    }

    #[gpui::test]
    async fn fit_on_a_diagram_with_one_node_and_on_none_does_not_produce_nan(
        cx: &mut TestAppContext,
    ) {
        init(cx);
        let finite = |viewport: Viewport| {
            viewport.x.is_finite() && viewport.y.is_finite() && viewport.zoom.is_finite()
        };

        // Not drawn yet, so the view has no size.
        let mut lone = Diagram::new("Lone");
        lone.add_node("Only", 500., 300.);
        let unsized_view = cx.new(|cx| DiagramView::new(lone.clone(), store(), cx));
        let fitted = unsized_view.update(cx, |view, cx| {
            view.fit_to_window(cx);
            view.viewport()
        });
        assert!(finite(fitted), "{fitted:?}");

        let empty = cx.new(|cx| DiagramView::new(Diagram::new("Empty"), store(), cx));
        let fitted = empty.update(cx, |view, cx| {
            view.fit_to_window(cx);
            view.viewport()
        });
        assert!(finite(fitted), "{fitted:?}");
        assert_eq!(fitted, Viewport::default());

        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(lone, store(), cx));
        cx.run_until_parked();
        let fitted = view.update(cx, |view, cx| {
            view.fit_to_window(cx);
            view.viewport()
        });
        cx.run_until_parked();
        assert!(finite(fitted), "{fitted:?}");
        assert!(fitted.zoom <= 1., "{fitted:?}");
        // The lone node sits in the middle of the view.
        let area = cx.debug_bounds("diagram-canvas").unwrap();
        let card = cx.debug_bounds("diagram-node-only").unwrap();
        assert!(
            (card.center().x - area.center().x).abs() <= px(1.),
            "{card:?} in {area:?}"
        );
        assert!(
            (card.center().y - area.center().y).abs() <= px(1.),
            "{card:?} in {area:?}"
        );
    }

    #[gpui::test]
    async fn the_viewport_is_saved_once_after_a_burst_of_pans(cx: &mut TestAppContext) {
        use crate::interaction::SAVE_DELAY;
        use std::time::Duration;

        let diagram = two_nodes();
        let id = diagram.id.clone();
        let (_directory, store) = saved(&diagram);
        let disk = DiagramStore::new(_directory.path().to_path_buf());
        init(cx);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        cx.run_until_parked();
        let saves = |cx: &mut VisualTestContext| view.read_with(cx, |view, _| view.saves());
        let (x, y) = BACKGROUND;
        let step = Duration::from_millis(300);

        for _ in 0..3 {
            cx.simulate_event(scroll(at(x, y), 10., 5., gpui::Modifiers::none()));
            cx.executor().advance_clock(step);
            cx.run_until_parked();
        }
        assert_eq!(saves(cx), 0, "every pan restarts the delay");
        assert_eq!(disk.load(&id).unwrap().viewport, Viewport::default());

        // Just short of the delay after the last pan.
        cx.executor()
            .advance_clock(SAVE_DELAY - step - Duration::from_millis(1));
        cx.run_until_parked();
        assert_eq!(saves(cx), 0);

        cx.executor().advance_clock(Duration::from_millis(2));
        cx.run_until_parked();
        assert_eq!(saves(cx), 1);
        let shown = view.read_with(cx, |view, _| view.viewport());
        assert_eq!(
            shown,
            Viewport {
                x: 30.,
                y: 15.,
                zoom: 1.
            }
        );
        assert_eq!(disk.load(&id).unwrap().viewport, shown);

        cx.executor().advance_clock(SAVE_DELAY * 4);
        cx.run_until_parked();
        assert_eq!(saves(cx), 1, "nothing changed since");
    }

    /// Opens `diagram` in a view without a window, applies `change`, drops the view before the
    /// save delay has passed, and returns the diagram as shown and as on disk.
    fn closed_right_after(
        diagram: Diagram,
        change: impl FnOnce(&mut DiagramView, &mut Context<DiagramView>),
        cx: &mut TestAppContext,
    ) -> (Diagram, Diagram) {
        init(cx);
        let id = diagram.id.clone();
        let (directory, store) = saved(&diagram);
        let view = cx.new(|cx| DiagramView::new(diagram, store, cx));
        let shown = view.update(cx, |view, cx| {
            change(view, cx);
            view.diagram.clone()
        });
        drop(view);
        cx.update(|_| {});
        cx.run_until_parked();
        let on_disk = DiagramStore::new(directory.path().to_path_buf())
            .load(&id)
            .unwrap();
        (shown, on_disk)
    }

    #[gpui::test]
    fn a_pan_pending_when_the_view_closes_is_written_at_once(cx: &mut TestAppContext) {
        let moved = Viewport {
            x: 70.,
            y: -30.,
            zoom: 1.5,
        };
        let (shown, on_disk) =
            closed_right_after(two_nodes(), |view, cx| view.set_viewport(moved, cx), cx);
        assert_eq!(shown.viewport, moved);
        assert_eq!(on_disk.viewport, moved);
    }

    #[gpui::test]
    fn an_auto_layout_pending_when_the_view_closes_is_written_at_once(cx: &mut TestAppContext) {
        let mut diagram = two_nodes();
        for node in &mut diagram.nodes {
            node.x = 0.;
            node.y = 0.;
        }
        let (shown, on_disk) = closed_right_after(diagram, |view, cx| view.auto_layout(cx), cx);
        assert_ne!(shown.nodes[0].x, shown.nodes[1].x, "laid out");
        assert_eq!(on_disk.nodes, shown.nodes);
    }

    #[gpui::test]
    async fn saving_keeps_a_title_renamed_from_the_panel(cx: &mut TestAppContext) {
        let diagram = two_nodes();
        let id = diagram.id.clone();
        let (directory, store) = saved(&diagram);
        let disk = DiagramStore::new(directory.path().to_path_buf());
        init(cx);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        cx.run_until_parked();

        disk.rename(&id, "Renamed").unwrap();
        let (x, y) = BACKGROUND;
        cx.simulate_event(scroll(at(x, y), 10., 5., gpui::Modifiers::none()));
        cx.executor().advance_clock(crate::interaction::SAVE_DELAY);
        cx.run_until_parked();

        let on_disk = disk.load(&id).unwrap();
        assert_eq!(on_disk.title, "Renamed");
        assert_eq!(on_disk.viewport.x, 10.);
        let tab = view.read_with(cx, |view, cx| view.tab_content_text(0, cx));
        assert_eq!(tab.as_ref(), "Renamed");
    }

    /// Two views of one diagram, each with its own store on the same directory, as two project
    /// windows have.
    fn two_views(
        diagram: &Diagram,
        cx: &mut TestAppContext,
    ) -> (tempfile::TempDir, Entity<DiagramView>, Entity<DiagramView>) {
        init(cx);
        let (directory, store) = saved(diagram);
        let other = DiagramStore::new(directory.path().to_path_buf());
        let a = cx.new(|cx| DiagramView::new(diagram.clone(), store, cx));
        let b = cx.new(|cx| DiagramView::new(diagram.clone(), other, cx));
        (directory, a, b)
    }

    /// Lets every waiting save happen.
    fn settle(cx: &mut TestAppContext) {
        cx.executor()
            .advance_clock(crate::interaction::SAVE_DELAY * 2);
        cx.run_until_parked();
    }

    fn on_disk(directory: &tempfile::TempDir, id: &str) -> Diagram {
        DiagramStore::new(directory.path().to_path_buf())
            .load(id)
            .unwrap()
    }

    fn titles(nodes: &[orchestrator::Node]) -> Vec<String> {
        nodes.iter().map(|node| node.title.clone()).collect()
    }

    #[gpui::test]
    fn a_pan_in_one_view_keeps_the_nodes_another_view_saved(cx: &mut TestAppContext) {
        let diagram = two_nodes();
        let id = diagram.id.clone();
        let (directory, a, b) = two_views(&diagram, cx);

        a.update(cx, |view, cx| {
            view.edit(|diagram| diagram.add_node("Deploy", 800., 0.), cx)
        });
        settle(cx);
        let moved = Viewport {
            x: 40.,
            y: 10.,
            zoom: 1.,
        };
        b.update(cx, |view, cx| view.set_viewport(moved, cx));
        settle(cx);

        let disk = on_disk(&directory, &id);
        assert_eq!(disk.viewport, moved);
        assert_eq!(titles(&disk.nodes), ["Plan", "Build", "Deploy"]);
        assert_eq!(disk.edges, diagram.edges);
    }

    #[gpui::test]
    fn a_save_of_only_the_viewport_leaves_the_nodes_on_disk_alone(cx: &mut TestAppContext) {
        let diagram = two_nodes();
        let id = diagram.id.clone();
        init(cx);
        let (directory, store) = saved(&diagram);
        let view = cx.new(|cx| DiagramView::new(diagram.clone(), store, cx));
        // Changed behind the view's back, with no event: only the view's own changes are written.
        let mut changed = diagram.clone();
        changed.add_node("Elsewhere", 0., 600.);
        DiagramStore::new(directory.path().to_path_buf())
            .save(&changed)
            .unwrap();

        view.update(cx, |view, cx| {
            view.set_viewport(
                Viewport {
                    x: 5.,
                    y: 5.,
                    zoom: 2.,
                },
                cx,
            )
        });
        settle(cx);

        let disk = on_disk(&directory, &id);
        assert_eq!(disk.viewport.zoom, 2.);
        assert_eq!(disk.nodes, changed.nodes);
    }

    #[gpui::test]
    fn a_view_with_nothing_pending_takes_the_nodes_another_view_saved(cx: &mut TestAppContext) {
        let diagram = two_nodes();
        let (_directory, a, b) = two_views(&diagram, cx);
        let viewport = Viewport {
            x: -20.,
            y: 30.,
            zoom: 1.5,
        };
        b.update(cx, |view, cx| view.set_viewport(viewport, cx));
        settle(cx);

        a.update(cx, |view, cx| {
            view.edit(
                |diagram| {
                    let deploy = diagram.add_node("Deploy", 800., 0.);
                    diagram.connect("build", &deploy).unwrap();
                },
                cx,
            )
        });
        settle(cx);

        let (a_diagram, b_diagram) = (
            a.read_with(cx, |view, _| view.diagram.clone()),
            b.read_with(cx, |view, _| view.diagram.clone()),
        );
        assert_eq!(titles(&b_diagram.nodes), ["Plan", "Build", "Deploy"]);
        assert_eq!(b_diagram.nodes, a_diagram.nodes);
        assert_eq!(b_diagram.edges, a_diagram.edges);
        assert_eq!(
            b_diagram.viewport, viewport,
            "each view keeps its own viewport"
        );
    }

    #[gpui::test]
    fn a_settings_change_is_saved_and_a_viewport_save_leaves_settings_alone(
        cx: &mut TestAppContext,
    ) {
        let diagram = two_nodes();
        let id = diagram.id.clone();
        let (directory, a, _b) = two_views(&diagram, cx);

        a.update(cx, |view, cx| {
            view.change_settings(|settings| settings.animation = false, cx)
        });
        settle(cx);
        assert!(!on_disk(&directory, &id).settings.animation);
        assert_eq!(on_disk(&directory, &id).nodes, diagram.nodes);

        // Another window changes the settings on disk; this view only pans.
        DiagramStore::new(directory.path().to_path_buf())
            .update(&id, |on_disk| {
                on_disk.settings.background = Some("#0f172a".into())
            })
            .unwrap();
        a.update(cx, |view, cx| {
            view.set_viewport(
                Viewport {
                    x: 1.,
                    y: 2.,
                    zoom: 1.,
                },
                cx,
            )
        });
        settle(cx);
        let disk = on_disk(&directory, &id);
        assert_eq!(disk.viewport.x, 1.);
        assert_eq!(disk.settings.background.as_deref(), Some("#0f172a"));
    }

    #[gpui::test]
    fn a_view_with_no_settings_change_waiting_takes_the_settings_another_view_saved(
        cx: &mut TestAppContext,
    ) {
        let diagram = two_nodes();
        let (_directory, a, b) = two_views(&diagram, cx);
        a.update(cx, |view, cx| {
            view.change_settings(|settings| settings.node_color = Some("#ff0072".into()), cx)
        });
        settle(cx);
        let taken = b.read_with(cx, |view, _| view.diagram.settings.clone());
        assert_eq!(taken.node_color.as_deref(), Some("#ff0072"));

        // A view with a change of its own waiting keeps it when the other view saves first.
        b.update(cx, |view, cx| {
            view.change_settings(|settings| settings.animation = false, cx)
        });
        a.update(cx, |view, cx| {
            view.change_settings(|settings| settings.background = Some("#18181b".into()), cx)
        });
        cx.run_until_parked();
        let kept = b.read_with(cx, |view, _| view.diagram.settings.clone());
        assert!(!kept.animation, "not replaced while its save is waiting");
        assert_eq!(kept.background, None);
        // Settings are taken and written as a whole: the last view to save wins.
        settle(cx);
        let (a_settings, b_settings) = (
            a.read_with(cx, |view, _| view.diagram.settings.clone()),
            b.read_with(cx, |view, _| view.diagram.settings.clone()),
        );
        assert_eq!(a_settings, b_settings, "the views agree again");
    }

    #[gpui::test]
    async fn a_taller_card_shows_more_of_its_prompt(cx: &mut TestAppContext) {
        let mut diagram = Diagram::new("Cards");
        diagram.add_node("Short", 0., 0.);
        diagram.add_node("Tall", 400., 0.);
        let prompt = "Read every file under the crate and write down what each module does, \
                      then list the public types, then explain how they fit together.\n\n\
                      Keep it short.";
        for node in &mut diagram.nodes {
            node.prompt = prompt.into();
        }
        diagram.nodes[1].height = Some(200.);
        let (_view, cx) = open(diagram, cx);

        let short_card = cx.debug_bounds("diagram-node-short").unwrap();
        let short = cx.debug_bounds("diagram-node-prompt-short").unwrap();
        let tall_card = cx.debug_bounds("diagram-node-tall").unwrap();
        let tall = cx.debug_bounds("diagram-node-prompt-tall").unwrap();
        assert!(
            tall.size.height > short.size.height * 2.,
            "{tall:?} vs {short:?}"
        );
        assert!(
            short.bottom() <= short_card.bottom(),
            "{short:?} {short_card:?}"
        );
        assert!(
            tall.bottom() <= tall_card.bottom(),
            "{tall:?} {tall_card:?}"
        );
    }

    #[gpui::test]
    async fn the_icon_is_centered_in_a_default_card_and_level_with_the_title_in_a_taller_one(
        cx: &mut TestAppContext,
    ) {
        let mut diagram = Diagram::new("Cards");
        diagram.add_node("Short", 0., 0.);
        diagram.add_node("Tall", 400., 0.);
        for node in &mut diagram.nodes {
            node.icon = Some("chat".into());
            node.prompt = "Write the plan".into();
        }
        diagram.nodes[1].height = Some(240.);
        diagram.nodes[1].prompt = "Read every file under the crate and write down what each \
                                   module does, then list the public types, then explain how \
                                   they fit together."
            .into();
        let (_view, cx) = open(diagram, cx);

        let card = cx.debug_bounds("diagram-node-short").unwrap();
        let icon = cx.debug_bounds("diagram-node-icon-short").unwrap();
        assert!(
            f32::from(icon.center().y - card.center().y).abs() < 1.,
            "{icon:?} centered in {card:?}"
        );

        let card = cx.debug_bounds("diagram-node-tall").unwrap();
        let icon = cx.debug_bounds("diagram-node-icon-tall").unwrap();
        let title = cx.debug_bounds("diagram-node-title-tall").unwrap();
        assert!(
            f32::from(icon.top() - title.top()).abs() < 1.,
            "{icon:?} level with {title:?}"
        );
        assert!(
            icon.top() < card.center().y - icon.size.height,
            "{icon:?} at the top of {card:?}"
        );
        let beside = cx.debug_bounds("diagram-node-prompt-beside-tall").unwrap();
        assert!(beside.left() >= icon.right(), "{beside:?} beside {icon:?}");
        assert!(beside.top() >= title.bottom(), "{beside:?} under {title:?}");
        assert!(
            beside.bottom() <= icon.bottom() + px(1.),
            "{beside:?} next to {icon:?}"
        );
        let prompt = cx.debug_bounds("diagram-node-prompt-tall").unwrap();
        assert!(prompt.top() >= icon.bottom(), "{prompt:?} below {icon:?}");
        assert!(
            f32::from(prompt.left() - icon.left()).abs() < 1.,
            "{prompt:?} spans the width under {icon:?}"
        );
        assert!(
            prompt.bottom() <= card.bottom(),
            "{prompt:?} inside {card:?}"
        );
    }

    #[gpui::test]
    async fn a_card_shows_its_title_and_its_prompt(cx: &mut TestAppContext) {
        let mut diagram = Diagram::new("Cards");
        diagram.add_node("Plan", 0., 0.);
        diagram.add_node("Build", 400., 0.);
        diagram.add_node("Ship", 800., 0.);
        diagram.nodes[0].prompt = "\n  Write the plan  \n\n\n  second line\n\n".into();
        diagram.nodes[0].icon = Some("chat".into());
        diagram.nodes[0].color = Some("#ff0072".into());
        diagram.nodes[1].icon = Some("no-such-icon".into());
        diagram.settings.node_color = Some("#3b82f6".into());
        let (view, cx) = open(diagram, cx);

        let cards = view.read_with(cx, |view, _| view.node_cards());
        assert_eq!(cards[0].title.as_ref(), "Plan");
        // Its line breaks stay, one blank line at most; an indent past the first line stays.
        assert_eq!(
            cards[0].subtitle.as_ref(),
            "Write the plan\n\n  second line"
        );
        assert_eq!(cards[0].icon, Some(IconName::Chat));
        assert_eq!(cards[0].color, crate::appearance::parse_color("#ff0072"));
        assert_eq!(cards[1].subtitle.as_ref(), "", "no prompt, no line");
        assert_eq!(cards[1].icon, None, "an unknown icon key shows none");
        assert_eq!(
            cards[1].color,
            crate::appearance::parse_color("#3b82f6"),
            "the diagram's default color"
        );

        assert!(cx.debug_bounds("diagram-node-title-plan").is_some());
        let prompt = cx.debug_bounds("diagram-node-prompt-plan").expect("prompt");
        let card = cx.debug_bounds("diagram-node-plan").unwrap();
        assert!(prompt.right() <= card.right(), "truncated to the card");
        assert!(cx.debug_bounds("diagram-node-icon-plan").is_some());
        assert!(cx.debug_bounds("diagram-node-prompt-build").is_none());
        assert!(cx.debug_bounds("diagram-node-icon-build").is_none());
        assert!(cx.debug_bounds("diagram-node-title-ship").is_some());
    }

    #[gpui::test]
    async fn a_card_background_is_the_nodes_then_the_diagrams_then_the_themes(
        cx: &mut TestAppContext,
    ) {
        let mut diagram = two_nodes();
        diagram.nodes[0].background = Some("#101820".into());
        diagram.settings.node_background = Some("#202830".into());
        let (view, cx) = open(diagram, cx);
        let cards = view.read_with(cx, |view, _| view.node_cards());
        assert_eq!(
            cards[0].background,
            crate::appearance::parse_color("#101820")
        );
        assert_eq!(
            cards[1].background,
            crate::appearance::parse_color("#202830")
        );
        view.update(cx, |view, cx| {
            view.change_settings(|settings| settings.node_background = None, cx)
        });
        let cards = view.read_with(cx, |view, _| view.node_cards());
        assert_eq!(cards[1].background, None, "the theme's");
    }

    #[gpui::test]
    async fn node_text_follows_the_font_size_set_and_the_zoom(cx: &mut TestAppContext) {
        init(cx);
        let mut diagram = two_nodes();
        diagram.nodes[0].prompt = "Write the plan".into();
        let id = diagram.nodes[0].id.clone();
        let (_directory, store) = saved(&diagram);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        let set_font_size = |size: f32, cx: &mut VisualTestContext| {
            cx.update(|_, cx| {
                cx.update_global::<settings::SettingsStore, _>(|store, cx| {
                    store.update_user_settings(cx, |settings| {
                        settings.theme.ui_font_size = Some(size.into());
                    })
                });
                let text = NodeText::of(cx);
                for (actual, expected) in [
                    (text.title, size),
                    (text.title_line, size * 22. / 14.),
                    (text.small, size - 4.),
                    (text.small_line, (size - 4.) * 1.4),
                ] {
                    assert!((actual - expected).abs() < 0.01, "{text:?} at {size}");
                }
                // As the app does when the settings file changes.
                cx.refresh_windows();
            });
            cx.run_until_parked();
        };
        let title_selector: &'static str = format!("diagram-node-title-{id}").leak();
        let card_selector: &'static str = format!("diagram-node-{id}").leak();
        let title_height = |cx: &mut VisualTestContext| {
            let title = cx.debug_bounds(title_selector).unwrap();
            let card = cx.debug_bounds(card_selector).unwrap();
            assert!(title.bottom() <= card.bottom(), "{title:?} in {card:?}");
            f32::from(title.size.height)
        };
        for size in [13., 16., 20.] {
            set_font_size(size, cx);
            let height = title_height(cx);
            assert!(
                (height - size * 22. / 14.).abs() < 1.,
                "{height} at {size}"
            );
        }
        view.update(cx, |view, cx| {
            let viewport = Viewport {
                zoom: 2.,
                ..view.diagram.viewport
            };
            view.set_viewport(viewport, cx)
        });
        cx.run_until_parked();
        assert!((title_height(cx) - 2. * 20. * 22. / 14.).abs() < 1.);
    }

    #[gpui::test]
    async fn a_line_up_button_lays_the_nodes_out_at_once(cx: &mut TestAppContext) {
        let diagram = two_nodes();
        let before = diagram.clone();
        let (_directory, store) = saved(&diagram);
        init(cx);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        cx.run_until_parked();
        view.update(cx, |view, cx| view.toggle_settings(cx));
        cx.run_until_parked();

        let bottom = cx
            .debug_bounds("diagram-setting-layout-align-bottom")
            .expect("the Bottom button");
        cx.simulate_click(bottom.center(), Modifiers::none());
        cx.run_until_parked();
        let mut expected = before.clone();
        expected.settings.layout_align = orchestrator::LayoutAlign::Bottom;
        auto_place(&mut expected);
        let after = view.read_with(cx, |view, _| view.diagram.clone());
        assert_eq!(
            after.settings.layout_align,
            orchestrator::LayoutAlign::Bottom
        );
        assert_eq!(after.nodes, expected.nodes, "laid out right away");
        assert_ne!(after.nodes, before.nodes, "the nodes moved");

        // One undo takes back both the choice and the layout.
        view.update(cx, |view, cx| view.undo(cx));
        let undone = view.read_with(cx, |view, _| view.diagram.clone());
        assert_eq!(undone.settings, before.settings);
        assert_eq!(undone.nodes, before.nodes);
    }

    #[gpui::test]
    async fn the_settings_show_animation_first_and_their_labels_open_the_pickers(
        cx: &mut TestAppContext,
    ) {
        let diagram = two_nodes();
        let (_directory, store) = saved(&diagram);
        init(cx);
        let (_view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        cx.run_until_parked();
        let settings = cx
            .debug_bounds("diagram-settings-button")
            .expect("the gear");
        cx.simulate_click(settings.center(), Modifiers::none());
        cx.run_until_parked();

        let top = |name: &'static str, cx: &mut VisualTestContext| {
            cx.debug_bounds(name).expect(name).top()
        };
        let order = [
            "diagram-setting-animation",
            "diagram-setting-background",
            "diagram-setting-node-color",
            "diagram-setting-node-background",
            "diagram-setting-layout-align",
        ];
        for pair in order.windows(2) {
            assert!(
                top(pair[0], cx) < top(pair[1], cx),
                "{} above {}",
                pair[0],
                pair[1]
            );
        }

        for label in [
            "diagram-setting-background-label",
            "diagram-setting-node-color-label",
            "diagram-setting-node-background-label",
        ] {
            let bounds = cx.debug_bounds(label).expect(label);
            cx.simulate_click(bounds.center(), Modifiers::none());
            cx.run_until_parked();
            assert!(cx.debug_bounds("color-picker").is_some(), "{label} opens");
            cx.simulate_click(bounds.center(), Modifiers::none());
            cx.run_until_parked();
            assert!(cx.debug_bounds("color-picker").is_none(), "{label} closes");
        }
    }

    #[gpui::test]
    async fn a_node_shows_an_open_hand_and_a_closed_one_while_it_is_dragged(
        cx: &mut TestAppContext,
    ) {
        let diagram = two_nodes();
        let (_directory, store) = saved(&diagram);
        init(cx);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        cx.run_until_parked();
        let cursor = |cx: &mut gpui::VisualTestContext| {
            view.read_with(cx, |view, _| card_cursor(&view.editing.gesture))
        };
        assert_eq!(cursor(cx), CursorStyle::OpenHand);
        cx.simulate_mouse_down(at(120., 30.), MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        assert_eq!(cursor(cx), CursorStyle::ClosedHand, "pressed on a node");
        cx.simulate_mouse_up(at(120., 30.), MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        assert_eq!(cursor(cx), CursorStyle::OpenHand, "dropped");
    }

    #[gpui::test]
    async fn dragging_the_background_shows_a_closed_hand(cx: &mut TestAppContext) {
        let diagram = two_nodes();
        let (_directory, store) = saved(&diagram);
        init(cx);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        cx.run_until_parked();
        let cursor =
            |cx: &mut gpui::VisualTestContext| view.read_with(cx, |view, _| view.grab_cursor());
        let none = Modifiers::none();
        let (x, y) = BACKGROUND;

        cx.simulate_mouse_down(at(x, y), MouseButton::Left, none);
        cx.run_until_parked();
        assert_eq!(
            cursor(cx),
            CursorStyle::OpenHand,
            "a press alone is a click"
        );
        cx.simulate_mouse_move(at(x + 60., y + 30.), MouseButton::Left, none);
        cx.run_until_parked();
        assert_eq!(cursor(cx), CursorStyle::ClosedHand, "the view is dragged");
        cx.simulate_mouse_up(at(x + 60., y + 30.), MouseButton::Left, none);
        cx.run_until_parked();
        assert_eq!(cursor(cx), CursorStyle::OpenHand, "let go");
    }

    #[gpui::test]
    async fn the_gear_opens_the_settings_and_a_choice_saves(cx: &mut TestAppContext) {
        let diagram = two_nodes();
        let id = diagram.id.clone();
        let (directory, store) = saved(&diagram);
        init(cx);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("diagram-settings").is_none());

        let gear = cx.debug_bounds("diagram-settings-button").expect("gear");
        cx.simulate_click(gear.center(), Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("diagram-settings").is_some(), "opened");

        // The swatches open a color picker, one at a time. Its first preset is the first
        // background preset; the third preset of the node colors is green.
        assert!(cx.debug_bounds("color-picker").is_none());
        let background = cx.debug_bounds("diagram-setting-background").unwrap();
        cx.simulate_click(background.center(), Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("color-picker").is_some(), "opened");
        let preset = cx.debug_bounds("color-picker-preset-0").unwrap();
        cx.simulate_click(preset.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(
            view.read_with(cx, |view, _| view.diagram.settings.background.clone())
                .as_deref(),
            Some("#f8fafc")
        );
        // Opening the other one closes this one (the open picker covers the other swatch, so
        // the view is asked directly, as the swatch's click does).
        view.update_in(cx, |view, window, cx| {
            view.toggle_picker(
                crate::appearance::PickerTarget::DefaultNodeColor,
                window,
                cx,
            )
        });
        cx.run_until_parked();
        assert_eq!(
            view.read_with(cx, |view, _| view
                .editing
                .picker
                .as_ref()
                .map(|open| open.target.clone())),
            Some(crate::appearance::PickerTarget::DefaultNodeColor),
            "only the second picker is open"
        );
        let preset = cx.debug_bounds("color-picker-preset-2").unwrap();
        cx.simulate_click(preset.center(), Modifiers::none());
        cx.run_until_parked();
        let settings = view.read_with(cx, |view, _| view.diagram.settings.clone());
        assert_eq!(settings.background.as_deref(), Some("#f8fafc"));
        assert_eq!(settings.node_color.as_deref(), Some("#2fb176"));
        assert!(settings.animation);
        settle_window(cx);
        assert_eq!(on_disk(&directory, &id).settings, settings);

        // The animation switch toggles the setting.
        let switch = cx.debug_bounds("diagram-setting-animation").unwrap();
        cx.simulate_click(
            switch.origin + gpui::point(px(12.), switch.size.height / 2.),
            Modifiers::none(),
        );
        cx.run_until_parked();
        assert!(!view.read_with(cx, |view, _| view.diagram.settings.animation));

        // The picker's Default button puts the theme's back, and closes the picker.
        let background = cx.debug_bounds("diagram-setting-background").unwrap();
        cx.simulate_click(background.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(
            cx.debug_bounds("color-picker").map(|_| ()),
            Some(()),
            "one picker"
        );
        let default = cx.debug_bounds("color-picker-default").unwrap();
        cx.simulate_click(default.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(
            view.read_with(cx, |view, _| view.diagram.settings.background.clone()),
            None
        );
        assert!(cx.debug_bounds("color-picker").is_none());

        // Escape closes an open picker first, and then the settings.
        let background = cx.debug_bounds("diagram-setting-background").unwrap();
        cx.simulate_click(background.center(), Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("color-picker").is_some());
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("color-picker").is_none(),
            "escape closes the picker"
        );
        assert!(
            cx.debug_bounds("diagram-settings").is_some(),
            "but not the settings"
        );
        // A click outside the picker closes it as well; the swatch itself toggles it.
        cx.simulate_click(background.center(), Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("color-picker").is_some());
        cx.simulate_click(background.center(), Modifiers::none());
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("color-picker").is_none(),
            "the swatch closes it"
        );
        cx.simulate_click(background.center(), Modifiers::none());
        cx.run_until_parked();
        cx.simulate_click(at(BACKGROUND.0, BACKGROUND.1), Modifiers::none());
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("color-picker").is_none(),
            "outside closes it"
        );

        // Escape closes it, and the gear opens and closes it too.
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("diagram-settings").is_none(),
            "escape closes"
        );
        let gear = cx.debug_bounds("diagram-settings-button").unwrap();
        cx.simulate_click(gear.center(), Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("diagram-settings").is_some());
        // The sidebar pushed the toolbar over.
        let gear = cx.debug_bounds("diagram-settings-button").unwrap();
        cx.simulate_click(gear.center(), Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("diagram-settings").is_none(), "gear closes");
    }

    #[gpui::test]
    async fn the_gear_sets_the_default_node_background_and_saves(cx: &mut TestAppContext) {
        let diagram = two_nodes();
        let id = diagram.id.clone();
        let (directory, store) = saved(&diagram);
        init(cx);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        cx.run_until_parked();
        let gear = cx.debug_bounds("diagram-settings-button").unwrap();
        cx.simulate_click(gear.center(), Modifiers::none());
        cx.run_until_parked();
        let button = cx
            .debug_bounds("diagram-setting-node-background")
            .expect("the row");
        cx.simulate_click(button.center(), Modifiers::none());
        cx.run_until_parked();
        // Backgrounds come with the background presets: the third is dark blue.
        let preset = cx.debug_bounds("color-picker-preset-2").expect("picker");
        cx.simulate_click(preset.center(), Modifiers::none());
        cx.run_until_parked();
        let background = |cx: &mut VisualTestContext| {
            view.read_with(cx, |view, _| view.diagram.settings.node_background.clone())
        };
        assert_eq!(background(cx).as_deref(), Some("#0f172a"));
        let cards = view.read_with(cx, |view, _| view.node_cards());
        assert_eq!(
            cards[0].background,
            crate::appearance::parse_color("#0f172a")
        );
        assert!(
            cx.debug_bounds("color-picker-alpha").is_some(),
            "a background has an opacity to choose"
        );
        settle_window(cx);
        assert_eq!(
            on_disk(&directory, &id).settings.node_background.as_deref(),
            Some("#0f172a")
        );
        // Default puts the theme's back.
        let default = cx.debug_bounds("color-picker-default").unwrap();
        cx.simulate_click(default.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(background(cx), None);
    }

    #[gpui::test]
    async fn a_drag_across_the_color_square_is_drawn_live_and_saved_once(cx: &mut TestAppContext) {
        let diagram = two_nodes();
        let id = diagram.id.clone();
        let (directory, store) = saved(&diagram);
        init(cx);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        cx.run_until_parked();
        let gear = cx.debug_bounds("diagram-settings-button").unwrap();
        cx.simulate_click(gear.center(), Modifiers::none());
        let button = cx.debug_bounds("diagram-setting-node-color").unwrap();
        cx.simulate_click(button.center(), Modifiers::none());
        cx.run_until_parked();
        let square = cx.debug_bounds("color-picker-square").expect("the picker");
        let none = Modifiers::none();
        // The picker stands right under its swatch.
        let picker = cx.debug_bounds("color-picker").unwrap();
        assert!(picker.top() >= button.bottom());
        assert!(
            picker.top() - button.bottom() < px(12.),
            "{picker:?} {button:?}"
        );
        assert!(picker.left() >= button.left() - px(1.));

        let color = |cx: &mut VisualTestContext| {
            view.read_with(cx, |view, _| view.diagram.settings.node_color.clone())
        };
        assert_eq!(color(cx), None);
        cx.simulate_mouse_down(
            square.origin + gpui::point(px(10.), px(10.)),
            gpui::MouseButton::Left,
            none,
        );
        let mut seen = vec![color(cx)];
        for step in 1..=10 {
            let offset = gpui::point(px(10. + step as f32 * 15.), px(10. + step as f32 * 8.));
            cx.simulate_mouse_move(square.origin + offset, gpui::MouseButton::Left, none);
            seen.push(color(cx));
        }
        cx.simulate_mouse_up(
            square.origin + gpui::point(px(160.), px(90.)),
            gpui::MouseButton::Left,
            none,
        );
        seen.dedup();
        assert!(seen.len() > 3, "the diagram follows the pointer: {seen:?}");
        assert!(seen.iter().all(Option::is_some));
        assert_eq!(
            view.read_with(cx, |view, _| view.saves()),
            0,
            "nothing written yet"
        );

        cx.executor().advance_clock(crate::interaction::SAVE_DELAY);
        cx.run_until_parked();
        assert_eq!(
            view.read_with(cx, |view, _| view.saves()),
            1,
            "one write for the drag"
        );
        assert_eq!(on_disk(&directory, &id).settings.node_color, color(cx));
    }

    fn settle_window(cx: &mut VisualTestContext) {
        cx.executor()
            .advance_clock(crate::interaction::SAVE_DELAY * 2);
        cx.run_until_parked();
    }

    #[gpui::test]
    fn the_diagram_background_and_its_dots_follow_the_setting(cx: &mut TestAppContext) {
        init(cx);
        cx.update(|cx| {
            let theme = Palette::from_theme(cx);
            let mut settings = DiagramSettings::default();
            assert_eq!(palette_with(&settings, theme).background, theme.background);
            assert_eq!(palette_with(&settings, theme).dot, theme.dot);
            settings.background = Some("#f8fafc".into());
            let light = palette_with(&settings, theme);
            assert_eq!(
                light.background,
                crate::appearance::parse_color("#f8fafc").unwrap()
            );
            assert!(light.dot.l < light.background.l);
            settings.background = Some("not a color".into());
            assert_eq!(palette_with(&settings, theme).background, theme.background);
        });
    }

    #[gpui::test]
    fn a_node_color_is_the_border_of_a_card_at_rest(cx: &mut TestAppContext) {
        let mut diagram = two_nodes();
        diagram.nodes[0].color = Some("#ff0072".into());
        let (view, cx) = open(diagram, cx);
        let cards = view.read_with(cx, |view, _| view.node_cards());
        assert_eq!(
            cards[0].color,
            Some(Hsla::from(gpui::rgb(0xff0072))),
            "drawn with the node's color"
        );
        assert_eq!(cards[1].color, None, "the theme's otherwise");
    }

    #[gpui::test]
    fn a_node_another_view_deleted_is_no_longer_selected(cx: &mut TestAppContext) {
        let diagram = two_nodes();
        let (_directory, a, b) = two_views(&diagram, cx);
        b.update(cx, |view, cx| {
            view.select(Some(Selection::Node("build".into())), cx)
        });

        a.update(cx, |view, cx| view.delete_node("build", cx));
        settle(cx);

        b.read_with(cx, |view, _| {
            assert_eq!(titles(&view.diagram.nodes), ["Plan"]);
            assert!(view.diagram.edges.is_empty());
            assert_eq!(view.selection(), None);
        });
    }

    #[gpui::test]
    fn a_view_with_its_own_pending_node_edits_keeps_them_and_its_save_wins(
        cx: &mut TestAppContext,
    ) {
        use std::time::Duration;

        let diagram = two_nodes();
        let id = diagram.id.clone();
        let (directory, a, b) = two_views(&diagram, cx);
        let half = crate::interaction::SAVE_DELAY / 2;

        a.update(cx, |view, cx| {
            view.edit(|diagram| diagram.add_node("From A", 800., 0.), cx)
        });
        cx.executor().advance_clock(half);
        cx.run_until_parked();
        b.update(cx, |view, cx| {
            view.edit(|diagram| diagram.add_node("From B", 0., 400.), cx)
        });
        // A's save happens while B's edit still waits.
        cx.executor().advance_clock(half + Duration::from_millis(1));
        cx.run_until_parked();
        assert_eq!(
            titles(&on_disk(&directory, &id).nodes),
            ["Plan", "Build", "From A"]
        );
        assert_eq!(
            titles(&b.read_with(cx, |view, _| view.diagram.nodes.clone())),
            ["Plan", "Build", "From B"],
            "B keeps its own edit"
        );

        settle(cx);
        let disk = on_disk(&directory, &id);
        assert_eq!(titles(&disk.nodes), ["Plan", "Build", "From B"]);
        assert_eq!(
            a.read_with(cx, |view, _| view.diagram.nodes.clone()),
            disk.nodes,
            "A had nothing pending and takes B's nodes"
        );
    }

    #[cfg(unix)]
    #[gpui::test]
    fn a_save_that_failed_is_written_when_the_view_closes(cx: &mut TestAppContext) {
        use std::os::unix::fs::PermissionsExt as _;

        let diagram = two_nodes();
        let id = diagram.id.clone();
        init(cx);
        let (directory, store) = saved(&diagram);
        let view = cx.new(|cx| DiagramView::new(diagram, store, cx));
        let permissions = |mode: u32| {
            std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(mode))
                .unwrap()
        };
        let moved = Viewport {
            x: 70.,
            y: -30.,
            zoom: 1.5,
        };

        // The file can be read but not replaced, so the save fails.
        permissions(0o555);
        view.update(cx, |view, cx| view.set_viewport(moved, cx));
        settle(cx);
        permissions(0o755);
        assert_eq!(view.read_with(cx, |view, _| view.saves()), 0);
        assert_eq!(on_disk(&directory, &id).viewport, Viewport::default());

        drop(view);
        cx.update(|_| {});
        cx.run_until_parked();
        assert_eq!(on_disk(&directory, &id).viewport, moved);
    }

    #[gpui::test]
    async fn the_toolbar_fits_and_lays_out_without_clearing_the_selection(cx: &mut TestAppContext) {
        let mut diagram = Diagram::new("Layout");
        let a = diagram.add_node("A", 0., 0.);
        let b = diagram.add_node("B", 0., 0.);
        let c = diagram.add_node("C", 0., 0.);
        diagram.connect(&a, &b).unwrap();
        diagram.connect(&a, &c).unwrap();
        let (_directory, store) = saved(&diagram);
        init(cx);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        cx.run_until_parked();
        let none = gpui::Modifiers::none();
        // All three nodes are stacked; "c" is drawn last, on top.
        cx.simulate_click(at(120., 30.), none);
        assert_eq!(
            view.read_with(cx, |view, _| view.selected().map(str::to_string))
                .as_deref(),
            Some("c")
        );

        let button = cx.debug_bounds("diagram-auto-layout").unwrap();
        cx.simulate_click(button.center(), none);
        cx.run_until_parked();
        let nodes = view.read_with(cx, |view, _| view.diagram.nodes.clone());
        assert!(nodes[0].x < nodes[1].x, "{nodes:?}");
        assert!(
            (nodes[1].y - nodes[2].y).abs() >= geometry::NODE_SIZE.height,
            "{nodes:?}"
        );
        assert_eq!(
            view.read_with(cx, |view, _| view.selected().map(str::to_string))
                .as_deref(),
            Some("c")
        );

        view.update(cx, |view, cx| {
            view.set_viewport(
                Viewport {
                    x: 900.,
                    y: 900.,
                    zoom: 2.,
                },
                cx,
            )
        });
        cx.run_until_parked();
        let button = cx.debug_bounds("diagram-fit-view").unwrap();
        cx.simulate_click(button.center(), none);
        cx.run_until_parked();
        let fitted = view.read_with(cx, |view, _| view.viewport());
        assert!(fitted.zoom <= 1., "{fitted:?}");
        assert_eq!(
            view.read_with(cx, |view, _| view.selected().map(str::to_string))
                .as_deref(),
            Some("c")
        );
    }
}
