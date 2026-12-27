//! "Durations", in the run history: how long the diagram's last runs took, oldest on the left,
//! the run shown marked.
//! With a node selected, how long its task took in each of them instead. A press on a bar shows
//! that run.

use super::{DURATION_RUNS, format_duration, gantt::outcome_color};
use crate::{style::Palette, view::DiagramView};
use agent_chat::{PastRun, RunHandle};
use gpui::{SharedString, px, relative};
use i18n::t;
use orchestrator::{Run, STOPPED_ERROR, Status};
use ui::{Tooltip, prelude::*};

const BAR_WIDTH: f32 = 14.;

/// How a run, or a task in it, ended, for the colour of its bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ending {
    Done,
    Failed,
    Stopped,
    /// It goes on: the length is so far.
    Running,
}

/// How long `run` took, or task `task` in it, and how it ended; so far, up to `now`, while it
/// goes on. `None` for a task that never ran, or a run that kept no times.
pub(crate) fn duration_of(run: &Run, task: Option<&str>, now: u64) -> Option<(u64, Ending)> {
    match task {
        Some(id) => {
            let tries = &run.states.get(id)?.tries;
            let first = tries.first()?;
            let latest = tries.last()?;
            let (end, ending) = match latest.outcome {
                None => (now, Ending::Running),
                Some(Status::Done) => (latest.ended_at?, Ending::Done),
                Some(_) if latest.error.as_deref() == Some(STOPPED_ERROR) => {
                    (latest.ended_at?, Ending::Stopped)
                }
                Some(_) => (latest.ended_at?, Ending::Failed),
            };
            Some((end.saturating_sub(first.started_at), ending))
        }
        None => {
            let start = crate::results::overview::run_start(run)?;
            let Some(end) = run.ended_at else {
                // A run that ended before times were kept has none to show.
                return (!run.is_finished()).then(|| (now.saturating_sub(start), Ending::Running));
            };
            let ending = if run.stopped {
                Ending::Stopped
            } else if run
                .states
                .values()
                .any(|state| state.status == Status::Failed)
            {
                Ending::Failed
            } else {
                Ending::Done
            };
            Some((end.saturating_sub(start), ending))
        }
    }
}

/// The bars for `runs` (newest first, as the history reads them): the last
/// [`DURATION_RUNS`], oldest first.
pub(crate) fn duration_bars(
    runs: &[PastRun],
    task: Option<&str>,
    cx: &App,
) -> Vec<(PastRun, Option<(u64, Ending)>)> {
    let now = orchestrator::now_ms();
    let mut bars: Vec<_> = runs
        .iter()
        .take(DURATION_RUNS)
        .map(|past| {
            // Cut off by Crab closing: it never went on to a length of its own.
            let duration = if crate::follow::interrupted(&past.handle, cx) {
                None
            } else {
                duration_of(past.handle.run(cx), task, now)
            };
            (past.clone(), duration)
        })
        .collect();
    bars.reverse();
    bars
}

/// Whether `past` is the run `shown` is.
fn is_shown(past: &RunHandle, shown: &RunHandle) -> bool {
    match (past.path(), shown.path()) {
        (Some(past), Some(shown)) => past == shown,
        _ => past.is_live() && shown.is_live(),
    }
}

impl DiagramView {
    pub(crate) fn render_durations(&self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(runs) = self.running.drawer.runs.as_ref() else {
            return empty(t!("Reading the runs…")).into_any_element();
        };
        let task = self.selected().map(str::to_string);
        let bars = duration_bars(runs, task.as_deref(), cx);
        let longest = bars
            .iter()
            .filter_map(|(_, duration)| duration.map(|(ms, _)| ms))
            .max()
            .unwrap_or(0);
        if longest == 0 {
            return empty(t!("No finished runs yet")).into_any_element();
        }
        let heading = match &task {
            Some(id) => t!(
                "How long {task} took in the last runs",
                task = self.task_title(id, cx)
            ),
            None => t!("How long the last runs took"),
        };
        let status = cx.theme().status();
        let columns = bars
            .into_iter()
            .enumerate()
            .map(|(index, (past, duration))| {
                let marked = self
                    .run_handle()
                    .is_some_and(|shown| is_shown(&past.handle, shown));
                let started = crate::history::started_label(past.started);
                let (height, color, tip) = match duration {
                    Some((ms, ending)) => (
                        (ms as f32 / longest as f32).max(0.02),
                        match ending {
                            Ending::Done => outcome_color(Some(Status::Done), cx),
                            Ending::Failed => outcome_color(Some(Status::Failed), cx),
                            Ending::Stopped => status.warning,
                            Ending::Running => outcome_color(None, cx),
                        },
                        if ending == Ending::Running {
                            format!(
                                "{started} · {}",
                                t!("{duration} so far", duration = format_duration(ms))
                            )
                        } else {
                            format!("{started} · {}", format_duration(ms))
                        },
                    ),
                    None => (
                        0.02,
                        palette.controls_separator,
                        format!(
                            "{started} · {}",
                            if crate::follow::interrupted(&past.handle, cx) {
                                t!("Interrupted")
                            } else {
                                t!("No times kept")
                            }
                        ),
                    ),
                };
                v_flex()
                    .id(SharedString::from(format!("diagram-duration-{index}")))
                    .debug_selector(move || format!("diagram-duration-{index}"))
                    .h_full()
                    .w(px(BAR_WIDTH + 6.))
                    .px(px(3.))
                    .justify_end()
                    .rounded_sm()
                    .when(marked, |column| {
                        column.bg(palette.controls_separator.opacity(0.6))
                    })
                    .cursor_pointer()
                    .tooltip(Tooltip::text(tip))
                    .on_click(cx.listener(move |view, _, _, cx| view.show_past(past.clone(), cx)))
                    .child(
                        div()
                            .w(px(BAR_WIDTH))
                            .h(relative(height))
                            .rounded_t_sm()
                            .bg(color),
                    )
            });
        v_flex()
            .debug_selector(|| "diagram-durations".into())
            .size_full()
            .px_3()
            .py_2()
            .gap_1()
            .child(
                h_flex()
                    .justify_between()
                    .child(
                        Label::new(heading)
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .child(
                        Label::new(t!(
                            "Longest: {duration}",
                            duration = format_duration(longest)
                        ))
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                    ),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_end()
                    .gap_1()
                    .children(columns),
            )
            .into_any_element()
    }
}

pub(super) fn empty(text: SharedString) -> Div {
    h_flex()
        .size_full()
        .justify_center()
        .child(Label::new(text).size(LabelSize::Small).color(Color::Muted))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run::tests::runnable;
    use orchestrator::Try;

    fn finished(plan: (u64, u64), build: (u64, u64), build_outcome: Status) -> Run {
        let mut run = Run::new(runnable().to_workflow().unwrap()).unwrap();
        run.start("plan").unwrap();
        run.finish("plan").unwrap();
        run.start("build").unwrap();
        match build_outcome {
            Status::Done => run.finish("build").unwrap(),
            _ => run.fail("build", "no").unwrap(),
        }
        let attempt = |(started_at, ended_at): (u64, u64), outcome| Try {
            started_at,
            ended_at: Some(ended_at),
            outcome: Some(outcome),
            error: None,
            chat: None,
            prompt: None,
            spent: None,
        };
        run.states.get_mut("plan").unwrap().tries = vec![attempt(plan, Status::Done)];
        run.states.get_mut("build").unwrap().tries = vec![attempt(build, build_outcome)];
        run.ended_at = Some(build.1);
        run
    }

    #[test]
    fn a_run_and_a_task_in_it_have_their_own_durations() {
        let run = finished((1_000, 4_000), (4_000, 10_000), Status::Done);
        assert_eq!(duration_of(&run, None, 99_000), Some((9_000, Ending::Done)));
        assert_eq!(
            duration_of(&run, Some("build"), 99_000),
            Some((6_000, Ending::Done))
        );
        let failed = finished((1_000, 2_000), (2_000, 3_000), Status::Failed);
        assert_eq!(
            duration_of(&failed, None, 99_000),
            Some((2_000, Ending::Failed))
        );
    }

    #[test]
    fn a_run_going_on_counts_so_far_and_a_task_that_never_ran_has_none() {
        let mut run = Run::new(runnable().to_workflow().unwrap()).unwrap();
        assert_eq!(duration_of(&run, Some("build"), 9_000), None, "never ran");
        run.start("plan").unwrap();
        run.states.get_mut("plan").unwrap().tries[0].started_at = 1_000;
        assert_eq!(
            duration_of(&run, None, 9_000),
            Some((8_000, Ending::Running))
        );
        assert_eq!(
            duration_of(&run, Some("plan"), 9_000),
            Some((8_000, Ending::Running))
        );
    }

    #[test]
    fn a_run_that_ended_before_times_were_kept_has_none() {
        let mut run = Run::new(runnable().to_workflow().unwrap()).unwrap();
        run.start("plan").unwrap();
        run.fail("plan", "no").unwrap();
        run.ended_at = None;
        run.states.get_mut("plan").unwrap().tries.clear();
        run.started_at = Some(1);
        assert!(run.is_finished());
        assert_eq!(duration_of(&run, None, 9_000), None);
    }
}
