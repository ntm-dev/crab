//! A message to several running tasks at once, such as to change course. Nodes are picked with
//! shift-click while a run goes on; with none picked, the message goes to every running task.
//! Each task's chat reads it in one more turn after the one it is in, and only a chat that has
//! not ended takes it. The field and its button are in the results drawer's overview.

use crate::{style::Palette, view::DiagramView};
use editor::Editor;
use gpui::{Context, PromptButton, PromptLevel, SharedString, Window};
use i18n::{t, tc};
use orchestrator::{Run, Status};
use std::collections::BTreeSet;
use ui::prelude::*;
use util::ResultExt as _;

/// The tasks a message goes to: the running ones among those picked, or every running task when
/// none is picked.
pub(crate) fn broadcast_targets(run: &Run, picked: &BTreeSet<String>) -> Vec<String> {
    run.workflow
        .tasks
        .iter()
        .filter(|task| run.status(&task.id) == Some(Status::Running))
        .filter(|task| picked.is_empty() || picked.contains(&task.id))
        .map(|task| task.id.clone())
        .collect()
}

impl DiagramView {
    /// Picks node `id` as a target of the message, or lets it go. Only while a run is going on.
    pub(crate) fn toggle_picked(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.run_handle().is_some_and(|handle| handle.is_live()) {
            return;
        }
        if !self.running.picked.remove(id) {
            self.running.picked.insert(id.to_string());
        }
        cx.notify();
    }

    pub(crate) fn broadcast_targets(&self, cx: &App) -> Vec<String> {
        self.run_handle()
            .filter(|handle| handle.is_live())
            .map(|handle| broadcast_targets(handle.run(cx), &self.running.picked))
            .unwrap_or_default()
    }

    /// Gives the drawer its field for the message, once.
    pub(crate) fn sync_broadcast_field(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.running.drawer.message.is_some() {
            return;
        }
        self.running.drawer.message = Some(cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text(&t!("Message to the running tasks"), window, cx);
            editor
        }));
    }

    fn title_of(&self, id: &str) -> SharedString {
        self.canvas_nodes()
            .find(|node| node.id == id)
            .map(|node| crate::view::display_title(&node.title))
            .unwrap_or_else(|| id.to_string().into())
    }

    /// Asks, then leaves the message for the tasks it goes to.
    pub(crate) fn confirm_broadcast(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.running.drawer.message.clone() else {
            return;
        };
        let text = editor.read(cx).text(cx).trim().to_string();
        let targets = self.broadcast_targets(cx);
        if text.is_empty() || targets.is_empty() {
            return;
        }
        let names = targets
            .iter()
            .map(|id| self.title_of(id).to_string())
            .collect::<Vec<_>>()
            .join(", ");
        let answer = window.prompt(
            PromptLevel::Warning,
            &t!("Send this message to {count} running tasks?", count = targets.len()),
            Some(&t!("{names}: {text}", names = names, text = text)),
            &[
                PromptButton::new(t!("Send")),
                PromptButton::cancel(t!("Cancel")),
            ],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await.ok() != Some(0) {
                return;
            }
            this.update_in(cx, |this, window, cx| {
                this.broadcast(&targets, &text, window, cx)
            })
            .log_err();
        })
        .detach();
    }

    fn broadcast(
        &mut self,
        targets: &[String],
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(handle) = self.run_handle().cloned() else {
            return;
        };
        let refused = handle.message_tasks(targets, text, cx);
        if refused.len() < targets.len() {
            if let Some(editor) = self.running.drawer.message.clone() {
                editor.update(cx, |editor, cx| editor.set_text("", window, cx));
            }
            self.running.picked.clear();
        }
        let message = if refused.is_empty() {
            t!("Message sent to {count} tasks", count = targets.len())
        } else {
            let names = refused
                .iter()
                .map(|(id, _)| self.title_of(id).to_string())
                .collect::<Vec<_>>()
                .join(", ");
            t!("Not sent to: {names}", names = names)
        };
        self.show_message(message, cx);
    }

    /// The message field and its button, while a run is going on.
    pub(crate) fn render_broadcast(&self, palette: &Palette, cx: &mut Context<Self>) -> Option<Div> {
        let editor = self.running.drawer.message.as_ref()?;
        let count = self.broadcast_targets(cx).len();
        if count == 0 {
            return None;
        }
        let ready = !editor.read(cx).text(cx).trim().is_empty();
        let label = if self.running.picked.is_empty() {
            t!("Send to all {count} running tasks", count = count)
        } else {
            t!("Send to {count} picked tasks", count = count)
        };
        Some(
            h_flex()
                .debug_selector(|| "diagram-broadcast".into())
                .gap_2()
                .items_end()
                .child(
                    div().flex_1().child(crate::inspector::field(
                        tc!("broadcast", "Message"),
                        editor,
                        palette,
                    )),
                )
                .child(
                    Button::new("diagram-broadcast-send", label)
                        .label_size(LabelSize::Small)
                        .size(ButtonSize::Compact)
                        .disabled(!ready)
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.confirm_broadcast(window, cx)
                        })),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        run::tests::{run_with_plan, runnable},
        view::tests::{init, saved},
    };
    use gpui::{Modifiers, TestAppContext};

    fn picked(ids: &[&str]) -> BTreeSet<String> {
        ids.iter().map(|id| id.to_string()).collect()
    }

    #[test]
    fn a_message_goes_to_the_running_tasks_among_those_picked_or_to_all_of_them() {
        let mut workflow = runnable().to_workflow().unwrap();
        workflow.tasks[1].depends_on.clear();
        let mut run = Run::new(workflow).unwrap();
        assert!(broadcast_targets(&run, &picked(&[])).is_empty(), "nothing runs yet");
        run.start("plan").unwrap();
        run.start("build").unwrap();
        assert_eq!(broadcast_targets(&run, &picked(&[])), ["plan", "build"]);
        assert_eq!(broadcast_targets(&run, &picked(&["build"])), ["build"]);
        assert!(broadcast_targets(&run, &picked(&["gone"])).is_empty());
        run.finish("plan").unwrap();
        assert_eq!(broadcast_targets(&run, &picked(&[])), ["build"]);
        assert!(
            broadcast_targets(&run, &picked(&["plan"])).is_empty(),
            "a task that ended takes nothing"
        );
    }

    #[gpui::test]
    async fn a_shift_click_picks_a_node_of_a_run_and_another_lets_it_go(cx: &mut TestAppContext) {
        init(cx);
        let (_directory, store) = saved(&runnable());
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(runnable(), store, cx));
        let plan = cx.debug_bounds("diagram-node-plan").unwrap().center();
        let picked = |cx: &mut gpui::VisualTestContext| {
            view.read_with(cx, |view, _| view.running.picked.clone())
        };

        cx.simulate_click(plan, Modifiers::shift());
        assert!(picked(cx).is_empty(), "no run is going on");

        // A saved run never changes, so nothing in it takes a message.
        view.update(cx, |view, cx| {
            view.show_run(run_with_plan(orchestrator::Status::Running, 1, None), cx)
        });
        cx.run_until_parked();
        cx.simulate_click(plan, Modifiers::shift());
        assert!(picked(cx).is_empty(), "a saved run is not going on");
    }
}
