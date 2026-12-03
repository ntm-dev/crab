use crate::{
    agent_panel::{chat_view_for, open_chat, store_for},
    turn_history::{self, LineOrigin},
};
use anyhow::{Context as _, Result};
use editor::Editor;
use gpui::{AppContext as _, Context, TaskExt as _, Window};
use i18n::t;
use language::Point;
use std::path::PathBuf;
use util::ResultExt as _;
use workspace::{Toast, Workspace, notifications::NotificationId};

struct TraceLineToast;

fn show(workspace: &mut Workspace, message: String, cx: &mut Context<Workspace>) {
    workspace.show_toast(
        Toast::new(NotificationId::unique::<TraceLineToast>(), message).autohide(),
        cx,
    );
}

/// What a line of code at `path`:`line` turned out to be, for the chat whose worktree holds it.
struct Traced {
    session_id: String,
    origin: LineOrigin,
}

/// Opens the chat message whose agent turn wrote the line at the cursor.
pub(crate) fn trace_line_to_chat(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(editor) = workspace.active_item_as::<Editor>(cx) else {
        show(
            workspace,
            t!("Open a file from a chat's worktree first.").to_string(),
            cx,
        );
        return;
    };
    let located = editor.update(cx, |editor, cx| {
        let anchor = editor.selections.newest_anchor().head();
        let path = editor.file_at(anchor, cx)?.as_local()?.abs_path(cx);
        let row = editor
            .buffer()
            .read(cx)
            .snapshot(cx)
            .summary_for_anchor::<Point>(&anchor)
            .row;
        Some((path, row + 1))
    });
    let Some((path, line)) = located else {
        show(
            workspace,
            t!("This file is not in a chat's worktree.").to_string(),
            cx,
        );
        return;
    };
    let store = store_for(workspace, cx);
    let directory = store.read(cx).directory();
    // Chats that run in their own worktree and whose worktree holds the file, newest first.
    let candidates: Vec<(String, PathBuf)> = store
        .read(cx)
        .sessions_metadata()
        .filter(|metadata| {
            metadata.cwd != metadata.project_root() && path.starts_with(&metadata.cwd)
        })
        .map(|metadata| (metadata.id.clone(), metadata.cwd.clone()))
        .collect();
    if candidates.is_empty() {
        show(
            workspace,
            t!("This file is not in a chat's worktree.").to_string(),
            cx,
        );
        return;
    }
    let tracing = cx.background_spawn(async move {
        let mut fallback: Option<Traced> = None;
        for (session_id, worktree) in candidates {
            let turns = turn_history::load_turns(&directory, &session_id)?;
            let relative = path
                .strip_prefix(&worktree)
                .context("the file is outside the worktree")?
                .to_string_lossy()
                .replace('\\', "/");
            let origin =
                match turn_history::line_origin(&worktree, &session_id, &turns, &relative, line)
                    .await
                {
                    Ok(origin) => origin,
                    Err(error) => {
                        log::debug!("no history for {session_id}: {error:#}");
                        continue;
                    }
                };
            let found = matches!(origin, LineOrigin::Turn { .. });
            let traced = Traced { session_id, origin };
            if found {
                return anyhow::Ok(Some(traced));
            }
            fallback.get_or_insert(traced);
        }
        Ok(fallback)
    });
    cx.spawn_in(window, async move |workspace, cx| {
        let traced = tracing.await;
        workspace
            .update_in(cx, |workspace, window, cx| match traced {
                Err(error) => show(
                    workspace,
                    t!(
                        "Couldn't trace this line: {error}",
                        error = format!("{error:#}")
                    )
                    .to_string(),
                    cx,
                ),
                Ok(None) => show(
                    workspace,
                    t!("No chat history explains this line.").to_string(),
                    cx,
                ),
                Ok(Some(Traced { session_id, origin })) => match origin {
                    LineOrigin::Turn { started_at } => {
                        let opening =
                            store.update(cx, |store, cx| store.open_session(&session_id, cx));
                        cx.spawn_in(window, async move |workspace, cx| {
                            let session = opening.await?;
                            workspace.update_in(cx, |workspace, window, cx| {
                                open_chat(workspace, session.clone(), window, cx);
                                if let Some(view) = chat_view_for(workspace, &session, cx) {
                                    view.update(cx, |view, cx| {
                                        view.reveal_turn_started_at(started_at, cx)
                                    });
                                }
                            })
                        })
                        .detach_and_log_err(cx);
                    }
                    LineOrigin::BetweenTurns { .. } => show(
                        workspace,
                        t!("This line was changed between agent turns, so most likely by you.")
                            .to_string(),
                        cx,
                    ),
                    LineOrigin::SinceLastTurn => show(
                        workspace,
                        t!("This line was changed after the agent's last turn.").to_string(),
                        cx,
                    ),
                    LineOrigin::BeforeChat => show(
                        workspace,
                        t!("This line was already in the project when the chat began.").to_string(),
                        cx,
                    ),
                },
            })
            .log_err();
    })
    .detach();
}
