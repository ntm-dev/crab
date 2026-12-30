//! The sidebar's "Schedule": when the whole workflow runs by itself (once, every day or on
//! weekdays). [`crate::scheduler`] runs it. Nothing typed counts before "Save schedule", so a time
//! half typed never starts a run.

use crate::{
    events::{ChangeKind, DiagramEvents},
    inspector::field,
    run::run_refused_message,
    scheduler::project_folders,
    style::{INSPECTOR_PADDING, Palette},
    task_chips::{Chip, Item, render_chip},
    view::DiagramView,
};
use editor::Editor;
use gpui::{AppContext as _, Context, Entity, Window};
use i18n::t;
use orchestrator::{
    TimeOfDay, now_ms,
    schedule::{Outcome, Repeat, Schedule, clock_label},
};
use std::rc::Rc;
use ui::prelude::*;
use util::ResultExt as _;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum RepeatKind {
    Once,
    #[default]
    Daily,
    Weekdays,
}

impl RepeatKind {
    fn of(repeat: &Repeat) -> Self {
        match repeat {
            Repeat::Once(_) => Self::Once,
            Repeat::Daily(_) => Self::Daily,
            Repeat::Weekdays(_) => Self::Weekdays,
        }
    }

    fn label(self) -> SharedString {
        match self {
            Self::Once => t!("Once"),
            Self::Daily => t!("Every day"),
            Self::Weekdays => t!("Monday to Friday"),
        }
    }
}

struct Fields {
    time: Entity<Editor>,
    date: Entity<Editor>,
}

#[derive(Default)]
pub(crate) struct ScheduleForm {
    /// Whether it is open in the sidebar.
    pub(crate) open: bool,
    pub(crate) kind: RepeatKind,
    fields: Option<Fields>,
    /// The schedule on disk, as last read.
    pub(crate) saved: Option<Schedule>,
    /// Why it was not saved.
    pub(crate) error: Option<SharedString>,
}

impl DiagramView {
    /// Reads the diagram's schedule again.
    pub(crate) fn load_schedule(&mut self, cx: &mut Context<Self>) {
        if let Some(mut schedules) = self.store.schedules().load().log_err() {
            self.editing.schedule.saved = schedules.remove(&self.diagram.id);
            cx.notify();
        }
    }

    pub(crate) fn toggle_schedule(&mut self, cx: &mut Context<Self>) {
        if self.editing.schedule.open {
            self.close_schedule();
        } else {
            self.close_settings(cx);
            self.load_schedule(cx);
            let form = &mut self.editing.schedule;
            form.open = true;
            form.kind = form
                .saved
                .as_ref()
                .map_or(RepeatKind::default(), |saved| RepeatKind::of(&saved.repeat));
        }
        cx.notify();
    }

    /// Closes the form, forgetting what was typed and not saved.
    pub(crate) fn close_schedule(&mut self) {
        let form = &mut self.editing.schedule;
        form.open = false;
        form.fields = None;
        form.error = None;
    }

    /// Makes the fields of the form once it is open.
    pub(crate) fn sync_schedule(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let form = &mut self.editing.schedule;
        if !form.open || form.fields.is_some() {
            return;
        }
        let repeat = form.saved.as_ref().map(|saved| saved.repeat);
        let time = repeat.map_or_else(TimeOfDay::now, |repeat| repeat.time());
        let date = repeat
            .and_then(|repeat| repeat.date())
            .unwrap_or_else(Repeat::today);
        let mut editor = |text: String| {
            cx.new(|cx| {
                let mut editor = Editor::single_line(window, cx);
                editor.set_text(text, window, cx);
                editor
            })
        };
        form.fields = Some(Fields {
            time: editor(time.to_string()),
            date: editor(date),
        });
    }

    /// Makes the fields again for `window`, with what is typed in them.
    pub(crate) fn remake_schedule_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(typed) = self.editing.schedule.fields.take() else {
            return;
        };
        self.sync_schedule(window, cx);
        let Some(fields) = &self.editing.schedule.fields else {
            return;
        };
        for (from, to) in [(typed.time, &fields.time), (typed.date, &fields.date)] {
            let text = from.read(cx).text(cx);
            to.update(cx, |editor, cx| editor.set_text(text, window, cx));
        }
    }

    /// Saves what the form says, or says why it can't.
    pub(crate) fn save_schedule(&mut self, cx: &mut Context<Self>) {
        self.editing.schedule.error = self.try_save_schedule(cx).err();
        cx.notify();
    }

    fn try_save_schedule(&mut self, cx: &mut Context<Self>) -> Result<(), SharedString> {
        let form = &self.editing.schedule;
        let Some(fields) = &form.fields else {
            return Ok(());
        };
        let time = TimeOfDay::parse(&fields.time.read(cx).text(cx))
            .ok_or_else(|| t!("Type a time like 09:30."))?;
        let repeat = match form.kind {
            RepeatKind::Daily => Repeat::Daily(time),
            RepeatKind::Weekdays => Repeat::Weekdays(time),
            RepeatKind::Once => Repeat::once(&fields.date.read(cx).text(cx), time)
                .ok_or_else(|| t!("Type a date like 2026-12-31."))?,
        };
        let now = now_ms();
        if repeat.is_over(now) {
            return Err(t!("That time has passed."));
        }
        // Found now rather than when nobody is there to read it.
        self.diagram
            .to_workflow()
            .map_err(|error| run_refused_message(&error))?;
        let folders = self
            .workspace
            .as_ref()
            .and_then(|workspace| workspace.upgrade())
            .map(|workspace| project_folders(workspace.read(cx), cx))
            .unwrap_or_default();
        if folders.is_empty() {
            return Err(t!("Open a folder on this computer first: the workflow runs in it."));
        }
        let saved = self
            .store
            .schedules()
            .set(&self.diagram.id, repeat, folders, now)
            .map_err(|error| save_failed(&error))?;
        self.editing.schedule.saved = Some(saved);
        self.tell_schedule_changed(cx);
        Ok(())
    }

    pub(crate) fn remove_schedule(&mut self, cx: &mut Context<Self>) {
        match self.store.schedules().remove(&self.diagram.id) {
            Ok(()) => {
                self.editing.schedule.saved = None;
                self.editing.schedule.error = None;
                self.tell_schedule_changed(cx);
            }
            Err(error) => self.editing.schedule.error = Some(save_failed(&error)),
        }
        cx.notify();
    }

    fn tell_schedule_changed(&self, cx: &mut Context<Self>) {
        let emitter = Some(cx.entity_id());
        DiagramEvents::emit(&self.diagram.id, ChangeKind::Scheduled, emitter, cx);
    }

    pub(crate) fn render_schedule(&self, palette: &Palette, cx: &mut Context<Self>) -> Option<Div> {
        let form = &self.editing.schedule;
        let fields = form.fields.as_ref().filter(|_| form.open)?;
        let items = [RepeatKind::Once, RepeatKind::Daily, RepeatKind::Weekdays]
            .into_iter()
            .map(|kind| Item {
                label: kind.label(),
                icon: None,
                chosen: kind == form.kind,
                pick: Rc::new(move |view, cx| {
                    view.editing.schedule.kind = kind;
                    view.editing.schedule.error = None;
                    cx.notify();
                }),
            })
            .collect();
        let chip = Chip {
            name: "schedule-repeat",
            mark: Some((IconName::Clock, Color::Muted)),
            label: form.kind.label(),
            tooltip: t!("How often it runs"),
            items,
        };
        let line = |text: SharedString, color: Color| {
            Label::new(text).size(LabelSize::Small).color(color)
        };
        let now = now_ms();
        let next = match &form.saved {
            None => t!("Not scheduled"),
            Some(saved) => match saved.next {
                Some(next) => t!("Next run: {time}", time = clock_label(next, now)),
                None => t!("No run left"),
            },
        };
        let folders = form.saved.as_ref().map(|saved| {
            let folders: Vec<String> = saved
                .folders
                .iter()
                .map(|folder| folder.display().to_string())
                .collect();
            t!("Runs in {folder}", folder = folders.join(", "))
        });
        let last = form
            .saved
            .as_ref()
            .and_then(|saved| saved.last.as_ref())
            .map(|last| {
                let time = clock_label(last.at, now);
                match &last.outcome {
                    Outcome::Started => (t!("{time}: started", time = time), Color::Muted),
                    Outcome::Missed => (
                        t!(
                            "{time}: missed, Crab was not open with that folder",
                            time = time
                        ),
                        Color::Warning,
                    ),
                    Outcome::Refused(why) => (
                        t!("{time}: did not run, {why}", time = time, why = why),
                        Color::Error,
                    ),
                }
            });
        let save = Button::new("diagram-schedule-save", t!("Save schedule"))
            .label_size(LabelSize::Small)
            .style(ButtonStyle::Filled)
            .on_click(cx.listener(|view, _, _, cx| view.save_schedule(cx)));
        let remove = form.saved.is_some().then(|| {
            div()
                .debug_selector(|| "diagram-schedule-remove".into())
                .child(
                    Button::new("diagram-schedule-remove", t!("Remove schedule"))
                        .label_size(LabelSize::Small)
                        .color(Color::Error)
                        .on_click(cx.listener(|view, _, _, cx| view.remove_schedule(cx))),
                )
        });
        Some(
            v_flex()
                .debug_selector(|| "diagram-schedule".into())
                .w_full()
                .p(px(INSPECTOR_PADDING))
                .gap(px(INSPECTOR_PADDING))
                .child(
                    v_flex()
                        .debug_selector(|| "diagram-schedule-status".into())
                        .child(line(next, Color::Default))
                        .children(folders.map(|folders| line(folders, Color::Muted)))
                        .children(last.map(|(text, color)| line(text, color))),
                )
                .child(h_flex().child(render_chip(chip, "", cx.entity().downgrade())))
                .when(form.kind == RepeatKind::Once, |panel| {
                    panel.child(field(t!("Date"), &fields.date, palette))
                })
                .child(field(t!("Time"), &fields.time, palette))
                .child(
                    h_flex()
                        .gap(px(INSPECTOR_PADDING))
                        .child(
                            div()
                                .debug_selector(|| "diagram-schedule-save".into())
                                .child(save),
                        )
                        .children(remove),
                )
                .children(form.error.clone().map(|error| {
                    div()
                        .debug_selector(|| "diagram-schedule-error".into())
                        .child(line(error, Color::Error))
                }))
                .child(line(
                    t!(
                        "It runs only while Crab is open with this folder and the computer is awake. Agents that ask for permission wait for your answer."
                    ),
                    Color::Muted,
                )),
        )
    }
}

fn save_failed(error: &anyhow::Error) -> SharedString {
    t!(
        "Couldn't save the schedule: {error}",
        error = format!("{error:#}")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        run::tests::runnable,
        view::tests::{init, saved},
    };
    use gpui::{TestAppContext, VisualTestContext};

    fn set(view: &Entity<DiagramView>, time: &str, date: &str, cx: &mut VisualTestContext) {
        view.update_in(cx, |view, window, cx| {
            let fields = view.editing.schedule.fields.as_ref().unwrap();
            let (time_field, date_field) = (fields.time.clone(), fields.date.clone());
            time_field.update(cx, |editor, cx| editor.set_text(time, window, cx));
            date_field.update(cx, |editor, cx| editor.set_text(date, window, cx));
            view.save_schedule(cx);
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    async fn the_form_saves_a_schedule_for_the_open_project_and_removes_it(
        cx: &mut TestAppContext,
    ) {
        init(cx);
        cx.update(|cx| workspace::AppState::test(cx));
        let diagram = runnable();
        let (_directory, store) = saved(&diagram);
        let id = diagram.id.clone();
        let on_disk = store.schedules();
        let files = fs::FakeFs::new(cx.executor());
        files.insert_tree("/project", serde_json::json!({})).await;
        let project =
            project::Project::test(files, [std::path::Path::new("/project")], cx).await;
        let (workspace, _) =
            cx.add_window_view(|window, cx| workspace::Workspace::test_new(project, window, cx));
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));

        view.update(cx, |view, cx| view.toggle_schedule(cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("diagram-schedule").is_some());

        // Without a project there is nowhere to run it.
        set(&view, "09:30", "", cx);
        assert!(cx.debug_bounds("diagram-schedule-error").is_some());
        assert!(on_disk.load().unwrap().is_empty());

        view.update(cx, |view, _| view.workspace = Some(workspace.downgrade()));
        set(&view, "9:3", "", cx);
        assert!(cx.debug_bounds("diagram-schedule-error").is_some());
        set(&view, "9:30", "", cx);
        assert!(cx.debug_bounds("diagram-schedule-error").is_none());
        let schedule = on_disk.load().unwrap()[&id].clone();
        assert_eq!(schedule.repeat, Repeat::Daily(TimeOfDay::parse("09:30").unwrap()));
        assert_eq!(schedule.folders, [std::path::PathBuf::from("/project")]);
        assert!(schedule.next.is_some());

        view.update(cx, |view, _| view.editing.schedule.kind = RepeatKind::Once);
        set(&view, "9:30", "2020-01-01", cx);
        assert!(cx.debug_bounds("diagram-schedule-error").is_some(), "it has passed");
        assert_eq!(on_disk.load().unwrap()[&id], schedule);

        view.update(cx, |view, cx| view.remove_schedule(cx));
        assert!(on_disk.load().unwrap().is_empty());
    }

    #[gpui::test]
    fn the_schedule_and_the_settings_take_turns_in_the_sidebar(cx: &mut TestAppContext) {
        init(cx);
        let diagram = runnable();
        let (_directory, store) = saved(&diagram);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        let shown = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            (
                cx.debug_bounds("diagram-schedule").is_some(),
                cx.debug_bounds("diagram-settings").is_some(),
            )
        };
        view.update(cx, |view, cx| view.toggle_schedule(cx));
        assert_eq!(shown(cx), (true, false));
        view.update(cx, |view, cx| view.toggle_settings(cx));
        assert_eq!(shown(cx), (false, true));
        view.update(cx, |view, cx| view.toggle_schedule(cx));
        assert_eq!(shown(cx), (true, false));
        let close = cx.debug_bounds("diagram-sidebar-close").unwrap().center();
        cx.simulate_click(close, gpui::Modifiers::none());
        assert_eq!(shown(cx), (false, false));
    }
}
