//! "Gantt": a row per task in the run's order, a bar per try on one time axis, from the first
//! start to the end of the run (to now while it goes). A press on a bar selects its node.

use super::{clock_time, format_duration};
use crate::{
    chrome,
    edit::Selection,
    history::SCROLLBAR_ROOM,
    style::Palette,
    view::{DiagramView, display_title},
};
use agent_chat::RunHandle;
use gpui::{Hsla, SharedString, Window, px, relative};
use i18n::t;
use orchestrator::{Run, Status, now_ms};
use ui::{Tooltip, prelude::*};

/// The width of the column of task names.
const LABEL_WIDTH: f32 = 160.;
const ROW_HEIGHT: f32 = 22.;
const BAR_HEIGHT: f32 = 12.;
/// The narrowest a bar is drawn, as a share of the axis, so a short try still shows.
const MIN_BAR: f32 = 0.004;

#[derive(Debug, PartialEq)]
pub(crate) struct GanttBar {
    /// Where it starts and ends on the axis, from 0 to 1.
    pub(crate) from: f32,
    pub(crate) to: f32,
    /// How the try ended; `None` while it runs.
    pub(crate) outcome: Option<Status>,
    pub(crate) started_at: u64,
    pub(crate) ended_at: Option<u64>,
    pub(crate) error: Option<String>,
}

#[derive(Debug, PartialEq)]
pub(crate) struct GanttRow {
    pub(crate) id: String,
    pub(crate) bars: Vec<GanttBar>,
}

#[derive(Debug, PartialEq)]
pub(crate) struct Gantt {
    /// The axis, in milliseconds since the Unix epoch.
    pub(crate) start: u64,
    pub(crate) end: u64,
    pub(crate) rows: Vec<GanttRow>,
    /// Whether the run goes on, so the axis ends now.
    pub(crate) going: bool,
}

/// Lays out the tries of `run` on one axis, `now` being the time it is. `going`: the run goes
/// on, so its axis ends now; one that ended, or was cut off by Crab closing, ends where its last
/// try did.
pub(crate) fn gantt(run: &Run, going: bool, now: u64) -> Gantt {
    let tries = || run.states.values().flat_map(|state| state.tries.iter());
    let start = tries()
        .map(|attempt| attempt.started_at)
        .min()
        .or(run.started_at.map(|seconds| seconds * 1000))
        .unwrap_or(now);
    let end = if going {
        now
    } else {
        run.ended_at
            .or_else(|| tries().filter_map(|attempt| attempt.ended_at).max())
            .unwrap_or(now)
    };
    let end = end.max(start + 1);
    let span = (end - start) as f32;
    let at = |ms: u64| (ms.saturating_sub(start) as f32 / span).clamp(0., 1.);
    let rows = run
        .workflow
        .tasks
        .iter()
        .map(|task| GanttRow {
            id: task.id.clone(),
            bars: run
                .states
                .get(&task.id)
                .map(|state| {
                    state
                        .tries
                        .iter()
                        .map(|attempt| GanttBar {
                            from: at(attempt.started_at),
                            to: at(attempt.ended_at.unwrap_or(end)),
                            outcome: attempt.outcome,
                            started_at: attempt.started_at,
                            ended_at: attempt.ended_at,
                            error: attempt.error.clone(),
                        })
                        .collect()
                })
                .unwrap_or_default(),
        })
        .collect();
    Gantt {
        start,
        end,
        rows,
        going,
    }
}

/// The colour of a try that ended with `outcome`, or of one running.
pub(crate) fn outcome_color(outcome: Option<Status>, cx: &App) -> Hsla {
    let status = cx.theme().status();
    match outcome {
        Some(Status::Done) => status.success,
        Some(Status::Failed) => status.error,
        _ => status.info,
    }
}

impl DiagramView {
    /// The name of node `id` as the canvas shows it, else as the run shown drew it (a task its
    /// coordinator added, or a node deleted since), or the id of a task no node has.
    pub(crate) fn task_title(&self, id: &str, cx: &App) -> SharedString {
        let ran = self
            .run_handle()
            .and_then(|handle| handle.run(cx).diagram.as_ref())
            .into_iter()
            .flat_map(|diagram| &diagram.nodes);
        self.canvas_nodes()
            .chain(ran)
            .find(|node| node.id == id)
            .map(|node| display_title(&node.title))
            .unwrap_or_else(|| SharedString::from(id.to_string()))
    }

    pub(super) fn render_gantt(
        &self,
        handle: &RunHandle,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let going = !handle.run(cx).is_finished() && !crate::follow::interrupted(handle, cx);
        let chart = gantt(handle.run(cx), going, now_ms());
        let selected = self.selected().map(str::to_string);
        let axis = h_flex()
            .h(px(ROW_HEIGHT))
            .child(div().w(px(LABEL_WIDTH)).flex_none())
            .child(
                h_flex()
                    .flex_1()
                    .justify_between()
                    .child(
                        Label::new(clock_time(chart.start))
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    )
                    .child(
                        Label::new(if chart.going {
                            t!("Now (+{duration})", duration = format_duration(chart.end - chart.start))
                        } else {
                            SharedString::from(format!(
                                "{} (+{})",
                                clock_time(chart.end),
                                format_duration(chart.end - chart.start)
                            ))
                        })
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                    ),
            );
        let rows = chart.rows.into_iter().map(|row| {
            let id = row.id.clone();
            let title = self.task_title(&row.id, cx);
            let is_selected = selected.as_deref() == Some(row.id.as_str());
            let bars = row.bars.into_iter().enumerate().map(|(index, bar)| {
                let number = index + 1;
                let length = bar
                    .ended_at
                    .unwrap_or(chart.end)
                    .saturating_sub(bar.started_at);
                let mut tip = t!(
                    "Try {number} · started {time} · {duration}",
                    number = number,
                    time = clock_time(bar.started_at),
                    duration = format_duration(length)
                )
                .to_string();
                if bar.outcome.is_none() {
                    tip.push_str(" · ");
                    tip.push_str(&t!("Running"));
                }
                if let Some(error) = &bar.error {
                    tip.push('\n');
                    tip.push_str(error);
                }
                let node = row.id.clone();
                let selector = format!("diagram-gantt-bar-{}-{number}", row.id);
                div()
                    .debug_selector(move || selector)
                    .id(SharedString::from(format!("diagram-gantt-bar-{}-{number}", row.id)))
                    .absolute()
                    .top(px((ROW_HEIGHT - BAR_HEIGHT) / 2.))
                    .h(px(BAR_HEIGHT))
                    .left(relative(bar.from))
                    .w(relative((bar.to - bar.from).max(MIN_BAR)))
                    .rounded_sm()
                    .bg(outcome_color(bar.outcome, cx))
                    .cursor_pointer()
                    .tooltip(Tooltip::text(tip))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.select(Some(Selection::Node(node.clone())), cx)
                    }))
            });
            h_flex()
                .h(px(ROW_HEIGHT))
                .when(is_selected, |row| row.bg(palette.controls_separator.opacity(0.4)))
                .child(
                    div()
                        .id(SharedString::from(format!("diagram-gantt-label-{id}")))
                        .w(px(LABEL_WIDTH))
                        .flex_none()
                        .pr_2()
                        .cursor_pointer()
                        .child(Label::new(title).size(LabelSize::Small).truncate())
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.select(Some(Selection::Node(id.clone())), cx)
                        })),
                )
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .h_full()
                        .border_b(px(1.))
                        .border_color(palette.controls_separator.opacity(0.5))
                        .children(bars),
                )
        });
        let content = v_flex()
            .id("diagram-gantt")
            .debug_selector(|| "diagram-gantt".into())
            .pl_3()
            .pr(px(SCROLLBAR_ROOM))
            .py_1()
            .child(axis)
            .children(rows);
        let scroll = &self.running.drawer.tab_scroll;
        chrome::scrolled("diagram-gantt-scrollbar", content, scroll, window, cx)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        results::tests::going_run,
        run::tests::{FakeStarter, runnable},
        view::tests::{init, saved},
    };
    use gpui::{Modifiers, TestAppContext};
    use orchestrator::Try;
    use std::rc::Rc;

    fn attempt(started_at: u64, ended_at: Option<u64>, outcome: Option<Status>) -> Try {
        Try {
            started_at,
            ended_at,
            outcome,
            error: None,
            chat: None,
            prompt: None,
            spent: None,
        }
    }

    #[test]
    fn tries_are_laid_on_one_axis_and_a_running_one_ends_now() {
        let mut workflow = runnable().to_workflow().unwrap();
        workflow.tasks[0].retries = 1;
        let mut run = orchestrator::Run::new(workflow).unwrap();
        run.start("plan").unwrap();
        run.fail("plan", "no").unwrap();
        run.start("plan").unwrap();
        run.finish("plan").unwrap();
        run.start("build").unwrap();
        // Times of our own, for exact shares.
        run.states.get_mut("plan").unwrap().tries = vec![
            attempt(1_000, Some(2_000), Some(Status::Failed)),
            attempt(2_000, Some(3_000), Some(Status::Done)),
        ];
        run.states.get_mut("build").unwrap().tries = vec![attempt(3_000, None, None)];

        let chart = gantt(&run, true, 5_000);
        assert!(chart.going);
        assert_eq!((chart.start, chart.end), (1_000, 5_000));
        let plan = &chart.rows[0];
        assert_eq!(plan.id, "plan");
        assert_eq!((plan.bars[0].from, plan.bars[0].to), (0., 0.25));
        assert_eq!(plan.bars[0].outcome, Some(Status::Failed));
        assert_eq!((plan.bars[1].from, plan.bars[1].to), (0.25, 0.5));
        let build = &chart.rows[1];
        assert_eq!((build.bars[0].from, build.bars[0].to), (0.5, 1.), "running: to now");
    }

    #[test]
    fn a_task_that_never_started_has_an_empty_row() {
        let run = orchestrator::Run::new(runnable().to_workflow().unwrap()).unwrap();
        let chart = gantt(&run, true, 5_000);
        assert_eq!(chart.rows.len(), 2);
        assert!(chart.rows.iter().all(|row| row.bars.is_empty()));
    }

    #[gpui::test]
    async fn a_press_on_a_bar_selects_its_node(cx: &mut TestAppContext) {
        init(cx);
        let (_directory, store) = saved(&runnable());
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(runnable(), store, cx));
        view.update(cx, |view, cx| {
            view.set_run_starter(Rc::new(FakeStarter::default()), cx);
            view.show_run(agent_chat::RunHandle::from_saved(going_run()), cx);
            view.toggle_drawer(cx);
            view.show_drawer_tab(crate::results::DrawerTab::Gantt, cx);
        });
        cx.run_until_parked();
        let bar = cx.debug_bounds("diagram-gantt-bar-build-1").expect("build's try");
        cx.simulate_click(bar.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(view.read_with(cx, |view, _| view.selected().map(str::to_string)), Some("build".into()));
    }
}
