//! "Overview": how the run shown went (its state, when it started and ended, how long it took,
//! how many tasks are done, failed or never started) and a note about it, kept in the run's file.

use super::{format_duration, time_of};
use crate::{
    chrome,
    history::{started_label, stopped_tasks},
    inspector::field,
    interaction::SAVE_DELAY,
    style::Palette,
    view::DiagramView,
};
use agent_chat::RunHandle;
use editor::{Editor, EditorEvent};
use gpui::{Entity, Subscription, Task, Window, px};
use i18n::t;
use orchestrator::{Run, Status, now_ms};
use std::path::PathBuf;
use ui::prelude::*;

const NAME_WIDTH: f32 = 110.;

/// The field for the note of the run shown, and which run that is.
pub(crate) struct NoteField {
    editor: Entity<Editor>,
    /// The file of the run it is the note of.
    run: Option<PathBuf>,
    _edited: Subscription,
    _saving: Option<Task<()>>,
}

/// The state of `run` in a word.
pub(crate) fn run_state(run: &Run) -> SharedString {
    if run.stopped {
        t!("Stopped")
    } else if crate::history::is_held_up(run) {
        t!("Paused")
    } else if !run.is_finished() {
        t!("Running")
    } else if run.states.values().any(|state| state.status == Status::Failed) {
        t!("Failed")
    } else {
        t!("Done")
    }
}

/// When `run` started, in milliseconds since the Unix epoch: its first try, or else what it
/// noted at its start.
pub(crate) fn run_start(run: &Run) -> Option<u64> {
    run.states
        .values()
        .flat_map(|state| state.tries.iter().map(|attempt| attempt.started_at))
        .min()
        .or(run.started_at.map(|seconds| seconds * 1000))
}

impl DiagramView {
    /// Gives the drawer's note field the note of the run shown, made anew when that run changes.
    pub(crate) fn sync_drawer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.running.drawer.open {
            return;
        }
        self.sync_broadcast_field(window, cx);
        let drawer = &self.running.drawer;
        let Some(handle) = self.run_handle() else {
            self.running.drawer.note = None;
            return;
        };
        let run = handle.path().map(ToOwned::to_owned);
        if drawer.note.as_ref().is_some_and(|note| note.run == run) {
            return;
        }
        let text = handle.run(cx).note.clone().unwrap_or_default();
        let editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text(&t!("Add a note about this run"), window, cx);
            editor.set_text(text, window, cx);
            editor
        });
        let edited = cx.subscribe(&editor, |view, editor, event: &EditorEvent, cx| {
            if matches!(event, EditorEvent::BufferEdited) {
                let text = editor.read(cx).text(cx);
                // Saved once typing pauses, not at every key.
                let saving = cx.spawn(async move |view, cx| {
                    cx.background_executor().timer(SAVE_DELAY).await;
                    view.update(cx, |view, cx| {
                        let note = Some(text.trim().to_string()).filter(|note| !note.is_empty());
                        view.set_run_note(note, cx);
                    })
                    .ok();
                });
                if let Some(note) = view.running.drawer.note.as_mut() {
                    note._saving = Some(saving);
                }
            }
        });
        self.running.drawer.note = Some(NoteField {
            editor,
            run,
            _edited: edited,
            _saving: None,
        });
    }

    /// Makes the drawer's fields again for `window`, with what is typed in them.
    pub(crate) fn remake_drawer_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(typed) = self.running.drawer.message.take() {
            self.sync_broadcast_field(window, cx);
            let text = typed.read(cx).text(cx);
            if let Some(editor) = &self.running.drawer.message {
                editor.update(cx, |editor, cx| editor.set_text(text, window, cx));
            }
        }
        // The next frame makes the note's field again from the run, so a note still waiting to
        // be saved has to be in it by then.
        if let Some(NoteField {
            editor,
            _saving: Some(_),
            ..
        }) = self.running.drawer.note.take()
        {
            let note = editor.read(cx).text(cx).trim().to_string();
            self.set_run_note(Some(note).filter(|note| !note.is_empty()), cx);
        }
    }

    pub(super) fn render_overview(
        &self,
        handle: &RunHandle,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let run = handle.run(cx);
        let start = run_start(run);
        let end = run.ended_at;
        let row = |name: SharedString, value: SharedString, selector: &'static str| {
            h_flex()
                .debug_selector(move || selector.into())
                .gap_2()
                .child(
                    div().w(px(NAME_WIDTH)).flex_none().child(
                        Label::new(name).size(LabelSize::Small).color(Color::Muted),
                    ),
                )
                .child(Label::new(value).size(LabelSize::Small))
        };
        let dash = || SharedString::from("—");
        let duration = match (start, end) {
            (Some(start), Some(end)) => format_duration(end.saturating_sub(start)).into(),
            (Some(start), None) if !run.is_finished() && !crate::follow::interrupted(handle, cx) => t!(
                "{duration} so far",
                duration = format_duration(now_ms().saturating_sub(start))
            ),
            _ => dash(),
        };
        let done = run.states.values().filter(|state| state.status == Status::Done).count();
        let stopped = stopped_tasks(run);
        let failed = run
            .states
            .values()
            .filter(|state| state.status == Status::Failed)
            .count()
            - stopped;
        let never = run
            .states
            .values()
            .filter(|state| state.tries.is_empty() && state.attempts == 0)
            .count();
        let tasks = t!(
            "{done} done · {failed} failed · {never} never started",
            done = done,
            failed = failed,
            never = never
        );
        let note = self
            .running
            .drawer
            .note
            .as_ref()
            .map(|note| field(t!("Note"), &note.editor, palette));
        let content = v_flex()
            .id("diagram-overview")
            .debug_selector(|| "diagram-overview".into())
            .px_3()
            .py_2()
            .gap_1p5()
            .child(row(
                t!("State"),
                if crate::follow::interrupted(handle, cx) {
                    t!("Interrupted: Crab closed while it ran")
                } else {
                    run_state(run)
                },
                "diagram-overview-state",
            ))
            .child(row(
                t!("Started"),
                start.map_or_else(dash, |start| started_label(time_of(start)).into()),
                "diagram-overview-started",
            ))
            .child(row(
                t!("Ended"),
                end.map_or_else(dash, |end| started_label(time_of(end)).into()),
                "diagram-overview-ended",
            ))
            .child(row(t!("Duration"), duration, "diagram-overview-duration"))
            .child(row(t!("Tasks"), tasks, "diagram-overview-tasks"))
            .children(self.render_added_row(cx))
            .child(
                div()
                    .max_w(px(560.))
                    .pt_1()
                    .children(self.render_broadcast(palette, cx)),
            )
            .child(div().max_w(px(560.)).pt_1().children(note));
        let scroll = &self.running.drawer.tab_scroll;
        chrome::scrolled("diagram-overview-scrollbar", content, scroll, window, cx)
            .into_any_element()
    }

    /// When the run's coordinator added tasks: how many, and "Keep in workflow", which copies
    /// them all into the diagram.
    fn render_added_row(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let count = self.added_count(cx);
        if count == 0 {
            return None;
        }
        let label = if count == 1 {
            t!("{count} task added by the coordinator", count = count)
        } else {
            t!("{count} tasks added by the coordinator", count = count)
        };
        Some(
            h_flex()
                .debug_selector(|| "diagram-overview-added".into())
                .gap_2()
                .child(div().w(px(NAME_WIDTH)).flex_none())
                .child(Label::new(label).size(LabelSize::Small))
                .child(
                    div().debug_selector(|| "diagram-keep-added".into()).child(
                        Button::new("diagram-keep-added", t!("Keep in workflow"))
                            .label_size(LabelSize::Small)
                            .size(ButtonSize::Compact)
                            .start_icon(Icon::new(IconName::Plus).size(IconSize::Small))
                            .on_click(cx.listener(|view, _, _, cx| view.keep_added(None, cx))),
                    ),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run::tests::runnable;

    #[test]
    fn a_run_says_how_it_went_in_a_word() {
        let mut run = Run::new(runnable().to_workflow().unwrap()).unwrap();
        run.start("plan").unwrap();
        assert_eq!(run_state(&run), "Running");
        run.stop();
        assert_eq!(run_state(&run), "Stopped");

        let mut run = Run::new(runnable().to_workflow().unwrap()).unwrap();
        run.start("plan").unwrap();
        run.fail("plan", "no").unwrap();
        assert_eq!(run_state(&run), "Failed");

        let mut run = Run::new(runnable().to_workflow().unwrap()).unwrap();
        for id in ["plan", "build"] {
            run.start(id).unwrap();
            run.finish(id).unwrap();
        }
        assert_eq!(run_state(&run), "Done");
    }
}
