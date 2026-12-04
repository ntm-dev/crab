//! A diagram opened as a tab in the editor area: a dot grid that follows the viewport, edges as
//! bezier curves with an arrowhead, nodes as cards with an input handle on the left and an output
//! handle on the right, the zoom controls in the bottom left corner and a toolbar with the
//! inspector under it in the top right (see [`crate::toolbar`]). Scrolling and dragging the
//! background pan, `Cmd`-scrolling and pinching zoom (see [`crate::interaction`]); nodes and
//! edges are added, moved, selected and deleted in [`crate::edit`]. The diagram is saved once it
//! has stayed still for a moment. The look follows xyflow; see [`crate::style`].

use crate::{
    MAX_ZOOM, MIN_ZOOM,
    edit::{Editing, Selection},
    events::{self, ChangeKind, DiagramEvents},
    geometry::{self, Rect, Size, arrow_head, edge_curve, fit, node_rect, to_screen},
    interaction::{Pan, SAVE_DELAY, ZOOM_STEP},
    run::{NodeRun, Running, card_border, render_run_badges},
    style::{
        CONTROL_BUTTON_SIZE, CONTROL_SEPARATOR_WIDTH, CONTROLS_MARGIN, DOT_DIAMETER, DOT_GAP,
        EDGE_SELECTED_STROKE_WIDTH, EDGE_STROKE_WIDTH, HANDLE_BORDER_WIDTH, HANDLE_DIAMETER,
        MIN_DOT_SPACING, NODE_CORNER_RADIUS, NODE_FONT_SIZE, NODE_PADDING, Palette,
    },
};
use gpui::{
    App, Bounds, Context, DispatchPhase, EventEmitter, FocusHandle, Focusable, Hsla, IntoElement,
    MouseButton, MouseMoveEvent, MouseUpEvent, PathBuilder, Pixels, Render, Subscription, Task,
    WeakEntity, Window, canvas, fill, point, size,
};
use i18n::t;
use orchestrator::{Diagram, DiagramStore, Viewport};
use std::{cell::Cell, rc::Rc, sync::Arc};
use ui::prelude::*;
use util::ResultExt as _;
use workspace::{
    Toast, Workspace,
    item::{Item, ItemEvent},
    notifications::NotificationId,
};

/// Where a node stands in a run (see [`crate::run`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeStatus {
    Idle,
    Blocked,
    Ready,
    Running,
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
        NodeStatus::Ready => theme.status().warning,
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
    pub bounds: Rect,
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

/// An edge in screen coordinates: a cubic bezier and the triangle of its arrowhead.
#[derive(Clone, Copy, Debug, PartialEq)]
struct EdgeShape {
    curve: [geometry::Point; 4],
    arrow: [geometry::Point; 3],
    selected: bool,
}

/// The shape of every edge whose two nodes exist. Computed in world units and then mapped to
/// the screen, so the arrowhead scales with the zoom like the rest of the diagram.
fn edge_shapes(
    diagram: &Diagram,
    view: &Viewport,
    selection: Option<&Selection>,
) -> Vec<EdgeShape> {
    let rect_of = |id: &str| {
        diagram
            .nodes
            .iter()
            .find(|node| node.id == id)
            .map(node_rect)
    };
    diagram
        .edges
        .iter()
        .filter_map(|edge| {
            let curve = edge_curve(&rect_of(&edge.from)?, &rect_of(&edge.to)?);
            let [_, _, control_b, end] = curve;
            let arrow = arrow_head(
                end,
                geometry::Point {
                    x: end.x - control_b.x,
                    y: end.y - control_b.y,
                },
            );
            Some(EdgeShape {
                curve: curve.map(|world| to_screen(view, world)),
                arrow: arrow.map(|world| to_screen(view, world)),
                selected: selection == Some(&Selection::Edge(edge.clone())),
            })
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

pub(crate) fn display_title(title: &str) -> SharedString {
    if title.trim().is_empty() {
        t!("Untitled")
    } else {
        SharedString::from(title.to_string())
    }
}

pub(crate) fn empty_hint() -> SharedString {
    t!("This diagram has no tasks yet.")
}

fn save_error_message(error: &anyhow::Error) -> SharedString {
    t!(
        "Couldn't save the diagram: {error}",
        error = format!("{error:#}")
    )
}

/// Writes the parts of a diagram the view owns (viewport, nodes, edges) and returns the title on
/// disk. The title is not the view's: the panel renames through the store while the tab keeps
/// the copy it opened with. [`DiagramStore::update`] reads and writes under the store's lock, so
/// a rename cannot slip in between. A diagram whose file is gone, deleted from the panel, is not
/// written back.
fn write_owned_fields(store: &DiagramStore, diagram: &Diagram) -> anyhow::Result<String> {
    let updated = store.update(&diagram.id, |on_disk| {
        on_disk.viewport = diagram.viewport;
        on_disk.nodes = diagram.nodes.clone();
        on_disk.edges = diagram.edges.clone();
    })?;
    Ok(updated.title)
}

pub struct DiagramView {
    pub(crate) diagram: Diagram,
    /// Shared with the background task that writes the diagram.
    store: Arc<DiagramStore>,
    pub(crate) focus_handle: FocusHandle,
    /// Shows a toast when a save fails, and starts runs. Unset until the view is added to a
    /// workspace.
    pub(crate) workspace: Option<WeakEntity<Workspace>>,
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
    /// The save waiting for the viewport to stay still for [`SAVE_DELAY`]. Each change replaces
    /// it, which drops (cancels) the one before. Set from a change until its write is done, so
    /// closing the view or quitting in between writes at once instead.
    pending_save: Option<Task<()>>,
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
        Self {
            diagram,
            store: Arc::new(store),
            focus_handle: cx.focus_handle(),
            workspace: None,
            running: Running::default(),
            editing: Editing::default(),
            pan: None,
            bounds: Rc::default(),
            pending_save: None,
            _flush_on_quit: cx.on_app_quit(|view, _| {
                view.flush_pending_save();
                async {}
            }),
            _changes: events::subscribe(cx, |view: &mut Self, event, cx| {
                if event.id == view.diagram.id {
                    view.follow(event.kind, cx);
                }
            }),
            #[cfg(test)]
            saves: 0,
        }
    }

    /// Writes a change still waiting for [`SAVE_DELAY`] right away, on this thread. Runs when
    /// the view goes away (its tab closed) or the app quits, when the waiting task would be
    /// dropped with the change unsaved. A failure is logged: there is no view left to show it.
    fn flush_pending_save(&mut self) {
        if self.pending_save.take().is_some()
            && let Err(error) = write_owned_fields(&self.store, &self.diagram)
            && !is_missing(&error)
        {
            Err::<(), _>(error).log_err();
        }
    }

    /// A rename takes the title on disk. A delete drops the waiting save and closes the tab.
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
                cx.emit(ItemEvent::CloseItem);
            }
            ChangeKind::Created | ChangeKind::Saved => {}
        }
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

    /// Shows every node, zoomed in at most to 1. A diagram without nodes, or a view that has not
    /// been drawn yet, gets a finite viewport too.
    pub fn fit_to_window(&mut self, cx: &mut Context<Self>) {
        let area = self.bounds.get().size;
        let viewport = fit(
            &self.diagram.nodes,
            Size {
                width: f32::from(area.width),
                height: f32::from(area.height),
            },
        );
        self.set_viewport(viewport, cx);
    }

    /// Lays the nodes out in columns by dependency, shows them all and saves the new positions.
    pub(crate) fn auto_layout(&mut self, cx: &mut Context<Self>) {
        self.edit(Diagram::auto_layout, cx);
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
        self.schedule_save(cx);
        cx.notify();
    }

    /// Writes the diagram once nothing has changed for [`SAVE_DELAY`]. Each call restarts the
    /// wait. Called only by [`Self::set_viewport`] and [`Self::edit`].
    pub(crate) fn schedule_save(&mut self, cx: &mut Context<Self>) {
        self.pending_save = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DELAY).await;
            let Ok((store, diagram)) =
                this.read_with(cx, |this, _| (this.store.clone(), this.diagram.clone()))
            else {
                return;
            };
            let saved = cx
                .background_spawn(async move { write_owned_fields(&store, &diagram) })
                .await;
            this.update(cx, |this, cx| this.finish_save(saved, cx)).ok();
        }));
    }

    fn finish_save(&mut self, saved: anyhow::Result<String>, cx: &mut Context<Self>) {
        self.pending_save = None;
        match saved {
            Ok(title) => {
                #[cfg(test)]
                {
                    self.saves += 1;
                }
                if title != self.diagram.title {
                    self.diagram.title = title;
                    cx.emit(ItemEvent::UpdateTab);
                    cx.notify();
                }
                DiagramEvents::emit(&self.diagram.id, ChangeKind::Saved, cx);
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
        Some(Icon::new(IconName::GitGraph))
    }

    fn added_to_workspace(
        &mut self,
        workspace: &mut Workspace,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
        self.workspace = Some(workspace.weak_handle());
    }
}

fn pixels(point: geometry::Point) -> gpui::Point<Pixels> {
    gpui::point(px(point.x), px(point.y))
}

/// Dots on every multiple of [`DOT_GAP`] in world units, so the grid moves with the viewport.
fn paint_dots(bounds: Bounds<Pixels>, view: &Viewport, color: Hsla, window: &mut Window) {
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

/// The edges, the selected one in the accent color, and the line of a connection being dragged
/// (`preview`, in view coordinates).
fn paint_edges(
    bounds: Bounds<Pixels>,
    edges: &[EdgeShape],
    preview: Option<[geometry::Point; 4]>,
    zoom: f32,
    palette: &Palette,
    window: &mut Window,
) {
    let at = |point: geometry::Point| bounds.origin + pixels(point);
    let stroke = |[start, control_a, control_b, end]: [geometry::Point; 4],
                  width: f32,
                  color: Hsla,
                  window: &mut Window| {
        let mut line = PathBuilder::stroke(px(width * zoom));
        line.move_to(at(start));
        line.cubic_bezier_to(at(end), at(control_a), at(control_b));
        if let Ok(path) = line.build() {
            window.paint_path(path, color);
        }
    };
    for edge in edges {
        let (color, width) = if edge.selected {
            (palette.edge_selected, EDGE_SELECTED_STROKE_WIDTH)
        } else {
            (palette.edge, EDGE_STROKE_WIDTH)
        };
        stroke(edge.curve, width, color, window);
        let mut arrow = PathBuilder::fill();
        arrow.add_polygon(&edge.arrow.map(at), true);
        if let Ok(path) = arrow.build() {
            window.paint_path(path, color);
        }
    }
    if let Some(curve) = preview {
        stroke(
            curve,
            EDGE_SELECTED_STROKE_WIDTH,
            palette.edge_selected,
            window,
        );
    }
}

/// A round connection handle centered on the left (input) or right (output) edge of a card.
fn render_handle(
    card: &NodeCard,
    zoom: f32,
    card_border_width: f32,
    palette: &Palette,
    left: bool,
) -> Div {
    let diameter = HANDLE_DIAMETER * zoom;
    // Insets are measured from inside the card's border.
    let inset = -(diameter / 2. + card_border_width);
    let top = card.bounds.size.height / 2. - diameter / 2. - card_border_width;
    let handle = div()
        .absolute()
        .top(px(top))
        .size(px(diameter))
        .rounded_full()
        .bg(palette.handle_fill)
        .border(px(HANDLE_BORDER_WIDTH * zoom))
        .border_color(palette.handle_border);
    if left {
        handle.left(px(inset))
    } else {
        handle.right(px(inset))
    }
}

fn render_card(
    card: &NodeCard,
    zoom: f32,
    selected: bool,
    run: Option<&NodeRun>,
    palette: &Palette,
    cx: &App,
) -> Div {
    let (border_color, border_width) = card_border(selected, run.map(|run| run.status), cx);
    let border_width = border_width * zoom;
    div()
        .debug_selector(|| format!("diagram-node-{}", card.id))
        .absolute()
        .left(px(card.bounds.origin.x))
        .top(px(card.bounds.origin.y))
        .w(px(card.bounds.size.width))
        .h(px(card.bounds.size.height))
        .p(px(NODE_PADDING * zoom))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(NODE_CORNER_RADIUS * zoom))
        .border(px(border_width))
        .border_color(border_color)
        .bg(palette.node_background)
        .child(
            div()
                .w_full()
                .text_center()
                .text_size(px(NODE_FONT_SIZE * zoom))
                .text_color(palette.node_text)
                .line_clamp(2)
                .child(card.title.clone()),
        )
        .children(run.map(|run| render_run_badges(&card.id, run, zoom, cx)))
        .child(render_handle(card, zoom, border_width, palette, true))
        .child(render_handle(card, zoom, border_width, palette, false))
}

/// Zoom in, zoom out and fit, as in xyflow's `Controls`. The panel occludes the diagram, so a
/// press on it neither pans nor clears the selection.
fn render_controls(palette: &Palette, cx: &mut Context<DiagramView>) -> Div {
    let button = |id: &'static str,
                  icon: IconName,
                  last: bool,
                  cx: &mut Context<DiagramView>,
                  action: fn(&mut DiagramView, &mut Context<DiagramView>)| {
        div()
            .id(id)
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
            |view, cx| view.zoom_by(ZOOM_STEP, cx),
        ))
        .child(button(
            "diagram-zoom-out",
            IconName::Dash,
            false,
            cx,
            |view, cx| view.zoom_by(1. / ZOOM_STEP, cx),
        ))
        .child(button(
            "diagram-fit",
            IconName::Maximize,
            true,
            cx,
            |view, cx| view.fit_to_window(cx),
        ))
}

impl Render for DiagramView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_inspector(window, cx);
        let palette = Palette::from_theme(cx);
        let root = div()
            .key_context("DiagramView")
            .track_focus(&self.focus_handle)
            .size_full()
            .relative()
            .overflow_hidden()
            .bg(palette.background)
            .on_key_down(cx.listener(Self::key_down));
        if self.diagram.nodes.is_empty() {
            // Measured here too, so "Add node" knows where the middle of the view is.
            let drawn_at = self.bounds.clone();
            let measure = canvas(move |bounds, _, _| drawn_at.set(bounds), |_, _, _, _| {})
                .absolute()
                .size_full();
            return root
                .child(measure)
                .child(
                    v_flex()
                        .debug_selector(|| "diagram-empty-hint".into())
                        .size_full()
                        .items_center()
                        .justify_center()
                        .child(Label::new(empty_hint()).color(Color::Muted)),
                )
                .child(self.render_side(&palette, cx));
        }

        let view = self.diagram.viewport;
        let edges = edge_shapes(&self.shown_diagram(), &view, self.selection());
        let preview = self.connection_preview();
        let drawn_at = self.bounds.clone();
        let this = cx.entity().downgrade();
        let background = canvas(
            move |bounds, _, _| drawn_at.set(bounds),
            move |bounds, _, window, _| {
                paint_dots(bounds, &view, palette.dot, window);
                paint_edges(bounds, &edges, preview, view.zoom, &palette, window);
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
        let cards: Vec<Div> = self
            .node_cards()
            .iter()
            .map(|card| {
                let selected = self.selected() == Some(card.id.as_str());
                let run = self.node_run(&card.id, cx);
                render_card(card, view.zoom, selected, run.as_ref(), &palette, cx)
            })
            .collect();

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
            .children(cards)
            .child(render_controls(&palette, cx))
            .child(self.render_side(&palette, cx))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use gpui::{Entity, TestAppContext, VisualTestContext};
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
        assert_eq!(empty_hint().as_ref(), "This diagram has no tasks yet.");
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
