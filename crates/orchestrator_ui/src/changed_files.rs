//! The files a finished task changed, listed in the inspector under its result, and those the
//! whole run changed, in the results drawer: each with the lines added and removed and git's
//! letter for what happened to it, its name in the color git shows that in. A press on one opens
//! what changed in it, in a tab.

use crate::{chrome, history::SCROLLBAR_ROOM, style::Palette, view::DiagramView};
use agent_chat::{ChangedFile, FileStatus};
use gpui::{Context, Div, ElementId, SharedString, Stateful, Task, Window};
use i18n::t;
use orchestrator::TaskResult;
use ui::{LoadingBar, Tooltip, prelude::*};

/// The height of a row of the list.
const ROW_HEIGHT: f32 = 22.;

/// The files the run shown changed.
pub(crate) struct RunFiles {
    /// The results they are of, to read them again once another task finishes.
    commits: Vec<String>,
    /// Each with the result its diff opens from; `None` while they are read for the first time.
    files: Option<Result<Vec<(ChangedFile, TaskResult)>, SharedString>>,
    _reading: Task<()>,
}

/// The lines added and removed, or that the file is not text.
fn line_counts(added: Option<u32>, removed: Option<u32>) -> Vec<Label> {
    match (added, removed) {
        (Some(added), Some(removed)) => vec![
            Label::new(format!("+{added}"))
                .size(LabelSize::XSmall)
                .color(Color::Created),
            Label::new(format!("\u{2212}{removed}"))
                .size(LabelSize::XSmall)
                .color(Color::Deleted),
        ],
        _ => vec![
            Label::new(t!("binary"))
                .size(LabelSize::XSmall)
                .color(Color::Muted),
        ],
    }
}

/// Git's letter for what happened to a file, the color it is shown in, and what it means.
fn status_mark(status: FileStatus) -> (&'static str, Color, SharedString) {
    match status {
        FileStatus::Added => ("A", Color::Created, t!("Added file")),
        FileStatus::Modified => ("M", Color::Modified, t!("Modified file")),
        FileStatus::Deleted => ("D", Color::Deleted, t!("Deleted file")),
    }
}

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
                let files = reading
                    .await
                    .map_err(|error| SharedString::from(format!("{error:#}")));
                this.update(cx, |this, cx| {
                    this.running.changed_files.insert(commit, Some(files));
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
    }

    /// Reads the files the run shown changed while the results drawer is open, and again
    /// whenever its results are others.
    pub(crate) fn sync_run_files(&mut self, cx: &mut Context<Self>) {
        if !self.drawer_open() {
            return;
        }
        let Some(handle) = self.run_handle() else {
            self.running.run_files = None;
            return;
        };
        let run = handle.run(cx);
        let commits: Vec<String> = run
            .states
            .values()
            .filter_map(|state| Some(state.result.as_ref()?.commit.clone()))
            .collect();
        if self
            .running
            .run_files
            .as_ref()
            .is_some_and(|read| read.commits == commits)
        {
            return;
        }
        let reading = agent_chat::run_changed_files(run, cx);
        // The run's files so far stay in sight while they are read again; another run's do not.
        let files = self
            .running
            .run_files
            .take()
            .filter(|read| read.commits.iter().any(|commit| commits.contains(commit)))
            .and_then(|read| read.files);
        let _reading = cx.spawn(async move |this, cx| {
            let files = reading
                .await
                .map_err(|error| SharedString::from(format!("{error:#}")));
            this.update(cx, |this, cx| {
                if let Some(read) = this.running.run_files.as_mut() {
                    read.files = Some(files);
                }
                cx.notify();
            })
            .ok();
        });
        self.running.run_files = Some(RunFiles {
            commits,
            files,
            _reading,
        });
    }

    /// How many files the run shown changed, once read.
    pub(crate) fn run_file_count(&self) -> Option<usize> {
        let files = self.running.run_files.as_ref()?.files.as_ref()?;
        files.as_ref().ok().map(Vec::len)
    }

    /// The names of the tasks of the run shown that changed file `path`.
    fn tasks_that_changed(&self, path: &str, cx: &App) -> Vec<SharedString> {
        let Some(handle) = self.run_handle() else {
            return Vec::new();
        };
        let run = handle.run(cx);
        run.workflow
            .tasks
            .iter()
            .filter(|task| {
                run.states
                    .get(&task.id)
                    .and_then(|state| state.result.as_ref())
                    .and_then(|result| {
                        let files = self.running.changed_files.get(&result.commit)?.as_ref()?;
                        files.as_ref().ok()
                    })
                    .is_some_and(|files| files.iter().any(|file| file.path == path))
            })
            .map(|task| self.task_title(&task.id, cx))
            .collect()
    }

    /// The drawer's "Files changed": every file the run shown changed.
    pub(crate) fn render_run_files(
        &self,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let message = |text: SharedString, color: Color| {
            div()
                .px_3()
                .py_2()
                .child(Label::new(text).size(LabelSize::Small).color(color))
                .into_any_element()
        };
        let files = match self
            .running
            .run_files
            .as_ref()
            .and_then(|read| read.files.as_ref())
        {
            None => {
                return div()
                    .relative()
                    .size_full()
                    .child(message(t!("Loading…"), Color::Muted))
                    .child(LoadingBar::new("run-files-loading").delayed().at_top())
                    .into_any_element();
            }
            Some(Err(error)) => {
                return message(
                    t!("Couldn't read the files changed: {error}", error = error),
                    Color::Error,
                );
            }
            Some(Ok(files)) if files.is_empty() => {
                return message(t!("No files changed"), Color::Muted);
            }
            Some(Ok(files)) => files,
        };
        let total = |lines: fn(&ChangedFile) -> Option<u32>| {
            Some(files.iter().filter_map(|(file, _)| lines(file)).sum())
        };
        let summary = h_flex()
            .debug_selector(|| "diagram-run-files-total".into())
            .h(px(ROW_HEIGHT))
            .px(px(4.))
            .gap(px(6.))
            .child(
                Label::new(t!("Changed by the whole run"))
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .children(line_counts(total(|file| file.added), total(|file| file.removed)));
        let rows: Vec<_> = files
            .iter()
            .enumerate()
            .map(|(index, (file, result))| {
                let tasks = self.tasks_that_changed(&file.path, cx).join(", ");
                self.render_changed_file(
                    format!("diagram-run-file-{index}"),
                    file,
                    result,
                    (!tasks.is_empty()).then(|| t!("Changed by {tasks}", tasks = tasks)),
                    palette,
                    cx,
                )
            })
            .collect();
        let content = v_flex()
            .id("diagram-run-files")
            .debug_selector(|| "diagram-run-files".into())
            .pl(px(8.))
            .pr(px(SCROLLBAR_ROOM))
            .py_1()
            .child(summary)
            .children(rows);
        let scroll = &self.running.drawer.tab_scroll;
        chrome::scrolled("diagram-run-files-scrollbar", content, scroll, window, cx)
            .into_any_element()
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
            let files = files.as_ref().ok()?;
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
            .children(
                files
                    .and_then(|files| files.as_ref()?.as_ref().ok())
                    .map(|files| chrome::count_badge(files.len(), cx)),
            );
        let body: Vec<AnyElement> = match files {
            Some(Some(Err(error))) => vec![
                Label::new(t!("Couldn't read the files changed: {error}", error = error))
                    .size(LabelSize::Small)
                    .color(Color::Error)
                    .into_any_element(),
            ],
            Some(Some(Ok(files))) if files.is_empty() => vec![
                Label::new(t!("No files changed"))
                    .size(LabelSize::Small)
                    .color(Color::Muted)
                    .into_any_element(),
            ],
            Some(Some(Ok(files))) => files
                .iter()
                .enumerate()
                .map(|(index, file)| {
                    self.render_changed_file(
                        format!("diagram-inspector-file-{index}"),
                        file,
                        &result,
                        None,
                        palette,
                        cx,
                    )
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

    /// A row named `name`, both its id and its debug selector. `note` goes under the path in its
    /// tooltip.
    fn render_changed_file(
        &self,
        name: String,
        file: &ChangedFile,
        result: &TaskResult,
        note: Option<SharedString>,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let (letter, color, meaning) = status_mark(file.status);
        let (folder, file_name) = match file.path.rsplit_once('/') {
            Some((folder, file_name)) => (Some(folder.to_string()), file_name.to_string()),
            None => (None, file.path.clone()),
        };
        let mut about = format!("{} · {meaning}", file.path);
        if let Some(note) = note {
            about.push('\n');
            about.push_str(&note);
        }
        let (result, path) = (result.clone(), file.path.clone());
        h_flex()
            .id(ElementId::from(SharedString::from(name.clone())))
            .debug_selector(move || name)
            .flex_none()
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
                h_flex()
                    .min_w_0()
                    .flex_1()
                    .gap(px(6.))
                    .overflow_hidden()
                    .child(
                        Label::new(file_name)
                            .size(LabelSize::Small)
                            .color(color)
                            .when(file.status == FileStatus::Deleted, |name| {
                                name.strikethrough()
                            })
                            .truncate(),
                    )
                    .children(folder.map(|folder| {
                        Label::new(folder)
                            .size(LabelSize::XSmall)
                            .color(Color::Muted)
                            .truncate()
                    })),
            )
            .children(line_counts(file.added, file.removed))
            .child(
                div()
                    .flex_none()
                    .w(px(12.))
                    .text_center()
                    .child(Label::new(letter).size(LabelSize::Small).color(color)),
            )
            .tooltip(Tooltip::text(about))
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
                status: FileStatus::Modified,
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
                    Some(Ok(paths.into_iter().map(file).collect())),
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

    /// A repository where a run started, one task changed two files and the next one took one of
    /// them back and added another.
    fn run_in_repository(root: &std::path::Path) -> Run {
        let git = |arguments: &[&str]| {
            let output = gpui::block_on(
                util::command::new_command("git")
                    .args([
                        "-c",
                        "user.name=Test",
                        "-c",
                        "user.email=test@localhost",
                        "-c",
                        "commit.gpgsign=false",
                    ])
                    .args(arguments)
                    .current_dir(root)
                    .output(),
            )
            .unwrap();
            assert!(output.status.success(), "{arguments:?}");
            String::from_utf8(output.stdout).unwrap().trim().to_string()
        };
        let commit = |message: &str| {
            git(&["add", "-A"]);
            git(&["commit", "-q", "-m", message]);
            git(&["rev-parse", "HEAD"])
        };
        git(&["init", "-q"]);
        std::fs::create_dir(root.join("src")).unwrap();
        std::fs::write(root.join("src/kept.rs"), "one\n").unwrap();
        std::fs::write(root.join("gone.rs"), "bye\n").unwrap();
        let start = commit("start");
        std::fs::write(root.join("src/kept.rs"), "one\ntwo\n").unwrap();
        std::fs::write(root.join("draft.md"), "draft\n").unwrap();
        let planned = commit("plan");
        std::fs::remove_file(root.join("draft.md")).unwrap();
        std::fs::remove_file(root.join("gone.rs")).unwrap();
        std::fs::write(root.join("src/new.rs"), "a\nb\n").unwrap();
        let built = commit("build");

        let mut run = Run::new(runnable().to_workflow().unwrap()).unwrap();
        run.base = Some(start.clone());
        for (id, base, commit) in [("plan", &start, &planned), ("build", &planned, &built)] {
            run.start(id).unwrap();
            run.set_result(
                id,
                TaskResult {
                    commit: commit.clone(),
                    base: Some(base.clone()),
                    repository: Some(root.join(".git")),
                    ..Default::default()
                },
            )
            .unwrap();
            run.finish(id).unwrap();
        }
        run
    }

    #[gpui::test]
    async fn the_drawer_lists_what_the_whole_run_changed(cx: &mut TestAppContext) {
        init(cx);
        cx.executor().allow_parking();
        let repository = tempfile::tempdir().unwrap();
        let run = run_in_repository(repository.path());
        let read = cx
            .update(|cx| agent_chat::run_changed_files(&run, cx))
            .await
            .unwrap();
        let listed: Vec<(&str, FileStatus, Option<u32>, Option<u32>)> = read
            .iter()
            .map(|(file, _)| (file.path.as_str(), file.status, file.added, file.removed))
            .collect();
        assert_eq!(
            listed,
            [
                ("gone.rs", FileStatus::Deleted, Some(0), Some(1)),
                ("src/kept.rs", FileStatus::Modified, Some(1), Some(0)),
                ("src/new.rs", FileStatus::Added, Some(2), Some(0)),
            ],
            "the draft one task added and the next removed is not a change of the run"
        );

        let (_directory, store) = saved(&runnable());
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(runnable(), store, cx));
        view.update(cx, |view, cx| {
            view.show_run(agent_chat::RunHandle::from_saved(run), cx);
            view.toggle_drawer(cx);
            view.show_drawer_tab(crate::results::DrawerTab::Files, cx);
        });
        cx.run_until_parked();
        // As if read: the reading itself is checked above, without a window.
        view.update(cx, |view, cx| {
            view.running.run_files.as_mut().unwrap().files = Some(Ok(read));
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(
            view.read_with(cx, |view, _| view.run_file_count()),
            Some(3)
        );
        assert!(cx.debug_bounds("diagram-run-files-total").is_some());
        assert!(cx.debug_bounds("diagram-run-file-2").is_some());
        assert!(cx.debug_bounds("diagram-run-file-3").is_none());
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
                Some(Ok(vec![
                    ChangedFile {
                        path: "PLAN.md".into(),
                        status: FileStatus::Modified,
                        added: Some(12),
                        removed: Some(3),
                    },
                    ChangedFile {
                        path: "logo.png".into(),
                        status: FileStatus::Added,
                        added: None,
                        removed: None,
                    },
                ])),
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
