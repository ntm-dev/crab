//! "Follow live": a toggle in the toolbar, on or off at any time, even before a run starts. While
//! it is on and a run on the diagram is going, the view keeps the running tasks in its middle, at
//! the zoom it has (zooming out when they do not fit). Each time other tasks start, it moves to
//! them; a task that ends does not move it. Panning or scrolling the diagram yourself while a run
//! is followed stops following; with no run going, moving the view leaves the toggle as it is.

use crate::{
    geometry::{MIN_ZOOM, Point, Rect, Size, bounds_of_rects, node_rect},
    view::DiagramView,
};
use gpui::{App, Context};
use orchestrator::Viewport;

/// Whether `handle` is a run read back from its file that never finished, with nothing carrying
/// it out any more: Crab was closed, or restarted, while it ran. It does not go on, so it is not
/// followed and offers no "Stop", and the diagram can run again.
pub(crate) fn interrupted(handle: &agent_chat::RunHandle, cx: &App) -> bool {
    !handle.is_live() && handle.path().is_some() && !handle.run(cx).is_finished()
}

/// Room kept round the running tasks when the view has to zoom out to show them all.
const FOLLOW_PADDING: f32 = 48.;

/// The viewport that shows the running tasks in `world`: their middle in the middle of `area`,
/// at `view`'s zoom, or zoomed out as far as it takes for all of them to fit. It never zooms in.
pub(crate) fn framing(view: &Viewport, world: &Rect, area: Size) -> Viewport {
    let fitting = ((area.width - 2. * FOLLOW_PADDING) / world.size.width.max(1.))
        .min((area.height - 2. * FOLLOW_PADDING) / world.size.height.max(1.));
    let zoom = view.zoom.min(fitting).max(MIN_ZOOM);
    centered_on(&Viewport { zoom, ..*view }, world, area)
}

/// The viewport at `view`'s zoom with the middle of `world` in the middle of `area`.
pub(crate) fn centered_on(view: &Viewport, world: &Rect, area: Size) -> Viewport {
    let middle = Point {
        x: world.origin.x + world.size.width / 2.,
        y: world.origin.y + world.size.height / 2.,
    };
    Viewport {
        x: area.width / 2. - middle.x * view.zoom,
        y: area.height / 2. - middle.y * view.zoom,
        zoom: view.zoom,
    }
}

impl DiagramView {
    /// Whether the run on the diagram is still going, so it can be followed. A past run looked
    /// at is not.
    pub(crate) fn can_follow(&self, cx: &App) -> bool {
        !self.viewing()
            && self
                .run_handle()
                .is_some_and(|handle| !handle.run(cx).is_finished() && !interrupted(handle, cx))
    }

    pub(crate) fn following(&self) -> bool {
        self.running.follow
    }

    /// Turns following on or off. Turned on while a run goes, it moves to the running tasks at
    /// once; with no run going, it waits for the next one.
    pub(crate) fn toggle_follow(&mut self, cx: &mut Context<Self>) {
        self.running.follow = !self.running.follow;
        self.running.followed.clear();
        self.sync_follow(cx);
        cx.notify();
    }

    /// The diagram is moved by hand: following a run going stops. With no run going there is
    /// nothing being followed, and the toggle stays as it is for the next run.
    pub(crate) fn stop_following(&mut self, cx: &mut Context<Self>) {
        if self.running.follow && self.can_follow(cx) {
            self.running.follow = false;
            cx.notify();
        }
    }

    /// While following, moves the view to the running tasks when they are not the ones it last
    /// moved to.
    pub(crate) fn sync_follow(&mut self, cx: &mut Context<Self>) {
        if !self.running.follow || !self.can_follow(cx) {
            self.running.followed.clear();
            return;
        }
        let mut running = self.running_ids(cx);
        if running.is_empty() {
            return;
        }
        // A subagent that starts moves the view as a task does.
        let subagents = self.running_subagents(&running);
        let subagent_ids: Vec<String> = subagents.iter().map(|node| node.id.clone()).collect();
        let subagent_rects: Vec<Rect> = subagents.into_iter().map(node_rect).collect();
        // Only a task that starts moves the view: one that ends leaves it where it is, so the
        // others still running do not jump about.
        if running
            .iter()
            .chain(&subagent_ids)
            .all(|id| self.running.followed.contains(id))
        {
            return;
        }
        let Some(world) = self
            .canvas_nodes()
            .filter(|node| running.contains(&node.id))
            .map(node_rect)
            .chain(subagent_rects)
            .reduce(|a, b| bounds_of_rects(&a, &b))
        else {
            return;
        };
        running.extend(subagent_ids);
        self.running.followed = running;
        let area = self.bounds.get().size;
        let area = Size {
            width: f32::from(area.width),
            height: f32::from(area.height),
        };
        let viewport = framing(&self.diagram.viewport, &world, area);
        self.set_viewport(viewport, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        run::tests::{FakeStarter, runnable},
        view::tests::{init, saved},
    };
    use gpui::{Modifiers, ScrollDelta, ScrollWheelEvent, TestAppContext, point, px};
    use orchestrator::Status;
    use std::rc::Rc;

    #[test]
    fn centering_keeps_the_zoom_and_puts_the_middle_of_the_rect_in_the_middle() {
        let view = Viewport {
            x: 7.,
            y: 9.,
            zoom: 2.,
        };
        let world = Rect {
            origin: Point { x: 100., y: 50. },
            size: Size {
                width: 40.,
                height: 20.,
            },
        };
        let area = Size {
            width: 800.,
            height: 600.,
        };
        let centered = centered_on(&view, &world, area);
        assert_eq!(centered.zoom, 2.);
        let middle = crate::geometry::to_screen(&centered, Point { x: 120., y: 60. });
        assert_eq!((middle.x, middle.y), (400., 300.));
    }

    #[test]
    fn tasks_too_far_apart_for_the_zoom_are_zoomed_out_to_and_close_ones_keep_it() {
        let view = Viewport {
            x: 0.,
            y: 0.,
            zoom: 1.5,
        };
        let area = Size {
            width: 1000.,
            height: 600.,
        };
        let rect = |x: f32, y: f32, width: f32, height: f32| Rect {
            origin: Point { x, y },
            size: Size { width, height },
        };

        let close = framing(&view, &rect(0., 0., 300., 100.), area);
        assert_eq!(close.zoom, 1.5, "fits at the zoom it has");

        let far = framing(&view, &rect(0., -300., 3300., 2000.), area);
        assert!(far.zoom < 1.5);
        let top_left = crate::geometry::to_screen(&far, Point { x: 0., y: -300. });
        let bottom_right = crate::geometry::to_screen(&far, Point { x: 3300., y: 1700. });
        assert!(top_left.x >= FOLLOW_PADDING - 0.01 && top_left.y >= FOLLOW_PADDING - 0.01);
        assert!(bottom_right.x <= area.width - FOLLOW_PADDING + 0.01);
        assert!(bottom_right.y <= area.height - FOLLOW_PADDING + 0.01);
    }

    #[gpui::test]
    async fn a_task_that_ends_does_not_move_the_view_one_that_starts_does(
        cx: &mut TestAppContext,
    ) {
        init(cx);
        let mut diagram = runnable();
        let docs = diagram.add_node("Docs", 400., 900.);
        let ship = diagram.add_node("Ship", 1600., 900.);
        diagram.connect("plan", &docs).unwrap();
        diagram.connect(&docs, &ship).unwrap();
        for node in &mut diagram.nodes {
            node.prompt = format!("do {}", node.id);
        }
        let (_directory, store) = saved(&diagram);
        let workflow = diagram.to_workflow().unwrap();
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        cx.run_until_parked();
        let show = |run: &orchestrator::Run, cx: &mut gpui::VisualTestContext| {
            view.update(cx, |view, cx| {
                view.show_run(agent_chat::RunHandle::from_saved(run.clone()), cx)
            });
            cx.run_until_parked();
        };
        let viewport =
            |cx: &mut gpui::VisualTestContext| view.read_with(cx, |view, _| view.diagram.viewport);

        // "build" and "docs" run side by side, and the view follows them.
        let mut run = orchestrator::Run::new(workflow).unwrap();
        run.start("plan").unwrap();
        run.finish("plan").unwrap();
        run.start("build").unwrap();
        run.start(&docs).unwrap();
        show(&run, cx);
        view.update(cx, |view, cx| view.toggle_follow(cx));
        cx.run_until_parked();
        let following_both = viewport(cx);

        // "docs" ends first: "build" still runs, and the view stays.
        run.finish(&docs).unwrap();
        show(&run, cx);
        assert_eq!(viewport(cx), following_both);

        // "ship" starts: the view moves to it and "build".
        run.start(&ship).unwrap();
        show(&run, cx);
        assert_ne!(viewport(cx), following_both);
        assert!(view.read_with(cx, |view, _| view.following()));
    }

    #[gpui::test]
    async fn following_turned_on_before_a_run_moves_to_it_when_it_starts(cx: &mut TestAppContext) {
        init(cx);
        let (_directory, store) = saved(&runnable());
        let (view, cx) =
            cx.add_window_view(|_, cx| DiagramView::new(runnable(), store, cx));
        cx.run_until_parked();
        view.update(cx, |view, cx| view.toggle_follow(cx));
        let before = view.read_with(cx, |view, _| view.diagram.viewport);

        let mut run = orchestrator::Run::new(runnable().to_workflow().unwrap()).unwrap();
        run.start("plan").unwrap();
        run.finish("plan").unwrap();
        run.start("build").unwrap();
        view.update(cx, |view, cx| {
            view.show_run(agent_chat::RunHandle::from_saved(run), cx)
        });
        cx.run_until_parked();
        assert!(view.read_with(cx, |view, _| view.following()));
        assert_ne!(view.read_with(cx, |view, _| view.diagram.viewport), before);
    }

    #[gpui::test]
    async fn following_moves_to_the_running_task_until_the_view_is_moved_by_hand(
        cx: &mut TestAppContext,
    ) {
        init(cx);
        let (_directory, store) = saved(&runnable());
        let (view, cx) =
            cx.add_window_view(|_, cx| DiagramView::new(runnable(), store, cx));
        view.update(cx, |view, cx| {
            view.set_run_starter(Rc::new(FakeStarter::default()), cx)
        });
        cx.run_until_parked();
        let following =
            |cx: &mut gpui::VisualTestContext| view.read_with(cx, |view, _| view.following());
        let click_follow = |cx: &mut gpui::VisualTestContext| {
            let follow = cx.debug_bounds("diagram-follow").unwrap();
            cx.simulate_click(follow.center(), Modifiers::none());
            cx.run_until_parked();
        };
        let scroll = |cx: &mut gpui::VisualTestContext| {
            cx.simulate_event(ScrollWheelEvent {
                position: point(px(100.), px(300.)),
                delta: ScrollDelta::Pixels(point(px(0.), px(40.))),
                ..Default::default()
            });
            cx.run_until_parked();
        };
        // Nothing runs: the toggle is there all the same, and turns on and off.
        click_follow(cx);
        assert!(following(cx));
        // Moving the view with no run going leaves it on, for the next run.
        scroll(cx);
        assert!(following(cx));
        click_follow(cx);
        assert!(!following(cx));

        // A run whose "build" is running.
        let mut run = orchestrator::Run::new(runnable().to_workflow().unwrap()).unwrap();
        run.start("plan").unwrap();
        run.finish("plan").unwrap();
        run.start("build").unwrap();
        assert_eq!(run.status("build"), Some(Status::Running));
        view.update(cx, |view, cx| {
            view.show_run(agent_chat::RunHandle::from_saved(run), cx)
        });
        cx.run_until_parked();
        assert!(!following(cx));

        let middle_of_build = |cx: &mut gpui::VisualTestContext| {
            view.read_with(cx, |view, _| {
                let node = view.diagram.nodes.iter().find(|node| node.id == "build").unwrap();
                let rect = node_rect(node);
                let center = crate::geometry::to_screen(
                    &view.diagram.viewport,
                    Point {
                        x: rect.origin.x + rect.size.width / 2.,
                        y: rect.origin.y + rect.size.height / 2.,
                    },
                );
                let area = view.bounds.get().size;
                (
                    center.x - f32::from(area.width) / 2.,
                    center.y - f32::from(area.height) / 2.,
                )
            })
        };
        let (x, y) = middle_of_build(cx);
        assert!(x.abs() > 1. || y.abs() > 1., "not centered yet");

        click_follow(cx);
        assert!(following(cx));
        let (x, y) = middle_of_build(cx);
        assert!(x.abs() < 0.5 && y.abs() < 0.5, "build is in the middle: {x} {y}");

        // Scrolling moves the view by hand while the run is followed: following stops.
        scroll(cx);
        assert!(!following(cx));
        // And it can be turned on again while the run goes.
        click_follow(cx);
        assert!(following(cx));
    }
}
