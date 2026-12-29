//! How the pointer moves a diagram: a scroll pans, a scroll with `Cmd` or a pinch zooms around
//! the pointer, a press on a node, a handle or an edge is handed to [`crate::edit`], and a press
//! on the background becomes a pan once it moves (or stays a click that clears the selection).
//! The arithmetic is in pure functions; the handlers at the end apply it to a [`DiagramView`].

use crate::{
    geometry::{NODE_SIZE, Point, handle_at, node_at, resize_grip_at, zoom_at},
    view::DiagramView,
};
use gpui::{
    Context, MouseButton, MouseDownEvent, MouseMoveEvent, PinchEvent, Pixels, ScrollWheelEvent,
    Window,
};
use orchestrator::Viewport;
use std::time::Duration;

/// Screen pixels the diagram moves per pixel scrolled.
pub(crate) const SCROLL_SPEED: f32 = 1.0;
/// Zoom per pixel scrolled with `Cmd` held: the zoom is multiplied by `2^(pixels * this)`, as
/// xyflow's wheel zoom does (`2^(-deltaY * 0.002)`), so 500 px up doubles it.
pub(crate) const ZOOM_PER_SCROLL_PIXEL: f32 = 0.002;
/// Factor of one press on the zoom in button (xyflow's `zoomIn` uses 1.2); zoom out divides.
pub(crate) const ZOOM_STEP: f32 = 1.2;
/// How far, in screen pixels (`|dx| + |dy|`), the pointer may move during a press that still
/// counts as a click.
pub(crate) const CLICK_SLOP: f32 = 3.0;
/// How long the viewport must stay still before it is written to disk, so a pan or a zoom
/// writes once instead of once per frame.
pub(crate) const SAVE_DELAY: Duration = Duration::from_millis(500);

/// The viewport after a scroll of `delta` screen pixels: the diagram follows the scroll.
pub(crate) fn scrolled(view: &Viewport, delta: Point) -> Viewport {
    Viewport {
        x: view.x + delta.x * SCROLL_SPEED,
        y: view.y + delta.y * SCROLL_SPEED,
        zoom: view.zoom,
    }
}

/// The zoom factor of a vertical scroll of `delta_y` screen pixels with `Cmd` held: scrolling up
/// (a positive delta) zooms in.
pub(crate) fn scroll_zoom_factor(delta_y: f32) -> f32 {
    2f32.powf(delta_y * ZOOM_PER_SCROLL_PIXEL)
}

/// The zoom factor of a pinch: its delta is the relative change, 0.1 for 10 % larger.
pub(crate) fn pinch_zoom_factor(delta: f32) -> f32 {
    1.0 + delta
}

/// A press of the left button on the background of the diagram.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Pan {
    pressed_at: Point,
    start: Viewport,
    moved: bool,
}

impl Pan {
    pub(crate) fn new(pressed_at: Point, start: Viewport) -> Self {
        Self {
            pressed_at,
            start,
            moved: false,
        }
    }

    /// The viewport with the pointer at `position`. Until the pointer has moved past
    /// [`CLICK_SLOP`] the press is still a click and nothing moves.
    pub(crate) fn moved_to(&mut self, position: Point) -> Option<Viewport> {
        let (dx, dy) = (
            position.x - self.pressed_at.x,
            position.y - self.pressed_at.y,
        );
        if !self.moved && dx.abs() + dy.abs() < CLICK_SLOP {
            return None;
        }
        self.moved = true;
        Some(Viewport {
            x: self.start.x + dx,
            y: self.start.y + dy,
            zoom: self.start.zoom,
        })
    }

    /// Whether the press ended where it began: a click on the background, not a pan.
    pub(crate) fn is_click(&self) -> bool {
        !self.moved
    }
}

impl DiagramView {
    /// A pointer position in window coordinates, inside the view.
    pub(crate) fn local(&self, position: gpui::Point<Pixels>) -> Point {
        let origin = self.bounds.get().origin;
        Point {
            x: f32::from(position.x - origin.x),
            y: f32::from(position.y - origin.y),
        }
    }

    /// Zooms by `factor` around the middle of the view, as the zoom buttons do.
    pub(crate) fn zoom_by(&mut self, factor: f32, cx: &mut Context<Self>) {
        let size = self.bounds.get().size;
        let middle = Point {
            x: f32::from(size.width) / 2.,
            y: f32::from(size.height) / 2.,
        };
        self.set_viewport(zoom_at(&self.diagram.viewport, middle, factor), cx);
    }

    pub(crate) fn press(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle, cx);
        self.clear_message(cx);
        let position = self.local(event.position);
        self.pan = None;
        if event.modifiers.shift
            && let Some(id) = node_at(self.drawn(), &self.diagram.viewport, position)
            && self.run_handle().is_some_and(|handle| handle.is_live())
        {
            self.toggle_picked(&id, cx);
            return;
        }
        if !self.press_on_diagram(position, cx) {
            self.pan = Some(Pan::new(position, self.diagram.viewport));
        }
        if event.click_count < 2 {
            return;
        }
        // A double click on a node's resize grip sizes it to its text; on the node itself it
        // opens its task's chat (see [`crate::run`]). A past run looked at has no grips, and a
        // node the run added (drawn beneath the diagram's own, which win) has none either.
        let grip = (!self.viewing())
            .then(|| resize_grip_at(&self.diagram, &self.diagram.viewport, position))
            .flatten();
        if let Some(id) = grip {
            self.editing.gesture = None;
            self.fit_node_to_text(&id, window, cx);
        } else if let Some(id) = node_at(self.drawn(), &self.diagram.viewport, position)
            .or_else(|| {
                handle_at(&self.diagram, &self.diagram.viewport, position)
                    .is_none()
                    .then(|| self.added_at(position))
                    .flatten()
            })
        {
            self.open_node_chat(&id, window, cx);
        } else if let Some(id) = self.subagent_at(position) {
            self.open_subagent_chat(&id, window, cx);
        }
    }

    /// Resizes node `id` so its title and prompt show whole, within the resize limits: taller
    /// first, wider only when it must (see [`crate::view::fitting_size`]). One undo step; nothing
    /// happens when it already has that size.
    pub(crate) fn fit_node_to_text(&mut self, id: &str, window: &Window, cx: &mut Context<Self>) {
        let has_icon = self
            .node_cards()
            .iter()
            .any(|card| card.id == id && card.icon.is_some());
        let Some(node) = self.diagram.nodes.iter().find(|node| node.id == id) else {
            return;
        };
        let width = node.width.unwrap_or(NODE_SIZE.width);
        let size =
            crate::view::fitting_size(&node.title, &node.prompt, has_icon, width, window, cx);
        if node.width == Some(size.width) && node.height == Some(size.height) {
            return;
        }
        self.edit(
            |diagram| {
                if let Some(node) = diagram.nodes.iter_mut().find(|node| node.id == id) {
                    node.width = Some(size.width);
                    node.height = Some(size.height);
                }
            },
            cx,
        );
    }

    /// Follows the pointer during a pan or a gesture of [`crate::edit`]. A move with the left
    /// button up means the release happened where the view could not see it: the pan or the
    /// gesture ends there.
    pub(crate) fn drag(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        if event.pressed_button != Some(MouseButton::Left) {
            self.end_pan(cx);
            self.end_gesture(None, cx);
            let position = self.local(event.position);
            self.hover_at(position, cx);
            return;
        }
        let position = self.local(event.position);
        if self.drag_gesture(position, cx) {
            return;
        }
        if let Some(viewport) = self.pan.as_mut().and_then(|pan| pan.moved_to(position)) {
            self.stop_following(cx);
            self.set_viewport(viewport, cx);
        }
    }

    /// Ends a press at `position` (window coordinates): a gesture is finished, a pan stays
    /// where it was dropped, and a click on the background clears the selection.
    pub(crate) fn release(&mut self, position: gpui::Point<Pixels>, cx: &mut Context<Self>) {
        let position = self.local(position);
        self.end_gesture(Some(position), cx);
        if self.end_pan(cx).is_some_and(|pan| pan.is_click()) {
            self.select(None, cx);
        }
    }

    /// Ends the pan, if any; the view is drawn again to let go of the closed hand it showed.
    fn end_pan(&mut self, cx: &mut Context<Self>) -> Option<Pan> {
        let pan = self.pan.take();
        if pan.is_some_and(|pan| !pan.is_click()) {
            cx.notify();
        }
        pan
    }

    /// Scrolling pans; scrolling with `Cmd` (`Ctrl` off macOS) zooms around the pointer.
    pub(crate) fn scroll(
        &mut self,
        event: &ScrollWheelEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let delta = event.delta.pixel_delta(window.line_height());
        let delta = Point {
            x: f32::from(delta.x),
            y: f32::from(delta.y),
        };
        let viewport = &self.diagram.viewport;
        let viewport = if event.modifiers.secondary() {
            zoom_at(
                viewport,
                self.local(event.position),
                scroll_zoom_factor(delta.y),
            )
        } else {
            scrolled(viewport, delta)
        };
        self.stop_following(cx);
        self.set_viewport(viewport, cx);
        cx.stop_propagation();
    }

    pub(crate) fn pinch(&mut self, event: &PinchEvent, cx: &mut Context<Self>) {
        let viewport = zoom_at(
            &self.diagram.viewport,
            self.local(event.position),
            pinch_zoom_factor(event.delta),
        );
        self.stop_following(cx);
        self.set_viewport(viewport, cx);
        cx.stop_propagation();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        geometry::{node_at, to_world},
        view::tests::{BACKGROUND, at, init, saved, scroll, two_nodes},
    };
    use gpui::{AppContext as _, Modifiers, MouseButton, TestAppContext, VisualTestContext, px};

    fn pt(x: f32, y: f32) -> Point {
        Point { x, y }
    }

    #[gpui::test]
    fn pointer_positions_are_measured_from_where_the_view_is_drawn(cx: &mut TestAppContext) {
        init(cx);
        let diagram = two_nodes();
        let (_directory, store) = saved(&diagram);
        let view = cx.new(|cx| DiagramView::new(diagram, store, cx));
        // A tab sits below and right of the window corner.
        let inside = view.update(cx, |view, _| {
            view.bounds.set(gpui::Bounds::new(
                at(100., 50.),
                gpui::size(px(800.), px(600.)),
            ));
            let local = view.local(at(160., 80.));
            (local, node_at(&view.diagram, &view.viewport(), local))
        });
        assert_eq!(inside, (pt(60., 30.), Some("plan".to_string())));
    }

    #[gpui::test]
    async fn a_move_with_no_button_held_ends_the_pan(cx: &mut TestAppContext) {
        let diagram = two_nodes();
        let (_directory, store) = saved(&diagram);
        init(cx);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        cx.run_until_parked();
        let none = Modifiers::none();
        let (x, y) = BACKGROUND;

        // The button went up outside the window, so no release arrived.
        cx.simulate_mouse_down(at(x, y), MouseButton::Left, none);
        cx.simulate_mouse_move(at(x + 50., y + 20.), None, none);
        cx.simulate_mouse_move(at(x + 80., y + 40.), MouseButton::Left, none);

        assert_eq!(
            view.read_with(cx, |view, _| (view.viewport(), view.pan)),
            (Viewport::default(), None)
        );
    }

    #[gpui::test]
    async fn scrolling_pans_the_view(cx: &mut TestAppContext) {
        let diagram = two_nodes();
        let (_directory, store) = saved(&diagram);
        init(cx);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        cx.run_until_parked();

        let (x, y) = BACKGROUND;
        cx.simulate_event(scroll(at(x, y), 30., -20., Modifiers::none()));
        cx.run_until_parked();

        assert_eq!(
            view.read_with(cx, |view, _| view.viewport()),
            Viewport {
                x: 30. * SCROLL_SPEED,
                y: -20. * SCROLL_SPEED,
                zoom: 1.
            }
        );
        let plan = cx.debug_bounds("diagram-node-plan").unwrap();
        assert_eq!((plan.origin.x, plan.origin.y), (px(30.), px(-20.)));
    }

    #[gpui::test]
    async fn zooming_with_the_cursor_over_a_node_keeps_that_node_under_the_cursor(
        cx: &mut TestAppContext,
    ) {
        let diagram = two_nodes();
        let (_directory, store) = saved(&diagram);
        init(cx);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        cx.run_until_parked();
        // Inside "plan", away from its handles.
        let cursor = pt(60., 30.);
        let under_cursor = |view: &DiagramView| {
            let viewport = view.viewport();
            (
                node_at(&view.diagram, &viewport, cursor),
                to_world(&viewport, cursor),
                viewport.zoom,
            )
        };
        let (node, world, zoom) = view.read_with(cx, |view, _| under_cursor(view));
        assert_eq!(node.as_deref(), Some("plan"));

        cx.simulate_event(scroll(
            at(cursor.x, cursor.y),
            0.,
            100.,
            Modifiers::secondary_key(),
        ));
        let (node_after, world_after, zoomed_in) = view.read_with(cx, |view, _| under_cursor(view));
        assert!(zoomed_in > zoom, "{zoomed_in} > {zoom}");
        assert_eq!(node_after.as_deref(), Some("plan"));
        assert!((world_after.x - world.x).abs() < 1e-3, "{world_after:?}");
        assert!((world_after.y - world.y).abs() < 1e-3, "{world_after:?}");

        cx.simulate_event(PinchEvent {
            position: at(cursor.x, cursor.y),
            delta: -0.5,
            ..Default::default()
        });
        let (node_after, world_after, pinched) = view.read_with(cx, |view, _| under_cursor(view));
        assert!(pinched < zoomed_in, "{pinched} < {zoomed_in}");
        assert_eq!(node_after.as_deref(), Some("plan"));
        assert!((world_after.x - world.x).abs() < 1e-3, "{world_after:?}");
        assert!((world_after.y - world.y).abs() < 1e-3, "{world_after:?}");
    }

    #[gpui::test]
    async fn clicking_a_node_selects_it_and_clicking_the_background_clears_it(
        cx: &mut TestAppContext,
    ) {
        let diagram = two_nodes();
        let (_directory, store) = saved(&diagram);
        init(cx);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        cx.run_until_parked();
        let selected = |cx: &mut VisualTestContext| {
            view.read_with(cx, |view, _| view.selected().map(str::to_string))
        };
        let none = Modifiers::none();
        let (x, y) = BACKGROUND;

        cx.simulate_click(at(120., 30.), none);
        assert_eq!(selected(cx).as_deref(), Some("plan"));
        cx.simulate_click(at(500., 230.), none);
        assert_eq!(selected(cx).as_deref(), Some("build"));

        cx.simulate_click(at(x, y), none);
        assert_eq!(selected(cx), None);

        // A press on the background that moves is a pan: the selection stays.
        cx.simulate_click(at(120., 30.), none);
        cx.simulate_mouse_down(at(x, y), MouseButton::Left, none);
        cx.simulate_mouse_move(at(x + 50., y + 20.), MouseButton::Left, none);
        cx.simulate_mouse_up(at(x + 50., y + 20.), MouseButton::Left, none);
        assert_eq!(selected(cx).as_deref(), Some("plan"));
        assert_eq!(
            view.read_with(cx, |view, _| view.viewport()),
            Viewport {
                x: 50.,
                y: 20.,
                zoom: 1.
            }
        );
    }

    #[test]
    fn a_press_that_stays_within_the_slop_is_a_click_and_moves_nothing() {
        let mut pan = Pan::new(pt(100., 100.), Viewport::default());
        assert_eq!(pan.moved_to(pt(101., 101.)), None);
        assert!(pan.is_click());
    }

    #[test]
    fn a_press_that_moves_pans_by_the_distance_from_where_it_began() {
        let start = Viewport {
            x: 10.,
            y: 20.,
            zoom: 1.5,
        };
        let mut pan = Pan::new(pt(100., 100.), start);
        assert_eq!(
            pan.moved_to(pt(150., 80.)),
            Some(Viewport {
                x: 60.,
                y: 0.,
                zoom: 1.5
            })
        );
        // Back where it began, it is still a pan, not a click.
        assert_eq!(pan.moved_to(pt(100., 100.)), Some(start));
        assert!(!pan.is_click());
    }

    #[test]
    fn scrolling_up_zooms_in_and_down_zooms_out() {
        assert!(scroll_zoom_factor(50.) > 1.);
        assert!(scroll_zoom_factor(-50.) < 1.);
        assert_eq!(scroll_zoom_factor(0.), 1.);
        assert!((scroll_zoom_factor(1. / ZOOM_PER_SCROLL_PIXEL) - 2.).abs() < 1e-4);
        assert!((pinch_zoom_factor(0.1) - 1.1).abs() < 1e-6);
    }
}
