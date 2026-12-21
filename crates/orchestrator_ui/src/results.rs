//! The drawer under the diagram that shows the run on it the way a scheduler shows a run: an
//! overview, a Gantt chart of every try, how long the diagram's last runs took, and what failed.
//! The toolbar's "Results" opens it while a run is shown (see [`DiagramView::toggle_drawer`]);
//! the diagram above it shrinks, so what floats over the diagram stays in sight.

mod durations;
mod failures;
mod gantt;
mod overview;

use crate::{
    style::{CONTROL_SEPARATOR_WIDTH, INSPECTOR_PADDING, Palette},
    view::DiagramView,
};
use agent_chat::PastRun;
use gpui::{
    CursorStyle, DispatchPhase, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    Task, Window, canvas, px,
};
use i18n::t;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use ui::prelude::*;

pub(crate) use overview::NoteField;

/// How tall the drawer opens, in pixels.
pub(crate) const DRAWER_HEIGHT: f32 = 280.;
/// The least it can be dragged down to.
pub(crate) const DRAWER_MIN_HEIGHT: f32 = 140.;
/// The least of the diagram it leaves above it.
const CANVAS_MIN_HEIGHT: f32 = 160.;
/// How far over and under its top edge a press starts resizing it.
const RESIZE_GRIP: f32 = 6.;
/// The most runs "Durations" shows.
pub(crate) const DURATION_RUNS: usize = 20;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum DrawerTab {
    #[default]
    Overview,
    Gantt,
    Durations,
    Failures,
}

impl DrawerTab {
    const ALL: [DrawerTab; 4] = [
        DrawerTab::Overview,
        DrawerTab::Gantt,
        DrawerTab::Durations,
        DrawerTab::Failures,
    ];

    fn key(self) -> &'static str {
        match self {
            DrawerTab::Overview => "overview",
            DrawerTab::Gantt => "gantt",
            DrawerTab::Durations => "durations",
            DrawerTab::Failures => "failures",
        }
    }

    fn label(self) -> SharedString {
        match self {
            DrawerTab::Overview => t!("Overview"),
            DrawerTab::Gantt => t!("Gantt"),
            DrawerTab::Durations => t!("Durations"),
            DrawerTab::Failures => t!("Failures"),
        }
    }
}

/// The drawer's state, kept while the diagram view lives.
#[derive(Default)]
pub(crate) struct Drawer {
    pub(crate) open: bool,
    pub(crate) tab: DrawerTab,
    /// Its height once dragged; [`DRAWER_HEIGHT`] until then.
    height: Option<f32>,
    /// While its top edge is dragged: where the pointer was at the press, and the height then.
    resizing: Option<(f32, f32)>,
    /// The diagram's runs for "Durations", newest first, once read.
    pub(crate) runs: Option<Vec<PastRun>>,
    _loading: Option<Task<()>>,
    /// The field for the note of the run shown.
    pub(crate) note: Option<NoteField>,
    /// The field for a message to the running tasks (see [`crate::broadcast`]).
    pub(crate) message: Option<gpui::Entity<editor::Editor>>,
}

impl Drawer {
    pub(crate) fn height(&self) -> f32 {
        self.height.unwrap_or(DRAWER_HEIGHT)
    }
}

/// `ms` since the Unix epoch as a time.
pub(crate) fn time_of(ms: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(ms)
}

/// A length of time, short: "4.2s", "42s", "2m 05s", "1h 02m".
pub(crate) fn format_duration(ms: u64) -> String {
    let seconds = ms / 1000;
    if ms < 10_000 {
        format!("{:.1}s", ms as f64 / 1000.)
    } else if seconds < 60 {
        format!("{seconds}s")
    } else if seconds < 3600 {
        format!("{}m {:02}s", seconds / 60, seconds % 60)
    } else {
        format!("{}h {:02}m", seconds / 3600, seconds % 3600 / 60)
    }
}

/// The time of day `ms` since the Unix epoch was, here: "14:05:09".
pub(crate) fn clock_time(ms: u64) -> String {
    let offset = time::UtcOffset::current_local_offset().unwrap_or(time::UtcOffset::UTC);
    let at = time::OffsetDateTime::from_unix_timestamp_nanos(ms as i128 * 1_000_000)
        .unwrap_or(time::OffsetDateTime::UNIX_EPOCH)
        .to_offset(offset);
    format!("{:02}:{:02}:{:02}", at.hour(), at.minute(), at.second())
}

impl DiagramView {
    /// Opens or closes the drawer.
    pub(crate) fn toggle_drawer(&mut self, cx: &mut Context<Self>) {
        let drawer = &mut self.running.drawer;
        drawer.open = !drawer.open;
        if drawer.open && drawer.tab == DrawerTab::Durations {
            self.load_drawer_runs(cx);
        }
        cx.notify();
    }

    pub(crate) fn drawer_open(&self) -> bool {
        self.running.drawer.open
    }

    pub(crate) fn show_drawer_tab(&mut self, tab: DrawerTab, cx: &mut Context<Self>) {
        self.running.drawer.tab = tab;
        if tab == DrawerTab::Durations {
            self.load_drawer_runs(cx);
        }
        cx.notify();
    }

    /// (Re)reads the diagram's runs for "Durations"; the bars shown stay until they are read.
    fn load_drawer_runs(&mut self, cx: &mut Context<Self>) {
        let reading = self.run_starter().history(&self.diagram.id, cx);
        self.running.drawer._loading = Some(cx.spawn(async move |view, cx| {
            let runs = reading.await;
            view.update(cx, |view, cx| {
                view.running.drawer.runs = Some(runs);
                cx.notify();
            })
            .ok();
        }));
    }

    fn start_drawer_resize(
        &mut self,
        event: &MouseDownEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let height = self.running.drawer.height();
        self.running.drawer.resizing = Some((f32::from(event.position.y), height));
        cx.stop_propagation();
        cx.notify();
    }

    /// Follows the pointer dragging the drawer's top edge, leaving the diagram at least
    /// [`CANVAS_MIN_HEIGHT`].
    fn resize_drawer(&mut self, y: Pixels, cx: &mut Context<Self>) {
        let Some((from, height)) = self.running.drawer.resizing else {
            return;
        };
        let current = self.running.drawer.height();
        let canvas = f32::from(self.bounds.get().size.height);
        let most = (canvas + current - CANVAS_MIN_HEIGHT).max(DRAWER_MIN_HEIGHT);
        let height = (height + from - f32::from(y)).clamp(DRAWER_MIN_HEIGHT, most);
        if height != current {
            self.running.drawer.height = Some(height);
            cx.notify();
        }
    }

    fn end_drawer_resize(&mut self, cx: &mut Context<Self>) {
        if self.running.drawer.resizing.take().is_some() {
            cx.notify();
        }
    }

    /// The drawer, while it is open and a run is shown.
    pub(crate) fn render_drawer(
        &self,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let drawer = &self.running.drawer;
        if !drawer.open {
            return None;
        }
        let handle = self.run_handle()?.clone();
        let tabs = DrawerTab::ALL.map(|tab| {
            let key = tab.key();
            div()
                .debug_selector(move || format!("diagram-drawer-tab-{key}"))
                .child(
                    Button::new(SharedString::from(format!("diagram-drawer-tab-{key}")), tab.label())
                        .label_size(LabelSize::Small)
                        .toggle_state(drawer.tab == tab)
                        .on_click(cx.listener(move |view, _, _, cx| view.show_drawer_tab(tab, cx))),
                )
        });
        let close = div().debug_selector(|| "diagram-drawer-close".into()).child(
            IconButton::new("diagram-drawer-close", IconName::Close)
                .icon_size(IconSize::Small)
                .on_click(cx.listener(|view, _, _, cx| view.toggle_drawer(cx))),
        );
        let body = match drawer.tab {
            DrawerTab::Overview => self.render_overview(&handle, palette, cx),
            DrawerTab::Gantt => self.render_gantt(&handle, palette, cx),
            DrawerTab::Durations => self.render_durations(&handle, palette, cx),
            DrawerTab::Failures => self.render_failures(&handle, palette, window, cx),
        };
        let grip = div()
            .debug_selector(|| "diagram-drawer-resize".into())
            .absolute()
            .left_0()
            .right_0()
            .top(px(-RESIZE_GRIP / 2.))
            .h(px(RESIZE_GRIP))
            .cursor(CursorStyle::ResizeRow)
            .on_mouse_down(MouseButton::Left, cx.listener(Self::start_drawer_resize));
        // While the edge is dragged, the pointer is followed anywhere in the window.
        let resizing = drawer.resizing.is_some().then(|| {
            let this = cx.entity().downgrade();
            canvas(
                |_, _, _| {},
                move |_, _, window, _| {
                    let moving = this.clone();
                    window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                        if phase == DispatchPhase::Bubble {
                            moving
                                .update(cx, |view, cx| view.resize_drawer(event.position.y, cx))
                                .ok();
                        }
                    });
                    let releasing = this.clone();
                    window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                        if phase == DispatchPhase::Bubble && event.button == MouseButton::Left {
                            releasing
                                .update(cx, |view, cx| view.end_drawer_resize(cx))
                                .ok();
                        }
                    });
                },
            )
            .absolute()
            .size_full()
        });
        Some(
            v_flex()
                .debug_selector(|| "diagram-drawer".into())
                .relative()
                .flex_none()
                .w_full()
                .h(px(drawer.height()))
                .bg(palette.controls_background)
                .border_t(px(CONTROL_SEPARATOR_WIDTH))
                .border_color(palette.controls_separator)
                .child(
                    h_flex()
                        .flex_none()
                        .justify_between()
                        .px(px(INSPECTOR_PADDING))
                        .py(px(INSPECTOR_PADDING / 2.))
                        .border_b(px(CONTROL_SEPARATOR_WIDTH))
                        .border_color(palette.controls_separator)
                        .child(h_flex().gap_1().children(tabs))
                        .child(close),
                )
                .child(div().flex_1().min_h_0().child(body))
                .child(grip)
                .children(resizing),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        run::tests::{FakeStarter, runnable},
        view::tests::{init, saved},
    };
    use gpui::{Modifiers, TestAppContext, point};
    use std::rc::Rc;

    #[test]
    fn durations_read_short() {
        assert_eq!(format_duration(4_200), "4.2s");
        assert_eq!(format_duration(42_000), "42s");
        assert_eq!(format_duration(125_000), "2m 05s");
        assert_eq!(format_duration(3_720_000), "1h 02m");
    }

    /// A run of [`runnable`] whose "plan" is done and "build" runs.
    pub(super) fn going_run() -> orchestrator::Run {
        let mut run = orchestrator::Run::new(runnable().to_workflow().unwrap()).unwrap();
        run.start("plan").unwrap();
        run.finish("plan").unwrap();
        run.start("build").unwrap();
        run
    }

    #[gpui::test]
    async fn the_results_button_opens_a_drawer_under_the_canvas(cx: &mut TestAppContext) {
        init(cx);
        let (_directory, store) = saved(&runnable());
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(runnable(), store, cx));
        view.update(cx, |view, cx| {
            view.set_run_starter(Rc::new(FakeStarter::default()), cx)
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("diagram-results").is_none(), "no run: no results");

        view.update(cx, |view, cx| {
            view.show_run(agent_chat::RunHandle::from_saved(going_run()), cx)
        });
        cx.run_until_parked();
        let button = cx.debug_bounds("diagram-results").expect("a run: its results");
        let canvas_before = cx.debug_bounds("diagram-canvas").unwrap();
        cx.simulate_click(button.center(), Modifiers::none());
        cx.run_until_parked();

        let drawer = cx.debug_bounds("diagram-drawer").expect("open");
        let canvas = cx.debug_bounds("diagram-canvas").unwrap();
        assert_eq!(canvas.bottom(), drawer.top(), "the diagram ends where the drawer starts");
        assert_eq!(drawer.bottom(), canvas_before.bottom());
        assert_eq!(f32::from(drawer.size.height), DRAWER_HEIGHT);
        let status = cx.debug_bounds("diagram-run-status").unwrap();
        assert!(status.bottom() <= drawer.top(), "the status bar stays above it");

        for (tab, selector) in [
            ("gantt", "diagram-drawer-tab-gantt"),
            ("durations", "diagram-drawer-tab-durations"),
            ("failures", "diagram-drawer-tab-failures"),
            ("overview", "diagram-drawer-tab-overview"),
        ] {
            let bounds = cx.debug_bounds(selector).unwrap();
            cx.simulate_click(bounds.center(), Modifiers::none());
            cx.run_until_parked();
            assert_eq!(
                view.read_with(cx, |view, _| view.running.drawer.tab.key()),
                tab
            );
        }

        // Its top edge drags it taller, and no smaller than the least.
        let grip = cx.debug_bounds("diagram-drawer-resize").unwrap().center();
        cx.simulate_mouse_down(grip, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(point(grip.x, grip.y - px(60.)), MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(point(grip.x, grip.y - px(60.)), MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        assert_eq!(view.read_with(cx, |view, _| view.running.drawer.height()), DRAWER_HEIGHT + 60.);
        let grip = cx.debug_bounds("diagram-drawer-resize").unwrap().center();
        cx.simulate_mouse_down(grip, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(point(grip.x, grip.y + px(1000.)), MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(point(grip.x, grip.y + px(1000.)), MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        assert_eq!(view.read_with(cx, |view, _| view.running.drawer.height()), DRAWER_MIN_HEIGHT);

        let close = cx.debug_bounds("diagram-drawer-close").unwrap();
        cx.simulate_click(close.center(), Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("diagram-drawer").is_none());
    }
}
