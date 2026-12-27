//! "Failures": every try of the run shown that failed, in the run's order: the task, which try,
//! when, the whole error, and the task's chat, where the agent's work can be read. Tries the
//! user's stop cut short are left out: they did not fail.

use super::{clock_time, durations::empty};
use crate::{chrome, history::SCROLLBAR_ROOM, style::Palette, view::DiagramView};
use agent_chat::RunHandle;
use gpui::{SharedString, Window, px};
use i18n::t;
use orchestrator::{Run, STOPPED_ERROR, Status};
use ui::prelude::*;

/// A failed try: its task, its number from 1, when it ended, its error, and whether it is the
/// task's latest try (whose chat the task's "Open chat" opens).
#[derive(Debug, PartialEq)]
pub(crate) struct Failure {
    pub(crate) task: String,
    pub(crate) number: usize,
    pub(crate) at: Option<u64>,
    pub(crate) error: String,
    pub(crate) latest: bool,
}

pub(crate) fn failures(run: &Run) -> Vec<Failure> {
    run.workflow
        .tasks
        .iter()
        .filter_map(|task| Some((task, run.states.get(&task.id)?)))
        .flat_map(|(task, state)| {
            let count = state.tries.len();
            state
                .tries
                .iter()
                .enumerate()
                .filter(|(_, attempt)| {
                    attempt.outcome == Some(Status::Failed)
                        && attempt.error.as_deref() != Some(STOPPED_ERROR)
                })
                .map(move |(index, attempt)| Failure {
                    task: task.id.clone(),
                    number: index + 1,
                    at: attempt.ended_at,
                    error: attempt.error.clone().unwrap_or_default(),
                    latest: index + 1 == count,
                })
        })
        .collect()
}

impl DiagramView {
    pub(super) fn render_failures(
        &self,
        handle: &RunHandle,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let run = handle.run(cx);
        let found = failures(run);
        if found.is_empty() {
            return empty(t!("No failures")).into_any_element();
        }
        let rows = found.into_iter().enumerate().map(|(index, failure)| {
            let has_chat = failure.latest
                && run
                    .states
                    .get(&failure.task)
                    .is_some_and(|state| state.chat.is_some());
            let node = failure.task.clone();
            let open_chat = has_chat.then(|| {
                Button::new(
                    SharedString::from(format!("diagram-failure-chat-{index}")),
                    t!("Open chat"),
                )
                .label_size(LabelSize::Small)
                .size(ButtonSize::Compact)
                .start_icon(Icon::new(IconName::Chat).size(IconSize::Small))
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.open_node_chat(&node, window, cx);
                }))
            });
            let mut heading = t!(
                "{task} · try {number}",
                task = self.task_title(&failure.task, cx),
                number = failure.number
            )
            .to_string();
            if let Some(at) = failure.at {
                heading.push_str(" · ");
                heading.push_str(&clock_time(at));
            }
            v_flex()
                .debug_selector(move || format!("diagram-failure-{index}"))
                .gap_1()
                .py_1p5()
                .border_b(px(1.))
                .border_color(palette.controls_separator.opacity(0.5))
                .child(
                    h_flex()
                        .justify_between()
                        .gap_2()
                        .child(
                            h_flex()
                                .gap_1p5()
                                .child(
                                    Icon::new(IconName::NodeFailed)
                                        .size(IconSize::XSmall)
                                        .color(Color::Error),
                                )
                                .child(Label::new(heading).size(LabelSize::Small)),
                        )
                        .children(open_chat),
                )
                .child(
                    Label::new(failure.error)
                        .size(LabelSize::Small)
                        .color(Color::Error),
                )
        });
        let content = v_flex()
            .id("diagram-failures")
            .debug_selector(|| "diagram-failures".into())
            .pl_3()
            .pr(px(SCROLLBAR_ROOM))
            .py_1()
            .children(rows);
        let scroll = &self.running.drawer.tab_scroll;
        chrome::scrolled("diagram-failures-scrollbar", content, scroll, window, cx)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run::tests::runnable;

    #[test]
    fn each_failed_try_is_listed_but_not_what_a_stop_cut_short() {
        let mut workflow = runnable().to_workflow().unwrap();
        workflow.tasks[0].retries = 1;
        let mut run = Run::new(workflow).unwrap();
        run.start("plan").unwrap();
        run.fail("plan", "tests did not pass").unwrap();
        run.start("plan").unwrap();
        run.fail("plan", "still not").unwrap();
        let found = failures(&run);
        assert_eq!(found.len(), 2);
        assert_eq!((found[0].number, found[0].latest), (1, false));
        assert_eq!(found[0].error, "tests did not pass");
        assert_eq!((found[1].number, found[1].latest), (2, true));

        let mut run = Run::new(runnable().to_workflow().unwrap()).unwrap();
        run.start("plan").unwrap();
        run.stop();
        assert!(failures(&run).is_empty());
    }
}
