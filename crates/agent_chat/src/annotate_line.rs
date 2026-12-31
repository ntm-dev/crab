//! Writing, reading and resolving notes on the lines at the cursor.

use crate::{
    agent_panel::store_for,
    annotations::{self, Annotation},
};
use editor::Editor;
use gpui::{
    AppContext as _, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    IntoElement, ParentElement, Render, Styled, TaskExt as _, Window, div, px,
};
use i18n::t;
use language::Point;
use std::path::PathBuf;
use std::sync::Arc;
use theme::ActiveTheme as _;
use ui::prelude::*;
use ui_input::InputField;
use util::ResultExt as _;
use workspace::{ModalView, Toast, Workspace, notifications::NotificationId};

struct NoteToast;

fn show(workspace: &mut Workspace, message: String, cx: &mut Context<Workspace>) {
    workspace.show_toast(
        Toast::new(NotificationId::unique::<NoteToast>(), message).autohide(),
        cx,
    );
}

/// The file and the lines (1-based, inclusive) the cursor or selection covers.
struct Located {
    editor: Entity<Editor>,
    path: PathBuf,
    text: String,
    start: usize,
    end: usize,
}

fn locate(workspace: &Workspace, cx: &mut Context<Workspace>) -> Option<Located> {
    let editor = workspace.active_item_as::<Editor>(cx)?;
    let handle = editor.clone();
    editor.update(cx, |editor, cx| {
        let selection = editor.selections.newest_anchor();
        let path = editor
            .file_at(selection.head(), cx)?
            .as_local()?
            .abs_path(cx);
        let snapshot = editor.buffer().read(cx).snapshot(cx);
        let start = snapshot.summary_for_anchor::<Point>(&selection.start);
        let end = snapshot.summary_for_anchor::<Point>(&selection.end);
        // A selection that ends at the start of a line does not cover that line.
        let last_row = if end.column == 0 && end.row > start.row {
            end.row - 1
        } else {
            end.row
        };
        Some(Located {
            editor: handle,
            path,
            text: snapshot.text(),
            start: start.row as usize + 1,
            end: last_row as usize + 1,
        })
    })
}

/// Asks for the text of a note, then saves it on the lines at the cursor.
pub(crate) fn annotate_line(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(located) = locate(workspace, cx) else {
        show(workspace, t!("Open a file first.").to_string(), cx);
        return;
    };
    let directory = store_for(workspace, cx).read(cx).directory();
    workspace.toggle_modal(window, cx, |window, cx| {
        NoteModal::new(located, directory, window, cx)
    });
}

/// Which notes sit on the lines at the cursor, with where they are now.
fn notes_here(
    workspace: &Workspace,
    cx: &mut Context<Workspace>,
) -> Option<(Located, Arc<std::path::Path>)> {
    let located = locate(workspace, cx)?;
    let directory = store_for(workspace, cx).read(cx).directory();
    Some((located, directory))
}

fn overlaps(note: (usize, usize), lines: (usize, usize)) -> bool {
    note.0 <= lines.1 && lines.0 <= note.1
}

/// Shows the notes on the lines at the cursor, or marks them resolved.
pub(crate) fn show_line_notes(
    workspace: &mut Workspace,
    resolve: bool,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some((located, directory)) = notes_here(workspace, cx) else {
        show(workspace, t!("Open a file first.").to_string(), cx);
        return;
    };
    let editor = located.editor.clone();
    let reading = cx.background_spawn(async move {
        let all = annotations::load(&directory)?;
        let here: Vec<_> = annotations::in_file(&all, &located.path, &located.text)
            .await
            .into_iter()
            .filter(|(_, start, end)| overlaps((*start, *end), (located.start, located.end)))
            .collect();
        if resolve {
            for (note, _, _) in &here {
                annotations::set_resolved(&directory, &note.id, true)?;
            }
        }
        anyhow::Ok(here)
    });
    cx.spawn_in(window, async move |workspace, cx| {
        let result = reading.await;
        workspace
            .update(cx, |workspace, cx| match result {
                Err(error) => show(
                    workspace,
                    t!(
                        "Couldn't read the notes: {error}",
                        error = format!("{error:#}")
                    )
                    .to_string(),
                    cx,
                ),
                Ok(here) if here.is_empty() => {
                    show(workspace, t!("No notes on this line.").to_string(), cx)
                }
                Ok(_) if resolve => {
                    crate::note_blocks::refresh(&editor, cx);
                    show(workspace, t!("Note resolved.").to_string(), cx)
                }
                Ok(here) => {
                    let lines: Vec<String> = here
                        .into_iter()
                        .map(|(note, start, _)| {
                            if note.resolved {
                                t!(
                                    "Line {line} (resolved): {text}",
                                    line = start,
                                    text = note.text
                                )
                                .to_string()
                            } else {
                                t!("Line {line}: {text}", line = start, text = note.text)
                                    .to_string()
                            }
                        })
                        .collect();
                    show(workspace, lines.join("\n"), cx);
                }
            })
            .log_err();
    })
    .detach();
}

struct NoteModal {
    input: Entity<InputField>,
    focus_handle: FocusHandle,
    located: Located,
    directory: Arc<std::path::Path>,
    is_saving: bool,
    error: Option<SharedString>,
}

impl NoteModal {
    fn new(
        located: Located,
        directory: Arc<std::path::Path>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| InputField::new(window, cx, &t!("Write a note…")));
        let focus_handle = input.focus_handle(cx);
        window.focus(&focus_handle, cx);
        Self {
            input,
            focus_handle,
            located,
            directory,
            is_saving: false,
            error: None,
        }
    }

    fn confirm(&mut self, _: &menu::Confirm, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_saving {
            return;
        }
        let text = self.input.read(cx).text(cx).trim().to_string();
        if text.is_empty() {
            cx.emit(DismissEvent);
            return;
        }
        let annotation = Annotation::new(
            uuid::Uuid::new_v4().to_string(),
            self.located.path.clone(),
            &self.located.text,
            self.located.start,
            self.located.end,
            text,
            chrono::Utc::now().timestamp_millis(),
        );
        let directory = self.directory.clone();
        let editor = self.located.editor.clone();
        let text = self.located.text.clone();
        let adding = cx.background_spawn(async move {
            let mut annotation = annotation;
            annotation.commit = annotations::commit_matching(&annotation.path, &text).await;
            annotations::add(&directory, annotation)
        });
        self.is_saving = true;
        self.error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = adding.await;
            if result.is_ok() {
                cx.update(|cx| crate::note_blocks::refresh(&editor, cx));
            }
            // What was written stays in the field when it could not be saved.
            let shown = this.update(cx, |this, cx| {
                this.is_saving = false;
                match &result {
                    Ok(()) => cx.emit(DismissEvent),
                    Err(error) => {
                        this.error = Some(t!("Couldn't save the note: {error}", error = error));
                        cx.notify();
                    }
                }
            });
            // The dialog may have been closed meanwhile.
            if shown.is_err() {
                result?;
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }
}

impl EventEmitter<DismissEvent> for NoteModal {}

impl Focusable for NoteModal {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ModalView for NoteModal {}

impl Render for NoteModal {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let lines = if self.located.start == self.located.end {
            t!("Line {line}", line = self.located.start).to_string()
        } else {
            t!(
                "Lines {start}–{end}",
                start = self.located.start,
                end = self.located.end
            )
            .to_string()
        };
        v_flex()
            .key_context("AgentChatNoteModal")
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::cancel))
            .elevation_3(cx)
            .w(px(480.))
            .p_3()
            .gap_2()
            .child(div().text_color(cx.theme().colors().text_muted).child(lines))
            .child(self.input.clone())
            .children(
                self.error
                    .clone()
                    .map(|error| Label::new(error).color(Color::Error)),
            )
    }
}
