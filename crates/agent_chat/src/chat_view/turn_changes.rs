use super::{ChatView, Entry};
use crate::{
    agent_panel::{TurnFork, fork_session_from_turn, open_chat},
    chat_style::{accent, text_faint, ui},
    turn_history::{self, DeclaredEdits, FileAttribution, FileChange, TurnChanges},
};
use agent_harness::ToolDiff;
use collections::{HashMap, HashSet};
use gpui::{
    AnyElement, AppContext as _, Context, ElementId, IntoElement, ParentElement, PromptButton,
    PromptLevel, SharedString, Styled, TaskExt as _, Window, div, px,
};
use i18n::t;
use std::path::PathBuf;
use theme::ActiveTheme as _;
use ui::prelude::*;
use util::ResultExt as _;
use workspace::{Toast, notifications::NotificationId};

/// Which turn summaries are expanded, and the text of the files whose diff was opened.
#[derive(Default)]
pub(super) struct TurnChangesState {
    expanded_turns: HashSet<usize>,
    opened_files: HashSet<String>,
    /// `None` once loading failed or the file is binary.
    diffs: HashMap<String, Option<ToolDiff>>,
    /// The turn last rewound to its start, and the snapshot that brings the worktree back.
    undo_rewind: Option<(usize, String)>,
}

fn file_key(changes: &TurnChanges, path: &str) -> String {
    format!("turn:{}:{}:{path}", changes.base_commit, changes.commit)
}

impl ChatView {
    /// The files the agent changed while answering the message that starts `turn_index`.
    fn changes_of_turn(&self, turn_index: usize, cx: &Context<Self>) -> Option<TurnChanges> {
        if self.subagent.is_some() {
            return None;
        }
        let entries = self.entries(cx);
        let at_of = |turn: usize| {
            let user = self.turns.get(turn)?.user?;
            match entries.get(user)? {
                Entry::User { at, .. } => Some(*at),
                _ => None,
            }
        };
        let from = at_of(turn_index)?;
        let until = at_of(turn_index + 1);
        let session = self.session.read(cx);
        turn_history::changes_started_between(session.turn_edits(), from, until)
            .filter(|changes| !changes.files.is_empty())
    }

    /// What the agent's own edit, write and patch tool calls named while answering this message.
    fn declared_edits_of_turn(&self, turn_index: usize, cx: &Context<Self>) -> DeclaredEdits {
        let entries = self.entries(cx);
        let Some(start) = self.turns.get(turn_index).and_then(|turn| turn.user) else {
            return DeclaredEdits::default();
        };
        let end = self
            .turns
            .get(turn_index + 1)
            .and_then(|turn| turn.user)
            .unwrap_or(entries.len())
            .min(entries.len());
        let calls = entries
            .get(start..end)
            .unwrap_or_default()
            .iter()
            .filter_map(|entry| match entry {
                Entry::Tool(tool) => Some(&tool.call),
                _ => None,
            });
        let cwd = self.session.read(cx).metadata().cwd.clone();
        DeclaredEdits::from_calls(calls, &cwd)
    }

    /// Scrolls to the message whose turn started at `started_at` and opens its changed files.
    pub(crate) fn reveal_turn_started_at(
        &mut self,
        started_at: i64,
        cx: &mut Context<Self>,
    ) -> bool {
        self.sync_turns(cx);
        let entries = self.entries(cx);
        let Some(turn) = self.turns.iter().rposition(|turn| {
            turn.user.is_some_and(|user| {
                matches!(entries.get(user), Some(Entry::User { at, .. }) if *at <= started_at)
            })
        }) else {
            return false;
        };
        self.list.pause_following_tail();
        self.list.scroll_to(gpui::ListOffset {
            item_ix: turn,
            offset_in_item: px(0.),
        });
        self.turn_changes.expanded_turns.insert(turn);
        self.revealed_turn = Some(turn);
        self._revealed_reset = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(super::REVEALED_HIGHLIGHT)
                .await;
            this.update(cx, |this, cx| {
                this.revealed_turn = None;
                cx.notify();
            })
            .ok();
        });
        cx.notify();
        true
    }

    pub(super) fn render_turn_changes(
        &self,
        turn_index: usize,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let changes = self.changes_of_turn(turn_index, cx)?;
        let faint = text_faint(cx);
        let open = self.turn_changes.expanded_turns.contains(&turn_index);
        let count = changes.files.len();
        let label = t!("{count} files changed", count = count).to_string();
        let header = self
            .group_header(
                ("agent-turn-changes", turn_index).into(),
                open,
                SharedString::from(label).into_any_element(),
                cx,
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                let expanded = &mut this.turn_changes.expanded_turns;
                if !expanded.remove(&turn_index) {
                    expanded.insert(turn_index);
                }
                cx.notify();
            }));
        let declared = self.declared_edits_of_turn(turn_index, cx);
        let mut rows: Vec<AnyElement> = if open {
            changes
                .files
                .iter()
                .map(|file| self.render_changed_file(&changes, file, &declared, faint, cx))
                .collect()
        } else {
            Vec::new()
        };
        if open {
            rows.push(self.render_fork_from_turn(turn_index, &changes, cx));
            rows.push(self.render_rewind_turn(turn_index, &changes, cx));
        }
        if let Some((rewound, undo_commit)) = &self.turn_changes.undo_rewind
            && *rewound == turn_index
        {
            rows.push(self.render_undo_rewind(turn_index, undo_commit.clone(), cx));
        }
        Some(
            v_flex()
                .w_full()
                .min_w_0()
                .child(header)
                .children(rows)
                .into_any_element(),
        )
    }

    /// The directory a rewind would change; chats outside their own worktree never rewind, because
    /// there the files may hold work that is not the agent's.
    fn rewindable_worktree(&self, cx: &Context<Self>) -> Option<PathBuf> {
        let session = self.session.read(cx);
        let metadata = session.metadata();
        (self.subagent.is_none()
            && !session.is_working()
            && metadata.cwd != metadata.project_root()
            && metadata.cwd.is_dir())
        .then(|| metadata.cwd.clone())
    }

    fn render_rewind_turn(
        &self,
        turn_index: usize,
        changes: &TurnChanges,
        cx: &Context<Self>,
    ) -> AnyElement {
        let enabled = self.rewindable_worktree(cx).is_some();
        let target = changes.base_commit.clone();
        h_flex()
            .id(("agent-rewind-turn", turn_index))
            .pl(px(24.))
            .h(px(24.))
            .text_size(ui(12.))
            .when(enabled, |this| this.cursor_pointer().text_color(accent(cx)))
            .when(!enabled, |this| this.text_color(text_faint(cx)))
            .child(t!("Rewind files to before this turn").to_string())
            .when(enabled, |this| {
                this.on_click(cx.listener(move |this, _, window, cx| {
                    this.confirm_rewind(turn_index, target.clone(), window, cx)
                }))
            })
            .into_any_element()
    }

    fn render_undo_rewind(
        &self,
        turn_index: usize,
        undo_commit: String,
        cx: &Context<Self>,
    ) -> AnyElement {
        h_flex()
            .id(("agent-undo-rewind", turn_index))
            .pl(px(24.))
            .h(px(24.))
            .cursor_pointer()
            .text_size(ui(12.))
            .text_color(accent(cx))
            .child(t!("Undo the rewind").to_string())
            .on_click(cx.listener(move |this, _, _, cx| {
                this.run_rewind(turn_index, undo_commit.clone(), true, cx)
            }))
            .into_any_element()
    }

    fn confirm_rewind(
        &mut self,
        turn_index: usize,
        target: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let answer = window.prompt(
            PromptLevel::Warning,
            &t!("Rewind the files to before this turn?"),
            Some(&t!(
                "Files in this chat's worktree go back to how they were before the turn. Your current state is saved first, so you can undo this."
            )),
            &[
                PromptButton::new(t!("Rewind")),
                PromptButton::cancel(t!("Cancel")),
            ],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await.ok() == Some(0) {
                this.update(cx, |this, cx| {
                    this.run_rewind(turn_index, target, false, cx)
                })
                .ok();
            }
        })
        .detach();
    }

    fn run_rewind(
        &mut self,
        turn_index: usize,
        target: String,
        undoing: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(worktree) = self.rewindable_worktree(cx) else {
            return;
        };
        let session_id = self.session.read(cx).metadata().id.clone();
        let workspace = self.workspace.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    turn_history::rewind(&worktree, &session_id, &target).await
                })
                .await;
            let message = match &result {
                Ok(_) if undoing => t!("The rewind was undone.").to_string(),
                Ok(_) => t!("The files are back to before this turn.").to_string(),
                Err(error) => {
                    t!("Couldn't rewind: {error}", error = format!("{error:#}")).to_string()
                }
            };
            this.update(cx, |this, cx| {
                match result {
                    Ok(_) if undoing => this.turn_changes.undo_rewind = None,
                    Ok(undo_commit) => {
                        this.turn_changes.undo_rewind = Some((turn_index, undo_commit))
                    }
                    Err(_) => {}
                }
                cx.notify();
            })
            .ok();
            workspace
                .update(cx, |workspace, cx| {
                    workspace.show_toast(
                        Toast::new(NotificationId::unique::<TurnChangesState>(), message)
                            .autohide(),
                        cx,
                    )
                })
                .ok();
        })
        .detach();
    }

    /// A new chat in a new worktree that starts exactly where this turn ended, with the
    /// conversation up to it: try a different next step without losing this one.
    fn render_fork_from_turn(
        &self,
        turn_index: usize,
        changes: &TurnChanges,
        cx: &Context<Self>,
    ) -> AnyElement {
        let keep_entries = self
            .turns
            .get(turn_index + 1)
            .and_then(|turn| turn.user)
            .unwrap_or_else(|| self.entries(cx).len());
        let fork = TurnFork {
            commit: changes.commit.clone(),
            keep_entries,
        };
        let parent_id = self.session.read(cx).metadata().id.clone();
        h_flex()
            .id(("agent-fork-from-turn", turn_index))
            .pl(px(24.))
            .h(px(24.))
            .cursor_pointer()
            .text_size(ui(12.))
            .text_color(accent(cx))
            .child(t!("Fork from this turn in a new worktree").to_string())
            .on_click(cx.listener(move |this, _, window, cx| {
                let forking = fork_session_from_turn(
                    this.project.clone(),
                    this.store.clone(),
                    parent_id.clone(),
                    Some(fork.clone()),
                    cx,
                );
                let workspace = this.workspace.clone();
                cx.spawn_in(window, async move |_, cx| {
                    match forking.await {
                        Ok(session) => {
                            workspace.update_in(cx, |workspace, window, cx| {
                                open_chat(workspace, session, window, cx)
                            })?;
                        }
                        Err(error) => {
                            workspace.update(cx, |workspace, cx| {
                                workspace.show_toast(
                                    Toast::new(
                                        NotificationId::unique::<TurnChangesState>(),
                                        t!(
                                            "Couldn't start a chat in a new worktree: {error}",
                                            error = format!("{error:#}")
                                        )
                                        .to_string(),
                                    )
                                    .autohide(),
                                    cx,
                                )
                            })?;
                        }
                    }
                    anyhow::Ok(())
                })
                .detach_and_log_err(cx);
            }))
            .into_any_element()
    }

    fn render_changed_file(
        &self,
        changes: &TurnChanges,
        file: &FileChange,
        declared: &DeclaredEdits,
        faint: gpui::Hsla,
        cx: &Context<Self>,
    ) -> AnyElement {
        let note = match declared.attribute(&file.path) {
            FileAttribution::Agent => None,
            FileAttribution::PatchUnknown => Some(t!("agent patch, file not named").to_string()),
            FileAttribution::ShellOrUser => Some(t!("command or you").to_string()),
            FileAttribution::NotAgent => Some(t!("not the agent: you").to_string()),
        };
        let key = file_key(changes, &file.path);
        let open = self.turn_changes.opened_files.contains(&key);
        let counts = match (file.added, file.removed) {
            (Some(added), Some(removed)) => format!("+{added} \u{2212}{removed}"),
            _ => t!("binary").to_string(),
        };
        let row = h_flex()
            .id(ElementId::from(SharedString::from(format!(
                "agent-changed-{key}"
            ))))
            .w_full()
            .min_w_0()
            .gap(px(8.))
            .pl(px(24.))
            .h(px(24.))
            .cursor_pointer()
            .text_size(ui(12.))
            .text_color(cx.theme().colors().text_muted)
            .hover(|style| style.text_color(cx.theme().colors().text))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .overflow_hidden()
                    .child(file.path.clone()),
            )
            .children(note.map(|note| div().flex_none().text_color(faint).child(note)))
            .child(div().flex_none().text_color(faint).child(counts))
            .on_click({
                let (changes, path, key) = (changes.clone(), file.path.clone(), key.clone());
                cx.listener(move |this, _, _, cx| {
                    if !this.turn_changes.opened_files.remove(&key) {
                        this.turn_changes.opened_files.insert(key.clone());
                        this.load_turn_file_diff(&changes, &path, cx);
                    }
                    cx.notify();
                })
            });
        let diff = open.then(|| match self.turn_changes.diffs.get(&key) {
            Some(Some(diff)) => self.render_diff(&self.diff_view(&key, diff, cx), cx),
            Some(None) => div()
                .pl(px(24.))
                .text_size(ui(12.))
                .text_color(faint)
                .child(t!("This file can't be shown as text.").to_string())
                .into_any_element(),
            None => div()
                .pl(px(24.))
                .text_size(ui(12.))
                .text_color(faint)
                .child(t!("Loading…").to_string())
                .into_any_element(),
        });
        v_flex()
            .w_full()
            .child(row)
            .children(diff)
            .into_any_element()
    }

    fn load_turn_file_diff(&mut self, changes: &TurnChanges, path: &str, cx: &mut Context<Self>) {
        let key = file_key(changes, path);
        if self.turn_changes.diffs.contains_key(&key) {
            return;
        }
        let metadata = self.session.read(cx).metadata();
        // The worktree may be gone; the history lives in the repository the project root is in.
        let repository: PathBuf = if metadata.cwd.is_dir() {
            metadata.cwd.clone()
        } else {
            metadata.project_root().to_path_buf()
        };
        let (base_commit, commit, path) = (
            changes.base_commit.clone(),
            changes.commit.clone(),
            path.to_string(),
        );
        cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_spawn({
                    let path = path.clone();
                    async move {
                        turn_history::file_before_after(&repository, &base_commit, &commit, &path)
                            .await
                            .log_err()
                    }
                })
                .await;
            this.update(cx, |this, cx| {
                let diff = loaded.map(|(old_text, new_text)| ToolDiff {
                    path,
                    old_text,
                    new_text,
                });
                this.turn_changes.diffs.insert(key, diff);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AgentKind,
        session::tests::{new_store, run_until},
    };
    use gpui::TestAppContext;
    use project::FakeFs;

    fn git(directory: &std::path::Path, arguments: &[&str]) {
        let output = std::process::Command::new("git")
            .args(["-c", "user.name=test", "-c", "user.email=t@example.com"])
            .args(arguments)
            .current_dir(directory)
            .output()
            .expect("git runs");
        assert!(output.status.success(), "git {arguments:?}: {output:?}");
    }

    #[gpui::test]
    async fn a_chat_turn_lists_its_changed_files_and_opens_their_diff(cx: &mut TestAppContext) {
        cx.update(|cx| {
            workspace::AppState::test(cx);
            editor::init(cx);
        });
        let history = tempfile::tempdir().expect("temporary directory");
        let repository = tempfile::tempdir().expect("temporary directory");
        git(repository.path(), &["init", "-b", "main"]);
        git(
            repository.path(),
            &["commit", "--allow-empty", "-m", "initial"],
        );
        let project_root = repository.path().join("project");
        std::fs::create_dir(&project_root).expect("project directory");
        let store = new_store(history.path(), cx);
        store.update(cx, |store, _| store.skip_plan_usage());
        let project = project::Project::test(FakeFs::new(cx.executor()), [], cx).await;
        let session = store.update(cx, |store, cx| {
            store.create_session_in(
                AgentKind::Claude,
                repository.path().to_path_buf(),
                Some(project_root),
                None,
                None,
                cx,
            )
        });
        let id = session.read_with(cx, |session, _| session.metadata().id.clone());
        session.update(cx, |session, cx| session.send_message("scenario:happy", cx));
        run_until(cx, |cx| {
            session.read_with(cx, |session, _| {
                !session.is_working() && !session.entries().is_empty()
            })
        });
        // The chat's own turn records itself too; let it finish so it cannot see the file below.
        let own_recording = session.update(cx, |session, _| session.take_turn_history_task());
        own_recording.await;
        let message_at = session.read_with(cx, |session, _| {
            session
                .entries()
                .iter()
                .find_map(|entry| match entry {
                    Entry::User { at, .. } => Some(*at),
                    _ => None,
                })
                .expect("the user message is in the transcript")
        });
        let base = turn_history::begin_turn(repository.path(), &id, None, message_at)
            .await
            .expect("turn begins");
        std::fs::write(
            repository.path().join("agent.txt"),
            "written by the agent\n",
        )
        .expect("file is written");
        turn_history::record_turn(history.path(), &id, repository.path(), message_at, base)
            .await
            .expect("turn is recorded");
        session.update(cx, |session, cx| session.reload_turn_edits(cx));
        run_until(cx, |cx| {
            session.read_with(cx, |session, _| !session.turn_edits().is_empty())
        });

        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
        let chat = workspace.update_in(cx, |workspace, window, cx| {
            let weak = cx.entity().downgrade();
            let chat = cx.new(|cx| {
                ChatView::new(
                    session.clone(),
                    store.clone(),
                    project.clone(),
                    weak,
                    window,
                    cx,
                )
            });
            workspace.add_item_to_active_pane(Box::new(chat.clone()), None, true, window, cx);
            chat
        });

        let changes = chat
            .update(cx, |chat, cx| chat.changes_of_turn(0, cx))
            .expect("the first message's turn changed files");
        assert_eq!(
            changes.files,
            [FileChange {
                path: "agent.txt".into(),
                added: Some(1),
                removed: Some(0),
            }]
        );
        assert!(
            chat.update(cx, |chat, cx| chat.render_turn_changes(0, cx))
                .is_some()
        );
        assert!(
            chat.update(cx, |chat, cx| chat.changes_of_turn(1, cx))
                .is_none(),
            "there is no second message"
        );

        assert!(chat.update(cx, |chat, cx| chat.reveal_turn_started_at(message_at, cx)));
        chat.read_with(cx, |chat, _| {
            assert_eq!(chat.revealed_turn, Some(0));
            assert!(chat.turn_changes.expanded_turns.contains(&0));
        });
        assert!(
            !chat.update(cx, |chat, cx| chat
                .reveal_turn_started_at(message_at - 100, cx)),
            "a turn from before the first message has no message to show"
        );

        chat.update(cx, |chat, cx| {
            chat.load_turn_file_diff(&changes, "agent.txt", cx)
        });
        let key = file_key(&changes, "agent.txt");
        run_until(cx, |cx| {
            chat.read_with(cx, |chat, _| chat.turn_changes.diffs.contains_key(&key))
        });
        let diff = chat.read_with(cx, |chat, _| chat.turn_changes.diffs[&key].clone());
        assert_eq!(
            diff,
            Some(ToolDiff {
                path: "agent.txt".into(),
                old_text: None,
                new_text: "written by the agent\n".into(),
            })
        );
    }
}
