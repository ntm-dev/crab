//! The messages over the run's status bar: a task started, ended or failed, the run ended. The
//! newest is at the bottom: it slides up out of the top edge of the bar, pushing the others up a
//! row. Messages fade from the top down: the oldest first, never one under a message still shown;
//! when too many are shown the oldest fades early as it is pushed. Every message moves on the
//! same curve at the same time, so the rows stay evenly spaced while they move.

use crate::{
    run_status::{NamedText, STATUS_HEIGHT},
    style::{CONTROL_SEPARATOR_WIDTH, CONTROLS_MARGIN, Palette},
    view::{DiagramView, display_title},
};
use gpui::{SharedString, Window, px};
use i18n::t;
use orchestrator::{Run, STOPPED_ERROR, Status};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    time::{Duration, Instant},
};
use ui::prelude::*;

/// How long a message stays before it fades.
pub(crate) const LIFETIME: Duration = Duration::from_millis(4000);
const LEAVE: Duration = Duration::from_millis(380);
/// How long a push takes.
const MOVE: Duration = Duration::from_millis(280);
/// How long after the message over it a message starts fading, at the least, so they fade one
/// after the other from the top.
const FADE_STAGGER: Duration = Duration::from_millis(150);
/// The most messages shown at once; a newer one makes the oldest fade early.
pub(crate) const MAX_SHOWN: usize = 3;
pub(crate) const ROW_HEIGHT: f32 = 26.;
const ROW_GAP: f32 = 6.;
/// As wide as the status bar can be.
const MESSAGE_MAX_WIDTH: f32 = 640.;
/// How far under the bottom row the feed's edge is, so the row's shadow is not cut.
const SHADOW_ROOM: f32 = 4.;
/// How much of a task's error a message quotes: short enough to show whole beside the name in
/// a message as wide as it gets (the chat and the results drawer have the whole error).
const ERROR_CHARS: usize = 70;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tone {
    Started,
    Paused,
    Done,
    Failed,
}

pub(crate) struct Message {
    /// Only the task's name in it is cut short when it is too long.
    pub text: NamedText,
    pub tone: Tone,
    id: u64,
    leaving_at: Instant,
    /// Its row, counting up from the bar (0 is the newest's row). Drawn lower by the feed's
    /// [`RunFeed::lag`] while a push moves every row up together.
    row: f32,
}

fn progress(now: Instant, since: Instant, length: Duration) -> f32 {
    let elapsed = now.saturating_duration_since(since).as_secs_f32();
    (elapsed / length.as_secs_f32()).clamp(0., 1.)
}

/// Fast first, slow at the end.
fn ease_out(t: f32) -> f32 {
    1. - (1. - t).powi(3)
}

impl Message {
    pub(crate) fn is_leaving(&self, now: Instant) -> bool {
        now >= self.leaving_at
    }

    /// How high above the bottom of the feed it is drawn, `lag` rows below its row, and how
    /// opaque. A new message is opaque from the start: the feed's bottom edge hides it until it
    /// slides up.
    fn frame(&self, lag: f32, now: Instant) -> (f32, f32) {
        let leave = if self.is_leaving(now) {
            progress(now, self.leaving_at, LEAVE)
        } else {
            0.
        };
        ((self.row - lag) * (ROW_HEIGHT + ROW_GAP), 1. - leave)
    }

    fn gone(&self, now: Instant) -> bool {
        now >= self.leaving_at + LEAVE
    }
}

/// What the feed saw of a run last time, to tell what changed.
struct Seen {
    run: Option<PathBuf>,
    states: BTreeMap<String, (Status, u32)>,
    finished: bool,
}

#[derive(Default)]
pub(crate) struct RunFeed {
    messages: Vec<Message>,
    next_id: u64,
    seen: Option<Seen>,
    /// How many rows below their rows every message was drawn when the last push began, and
    /// when it began. The lag eases to 0 from there; one lag for all keeps the rows a row apart.
    lag_from: f32,
    pushed_at: Option<Instant>,
}

impl RunFeed {
    pub(crate) fn messages(&self) -> &[Message] {
        &self.messages
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.messages.is_empty()
    }

    /// How many rows below their rows the messages are drawn now.
    fn lag(&self, now: Instant) -> f32 {
        match self.pushed_at {
            Some(pushed_at) => self.lag_from * (1. - ease_out(progress(now, pushed_at, MOVE))),
            None => 0.,
        }
    }

    /// Where message `index` is drawn and how opaque. With `still` (motion reduced) every
    /// message sits in its row and only fades.
    pub(crate) fn frame(&self, index: usize, now: Instant, still: bool) -> (f32, f32) {
        let lag = if still { 0. } else { self.lag(now) };
        self.messages[index].frame(lag, now)
    }

    /// Shows `text` in the newest row, pushing the others up a row. The new one comes up from
    /// the row under it, behind the bar, as they move.
    pub(crate) fn push(&mut self, text: impl Into<NamedText>, tone: Tone, now: Instant) {
        let text = text.into();
        self.lag_from = self.lag(now) + 1.;
        self.pushed_at = Some(now);
        for message in &mut self.messages {
            message.row += 1.;
        }
        // Not before the message over it has started fading.
        let leaving_at = self
            .messages
            .last()
            .map_or(now + LIFETIME, |over| {
                (now + LIFETIME).max(over.leaving_at + FADE_STAGGER)
            });
        self.messages.push(Message {
            text,
            tone,
            id: self.next_id,
            leaving_at,
            row: 0.,
        });
        self.next_id += 1;
        let staying = self.messages.iter().filter(|m| !m.is_leaving(now)).count();
        for message in self
            .messages
            .iter_mut()
            .filter(|m| !m.is_leaving(now))
            .take(staying.saturating_sub(MAX_SHOWN))
        {
            message.leaving_at = now;
        }
    }

    /// Forgets the messages that have faded.
    pub(crate) fn prune(&mut self, now: Instant) {
        self.messages.retain(|message| !message.gone(now));
    }

    /// Forgets the run it followed; the messages shown fade as they would.
    pub(crate) fn forget_run(&mut self) {
        self.seen = None;
    }

    /// Adds a message for each change in `run` since the last call: tasks that ended first, then
    /// tasks that started, then the end of the run. A run seen for the first time is announced
    /// only if it has just begun (no task ended, none tried twice); otherwise it is taken as it
    /// is, so opening a diagram halfway through a run does not replay it.
    pub(crate) fn observe(
        &mut self,
        key: Option<PathBuf>,
        run: &Run,
        title: impl Fn(&str) -> SharedString,
        now: Instant,
    ) {
        let states: BTreeMap<String, (Status, u32)> = run
            .states
            .iter()
            .map(|(id, state)| (id.clone(), (state.status, state.attempts)))
            .collect();
        let finished = run.is_finished();
        let seen = match self.seen.take() {
            Some(seen) if seen.run == key => seen,
            _ => {
                let fresh = run.states.values().all(|state| {
                    matches!(state.status, Status::Ready | Status::Blocked | Status::Running)
                        && state.attempts <= 1
                });
                Seen {
                    run: key.clone(),
                    states: if fresh {
                        BTreeMap::default()
                    } else {
                        states.clone()
                    },
                    finished: !fresh && finished,
                }
            }
        };
        let mut ended = Vec::new();
        let mut started = Vec::new();
        for task in &run.workflow.tasks {
            let Some(state) = run.states.get(&task.id) else {
                continue;
            };
            let (was, attempts) = seen
                .states
                .get(&task.id)
                .copied()
                .unwrap_or((Status::Blocked, 0));
            let name = title(&task.id);
            let error = || error_line(state.error.as_deref().unwrap_or_default());
            // The name goes in after the line is translated, so only it gives way.
            let task_mark = NamedText::mark();
            let named = |line: SharedString| NamedText::around(line, name.clone());
            if was == Status::Running {
                match state.status {
                    Status::Done => ended.push((
                        named(t!("{task} is done", task = task_mark)),
                        Tone::Done,
                    )),
                    Status::Failed if state.error.as_deref() != Some(STOPPED_ERROR) => ended.push((
                        named(t!("{task} failed: {error}", task = task_mark, error = error())),
                        Tone::Failed,
                    )),
                    Status::Ready => ended.push((
                        named(t!(
                            "{task} failed and will be tried again: {error}",
                            task = task_mark,
                            error = error()
                        )),
                        Tone::Failed,
                    )),
                    Status::Paused => ended.push((
                        named(t!("{task} is paused", task = task_mark)),
                        Tone::Paused,
                    )),
                    _ => {}
                }
            }
            if state.status == Status::Running && was == Status::Paused {
                started.push((named(t!("{task} goes on", task = task_mark)), Tone::Started));
            } else if state.status == Status::Running && (was != Status::Running || state.attempts > attempts)
            {
                let text = if state.attempts > 1 {
                    named(t!(
                        "Trying {task} again (attempt {attempt})",
                        task = task_mark,
                        attempt = state.attempts
                    ))
                } else {
                    named(t!("Started {task}", task = task_mark))
                };
                started.push((text, Tone::Started));
            }
        }
        for (text, tone) in ended.into_iter().chain(started) {
            self.push(text, tone, now);
        }
        if finished && !seen.finished {
            let (done, total) = run.progress();
            let failed = run
                .states
                .values()
                .filter(|state| state.status == Status::Failed)
                .count();
            if run.stopped {
                self.push(t!("The run was stopped"), Tone::Failed, now);
            } else if failed > 0 || done < total {
                self.push(
                    t!(
                        "The run ended: {done} of {total} tasks done, {failed} failed",
                        done = done,
                        total = total,
                        failed = failed
                    ),
                    Tone::Failed,
                    now,
                );
            } else {
                self.push(t!("All {total} tasks are done", total = total), Tone::Done, now);
            }
        }
        self.seen = Some(Seen {
            run: key,
            states,
            finished,
        });
    }
}

/// The first line of an error, cut short.
fn error_line(error: &str) -> String {
    let line = error.lines().next().unwrap_or_default().trim();
    if line.chars().count() > ERROR_CHARS {
        let cut: String = line.chars().take(ERROR_CHARS).collect();
        format!("{cut}…")
    } else {
        line.to_string()
    }
}

impl DiagramView {
    /// Keeps the feed up with the run being carried out, and asks for frames while a message
    /// moves or fades.
    pub(crate) fn sync_feed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let now = Instant::now();
        self.running.feed.prune(now);
        match self.run_handle() {
            Some(handle) if handle.is_live() && !self.viewing() => {
                let key = handle.path().map(ToOwned::to_owned);
                let titles: BTreeMap<String, SharedString> = self
                    .canvas_nodes()
                    .map(|node| (node.id.clone(), display_title(&node.title)))
                    .collect();
                let run = handle.run(cx).clone();
                self.running.feed.observe(
                    key,
                    &run,
                    |id| {
                        titles
                            .get(id)
                            .cloned()
                            .unwrap_or_else(|| SharedString::from(id.to_string()))
                    },
                    now,
                );
            }
            _ => self.running.feed.forget_run(),
        }
        if !self.running.feed.is_empty() {
            window.request_animation_frame();
        }
    }

    pub(crate) fn render_feed(&self, palette: &Palette, cx: &mut Context<Self>) -> Option<Div> {
        if self.running.feed.is_empty() {
            return None;
        }
        let now = Instant::now();
        let still = cx.reduce_motion();
        let feed = &self.running.feed;
        let rows = feed.messages().iter().enumerate().map(|(index, message)| {
            let (bottom, opacity) = feed.frame(index, now, still);
            let (icon, color) = match message.tone {
                Tone::Started => (IconName::PlayFilled, Color::Accent),
                Tone::Paused => (IconName::DebugPause, Color::Warning),
                Tone::Done => (IconName::NodeDone, Color::Success),
                Tone::Failed => (IconName::NodeFailed, Color::Error),
            };
            h_flex()
                .absolute()
                .left_0()
                .right_0()
                .bottom(px(bottom + SHADOW_ROOM))
                .justify_center()
                .opacity(opacity)
                .child(
                    h_flex()
                        .debug_selector({
                            let id = message.id;
                            move || format!("diagram-feed-message-{id}")
                        })
                        .h(px(ROW_HEIGHT))
                        .max_w(px(MESSAGE_MAX_WIDTH))
                        .px_2p5()
                        .gap_1p5()
                        .rounded_full()
                        .bg(palette.controls_background)
                        .border(px(CONTROL_SEPARATOR_WIDTH))
                        .border_color(palette.controls_separator)
                        .shadow_sm()
                        .child(Icon::new(icon).size(IconSize::XSmall).color(color))
                        .child(message.text.render(Color::Default)),
                )
        });
        // Over the status bar while it shows, where it was once it is gone. The bottom edge
        // hides a message until it slides up out of it.
        let above = if self.can_follow(cx) {
            STATUS_HEIGHT + ROW_GAP
        } else {
            0.
        };
        // Room under the bottom row, inside the edge, for its shadow.
        let height = (MAX_SHOWN + 1) as f32 * (ROW_HEIGHT + ROW_GAP) + SHADOW_ROOM;
        Some(
            div()
                .debug_selector(|| "diagram-feed".into())
                .absolute()
                .left_0()
                .right_0()
                .bottom(px(CONTROLS_MARGIN + above - SHADOW_ROOM))
                .h(px(height))
                .overflow_hidden()
                .children(rows),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run::tests::runnable;

    fn titles(id: &str) -> SharedString {
        SharedString::from(id.to_uppercase())
    }

    fn texts(feed: &RunFeed) -> Vec<String> {
        feed.messages().iter().map(|m| m.text.text()).collect()
    }

    #[test]
    fn a_message_rises_in_from_behind_the_bar_stays_then_fades_in_its_row() {
        let start = Instant::now();
        let mut feed = RunFeed::default();
        feed.push("hello", Tone::Started, start);

        let (bottom, opacity) = feed.frame(0, start, false);
        assert_eq!(opacity, 1., "opaque: the feed's edge hides it until it slides up");
        assert_eq!(bottom, -(ROW_HEIGHT + ROW_GAP), "starts a row below, under the edge");

        let settled = start + MOVE;
        assert_eq!(feed.frame(0, settled, false), (0., 1.));
        assert_eq!(feed.frame(0, start + LIFETIME, false), (0., 1.));

        let fading = start + LIFETIME + LEAVE / 2;
        let (bottom, opacity) = feed.frame(0, fading, false);
        assert!(bottom == 0. && opacity > 0. && opacity < 1.);

        feed.prune(start + LIFETIME + LEAVE);
        assert!(feed.is_empty());
    }

    #[test]
    fn messages_fade_from_the_top_down_even_when_shown_together() {
        let start = Instant::now();
        let mut feed = RunFeed::default();
        feed.push("one", Tone::Started, start);
        feed.push("two", Tone::Started, start);
        feed.push("three", Tone::Done, start + Duration::from_millis(50));
        let leaving: Vec<Instant> = feed.messages().iter().map(|m| m.leaving_at).collect();
        assert!(leaving[0] < leaving[1] && leaving[1] < leaving[2], "{leaving:?}");
        // Half way through the top one's fade, the ones under it are still whole.
        let at = leaving[0] + LEAVE / 2;
        assert!(feed.frame(0, at, false).1 < 1.);
        assert!(feed.frame(1, at, false).1 > feed.frame(0, at, false).1);
        assert_eq!(feed.frame(2, at, false).1, 1.);
    }

    #[test]
    fn a_newer_message_pushes_the_others_up_and_too_many_make_the_oldest_fade_early() {
        let start = Instant::now();
        let mut feed = RunFeed::default();
        feed.push("one", Tone::Started, start);
        let later = start + Duration::from_millis(500);
        feed.push("two", Tone::Started, later);
        let row = ROW_HEIGHT + ROW_GAP;
        let settled = later + MOVE;
        assert_eq!(feed.frame(0, settled, false).0, row);
        // Half way up while it moves.
        let moving = feed.frame(0, later + MOVE / 2, false).0;
        assert!(moving > 0. && moving < row);

        // Another push in the middle of the move: the rows stay a row apart all along.
        let now = later + Duration::from_millis(100);
        feed.push("three", Tone::Done, now);
        for step in 0..=10 {
            let at = now + MOVE * step / 10;
            for index in 0..2 {
                let gap = feed.frame(index, at, false).0 - feed.frame(index + 1, at, false).0;
                assert!((gap - row).abs() < 0.01, "{gap} at step {step}");
            }
        }
        assert!(feed.messages().iter().all(|m| !m.is_leaving(now)), "three fit");
        feed.push("four", Tone::Failed, now);
        assert!(feed.messages()[0].is_leaving(now), "the oldest goes early");
        assert!(feed.messages()[1..].iter().all(|m| !m.is_leaving(now)));
        // Motion reduced: in its row, only fading.
        assert_eq!(feed.frame(3, now, true).0, 0.);
    }

    #[test]
    fn changes_in_a_run_become_messages_in_order() {
        let mut diagram = runnable();
        let docs = diagram.add_node("Docs", 400., 600.);
        diagram.connect("plan", &docs).unwrap();
        for node in &mut diagram.nodes {
            node.prompt = format!("do {}", node.id);
        }
        let mut run = Run::new(diagram.to_workflow().unwrap()).unwrap();
        let key = Some(PathBuf::from("/runs/a.json"));
        let now = Instant::now();
        let mut feed = RunFeed::default();

        run.start("plan").unwrap();
        feed.observe(key.clone(), &run, titles, now);
        assert_eq!(texts(&feed), ["Started PLAN"]);

        run.finish("plan").unwrap();
        run.start("build").unwrap();
        run.start(&docs).unwrap();
        feed.observe(key.clone(), &run, titles, now);
        assert_eq!(
            texts(&feed)[1..],
            [
                "PLAN is done".to_string(),
                "Started BUILD".to_string(),
                format!("Started {}", docs.to_uppercase()),
            ]
        );

        run.finish(&docs).unwrap();
        run.stop();
        feed.observe(key.clone(), &run, titles, now);
        let all = texts(&feed);
        assert_eq!(
            all[all.len() - 2..],
            [
                format!("{} is done", docs.to_uppercase()),
                "The run was stopped".to_string(),
            ],
            "a task cut short by the stop gets no message of its own"
        );
        // Only the task's name may be cut short: it is apart from the rest of the line.
        let done = &feed.messages()[feed.messages().len() - 2].text;
        assert_eq!(
            (done.before.as_ref(), done.names.to_string(), done.after.as_ref()),
            ("", docs.to_uppercase(), " is done")
        );
        // Nothing changed: nothing more.
        let count = feed.messages().len();
        feed.observe(key, &run, titles, now);
        assert_eq!(feed.messages().len(), count);
    }

    #[test]
    fn a_run_found_half_way_is_not_replayed() {
        let mut run = Run::new(runnable().to_workflow().unwrap()).unwrap();
        run.start("plan").unwrap();
        run.finish("plan").unwrap();
        run.start("build").unwrap();
        let mut feed = RunFeed::default();
        let now = Instant::now();
        feed.observe(Some(PathBuf::from("/runs/b.json")), &run, titles, now);
        assert!(feed.is_empty());
        run.fail("build", "tests broke\nmore detail").unwrap();
        feed.observe(Some(PathBuf::from("/runs/b.json")), &run, titles, now);
        assert_eq!(
            texts(&feed),
            [
                "BUILD failed: tests broke",
                "The run ended: 1 of 2 tasks done, 1 failed"
            ]
        );
    }
}
