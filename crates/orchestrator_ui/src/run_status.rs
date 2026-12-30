//! The bar at the bottom middle of the canvas while a run goes: which tasks run, how many are
//! done and failed (its background fills from the left as they end), and how long ago the run
//! started. Also asks before the
//! toolbar's "Stop" stops the run.

use crate::{
    history::{is_held_up, run_counts},
    style::{CONTROL_SEPARATOR_WIDTH, CONTROLS_MARGIN, Palette},
    view::{DiagramView, display_title},
};
use gpui::{Hsla, PromptButton, PromptLevel, SharedString, Window, px, relative};
use i18n::t;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use ui::{CommonAnimationExt as _, prelude::*};
use util::ResultExt as _;

/// How many running tasks the bar names before it only counts the rest.
const NAMED_TASKS: usize = 2;
pub(crate) const STATUS_HEIGHT: f32 = 28.;
const STATUS_MAX_WIDTH: f32 = 920.;
/// The bar may get this wide even where the canvas is too narrow to stay clear of the mini map.
const STATUS_MIN_ROOM: f32 = 400.;
/// How wide the bar must be allowed to get to say how long ago the run started.
const STATUS_STARTED_ROOM: f32 = 820.;
/// How strongly the ended tasks tint the bar behind its text.
const PROGRESS_OPACITY: f32 = 0.22;
/// How often the bar is drawn again for how long ago the run started.
const CLOCK_TICK: Duration = Duration::from_secs(20);

/// "Running A, B and 2 more", or "Waiting" between two tasks.
/// Stands for the task names in a translated line, to find where they go in it.
const NAMES_MARK: &str = "\u{1}";

/// A line of the status bar or of a message, in three parts: only the task names in the middle
/// give way when it is too long (cut short with "…"); what is around them always shows whole.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct NamedText {
    pub(crate) before: SharedString,
    pub(crate) names: SharedString,
    pub(crate) after: SharedString,
}

impl NamedText {
    /// `line`, made with [`NamedText::mark`] where the names go, around `names`.
    pub(crate) fn around(line: SharedString, names: impl Into<SharedString>) -> Self {
        match line.split_once(NAMES_MARK) {
            Some((before, after)) => Self {
                before: before.to_string().into(),
                names: names.into(),
                after: after.to_string().into(),
            },
            None => line.into(),
        }
    }

    /// What to put in a translated line where the names go.
    pub(crate) fn mark() -> &'static str {
        NAMES_MARK
    }

    /// The whole line.
    #[cfg(test)]
    pub(crate) fn text(&self) -> String {
        format!("{}{}{}", self.before, self.names, self.after)
    }

    pub(crate) fn render(&self, color: Color) -> Div {
        let fixed = |text: &SharedString| {
            (!text.is_empty()).then(|| {
                div().flex_none().child(
                    Label::new(text.clone())
                        .size(LabelSize::Small)
                        .color(color)
                        .single_line(),
                )
            })
        };
        // Clipped, so that a line with no room even for its fixed parts never runs over what
        // stands next to it.
        h_flex()
            .min_w_0()
            .overflow_hidden()
            .children(fixed(&self.before))
            .when(!self.names.is_empty(), |line| {
                line.child(
                    div()
                        .debug_selector(|| "diagram-named-text-names".into())
                        .min_w(px(NAMES_MIN_WIDTH))
                        .overflow_hidden()
                        .child(
                            Label::new(self.names.clone())
                                .size(LabelSize::Small)
                                .color(color)
                                .truncate(),
                        ),
                )
            })
            .children(fixed(&self.after))
    }
}

impl From<SharedString> for NamedText {
    fn from(line: SharedString) -> Self {
        Self {
            before: line,
            ..Self::default()
        }
    }
}

impl From<&'static str> for NamedText {
    fn from(line: &'static str) -> Self {
        SharedString::from(line).into()
    }
}

/// The least of the names a long line keeps showing, as "Ta…".
const NAMES_MIN_WIDTH: f32 = 40.;

pub(crate) fn running_label(names: &[SharedString]) -> NamedText {
    if names.is_empty() {
        return t!("Waiting").into();
    }
    let shown = names
        .iter()
        .take(NAMED_TASKS)
        .map(|name| name.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let outer = NamedText::around(t!("Running {names}", names = NamedText::mark()), "");
    if names.len() <= NAMED_TASKS {
        return NamedText {
            names: shown.into(),
            ..outer
        };
    }
    // "and 2 more" is not a name: it shows whole, with the line's end.
    let inner = NamedText::around(
        t!(
            "{names} and {count} more",
            names = NamedText::mark(),
            count = names.len() - NAMED_TASKS
        ),
        "",
    );
    NamedText {
        before: format!("{}{}", outer.before, inner.before).into(),
        names: shown.into(),
        after: format!("{}{}", inner.after, outer.after).into(),
    }
}

fn unit(count: u64, one: SharedString, many: SharedString) -> String {
    if count == 1 { one } else { many }.to_string()
}

/// "Started just now", "Started 2 minutes ago", "Started 2 hours 2 minutes ago", "Started 1 day
/// ago", for a run started `seconds` ago.
pub(crate) fn started_label(seconds: u64) -> SharedString {
    const MINUTE: u64 = 60;
    const HOUR: u64 = 60 * MINUTE;
    const DAY: u64 = 24 * HOUR;
    let minutes = |count: u64| {
        unit(
            count,
            t!("{count} minute", count = count),
            t!("{count} minutes", count = count),
        )
    };
    let hours = |count: u64| {
        unit(
            count,
            t!("{count} hour", count = count),
            t!("{count} hours", count = count),
        )
    };
    let time = if seconds < MINUTE {
        return t!("Started just now");
    } else if seconds < HOUR {
        minutes(seconds / MINUTE)
    } else if seconds < DAY {
        let rest = seconds % HOUR / MINUTE;
        let mut time = hours(seconds / HOUR);
        if rest > 0 {
            time.push(' ');
            time.push_str(&minutes(rest));
        }
        time
    } else {
        let days = seconds / DAY;
        unit(
            days,
            t!("{count} day", count = days),
            t!("{count} days", count = days),
        )
    };
    t!("Started {time} ago", time = time)
}

/// The mark of something that runs: an open circle that turns, still when `animated` is off or
/// the system asks for less motion.
pub(crate) fn running_icon(
    id: impl Into<ElementId>,
    size: IconSize,
    animated: bool,
    cx: &App,
) -> AnyElement {
    let icon = Icon::new(IconName::LoadCircle)
        .size(size)
        .color(Color::Accent);
    if animated && !cx.reduce_motion() {
        icon.with_keyed_rotate_animation(id, 1).into_any_element()
    } else {
        icon.into_any_element()
    }
}

impl DiagramView {
    /// Draws the bar again now and then while a run goes, so how long ago it started stays true.
    pub(crate) fn sync_clock(&mut self, cx: &mut Context<Self>) {
        if !self.can_follow(cx) {
            self.running.clock = None;
            return;
        }
        if self.running.clock.is_none() {
            self.running.clock = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(CLOCK_TICK).await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            }));
        }
    }

    /// The toolbar's "Stop": asks, then stops the run.
    pub(crate) fn confirm_stop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let answer = window.prompt(
            PromptLevel::Warning,
            &t!("Stop this run?"),
            Some(&t!(
                "The running tasks are stopped, and no other task starts."
            )),
            &[
                PromptButton::new(t!("Stop")),
                PromptButton::cancel(t!("Cancel")),
            ],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await.ok() != Some(0) {
                return;
            }
            this.update(cx, |this, cx| {
                if let Some(handle) = this.run_handle().cloned() {
                    handle.stop(cx);
                }
                cx.notify();
            })
            .log_err();
        })
        .detach();
    }

    /// The bar, while a run started here has not ended.
    pub(crate) fn render_run_status(&self, palette: &Palette, cx: &mut Context<Self>) -> Option<Div> {
        if !self.can_follow(cx) {
            return None;
        }
        let run = self.run_handle()?.run(cx);
        let (done, total, failed) = run_counts(run);
        let started = run.started_at.map(|started| {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(started, |now| now.as_secs());
            started_label(now.saturating_sub(started))
        });
        let running = self.running_ids(cx);
        let names: Vec<SharedString> = self
            .canvas_nodes()
            .filter(|node| running.contains(&node.id))
            .map(|node| display_title(&node.title))
            .collect();
        // Nothing runs while every task left waits for its time: the bar says when the next starts.
        let now = orchestrator::now_ms();
        let held_up = is_held_up(run);
        let next_start = run
            .next_timed_start(now)
            .filter(|_| names.is_empty() && !held_up);
        let running = match next_start {
            _ if held_up => NamedText::from(t!("Paused")),
            Some(at) => NamedText::from(t!(
                "Next task starts at {time}",
                time = orchestrator::schedule::clock_label(at, now)
            )),
            None => running_label(&names),
        }
        .render(Color::Default)
        .when(next_start.is_some(), |line| line.flex_none());
        let icon = if held_up {
            Icon::new(IconName::DebugPause)
                .size(IconSize::XSmall)
                .color(Color::Warning)
                .into_any_element()
        } else {
            running_icon(
                "diagram-run-status-icon",
                IconSize::XSmall,
                self.drawn().settings.animation,
                cx,
            )
        };
        // The bar fills from the left as tasks end: the done ones, then the failed ones. A clip
        // only cuts straight, so each fill is a whole pill the shape of the bar, cut at its share
        // from the left: its ends stay as round as the bar's. The failed fill goes from the left
        // too, under the done one, so the colours (opaque) never mix.
        let share = |count: usize| count as f32 / total.max(1) as f32;
        let background = palette.controls_background;
        let fill = |selector: &'static str, fraction: f32, color: Hsla| {
            (fraction > 0.).then(|| {
                div()
                    .debug_selector(move || selector.into())
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left_0()
                    .w(relative(fraction))
                    .overflow_hidden()
                    .child(
                        div()
                            .h_full()
                            .w(relative(1. / fraction))
                            .rounded_full()
                            .bg(background.blend(color.opacity(PROGRESS_OPACITY))),
                    )
            })
        };
        let failed_fill = fill(
            "diagram-run-progress-failed",
            share(done + failed),
            cx.theme().status().error,
        );
        let done_fill = fill(
            "diagram-run-progress-done",
            share(done),
            cx.theme().status().success,
        );
        // Centered, so it keeps clear of the mini map in the corner on both sides.
        let corner = if self.editing.minimap.hidden {
            CONTROLS_MARGIN
        } else {
            crate::minimap::MINIMAP_WIDTH + 2. * CONTROLS_MARGIN
        };
        let room = f32::from(self.bounds.get().size.width) - 2. * corner;
        let max_width = room.clamp(STATUS_MIN_ROOM, STATUS_MAX_WIDTH);
        // The least important part, left out where the names of the running tasks need the room.
        let started = started.filter(|_| max_width >= STATUS_STARTED_ROOM);
        // Left out too where it would cut off the time the next task starts at.
        let spent = crate::run::spent_label(&run.total_spent())
            .filter(|_| next_start.is_none() || max_width >= STATUS_STARTED_ROOM);
        let dot = || Label::new("·").size(LabelSize::Small).color(Color::Muted);
        let fixed = |label: Label| div().flex_none().child(label);
        let pill = h_flex()
            .debug_selector(|| "diagram-run-status".into())
            .relative()
            .occlude()
            .overflow_hidden()
            .h(px(STATUS_HEIGHT))
            .max_w(px(max_width))
            .px_3()
            .gap_1p5()
            .rounded_full()
            .bg(palette.controls_background)
            .border(px(CONTROL_SEPARATOR_WIDTH))
            .border_color(palette.controls_separator)
            .shadow_md()
            .children(failed_fill)
            .children(done_fill)
            .child(icon)
            .child(running)
            .child(dot())
            .child(fixed(
                Label::new(t!(
                    "{done} of {total} tasks done",
                    done = done,
                    total = total
                ))
                .size(LabelSize::Small)
                .color(Color::Muted),
            ))
            .when_some(spent, |pill, spent| {
                pill.child(dot()).child(fixed(
                    Label::new(spent)
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                ))
            })
            .when(failed > 0, |pill| {
                pill.child(dot()).child(fixed(
                    Label::new(t!("{count} failed", count = failed))
                        .size(LabelSize::Small)
                        .color(Color::Error),
                ))
            })
            .when_some(started, |pill, started| {
                pill.child(dot()).child(
                    div()
                        .debug_selector(|| "diagram-run-started".into())
                        .flex_none()
                        .child(
                            Label::new(started)
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        ),
                )
            });
        Some(
            h_flex()
                .absolute()
                .left_0()
                .right_0()
                .bottom(px(CONTROLS_MARGIN))
                .justify_center()
                .child(pill),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        run::tests::runnable,
        view::tests::{init, saved},
    };
    use gpui::TestAppContext;

    #[test]
    fn the_bar_names_two_running_tasks_and_counts_the_rest() {
        let names = |list: &[&str]| -> Vec<SharedString> {
            list.iter().map(|name| SharedString::from(name.to_string())).collect()
        };
        assert_eq!(running_label(&[]).text(), "Waiting");
        assert_eq!(running_label(&names(&["Plan"])).text(), "Running Plan");
        assert_eq!(
            running_label(&names(&["Plan", "Build"])).text(),
            "Running Plan, Build"
        );
        // Only the names give way: "Running" and "and 2 more" stay whole around them.
        let many = running_label(&names(&["Plan", "Build", "Docs", "Ship"]));
        assert_eq!(many.text(), "Running Plan, Build and 2 more");
        assert_eq!(
            (many.before.as_ref(), many.names.as_ref(), many.after.as_ref()),
            ("Running ", "Plan, Build", " and 2 more")
        );
    }

    #[test]
    fn how_long_ago_a_run_started_reads_naturally() {
        assert_eq!(started_label(20), "Started just now");
        assert_eq!(started_label(60), "Started 1 minute ago");
        assert_eq!(started_label(2 * 60 + 5), "Started 2 minutes ago");
        assert_eq!(started_label(3600), "Started 1 hour ago");
        assert_eq!(started_label(2 * 3600 + 2 * 60), "Started 2 hours 2 minutes ago");
        assert_eq!(started_label(3600 + 60), "Started 1 hour 1 minute ago");
        assert_eq!(started_label(86400 + 5 * 3600), "Started 1 day ago");
        assert_eq!(started_label(3 * 86400), "Started 3 days ago");
    }

    #[gpui::test]
    async fn the_bar_shows_while_a_run_goes_and_leaves_when_it_ends(cx: &mut TestAppContext) {
        init(cx);
        let mut diagram = runnable();
        let docs = diagram.add_node("Docs", 400., 600.);
        diagram.connect("plan", &docs).unwrap();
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
        let shown = |cx: &mut gpui::VisualTestContext| {
            cx.debug_bounds("diagram-run-status").is_some()
        };
        assert!(!shown(cx), "nothing runs");
        assert!(cx.debug_bounds("diagram-run").is_some());

        let mut run = orchestrator::Run::new(workflow).unwrap();
        run.started_at = Some(
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() - 125,
        );
        run.start("plan").unwrap();
        run.finish("plan").unwrap();
        run.start("build").unwrap();
        run.start(&docs).unwrap();
        show(&run, cx);
        assert!(shown(cx));
        assert!(cx.debug_bounds("diagram-run-started").is_some());
        // "Run" gives way to "Stop".
        assert!(cx.debug_bounds("diagram-run").is_none());
        assert!(cx.debug_bounds("diagram-stop").is_some());
        // In the middle, at the bottom.
        let bar = cx.debug_bounds("diagram-run-status").unwrap();
        let canvas = cx.debug_bounds("diagram-canvas").unwrap();
        let middle = bar.origin.x + bar.size.width / 2.;
        assert!((middle - (canvas.origin.x + canvas.size.width / 2.)).abs() < px(1.));
        assert!(bar.bottom() < canvas.bottom() && bar.bottom() > canvas.bottom() - px(40.));
        // One of three done: a third of the bar is tinted.
        let filled = cx.debug_bounds("diagram-run-progress-done").unwrap();
        let inner = bar.size.width - px(2. * CONTROL_SEPARATOR_WIDTH);
        assert!((filled.size.width - inner / 3.).abs() < px(0.5), "{filled:?} of {bar:?}");
        assert_eq!(filled.left(), bar.left() + px(CONTROL_SEPARATOR_WIDTH));

        // "Stop" asks first; "Cancel" leaves the run going.
        let stop = cx.debug_bounds("diagram-stop").unwrap();
        cx.simulate_click(stop.center(), gpui::Modifiers::none());
        assert!(cx.has_pending_prompt(), "stopping asks first");
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        assert!(shown(cx));

        run.fail("build", "boom").unwrap();
        run.finish(&docs).unwrap();
        show(&run, cx);
        assert!(!shown(cx), "the run ended");
        assert!(cx.debug_bounds("diagram-run").is_some());
    }

    #[gpui::test]
    async fn a_run_cut_off_by_crab_closing_does_not_keep_the_diagram_from_running(
        cx: &mut TestAppContext,
    ) {
        init(cx);
        let (directory, store) = saved(&runnable());
        let workflow = runnable().to_workflow().unwrap();
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(runnable(), store, cx));
        let mut run = orchestrator::Run::new(workflow).unwrap();
        run.start("plan").unwrap();
        // Read back from its file: nothing carries it out any more.
        let path = directory.path().join("run.json");
        view.update(cx, |view, cx| {
            view.show_run(agent_chat::RunHandle::from_saved_at(run, path), cx)
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("diagram-run-status").is_none(), "it does not go on");
        assert!(cx.debug_bounds("diagram-stop").is_none(), "nothing to stop");
        assert!(cx.debug_bounds("diagram-run").is_some(), "the diagram can run again");
        // Its task that was running is not drawn running: no glow, no moving border.
        assert!(view.read_with(cx, |view, cx| view.running_ids(cx)).is_empty());
        let plan = view.read_with(cx, |view, cx| view.node_run("plan", cx)).unwrap();
        assert_eq!(plan.status, crate::view::NodeStatus::Failed);
    }

    /// The bar's width and its "Started …" label's bounds while node "plan", named `title`,
    /// runs.
    async fn bar_while_running(
        title: &str,
        cx: &mut TestAppContext,
    ) -> (gpui::Bounds<gpui::Pixels>, gpui::Bounds<gpui::Pixels>) {
        let mut diagram = runnable();
        diagram.nodes[0].title = title.to_string();
        let (_directory, store) = saved(&diagram);
        let workflow = diagram.to_workflow().unwrap();
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        cx.simulate_resize(gpui::size(px(1400.), px(800.)));
        let mut run = orchestrator::Run::new(workflow).unwrap();
        run.started_at = Some(SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs());
        run.start("plan").unwrap();
        view.update(cx, |view, cx| {
            view.show_run(agent_chat::RunHandle::from_saved(run), cx)
        });
        cx.run_until_parked();
        (
            cx.debug_bounds("diagram-run-status").unwrap(),
            cx.debug_bounds("diagram-run-started").unwrap(),
        )
    }

    #[gpui::test]
    async fn the_bar_grows_with_a_long_task_name_up_to_its_most_then_cuts_it_short(
        cx: &mut TestAppContext,
    ) {
        init(cx);
        let (short, _) = bar_while_running("Plan", cx).await;
        // The test font is wide: a few more letters are enough to show the bar grows.
        let (medium, _) = bar_while_running("Plan it all", cx).await;
        let (long, started) = bar_while_running(&"Plan the release ".repeat(20), cx).await;
        assert!(medium.size.width > short.size.width, "{medium:?} {short:?}");
        assert!(long.size.width > medium.size.width, "{long:?} {medium:?}");
        assert!(long.size.width <= px(STATUS_MAX_WIDTH), "{long:?}");
        // The name gives way, not what follows it: "Started …" is whole, inside the bar.
        assert!(started.right() <= long.right(), "{started:?} {long:?}");
        assert!(started.left() > long.left());
    }
}
