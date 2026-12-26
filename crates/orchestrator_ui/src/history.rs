//! The run history of a diagram: a popover under the toolbar lists every run of it, newest
//! first, with when it started and how far it got. Picking one shows that run on the nodes, its
//! statuses and, in the inspector, what each task left (see [`DiagramView::render_node_result`]).
//!
//! A past run is looked at, not edited: the diagram is drawn as it was when the run started
//! (the copy the run kept, see [`Run::diagram`]) and nothing can change it until "Back to
//! editing". That copy lives in [`Viewing`], never in [`DiagramView::diagram`], whose changes
//! are what gets saved. Only the viewport is shared, so panning stays where it was.

use crate::{
    run::node_status,
    style::{
        CONTROL_SEPARATOR_WIDTH, INSPECTOR_FIELD_CORNER_RADIUS, INSPECTOR_FIELD_PADDING,
        INSPECTOR_PADDING, Palette,
    },
    view::{DiagramView, NodeStatus},
};
use agent_chat::{PastRun, RunHandle};
use gpui::{App, Context, ScrollHandle, Task, Window};
use i18n::t;
use orchestrator::{Diagram, Run, Status};
use std::time::SystemTime;
use ui::{ListItem, WithScrollbar, prelude::*};

/// The tallest the list of runs gets before it scrolls, in pixels.
const HISTORY_MAX_HEIGHT: f32 = 320.;
/// The width of the list's scrollbar track (a 6 px thumb and 4 px around it), kept free of rows.
pub(crate) const SCROLLBAR_ROOM: f32 = 14.;
/// The tallest a task's result gets in the inspector before it scrolls, in pixels.
const RESULT_MAX_HEIGHT: f32 = 160.;

/// The tabs of what the selected node's task did in the run shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum TaskTab {
    #[default]
    Result,
    Prompt,
    Tries,
}

impl TaskTab {
    const ALL: [TaskTab; 3] = [TaskTab::Result, TaskTab::Prompt, TaskTab::Tries];

    fn key(self) -> &'static str {
        match self {
            TaskTab::Result => "result",
            TaskTab::Prompt => "prompt",
            TaskTab::Tries => "tries",
        }
    }

    fn label(self) -> SharedString {
        match self {
            TaskTab::Result => t!("Result"),
            TaskTab::Prompt => t!("Prompt sent"),
            TaskTab::Tries => t!("Tries"),
        }
    }
}

/// The open run history: the runs, once read.
pub(crate) struct History {
    runs: Option<Vec<PastRun>>,
    /// Where the list of runs is scrolled to, for its scrollbar.
    scroll: ScrollHandle,
    _loading: Task<()>,
}

/// A past run picked in the history, while the diagram shows it.
pub(crate) struct Viewing {
    /// The diagram as the run started it, with the view's viewport. A run that kept no copy
    /// shows a copy of the diagram as it is.
    pub(crate) diagram: Diagram,
    /// When the run started, for the banner.
    started: SystemTime,
    /// The run shown before, shown again on the way back to editing.
    previous: Option<RunHandle>,
}

/// How far `run` got: its tasks that are done, all of them, and those that failed.
pub(crate) fn run_counts(run: &Run) -> (usize, usize, usize) {
    let count = |status: Status| {
        run.states
            .values()
            .filter(|state| state.status == status)
            .count()
    };
    (count(Status::Done), run.states.len(), count(Status::Failed))
}

/// The line under a run in the history: how far it got, whether it was stopped, how many tasks
/// failed (those the stop cut short left out: the stop says why) and whether it runs now.
fn run_detail(run: &Run, live: bool) -> String {
    let (done, total, failed) = run_counts(run);
    let mut detail = t!("{done} of {total} done", done = done, total = total).to_string();
    let failed = failed - stopped_tasks(run);
    if run.stopped {
        detail.push_str(" · ");
        detail.push_str(&t!("Stopped"));
    }
    if failed > 0 {
        detail.push_str(" · ");
        detail.push_str(&t!("{count} failed", count = failed));
    }
    if let Some(spent) = crate::run::spent_label(&run.total_spent()) {
        detail.push_str(" · ");
        detail.push_str(&spent);
    }
    if !run.is_finished() {
        detail.push_str(" · ");
        // Not finished and not going on: Crab closed while it ran.
        detail.push_str(&if live { t!("Running now") } else { t!("Interrupted") });
    }
    detail
}

/// The tasks of `run` its stop cut short.
pub(crate) fn stopped_tasks(run: &Run) -> usize {
    run.states
        .values()
        .filter(|state| {
            state.status == Status::Failed
                && state.error.as_deref() == Some(orchestrator::STOPPED_ERROR)
        })
        .count()
}

pub(crate) fn started_label(started: SystemTime) -> String {
    let timestamp = time::OffsetDateTime::from(started);
    let now = time::OffsetDateTime::now_utc();
    let offset = time::UtcOffset::current_local_offset().unwrap_or(time::UtcOffset::UTC);
    time_format::format_localized_timestamp(
        timestamp,
        now,
        offset,
        time_format::TimestampFormat::EnhancedAbsolute,
    )
}

impl DiagramView {
    /// Opens or closes the history. It takes the place of the settings and of the inspector, so
    /// opening it closes the one and clears the selection.
    pub(crate) fn toggle_history(&mut self, cx: &mut Context<Self>) {
        if self.running.history.take().is_none() {
            self.close_settings(cx);
            self.select(None, cx);
            self.load_history(cx);
        }
        cx.notify();
    }

    pub(crate) fn close_history(&mut self, cx: &mut Context<Self>) {
        if self.running.history.take().is_some() {
            cx.notify();
        }
    }

    pub(crate) fn history_open(&self) -> bool {
        self.running.history.is_some()
    }

    /// Whether the toolbar offers the history: the diagram has run (a run is shown, or some
    /// were found), or the history is open or looked at, so it can be closed again.
    pub(crate) fn has_history(&self) -> bool {
        self.running.has_runs
            || self.run_handle().is_some()
            || self.history_open()
            || self.viewing()
    }

    /// Reads in the background whether the diagram has runs, for [`Self::has_history`].
    pub(crate) fn check_history(&mut self, cx: &mut Context<Self>) {
        let reading = self.run_starter().history(&self.diagram.id, cx);
        self.running._history_check = Some(cx.spawn(async move |view, cx| {
            let has_runs = !reading.await.is_empty();
            view.update(cx, |view, cx| {
                if view.running.has_runs != has_runs {
                    view.running.has_runs = has_runs;
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    /// (Re)reads the runs of the diagram for the open history; the list it showed stays until
    /// they are read.
    pub(crate) fn load_history(&mut self, cx: &mut Context<Self>) {
        let reading = self.run_starter().history(&self.diagram.id, cx);
        let loading = cx.spawn(async move |view, cx| {
            let runs = reading.await;
            view.update(cx, |view, cx| {
                view.running.has_runs = !runs.is_empty();
                if let Some(history) = view.running.history.as_mut() {
                    history.runs = Some(runs);
                    cx.notify();
                }
            })
            .ok();
        });
        let (runs, scroll) = match self.running.history.take() {
            Some(history) => (history.runs, history.scroll),
            None => (None, ScrollHandle::new()),
        };
        self.running.history = Some(History {
            runs,
            scroll,
            _loading: loading,
        });
    }

    /// Shows run `index` of the open history on the diagram. A finished or stopped run is looked
    /// at on the diagram it ran (see [`Viewing`]); the run going on now is the diagram's own, so
    /// picking it goes back to editing.
    fn show_past_run(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(past) = self
            .running
            .history
            .as_ref()
            .and_then(|history| history.runs.as_ref()?.get(index))
        else {
            return;
        };
        self.show_past(past.clone(), cx);
    }

    /// Shows run `past` on the diagram, as picking it in the history does.
    pub(crate) fn show_past(&mut self, past: PastRun, cx: &mut Context<Self>) {
        let (handle, started) = (past.handle, past.started);
        if handle.is_live() {
            self.stop_viewing(cx);
            self.show_run(handle, cx);
            return;
        }
        let mut diagram = handle
            .run(cx)
            .diagram
            .clone()
            .unwrap_or_else(|| self.diagram.clone());
        diagram.viewport = self.diagram.viewport;
        let previous = match self.running.viewing.take() {
            Some(viewing) => viewing.previous,
            None => self.run_handle().cloned(),
        };
        self.running.viewing = Some(Viewing {
            diagram,
            started,
            previous,
        });
        // Nothing of the diagram being edited stays picked or half done.
        self.editing.gesture = None;
        self.editing.hover = None;
        self.editing.grip_hover = None;
        self.editing.picker = None;
        self.editing.icon_grid = None;
        self.editing.settings_open = false;
        self.clear_message(cx);
        self.select(None, cx);
        self.show_run(handle, cx);
    }

    /// Leaves the past run picked in the history: the diagram can be edited again, and shows
    /// the run it showed before.
    pub(crate) fn stop_viewing(&mut self, cx: &mut Context<Self>) {
        let Some(viewing) = self.running.viewing.take() else {
            return;
        };
        self.editing.gesture = None;
        self.select(None, cx);
        match viewing.previous {
            Some(handle) => self.show_run(handle, cx),
            None => self.clear_run(cx),
        }
        cx.notify();
    }

    /// Whether a past run is being looked at, so nothing can be edited.
    pub(crate) fn viewing(&self) -> bool {
        self.running.viewing.is_some()
    }

    /// The diagram drawn: the one the past run looked at ran, or else the one being edited.
    /// Every hit test reads this one, so a press finds what it is drawn on.
    pub(crate) fn drawn(&self) -> &Diagram {
        self.running
            .viewing
            .as_ref()
            .map_or(&self.diagram, |viewing| &viewing.diagram)
    }

    /// The strip under the toolbar while a past run is looked at: which run, and the way back.
    pub(crate) fn render_viewing_banner(
        &self,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let viewing = self.running.viewing.as_ref()?;
        let back = Button::new("diagram-back-to-editing", t!("Back to editing"))
            .label_size(LabelSize::Small)
            .start_icon(Icon::new(IconName::ArrowLeft).size(IconSize::Small))
            .style(ButtonStyle::Filled)
            .on_click(cx.listener(|view, _, window, cx| {
                window.focus(&view.focus_handle, cx);
                view.stop_viewing(cx)
            }));
        Some(
            h_flex()
                .debug_selector(|| "diagram-viewing".into())
                .occlude()
                .w(self.side_width())
                .p(px(INSPECTOR_PADDING))
                .gap(px(INSPECTOR_PADDING))
                .justify_between()
                .bg(palette.controls_background)
                .border(px(CONTROL_SEPARATOR_WIDTH))
                .border_color(palette.controls_separator)
                .child(
                    Label::new(t!(
                        "Viewing run: {time}",
                        time = started_label(viewing.started)
                    ))
                    .size(LabelSize::Small)
                    .color(Color::Muted)
                    .single_line()
                    .truncate(),
                )
                .child(
                    div()
                        .flex_none()
                        .debug_selector(|| "diagram-back-to-editing".into())
                        .child(back),
                ),
        )
    }

    /// The inspector of the selected node while a past run is looked at, or of a node the run's
    /// coordinator added: what the task was asked and what it left, to read only. An added node
    /// can be kept in the workflow.
    pub(crate) fn render_viewed_node(
        &self,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let id = self.selected()?.to_string();
        let node = self.canvas_nodes().find(|node| node.id == id)?;
        let keep = self.is_added(&id, cx).then(|| {
            let kept = id.clone();
            div().debug_selector(|| "diagram-keep-node".into()).child(
                Button::new("diagram-keep-node", t!("Keep in workflow"))
                    .label_size(LabelSize::Small)
                    .start_icon(Icon::new(IconName::Plus).size(IconSize::Small))
                    .style(ButtonStyle::Filled)
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.keep_added(Some(vec![kept.clone()]), cx)
                    })),
            )
        });
        let title = if node.title.trim().is_empty() {
            t!("Untitled")
        } else {
            SharedString::from(node.title.clone())
        };
        let prompt = SharedString::from(node.prompt.trim().to_string());
        let result = self.render_node_result(&id, palette, window, cx);
        let section = |label: SharedString| {
            Label::new(label)
                .size(LabelSize::Small)
                .color(Color::Muted)
        };
        Some(
            v_flex()
                .debug_selector(|| "diagram-inspector".into())
                .occlude()
                .w(self.side_width())
                .p(px(INSPECTOR_PADDING))
                .gap(px(INSPECTOR_PADDING))
                .bg(palette.controls_background)
                .border(px(CONTROL_SEPARATOR_WIDTH))
                .border_color(palette.controls_separator)
                .child(
                    v_flex()
                        .gap(px(INSPECTOR_PADDING / 2.))
                        .child(section(t!("Name")))
                        .child(Label::new(title).size(LabelSize::Small)),
                )
                .children(keep)
                .child(
                    v_flex()
                        .gap(px(INSPECTOR_PADDING / 2.))
                        .child(section(t!("Prompt")))
                        .child(text_box(
                            "diagram-inspector-viewed-prompt",
                            &self.running.viewed_prompt_scroll,
                            Label::new(prompt).size(LabelSize::Small),
                            palette,
                            window,
                            cx,
                        )),
                )
                .children(result),
        )
    }

    /// The file of the run the history marks as picked: the past run looked at. Back to editing,
    /// none is, though the diagram may still show the run it showed before.
    fn marked_run(&self) -> Option<&std::path::Path> {
        if !self.viewing() {
            return None;
        }
        self.run_handle()?.path()
    }

    /// The popover under the toolbar, while it is open.
    pub(crate) fn render_history(
        &self,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let history = self.running.history.as_ref()?;
        let shown = self.marked_run().map(ToOwned::to_owned);
        let body = match &history.runs {
            None => Label::new(t!("Loading…"))
                .size(LabelSize::Small)
                .color(Color::Muted)
                .into_any_element(),
            Some(runs) if runs.is_empty() => Label::new(t!("This workflow has not been run yet."))
                .size(LabelSize::Small)
                .color(Color::Muted)
                .into_any_element(),
            Some(runs) => div()
                .debug_selector(|| "diagram-history-runs".into())
                .relative()
                .child(
                    v_flex()
                        .id("diagram-history-runs")
                        .max_h(px(HISTORY_MAX_HEIGHT))
                        // The rows stop short of the scrollbar, drawn over the right edge.
                        .pr(px(SCROLLBAR_ROOM))
                        .overflow_y_scroll()
                        .track_scroll(&history.scroll)
                        .children(runs.iter().enumerate().map(|(index, past)| {
                            let selected =
                                shown.is_some() && past.handle.path() == shown.as_deref();
                            self.render_past_run(index, past, selected, cx)
                        })),
                )
                .vertical_scrollbar_for(&history.scroll, window, cx)
                .into_any_element(),
        };
        Some(
            v_flex()
                .debug_selector(|| "diagram-history".into())
                .occlude()
                .w(self.side_width())
                .p(px(INSPECTOR_PADDING))
                .gap(px(INSPECTOR_PADDING / 2.))
                .bg(palette.controls_background)
                .border(px(CONTROL_SEPARATOR_WIDTH))
                .border_color(palette.controls_separator)
                .child(
                    Label::new(t!("Run history"))
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .child(body),
        )
    }

    fn render_past_run(
        &self,
        index: usize,
        past: &PastRun,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let run = past.handle.run(cx);
        let (_, _, failed) = run_counts(run);
        // The marks the nodes get (see [`crate::run::render_corner_mark`]).
        let (icon, color) = if run.stopped {
            (IconName::NodeStopped, Color::Warning)
        } else if failed > 0 {
            (IconName::NodeFailed, Color::Error)
        } else if run.is_finished() {
            (IconName::NodeDone, Color::Success)
        } else if past.handle.is_live() {
            (IconName::ArrowCircle, Color::Accent)
        } else {
            (IconName::Dash, Color::Muted)
        };
        let detail = run_detail(run, past.handle.is_live());
        div()
            .debug_selector(move || format!("diagram-history-run-{index}"))
            .cursor_pointer()
            .child(
                ListItem::new(("diagram-history-run", index))
                    .toggle_state(selected)
                    .start_slot(Icon::new(icon).size(IconSize::Small).color(color))
                    .child(
                        v_flex()
                            .min_w_0()
                            .child(
                                Label::new(started_label(past.started))
                                    .size(LabelSize::Small)
                                    .single_line()
                                    .truncate(),
                            )
                            .child(
                                Label::new(detail)
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted)
                                    .single_line()
                                    .truncate(),
                            ),
                    )
                    .on_click(cx.listener(move |view, _, _, cx| view.show_past_run(index, cx))),
            )
    }

    /// What node `id`'s task did in the run the diagram shows, in tabs: what it left and the
    /// files it changed, the prompt it was last sent, and each of its tries. Nothing for a task
    /// that never started.
    pub(crate) fn render_node_result(
        &self,
        id: &str,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let state = self.run_handle()?.run(cx).states.get(id)?.clone();
        let result = self.render_result_text(id, palette, window, cx);
        if state.tries.is_empty() {
            // A run that kept no tries: its result alone, as before tries were kept.
            return result.map(|result| {
                v_flex()
                    .gap(px(INSPECTOR_PADDING))
                    .child(result)
                    .children(self.render_changed_files(id, palette, cx))
            });
        }
        let current = self.running.task_tab;
        let tabs = TaskTab::ALL.map(|tab| {
            let key = tab.key();
            div()
                .debug_selector(move || format!("diagram-inspector-tab-{key}"))
                .child(
                    Button::new(SharedString::from(format!("diagram-inspector-tab-{key}")), tab.label())
                        .label_size(LabelSize::Small)
                        .size(ButtonSize::Compact)
                        .toggle_state(current == tab)
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.running.task_tab = tab;
                            cx.notify();
                        })),
                )
        });
        let body = match current {
            TaskTab::Result => v_flex()
                .gap(px(INSPECTOR_PADDING))
                .children(result.or_else(|| {
                    Some(
                        div().child(
                            Label::new(t!("No result yet"))
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        ),
                    )
                }))
                .children(self.render_changed_files(id, palette, cx)),
            TaskTab::Prompt => {
                let prompt = state
                    .tries
                    .last()
                    .and_then(|latest| latest.prompt.clone())
                    .map_or_else(|| t!("The prompt sent was not kept"), SharedString::from);
                v_flex().child(text_box(
                    "diagram-inspector-sent-prompt",
                    &self.running.sent_prompt_scroll,
                    Label::new(prompt).size(LabelSize::Small),
                    palette,
                    window,
                    cx,
                ))
            }
            TaskTab::Tries => {
                let now = orchestrator::now_ms();
                v_flex().gap(px(INSPECTOR_PADDING / 2.)).children(
                    state.tries.iter().enumerate().map(|(index, attempt)| {
                        let (icon, color, outcome) = match attempt.outcome {
                            Some(Status::Done) => (IconName::NodeDone, Color::Success, t!("Done")),
                            Some(_) if attempt.error.as_deref() == Some(orchestrator::STOPPED_ERROR) => {
                                (IconName::NodeStopped, Color::Warning, t!("Stopped"))
                            }
                            Some(_) => (IconName::NodeFailed, Color::Error, t!("Failed")),
                            None => (IconName::ArrowCircle, Color::Accent, t!("Running")),
                        };
                        let length = attempt.ended_at.unwrap_or(now).saturating_sub(attempt.started_at);
                        let line = format!(
                            "{} · {} · {} · {}",
                            t!("Try {number}", number = index + 1),
                            crate::results::clock_time(attempt.started_at),
                            crate::results::format_duration(length),
                            outcome
                        );
                        let error = attempt
                            .error
                            .clone()
                            .filter(|error| error != orchestrator::STOPPED_ERROR);
                        v_flex()
                            .debug_selector(move || format!("diagram-inspector-try-{}", index + 1))
                            .gap_0p5()
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .child(Icon::new(icon).size(IconSize::XSmall).color(color))
                                    .child(Label::new(line).size(LabelSize::Small)),
                            )
                            .children(error.map(|error| {
                                Label::new(error).size(LabelSize::XSmall).color(Color::Error)
                            }))
                    }),
                )
            }
        };
        Some(
            v_flex()
                .debug_selector(|| "diagram-inspector-run".into())
                .gap(px(INSPECTOR_PADDING / 2.))
                .child(h_flex().gap_1().children(tabs))
                .child(body),
        )
    }

    /// What node `id`'s task left in the run the diagram shows: its final answer, or why it
    /// failed, and a button to its chat. Nothing for a task that has not finished.
    fn render_result_text(
        &self,
        id: &str,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let state = self.run_handle()?.run(cx).states.get(id)?;
        let status = node_status(state.status);
        let text = match status {
            NodeStatus::Done => state.result.as_ref().map(|result| result.summary.clone()),
            NodeStatus::Failed => state.error.clone(),
            _ => None,
        }?;
        let has_chat = state.chat.is_some();
        let color = if status == NodeStatus::Failed {
            Color::Error
        } else {
            Color::Default
        };
        let node = id.to_string();
        let open_chat = has_chat.then(|| {
            div()
                .debug_selector(|| "diagram-inspector-result-chat".into())
                .child(
                    Button::new("diagram-inspector-result-chat", t!("Open chat"))
                        .label_size(LabelSize::Small)
                        .size(ButtonSize::Compact)
                        .start_icon(Icon::new(IconName::Chat).size(IconSize::Small))
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.open_node_chat(&node, window, cx);
                        })),
                )
        });
        Some(
            v_flex()
                .debug_selector(|| "diagram-inspector-result".into())
                .gap(px(INSPECTOR_PADDING / 2.))
                .child(
                    h_flex()
                        .justify_between()
                        .gap(px(INSPECTOR_PADDING))
                        .child(
                            Label::new(t!("Result"))
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        )
                        .children(open_chat),
                )
                .child(text_box(
                    "diagram-inspector-result-text",
                    &self.running.result_scroll,
                    Label::new(text).size(LabelSize::Small).color(color),
                    palette,
                    window,
                    cx,
                )),
        )
    }
}

/// Text to read in a frame like the inspector's fields: past [`RESULT_MAX_HEIGHT`] it scrolls,
/// with a scrollbar over its right edge.
fn text_box(
    id: &'static str,
    scroll: &ScrollHandle,
    text: Label,
    palette: &Palette,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    div()
        .debug_selector(move || id.into())
        .rounded(px(INSPECTOR_FIELD_CORNER_RADIUS))
        .border(px(CONTROL_SEPARATOR_WIDTH))
        .border_color(palette.field_border)
        .bg(palette.field_background)
        .child(
            div()
                .relative()
                .child(
                    div()
                        .id(id)
                        .max_h(px(RESULT_MAX_HEIGHT))
                        .p(px(INSPECTOR_FIELD_PADDING))
                        // The text stops short of the scrollbar, drawn over the right edge.
                        .pr(px(SCROLLBAR_ROOM))
                        .overflow_y_scroll()
                        .track_scroll(scroll)
                        .child(text),
                )
                .vertical_scrollbar_for(scroll, window, cx),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        run::tests::{FakeStarter, runnable},
        view::tests::{init, saved},
    };
    use agent_chat::RunHandle;
    use gpui::{Modifiers, TestAppContext, VisualTestContext};
    use orchestrator::TaskResult;
    use std::{path::PathBuf, rc::Rc, time::Duration};

    /// A saved run of [`runnable`] in which "plan" ended with `status`, leaving `text`.
    fn past(status: Status, text: &str, name: &str, age: u64) -> PastRun {
        PastRun {
            handle: RunHandle::from_saved_at(
                past_run(status, text),
                PathBuf::from(format!("/runs/{name}.json")),
            ),
            started: SystemTime::now() - Duration::from_secs(age),
        }
    }

    fn past_run(status: Status, text: &str) -> Run {
        let mut run = Run::new(runnable().to_workflow().unwrap()).unwrap();
        let state = run.states.get_mut("plan").unwrap();
        state.status = status;
        state.attempts = 1;
        state.chat = Some("chat-plan".into());
        if status == Status::Done {
            state.result = Some(TaskResult {
                commit: "abc".into(),
                summary: text.into(),
                ..Default::default()
            });
        } else {
            state.error = Some(text.into());
        }
        run
    }

    fn click(selector: &'static str, cx: &mut VisualTestContext) {
        let bounds = cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} is drawn"));
        cx.simulate_click(bounds.center(), Modifiers::none());
        cx.run_until_parked();
    }

    #[gpui::test]
    async fn the_history_lists_the_runs_and_shows_the_one_picked(cx: &mut TestAppContext) {
        init(cx);
        let (_directory, store) = saved(&runnable());
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(runnable(), store, cx));
        let starter = Rc::new(FakeStarter::default());
        *starter.history.borrow_mut() = vec![
            past(Status::Failed, "tests failed", "newer", 60),
            past(Status::Done, "Wrote the plan.", "older", 3600),
        ];
        view.update(cx, |view, cx| view.set_run_starter(starter.clone(), cx));
        cx.run_until_parked();
        let status = |cx: &mut VisualTestContext| {
            view.read_with(cx, |view, cx| view.node_run("plan", cx).map(|run| run.status))
        };

        let shown =
            |selector: &'static str, cx: &mut VisualTestContext| cx.debug_bounds(selector).is_some();

        // The history, the settings and the inspector take one another's place.
        click("diagram-node-plan", cx);
        assert!(shown("diagram-inspector", cx));
        click("diagram-history-button", cx);
        assert!(shown("diagram-history", cx));
        assert!(!shown("diagram-inspector", cx), "the history closes the inspector");
        click("diagram-settings-button", cx);
        assert!(shown("diagram-settings", cx));
        assert!(!shown("diagram-history", cx), "the settings close the history");
        click("diagram-history-button", cx);
        assert!(!shown("diagram-settings", cx), "the history closes the settings");

        assert!(shown("diagram-history", cx));
        assert!(shown("diagram-history-run-0", cx));
        assert!(shown("diagram-history-run-1", cx));
        // The rows leave the scrollbar its own room.
        let row = cx.debug_bounds("diagram-history-run-0").unwrap();
        let list = cx.debug_bounds("diagram-history-runs").unwrap();
        assert!(
            f32::from(list.right() - row.right()) >= SCROLLBAR_ROOM - 0.5,
            "{row:?} in {list:?}"
        );
        assert_eq!(status(cx), None, "nothing is shown until a run is picked");

        click("diagram-history-run-1", cx);
        assert_eq!(status(cx), Some(NodeStatus::Done));
        // The inspector of "plan" says what it left; the history makes way for it.
        click("diagram-node-plan", cx);
        assert!(shown("diagram-inspector-result", cx));
        assert!(!shown("diagram-history", cx), "a selection closes the history");
        // "Open chat" is beside the "Result" label, above the framed text.
        let chat = cx.debug_bounds("diagram-inspector-result-chat").unwrap();
        let text = cx.debug_bounds("diagram-inspector-result-text").unwrap();
        assert!(chat.bottom() <= text.top(), "{chat:?} above {text:?}");

        click("diagram-history-button", cx);
        click("diagram-history-run-0", cx);
        assert_eq!(status(cx), Some(NodeStatus::Failed));
        click("diagram-node-plan", cx);
        assert!(shown("diagram-inspector-result", cx));

        // Escape closes it; the run picked stays on the diagram.
        click("diagram-history-button", cx);
        assert!(shown("diagram-history", cx));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.debug_bounds("diagram-history").is_none());
        assert_eq!(status(cx), Some(NodeStatus::Failed));
    }

    #[gpui::test]
    async fn a_past_run_shows_the_diagram_it_ran_and_nothing_can_edit_it(
        cx: &mut TestAppContext,
    ) {
        init(cx);
        // Since the run, "plan" was renamed and moved, and "review" was added.
        let ran = runnable();
        let mut now = runnable();
        now.nodes[0].title = "Plan it".into();
        now.nodes[0].x = 600.;
        now.add_node("Review", 0., 400.);
        let (directory, store) = saved(&now);
        let file = directory.path().join(format!("{}.json", now.id));
        let on_disk = || std::fs::read(&file).unwrap();
        let before = on_disk();
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(now, store, cx));
        let mut run = past_run(Status::Failed, "tests failed");
        run.diagram = Some(ran);
        let starter = Rc::new(FakeStarter::default());
        *starter.history.borrow_mut() = vec![PastRun {
            handle: RunHandle::from_saved_at(run, PathBuf::from("/runs/older.json")),
            started: SystemTime::now() - Duration::from_secs(60),
        }];
        view.update(cx, |view, cx| view.set_run_starter(starter.clone(), cx));
        cx.run_until_parked();
        let editing =view.read_with(cx, |view, _| view.diagram.clone());
        let titles = |cx: &mut VisualTestContext| {
            view.read_with(cx, |view, _| {
                view.node_cards()
                    .iter()
                    .map(|card| card.title.to_string())
                    .collect::<Vec<_>>()
            })
        };
        assert_eq!(titles(cx), ["Plan it", "Build", "Review"]);

        // The latest run is on the diagram, as on opening it.
        let latest = past(Status::Done, "Wrote the plan.", "latest", 30).handle;
        view.update(cx, |view, cx| view.show_run(latest, cx));
        let marked = |cx: &mut VisualTestContext| {
            view.read_with(cx, |view, _| view.marked_run().map(ToOwned::to_owned))
        };
        click("diagram-history-button", cx);
        assert_eq!(marked(cx), None, "editing, no run is marked");
        click("diagram-history-run-0", cx);
        assert!(view.read_with(cx, |view, _| view.viewing()));
        assert_eq!(marked(cx), Some(PathBuf::from("/runs/older.json")));
        assert_eq!(titles(cx), ["Plan", "Build"], "drawn as it was when it ran");
        assert!(cx.debug_bounds("diagram-viewing").is_some());
        for edit in [
            "diagram-undo",
            "diagram-redo",
            "diagram-run",
            "diagram-add-node",
            "diagram-auto-layout",
            "diagram-settings-button",
        ] {
            assert!(cx.debug_bounds(edit).is_none(), "{edit} is hidden");
        }
        assert!(cx.debug_bounds("diagram-history-button").is_some());
        assert!(cx.debug_bounds("diagram-fit-view").is_some());

        // Every way to edit is shut: dragging the node, deleting it, undo, the context menu.
        let plan = cx.debug_bounds("diagram-node-plan").unwrap().center();
        let none = Modifiers::none();
        cx.simulate_mouse_down(plan, gpui::MouseButton::Left, none);
        cx.simulate_mouse_move(
            plan + gpui::point(gpui::px(80.), gpui::px(40.)),
            gpui::MouseButton::Left,
            none,
        );
        cx.simulate_mouse_up(
            plan + gpui::point(gpui::px(80.), gpui::px(40.)),
            gpui::MouseButton::Left,
            none,
        );
        cx.run_until_parked();
        let selected = view.read_with(cx, |view, _| view.selected().map(ToOwned::to_owned));
        assert_eq!(selected.as_deref(), Some("plan"));
        // The inspector is there to read: what the task was asked, and what it left.
        assert!(cx.debug_bounds("diagram-inspector-viewed-prompt").is_some());
        assert!(cx.debug_bounds("diagram-inspector-result").is_some());
        cx.simulate_keystrokes("backspace");
        cx.simulate_keystrokes(if cfg!(target_os = "macos") { "cmd-z" } else { "ctrl-z" });
        cx.simulate_mouse_down(plan, gpui::MouseButton::Right, none);
        cx.run_until_parked();
        view.update(cx, |view, cx| view.add_node(cx));
        cx.executor().advance_clock(crate::interaction::SAVE_DELAY * 2);
        cx.run_until_parked();
        assert_eq!(titles(cx), ["Plan", "Build"]);
        assert_eq!(view.read_with(cx, |view, _| view.diagram.clone()), editing);
        assert_eq!(on_disk(), before, "nothing was written");

        // Back to editing: the diagram as it is, which edits again.
        click("diagram-back-to-editing", cx);
        assert!(!view.read_with(cx, |view, _| view.viewing()));
        assert!(cx.debug_bounds("diagram-viewing").is_none());
        assert_eq!(titles(cx), ["Plan it", "Build", "Review"]);
        assert_eq!(
            view.read_with(cx, |view, cx| view.node_run("plan", cx).map(|run| run.status)),
            Some(NodeStatus::Done),
            "the run shown before is back"
        );
        assert_eq!(marked(cx), None, "but it is not marked as picked");
        view.update(cx, |view, cx| view.add_node(cx));
        assert_eq!(titles(cx).len(), 4);
        drop(view);
        drop(directory);
    }

    #[gpui::test]
    async fn the_run_shown_on_opening_leaves_the_diagram_editable(cx: &mut TestAppContext) {
        init(cx);
        let (_directory, store) = saved(&runnable());
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(runnable(), store, cx));
        let shown = past(Status::Done, "Wrote the plan.", "latest", 60).handle;
        view.update(cx, |view, cx| view.show_run(shown, cx));
        cx.run_until_parked();
        assert!(!view.read_with(cx, |view, _| view.viewing()));
        assert!(cx.debug_bounds("diagram-viewing").is_none());
        assert!(cx.debug_bounds("diagram-add-node").is_some());
        view.update(cx, |view, cx| view.add_node(cx));
        assert_eq!(view.read_with(cx, |view, _| view.diagram.nodes.len()), 3);
    }

    #[gpui::test]
    async fn the_toolbar_offers_the_history_once_there_are_runs_and_fit_once_there_are_nodes(
        cx: &mut TestAppContext,
    ) {
        init(cx);
        let empty = Diagram::new("Empty");
        let (_directory, store) = saved(&empty);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(empty, store, cx));
        let starter = Rc::new(FakeStarter::default());
        view.update(cx, |view, cx| view.set_run_starter(starter.clone(), cx));
        cx.run_until_parked();
        let shown =
            |selector: &'static str, cx: &mut VisualTestContext| cx.debug_bounds(selector).is_some();
        assert!(!shown("diagram-history-button", cx), "it never ran");
        assert!(!shown("diagram-fit-view", cx), "nothing to fit");
        assert!(shown("diagram-empty-add-node", cx));

        view.update(cx, |view, cx| view.add_node(cx));
        cx.run_until_parked();
        for selector in [
            "diagram-run",
            "diagram-add-node",
            "diagram-fit-view",
            "diagram-auto-layout",
        ] {
            assert!(shown(selector, cx), "{selector} once there is a node");
        }
        assert!(!shown("diagram-empty-add-node", cx));

        // Runs found on disk, as when a diagram that ran before is opened.
        *starter.history.borrow_mut() = vec![past(Status::Done, "Wrote the plan.", "older", 60)];
        view.update(cx, |view, cx| view.set_run_starter(starter.clone(), cx));
        cx.run_until_parked();
        assert!(shown("diagram-history-button", cx));
    }

    #[test]
    fn a_run_is_counted_by_how_far_it_got() {
        let mut run = Run::new(runnable().to_workflow().unwrap()).unwrap();
        assert_eq!(run_counts(&run), (0, 2, 0));
        run.states.get_mut("plan").unwrap().status = Status::Done;
        run.states.get_mut("build").unwrap().status = Status::Failed;
        assert_eq!(run_counts(&run), (1, 2, 1));
    }

    #[test]
    fn a_stopped_run_says_so_and_does_not_count_what_the_stop_cut_short_as_failures() {
        let mut run = Run::new(runnable().to_workflow().unwrap()).unwrap();
        run.start("plan").unwrap();
        assert_eq!(run_detail(&run, true), "0 of 2 done · Running now");
        // The same run read back from its file, with nothing carrying it out.
        assert_eq!(run_detail(&run, false), "0 of 2 done · Interrupted");
        run.stop();
        assert_eq!(run_detail(&run, true), "0 of 2 done · Stopped");

        let mut failed = Run::new(runnable().to_workflow().unwrap()).unwrap();
        failed.start("plan").unwrap();
        failed.fail("plan", "broke").unwrap();
        assert_eq!(run_detail(&failed, false), "0 of 2 done · 1 failed");
    }

    #[gpui::test]
    async fn the_inspector_shows_the_prompt_a_task_was_sent_and_its_tries(
        cx: &mut TestAppContext,
    ) {
        init(cx);
        let (_directory, store) = saved(&runnable());
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(runnable(), store, cx));
        let mut workflow = runnable().to_workflow().unwrap();
        workflow.tasks[0].retries = 1;
        let mut run = Run::new(workflow).unwrap();
        run.start("plan").unwrap();
        run.set_prompt("plan", "do plan, and what came before").unwrap();
        run.fail("plan", "flaky").unwrap();
        run.start("plan").unwrap();
        run.set_prompt("plan", "do plan again").unwrap();
        run.finish("plan").unwrap();
        view.update(cx, |view, cx| {
            view.set_run_starter(Rc::new(FakeStarter::default()), cx);
            view.show_run(RunHandle::from_saved(run), cx);
            view.select(Some(crate::edit::Selection::Node("plan".into())), cx);
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("diagram-inspector-run").is_some());

        let click = |selector: &'static str, cx: &mut VisualTestContext| {
            let bounds = cx.debug_bounds(selector).unwrap();
            cx.simulate_click(bounds.center(), Modifiers::none());
            cx.run_until_parked();
        };
        click("diagram-inspector-tab-prompt", cx);
        assert!(cx.debug_bounds("diagram-inspector-sent-prompt").is_some());
        click("diagram-inspector-tab-tries", cx);
        assert!(cx.debug_bounds("diagram-inspector-try-1").is_some());
        assert!(cx.debug_bounds("diagram-inspector-try-2").is_some());
        assert!(cx.debug_bounds("diagram-inspector-try-3").is_none());

        // "build" never started: nothing of the run for it.
        view.update(cx, |view, cx| {
            view.select(Some(crate::edit::Selection::Node("build".into())), cx)
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("diagram-inspector-run").is_none());
    }
}
