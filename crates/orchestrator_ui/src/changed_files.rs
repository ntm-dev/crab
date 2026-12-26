//! The files a finished task changed, listed in the inspector under its result: each with the
//! lines it added and removed. A press on one opens what the task changed in it, in a tab.

use crate::{style::Palette, view::DiagramView};
use agent_chat::ChangedFile;
use gpui::{Context, Div, ElementId, SharedString, Window};
use i18n::t;
use orchestrator::TaskResult;
use ui::prelude::*;
use util::ResultExt as _;

/// The height of a row of the list.
const ROW_HEIGHT: f32 = 22.;

impl DiagramView {
    /// The result of task `id` in the run shown, when it finished.
    fn finished_result(&self, id: &str, cx: &App) -> Option<TaskResult> {
        self.run_handle()?
            .run(cx)
            .states
            .get(id)?
            .result
            .clone()
    }

    /// Starts reading the files each finished task changed, once per result.
    pub(crate) fn sync_changed_files(&mut self, cx: &mut Context<Self>) {
        let Some(handle) = self.run_handle() else {
            return;
        };
        let results: Vec<TaskResult> = handle
            .run(cx)
            .states
            .values()
            .filter_map(|state| state.result.clone())
            .filter(|result| {
                result.base.is_some() && !self.running.changed_files.contains_key(&result.commit)
            })
            .collect();
        for result in results {
            let commit = result.commit.clone();
            self.running.changed_files.insert(commit.clone(), None);
            let reading = agent_chat::task_changed_files(&result, cx);
            cx.spawn(async move |this, cx| {
                let files = reading.await.log_err().unwrap_or_default();
                this.update(cx, |this, cx| {
                    this.running.changed_files.insert(commit, Some(files));
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
    }

    /// The warnings task `id` gets for a file another task changed too, one per such task.
    pub(crate) fn file_clash_warnings(&self, id: &str, cx: &App) -> Vec<SharedString> {
        let Some(handle) = self.run_handle() else {
            return Vec::new();
        };
        let run = handle.run(cx);
        let changed = |task: &str| -> Option<Vec<&str>> {
            let result = run.states.get(task)?.result.as_ref()?;
            let files = self.running.changed_files.get(&result.commit)?.as_ref()?;
            Some(files.iter().map(|file| file.path.as_str()).collect())
        };
        run.file_clashes(id, changed)
            .into_iter()
            .map(|(other, files)| {
                let title = self
                    .canvas_nodes()
                    .find(|node| node.id == other)
                    .map(|node| crate::view::display_title(&node.title))
                    .unwrap_or_else(|| other.clone().into());
                let shown = files.iter().take(2).cloned().collect::<Vec<_>>().join(", ");
                match files.len() {
                    0..=2 => t!("{files} also changed by {task}", files = shown, task = title),
                    more => t!(
                        "{files} and {count} more also changed by {task}",
                        files = shown,
                        count = more - 2,
                        task = title
                    ),
                }
            })
            .collect()
    }

    fn open_changed_file(&mut self, result: TaskResult, path: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.clone() else {
            return;
        };
        // Deferred like opening a chat: the new tab takes the focus.
        self.editing.gesture = None;
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    agent_chat::open_task_file_diff(workspace, &result, &path, window, cx)
                })
                .ok();
        });
    }

    /// The list of the files task `id` changed; nothing for a task that has not finished, or
    /// whose result does not say what it started from.
    pub(crate) fn render_changed_files(
        &self,
        id: &str,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let result = self.finished_result(id, cx)?;
        result.base.as_ref()?;
        let files = self.running.changed_files.get(&result.commit);
        let header = h_flex()
            .gap(px(6.))
            .child(
                Label::new(t!("Files changed"))
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .children(files.and_then(Option::as_ref).map(|files| {
                Label::new(files.len().to_string())
                    .size(LabelSize::Small)
                    .color(Color::Muted)
            }));
        let body: Vec<AnyElement> = match files {
            Some(Some(files)) if files.is_empty() => vec![
                Label::new(t!("No files changed"))
                    .size(LabelSize::Small)
                    .color(Color::Muted)
                    .into_any_element(),
            ],
            Some(Some(files)) => files
                .iter()
                .enumerate()
                .map(|(index, file)| {
                    self.render_changed_file(index, file, &result, palette, cx)
                        .into_any_element()
                })
                .collect(),
            _ => vec![
                Label::new(t!("Loading…"))
                    .size(LabelSize::Small)
                    .color(Color::Muted)
                    .into_any_element(),
            ],
        };
        Some(
            v_flex()
                .debug_selector(|| "diagram-inspector-files".into())
                .gap(px(2.))
                .child(header)
                .children(body),
        )
    }

    fn render_changed_file(
        &self,
        index: usize,
        file: &ChangedFile,
        result: &TaskResult,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let counts: Vec<AnyElement> = match (file.added, file.removed) {
            (Some(added), Some(removed)) => vec![
                Label::new(format!("+{added}"))
                    .size(LabelSize::XSmall)
                    .color(Color::Created)
                    .into_any_element(),
                Label::new(format!("\u{2212}{removed}"))
                    .size(LabelSize::XSmall)
                    .color(Color::Deleted)
                    .into_any_element(),
            ],
            _ => vec![
                Label::new(t!("binary"))
                    .size(LabelSize::XSmall)
                    .color(Color::Muted)
                    .into_any_element(),
            ],
        };
        let (result, path) = (result.clone(), file.path.clone());
        h_flex()
            .id(ElementId::from(SharedString::from(format!(
                "diagram-inspector-file-{index}"
            ))))
            .debug_selector(move || format!("diagram-inspector-file-{index}"))
            .h(px(ROW_HEIGHT))
            .px(px(4.))
            .gap(px(6.))
            .rounded_sm()
            .cursor_pointer()
            .hover(|style| style.bg(palette.controls_hover))
            .child(
                Icon::new(IconName::File)
                    .size(IconSize::XSmall)
                    .color(Color::Muted),
            )
            .child(
                div().min_w_0().flex_1().overflow_hidden().child(
                    Label::new(file.path.clone())
                        .size(LabelSize::Small)
                        .truncate(),
                ),
            )
            .children(counts)
            .on_click(cx.listener(move |view, _, window, cx| {
                view.open_changed_file(result.clone(), path.clone(), window, cx)
            }))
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
    use orchestrator::Run;

    #[gpui::test]
    async fn tasks_side_by_side_that_changed_one_file_warn_each_other(cx: &mut TestAppContext) {
        let mut diagram = orchestrator::Diagram::new("Clash");
        let left = diagram.add_node("Left", 0., 0.);
        let right = diagram.add_node("Right", 400., 0.);
        let after = diagram.add_node("After", 800., 0.);
        diagram.connect(&left, &after).unwrap();
        for node in &mut diagram.nodes {
            node.prompt = format!("do {}", node.id);
        }
        init(cx);
        let (_directory, store) = saved(&diagram);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram.clone(), store, cx));
        let mut run = Run::new(diagram.to_workflow().unwrap()).unwrap();
        for id in [&left, &right, &after] {
            run.start(id).unwrap();
            run.set_result(
                id,
                TaskResult {
                    commit: format!("commit-{id}"),
                    base: Some("before".into()),
                    ..Default::default()
                },
            )
            .unwrap();
            run.finish(id).unwrap();
        }
        view.update(cx, |view, cx| {
            view.show_run(agent_chat::RunHandle::from_saved(run), cx);
            let file = |path: &str| ChangedFile {
                path: path.into(),
                added: None,
                removed: None,
            };
            for (id, paths) in [
                (&left, vec!["shared.rs", "left.rs"]),
                (&right, vec!["shared.rs"]),
                (&after, vec!["shared.rs"]),
            ] {
                view.running.changed_files.insert(
                    format!("commit-{id}"),
                    Some(paths.into_iter().map(file).collect()),
                );
            }
        });
        let warnings = |cx: &mut gpui::VisualTestContext, id: &str| {
            view.read_with(cx, |view, cx| view.file_clash_warnings(id, cx))
        };
        assert_eq!(
            warnings(cx, &left),
            vec![SharedString::from("shared.rs also changed by Right")]
        );
        let mut beside_right = warnings(cx, &right);
        beside_right.sort();
        assert_eq!(
            beside_right,
            vec![
                SharedString::from("shared.rs also changed by After"),
                SharedString::from("shared.rs also changed by Left"),
            ],
            "Right runs beside both: After only waits for Left"
        );
        assert_eq!(
            warnings(cx, &after),
            vec![SharedString::from("shared.rs also changed by Right")]
        );
    }

    #[gpui::test]
    async fn a_finished_task_lists_the_files_it_changed(cx: &mut TestAppContext) {
        init(cx);
        let (_directory, store) = saved(&runnable());
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(runnable(), store, cx));
        let mut run = Run::new(runnable().to_workflow().unwrap()).unwrap();
        run.start("plan").unwrap();
        run.set_result(
            "plan",
            TaskResult {
                commit: "after".into(),
                summary: "Planned.".into(),
                base: Some("before".into()),
                ..Default::default()
            },
        )
        .unwrap();
        run.finish("plan").unwrap();
        view.update(cx, |view, cx| {
            view.show_run(agent_chat::RunHandle::from_saved(run), cx);
            // As if read: the result has no repository to read them from.
            view.running.changed_files.insert(
                "after".into(),
                Some(vec![
                    ChangedFile {
                        path: "PLAN.md".into(),
                        added: Some(12),
                        removed: Some(3),
                    },
                    ChangedFile {
                        path: "logo.png".into(),
                        added: None,
                        removed: None,
                    },
                ]),
            );
            view.select(Some(crate::Selection::Node("plan".into())), cx);
        });
        cx.run_until_parked();
        let result = cx.debug_bounds("diagram-inspector-result").unwrap();
        let list = cx.debug_bounds("diagram-inspector-files").expect("listed");
        assert!(list.top() >= result.bottom() - px(1.), "under the result");
        assert!(cx.debug_bounds("diagram-inspector-file-0").is_some());
        assert!(cx.debug_bounds("diagram-inspector-file-1").is_some());
        assert!(cx.debug_bounds("diagram-inspector-file-2").is_none());

        // "build" has not finished: no list.
        view.update(cx, |view, cx| {
            view.select(Some(crate::Selection::Node("build".into())), cx)
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("diagram-inspector-files").is_none());
    }
}
