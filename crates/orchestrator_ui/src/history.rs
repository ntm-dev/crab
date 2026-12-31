//! The run history of a diagram: a tab of the results drawer lists every run of it, newest
//! first, with when it started and how far it got. Picking one shows that run on the nodes, its
//! statuses and, in the inspector, what each task left (see [`DiagramView::render_node_result`]).
//!
//! A past run is looked at, not edited: the diagram is drawn as it was when the run started
//! (the copy the run kept, see [`Run::diagram`]) and nothing can change it until "Back to
//! editing". That copy lives in [`Viewing`], never in [`DiagramView::diagram`], whose changes
//! are what gets saved. Only the viewport is shared, so panning stays where it was.

use crate::{
    activity::{ActivityPanel, Scope},
    chrome::{self, TabLook},
    run::node_status,
    run_status::running_icon,
    style::{
        CONTROL_SEPARATOR_WIDTH, INSPECTOR_FIELD_CORNER_RADIUS, INSPECTOR_FIELD_PADDING,
        INSPECTOR_PADDING, Palette,
    },
    view::{DiagramView, NodeStatus, display_title},
};
use agent_chat::{PastRun, RunHandle};
use gpui::{App, Context, ScrollHandle, Window};
use i18n::t;
use markdown::{HeadingLevelStyles, Markdown, MarkdownElement, MarkdownFont, MarkdownStyle};
use orchestrator::{Diagram, Run, Status};
use std::time::SystemTime;
use ui::{ListItem, LoadingBar, Tooltip, WithScrollbar, prelude::*};
use util::ResultExt as _;

/// The width of the list's scrollbar track (a 6 px thumb and 4 px around it), kept free of rows.
pub(crate) const SCROLLBAR_ROOM: f32 = 14.;
/// The tallest a task's result gets in the inspector before it scrolls, in pixels.
const RESULT_MAX_HEIGHT: f32 = 320.;
/// The room on each side of the name of a [`TaskTab`].
const TASK_TAB_PADDING: f32 = 2.;

/// The tabs of what the selected node's task did in the run shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum TaskTab {
    #[default]
    Result,
    /// What the task's agent did (see [`crate::activity`]).
    Activity,
    Prompt,
    Tries,
}

impl TaskTab {
    const ALL: [TaskTab; 4] = [
        TaskTab::Result,
        TaskTab::Activity,
        TaskTab::Prompt,
        TaskTab::Tries,
    ];

    fn key(self) -> &'static str {
        match self {
            TaskTab::Result => "result",
            TaskTab::Activity => "activity",
            TaskTab::Prompt => "prompt",
            TaskTab::Tries => "tries",
        }
    }

    fn label(self) -> SharedString {
        match self {
            TaskTab::Result => t!("Result"),
            TaskTab::Activity => t!("Activity"),
            TaskTab::Prompt => t!("Sent"),
            TaskTab::Tries => t!("Tries"),
        }
    }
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
        detail.push_str(&if is_held_up(run) {
            t!("Paused")
        } else if live {
            t!("Running now")
        } else {
            t!("Interrupted")
        });
    }
    detail
}

/// Whether tasks of `run` are paused and none runs.
pub(crate) fn is_held_up(run: &Run) -> bool {
    !run.paused().is_empty()
        && !run
            .states
            .values()
            .any(|state| state.status == Status::Running)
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
    /// Whether the toolbar offers "Results": the diagram has run (a run is shown or looked at,
    /// or some were found).
    pub(crate) fn has_history(&self) -> bool {
        self.running.has_runs || self.run_handle().is_some() || self.viewing()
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

    /// (Re)reads the runs of the diagram for the drawer's history; the list it showed stays
    /// until they are read.
    pub(crate) fn load_history(&mut self, cx: &mut Context<Self>) {
        let reading = self.run_starter().history(&self.diagram.id, cx);
        self.running.drawer._loading = Some(cx.spawn(async move |view, cx| {
            let runs = reading.await;
            view.update(cx, |view, cx| {
                view.running.has_runs = !runs.is_empty();
                view.running.drawer.runs = Some(runs);
                cx.notify();
            })
            .ok();
        }));
    }

    /// Shows run `index` of the history on the diagram. A finished or stopped run is looked
    /// at on the diagram it ran (see [`Viewing`]); the run going on now is the diagram's own, so
    /// picking it goes back to editing.
    fn show_past_run(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(past) = self
            .running
            .drawer
            .runs
            .as_ref()
            .and_then(|runs| runs.get(index))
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
        self.close_schedule();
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

    /// Shows the run of the diagram that is going on, if another view, another window or the
    /// diagram's schedule started it. While a past run is looked at, it is shown after that.
    pub(crate) fn pick_up_live_run(&mut self, cx: &mut Context<Self>) {
        let Some(live) = agent_chat::live_run_of_diagram(&self.diagram.id, cx) else {
            return;
        };
        let shown = match &self.running.viewing {
            Some(viewing) => viewing.previous.as_ref(),
            None => self.run_handle(),
        };
        if shown.is_some_and(|shown| shown.is_live() && shown.path() == live.path()) {
            return;
        }
        match &mut self.running.viewing {
            Some(viewing) => viewing.previous = Some(live),
            None => self.show_run(live, cx),
        }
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

    /// The strip under the toolbar while tasks of the diagram's run are paused: why, when they go
    /// on, and a button to have them go on now.
    pub(crate) fn render_pause_banner(
        &self,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if self.viewing() {
            return None;
        }
        let handle = self.run_handle()?;
        let paused = handle.run(cx).paused();
        let (first, pause) = paused.first()?;
        let title = self
            .canvas_nodes()
            .find(|node| node.id == *first)
            .map_or_else(|| first.to_string().into(), |node| display_title(&node.title));
        let line = if paused.len() == 1 {
            t!("\"{node}\" is paused.", node = title)
        } else {
            t!("{count} tasks are paused.", count = paused.len())
        };
        let reason = agent_chat::pause_label(pause, cx);
        let message = SharedString::from(pause.message.clone());
        Some(
            h_flex()
                .debug_selector(|| "diagram-paused".into())
                .occlude()
                .p(px(INSPECTOR_PADDING))
                .gap(px(INSPECTOR_PADDING))
                .bg(palette
                    .controls_background
                    .blend(cx.theme().status().warning_background))
                .border(px(CONTROL_SEPARATOR_WIDTH))
                .border_color(cx.theme().status().warning_border)
                .child(
                    Icon::new(IconName::Warning)
                        .size(IconSize::Small)
                        .color(Color::Warning),
                )
                .child(
                    div()
                        .id("diagram-paused-reason")
                        .flex_1()
                        .min_w_0()
                        .child(Label::new(format!("{line} {reason}")).size(LabelSize::Small))
                        .when(!message.is_empty(), |reason| {
                            reason.tooltip(Tooltip::text(message))
                        }),
                )
                .child(
                    div()
                        .flex_none()
                        .debug_selector(|| "diagram-continue-run".into())
                        .child(
                            Button::new("diagram-continue-run", t!("Continue"))
                                .label_size(LabelSize::Small)
                                .start_icon(Icon::new(IconName::PlayFilled).size(IconSize::Small))
                                .style(ButtonStyle::Filled)
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.continue_paused_run(window, cx)
                                })),
                        ),
                ),
        )
    }

    fn continue_paused_run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(handle), Some(workspace)) = (self.run_handle().cloned(), self.workspace.clone())
        else {
            return;
        };
        let starter = self.run_starter();
        // Deferred: carrying out a saved run again changes this view while it is being updated.
        window.defer(cx, move |_, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    starter.continue_paused(workspace, &handle, cx)
                })
                .log_err();
        });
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
        let section =
            |label: SharedString| Label::new(label).size(LabelSize::Small).color(Color::Muted);
        Some(
            v_flex()
                .debug_selector(|| "diagram-inspector".into())
                .w_full()
                .p(px(INSPECTOR_PADDING))
                .gap(px(INSPECTOR_PADDING))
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

    /// The drawer's "Run history": every run, newest first, or with "Durations" on, a chart of
    /// how long they took.
    pub(crate) fn render_run_history(
        &self,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let chart = self.running.drawer.chart;
        let toggle = Button::new("diagram-history-durations", t!("Durations"))
            .label_size(LabelSize::Small)
            .start_icon(Icon::new(IconName::Table).size(IconSize::Small))
            .toggle_state(chart)
            .on_click(cx.listener(|view, _, _, cx| view.toggle_duration_chart(cx)));
        let body = if chart {
            self.render_durations(palette, cx)
        } else {
            self.render_past_runs(window, cx)
        };
        v_flex()
            .debug_selector(|| "diagram-history".into())
            .relative()
            .size_full()
            .when(self.running.drawer.runs.is_none(), |this| {
                this.child(LoadingBar::new("diagram-history-loading").delayed().at_top())
            })
            .child(
                h_flex()
                    .flex_none()
                    .justify_end()
                    .px(px(INSPECTOR_PADDING))
                    .pt(px(INSPECTOR_PADDING / 2.))
                    .child(
                        div()
                            .debug_selector(|| "diagram-history-durations".into())
                            .child(toggle),
                    ),
            )
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    fn render_past_runs(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let drawer = &self.running.drawer;
        let message = |text: SharedString| {
            div()
                .px(px(INSPECTOR_PADDING))
                .child(Label::new(text).size(LabelSize::Small).color(Color::Muted))
                .into_any_element()
        };
        let Some(runs) = drawer.runs.as_ref() else {
            return message(t!("Loading…"));
        };
        if runs.is_empty() {
            return message(t!("This workflow has not been run yet."));
        }
        let shown = self.marked_run().map(ToOwned::to_owned);
        let scroll = drawer.scroll.clone();
        div()
            .debug_selector(|| "diagram-history-runs".into())
            .relative()
            .size_full()
            .child(
                v_flex()
                    .id("diagram-history-runs")
                    .size_full()
                    // The rows stop short of the scrollbar, drawn over the right edge.
                    .pr(px(SCROLLBAR_ROOM))
                    .overflow_y_scroll()
                    .track_scroll(&scroll)
                    .children(runs.iter().enumerate().map(|(index, past)| {
                        let selected = shown.is_some() && past.handle.path() == shown.as_deref();
                        self.render_past_run(index, past, selected, cx)
                    })),
            )
            .custom_scrollbars(
                chrome::scrollbar("diagram-history-scrollbar", &scroll, cx),
                window,
                cx,
            )
            .into_any_element()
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
        let still = |icon: IconName, color: Color| {
            Icon::new(icon)
                .size(IconSize::Small)
                .color(color)
                .into_any_element()
        };
        let mark = if run.stopped {
            still(IconName::NodeStopped, Color::Warning)
        } else if failed > 0 {
            still(IconName::NodeFailed, Color::Error)
        } else if run.is_finished() {
            still(IconName::NodeDone, Color::Success)
        } else if past.handle.is_live() {
            running_icon(
                ("diagram-history-running", index),
                IconSize::Small,
                self.drawn().settings.animation,
                cx,
            )
        } else {
            still(IconName::Dash, Color::Muted)
        };
        let detail = run_detail(run, past.handle.is_live());
        div()
            .debug_selector(move || format!("diagram-history-run-{index}"))
            .cursor_pointer()
            .child(
                ListItem::new(("diagram-history-run", index))
                    .toggle_state(selected)
                    .start_slot(mark)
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
        let result = self.render_result_text(id, state.tries.is_empty(), palette, window, cx);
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
            chrome::tab(
                format!("diagram-inspector-tab-{}", tab.key()),
                tab.label(),
                None,
                TabLook {
                    selected: current == tab,
                    at_border: false,
                    padding: TASK_TAB_PADDING,
                },
                palette,
                cx,
            )
            .on_click(cx.listener(move |view, _, _, cx| {
                view.running.task_tab = tab;
                cx.notify();
            }))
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
            TaskTab::Activity => v_flex().map(|this| match &self.running.activity {
                Some((_, panel)) => this.child(panel.clone()),
                None => this.child(
                    Label::new(t!("The task has no chat yet"))
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                ),
            }),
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
                        let still = |icon: IconName, color: Color| {
                            Icon::new(icon)
                                .size(IconSize::XSmall)
                                .color(color)
                                .into_any_element()
                        };
                        let (mark, outcome) = match attempt.outcome {
                            Some(Status::Done) => {
                                (still(IconName::NodeDone, Color::Success), t!("Done"))
                            }
                            Some(_)
                                if attempt.error.as_deref()
                                    == Some(orchestrator::STOPPED_ERROR) =>
                            {
                                (still(IconName::NodeStopped, Color::Warning), t!("Stopped"))
                            }
                            Some(_) => (still(IconName::NodeFailed, Color::Error), t!("Failed")),
                            None => (
                                running_icon(
                                    ("diagram-try-running", index),
                                    IconSize::XSmall,
                                    self.drawn().settings.animation,
                                    cx,
                                ),
                                t!("Running"),
                            ),
                        };
                        let length = attempt
                            .ended_at
                            .unwrap_or(now)
                            .saturating_sub(attempt.started_at);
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
                                    .child(mark)
                                    .child(Label::new(line).size(LabelSize::Small)),
                            )
                            .children(error.map(|error| {
                                Label::new(error)
                                    .size(LabelSize::XSmall)
                                    .color(Color::Error)
                            }))
                    }),
                )
            }
        };
        Some(
            v_flex()
                .debug_selector(|| "diagram-inspector-run".into())
                .gap(px(INSPECTOR_PADDING))
                .child(
                    h_flex()
                        .relative()
                        .items_end()
                        .child(chrome::tab_line(palette))
                        .child(chrome::tab_strip("diagram-inspector-tabs", tabs)),
                )
                .child(body),
        )
    }

    /// Follows what the chat of the selected node's task does, while that is what is shown.
    pub(crate) fn sync_activity(&mut self, cx: &mut Context<Self>) {
        let chat = self
            .selected()
            .filter(|_| self.running.task_tab == TaskTab::Activity)
            .and_then(|id| self.run_handle()?.run(cx).states.get(id)?.chat.clone());
        let shown = self.running.activity.as_ref().map(|(chat, _)| chat);
        if shown == chat.as_ref() {
            return;
        }
        self.running.activity = chat.and_then(|chat| {
            let workspace = self.workspace.clone()?;
            let feed = self.running.activity_feed(&workspace, &chat, cx)?;
            let panel = cx.new(|cx| ActivityPanel::new(feed, Scope::Everyone, true, workspace, cx));
            Some((chat, panel))
        });
    }

    /// Reads the selected node's result as markdown, once per text.
    pub(crate) fn sync_result_markdown(&mut self, cx: &mut Context<Self>) {
        let text = self.selected().and_then(|id| {
            let state = self.run_handle()?.run(cx).states.get(id)?;
            (state.status == Status::Done)
                .then(|| state.result.as_ref())
                .flatten()
                .map(|result| SharedString::from(result.summary.clone()))
        });
        let shown = self.running.result_markdown.as_ref().map(|(text, _)| text);
        if shown == text.as_ref() {
            return;
        }
        self.running.result_scroll.set_offset(Default::default());
        self.running.result_markdown = text.map(|text| {
            let markdown = cx.new(|cx| Markdown::new(text.clone(), None, None, cx));
            (text, markdown)
        });
    }

    /// What node `id`'s task left in the run the diagram shows: its final answer, as a preview or
    /// as it was written, or why it failed, and a button to its chat. `titled`: no tab above says
    /// that it is the result. Nothing for a task that has not finished.
    fn render_result_text(
        &self,
        id: &str,
        titled: bool,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let state = self.run_handle()?.run(cx).states.get(id)?;
        let status = node_status(state.status);
        let text = match status {
            NodeStatus::Done => state.result.as_ref().map(|result| result.summary.clone()),
            NodeStatus::Failed => state.error.clone(),
            NodeStatus::Paused => state
                .pause
                .as_ref()
                .map(|pause| format!("{}\n\n{}", agent_chat::pause_label(pause, cx), pause.message)),
            _ => None,
        }?;
        let has_chat = state.chat.is_some();
        let raw = self.running.raw_result;
        let preview = self
            .running
            .result_markdown
            .as_ref()
            .filter(|(read, _)| status == NodeStatus::Done && read.as_ref() == text.as_str())
            .map(|(_, markdown)| markdown.clone());
        let toggle = preview.is_some().then(|| {
            div()
                .debug_selector(|| "diagram-inspector-result-raw".into())
                .child(
                    Button::new("diagram-inspector-result-raw", t!("Raw"))
                        .label_size(LabelSize::Small)
                        .size(ButtonSize::Compact)
                        .start_icon(Icon::new(IconName::Code).size(IconSize::Small))
                        .toggle_state(raw)
                        .tooltip(Tooltip::text(t!("Show the text as the agent wrote it")))
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.running.raw_result = !view.running.raw_result;
                            view.running.result_scroll.set_offset(Default::default());
                            cx.notify();
                        })),
                )
        });
        let body = match preview.filter(|_| !raw) {
            Some(markdown) => div()
                .debug_selector(|| "diagram-inspector-result-preview".into())
                .child(MarkdownElement::new(markdown, result_style(window, cx)))
                .into_any_element(),
            None if status == NodeStatus::Failed => Label::new(text)
                .size(LabelSize::Small)
                .color(Color::Error)
                .into_any_element(),
            None => Label::new(text)
                .size(LabelSize::Small)
                .buffer_font(cx)
                .into_any_element(),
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
                            h_flex()
                                .gap(px(INSPECTOR_PADDING / 2.))
                                .when(titled, |this| {
                                    this.child(
                                        Label::new(t!("Result"))
                                            .size(LabelSize::Small)
                                            .color(Color::Muted),
                                    )
                                })
                                .children(toggle),
                        )
                        .children(open_chat),
                )
                .child(text_box(
                    "diagram-inspector-result-text",
                    &self.running.result_scroll,
                    body,
                    palette,
                    window,
                    cx,
                )),
        )
    }
}

/// How a result reads as a preview: at the size of the inspector's other text, its headings
/// hardly larger, to suit a narrow column.
fn result_style(window: &Window, cx: &App) -> MarkdownStyle {
    let mut style = MarkdownStyle::themed(MarkdownFont::Editor, window, cx);
    let size = |scale: f32| (TextSize::Small.rems(cx) * scale).into();
    style.base_text_style.font_size = size(1.);
    // Body text takes its size from the container, code from its own style.
    style.container_style.text.font_size = Some(size(1.));
    style.code_block.text.font_size = Some(size(1.));
    style.inline_code.font_size = Some(size(1.));
    let heading = |scale: f32| {
        Some(gpui::TextStyleRefinement {
            font_size: Some(size(scale)),
            font_weight: Some(gpui::FontWeight::SEMIBOLD),
            ..Default::default()
        })
    };
    style.heading_level_styles = Some(HeadingLevelStyles {
        h1: heading(1.3),
        h2: heading(1.2),
        h3: heading(1.1),
        h4: heading(1.),
        h5: heading(1.),
        h6: heading(1.),
    });
    style.soft_break_as_hard_break = true;
    style
}

/// Text to read in a frame like the inspector's fields: past [`RESULT_MAX_HEIGHT`] it scrolls,
/// with a scrollbar over its right edge.
pub(crate) fn text_box(
    id: &'static str,
    scroll: &ScrollHandle,
    text: impl IntoElement,
    palette: &Palette,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    text_box_up_to(RESULT_MAX_HEIGHT, id, scroll, text, palette, window, cx)
}

/// [`text_box`] that scrolls past `height` pixels.
pub(crate) fn text_box_up_to(
    height: f32,
    id: &'static str,
    scroll: &ScrollHandle,
    text: impl IntoElement,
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
                        .max_h(px(height))
                        .p(px(INSPECTOR_FIELD_PADDING))
                        // The text stops short of the scrollbar, drawn over the right edge.
                        .pr(px(SCROLLBAR_ROOM))
                        .overflow_y_scroll()
                        .track_scroll(scroll)
                        .child(text),
                )
                .custom_scrollbars(chrome::scrollbar((id, 0usize), scroll, cx), window, cx),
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
            view.read_with(cx, |view, cx| {
                view.node_run("plan", cx).map(|run| run.status)
            })
        };

        let shown = |selector: &'static str, cx: &mut VisualTestContext| {
            cx.debug_bounds(selector).is_some()
        };

        // With no run shown, "Results" opens straight onto the history.
        click("diagram-node-plan", cx);
        click("diagram-results", cx);
        assert!(shown("diagram-history", cx));
        assert!(shown("diagram-inspector", cx), "the sidebar stays");
        assert!(
            !shown("diagram-drawer-tab-overview", cx),
            "no run to sum up"
        );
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
        assert!(shown("diagram-history", cx), "still on the list");
        // The inspector of "plan" says what it left.
        click("diagram-node-plan", cx);
        assert!(shown("diagram-inspector-result", cx));
        // "Open chat" is beside the "Result" label, above the framed text.
        let chat = cx.debug_bounds("diagram-inspector-result-chat").unwrap();
        let text = cx.debug_bounds("diagram-inspector-result-text").unwrap();
        assert!(chat.bottom() <= text.top(), "{chat:?} above {text:?}");

        click("diagram-history-run-0", cx);
        assert_eq!(status(cx), Some(NodeStatus::Failed));

        // "Durations" swaps the list for how long the runs took, and back.
        click("diagram-history-durations", cx);
        assert!(!shown("diagram-history-runs", cx));
        click("diagram-history-durations", cx);
        assert!(shown("diagram-history-runs", cx));

        // Closing the drawer leaves the run picked on the diagram.
        click("diagram-drawer-close", cx);
        assert!(!shown("diagram-history", cx));
        assert_eq!(status(cx), Some(NodeStatus::Failed));
    }

    #[gpui::test]
    async fn a_past_run_shows_the_diagram_it_ran_and_nothing_can_edit_it(cx: &mut TestAppContext) {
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
        let editing = view.read_with(cx, |view, _| view.diagram.clone());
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
        click("diagram-results", cx);
        click("diagram-drawer-tab-history", cx);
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
        assert!(cx.debug_bounds("diagram-results").is_some());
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
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-z"
        } else {
            "ctrl-z"
        });
        cx.simulate_mouse_down(plan, gpui::MouseButton::Right, none);
        cx.run_until_parked();
        view.update(cx, |view, cx| view.add_node(cx));
        cx.executor()
            .advance_clock(crate::interaction::SAVE_DELAY * 2);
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
            view.read_with(cx, |view, cx| view
                .node_run("plan", cx)
                .map(|run| run.status)),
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
    async fn a_paused_run_says_why_and_offers_to_go_on(cx: &mut TestAppContext) {
        init(cx);
        let (_directory, store) = saved(&runnable());
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(runnable(), store, cx));
        let mut run = past_run(Status::Paused, "");
        run.states.get_mut("plan").unwrap().pause = Some(orchestrator::Pause {
            cause: orchestrator::PauseCause::UsageLimit,
            message: "limit reached".into(),
            resume_at: None,
            conflicted: Vec::new(),
        });
        let handle = RunHandle::from_saved_at(run, PathBuf::from("/runs/paused.json"));
        view.update(cx, |view, cx| view.show_run(handle, cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("diagram-paused").is_some());
        assert!(cx.debug_bounds("diagram-continue-run").is_some());
        assert_eq!(
            view.read_with(cx, |view, cx| view.node_run("plan", cx).map(|run| run.status)),
            Some(NodeStatus::Paused)
        );

        let done = past(Status::Done, "Wrote the plan.", "latest", 60).handle;
        view.update(cx, |view, cx| view.show_run(done, cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("diagram-paused").is_none());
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
        let shown = |selector: &'static str, cx: &mut VisualTestContext| {
            cx.debug_bounds(selector).is_some()
        };
        assert!(!shown("diagram-results", cx), "it never ran");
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
        assert!(shown("diagram-results", cx));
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
    async fn the_inspector_shows_the_prompt_a_task_was_sent_and_its_tries(cx: &mut TestAppContext) {
        init(cx);
        let (_directory, store) = saved(&runnable());
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(runnable(), store, cx));
        let mut workflow = runnable().to_workflow().unwrap();
        workflow.tasks[0].retries = 1;
        let mut run = Run::new(workflow).unwrap();
        run.start("plan").unwrap();
        run.set_prompt("plan", "do plan, and what came before")
            .unwrap();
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
