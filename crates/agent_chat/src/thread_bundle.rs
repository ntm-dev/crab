//! A chat packed into one file another machine can open: the conversation, the notes on its code
//! and the changes it made since the commit it started from. Nothing the chat did not share is
//! in it: no ignored files, no unsent messages, no attached files.

use crate::{
    AgentKind,
    agent_panel::{chat_roots, open_chat, store_for},
    annotations::{self, Annotation},
    chat_panel::ChatPanel,
    chat_view::ChatView,
    session::{AgentSession, AgentStore, SerializedEntry},
    session_worktree::{create_session_worktree_at, remove_session_worktree},
    turn_history::{run_git, snapshot_tree},
};
use anyhow::{Context as _, Result, bail, ensure};
use gpui::{App, AppContext as _, Context, Entity, PathPromptOptions, Task, Window};
use i18n::t;
use project::Project;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use util::ResultExt as _;
use workspace::{Toast, Workspace, notifications::NotificationId};

const VERSION: u32 = 1;
const EXTENSION: &str = "crabthread";

#[derive(Serialize, Deserialize)]
pub(crate) struct Bundle {
    version: u32,
    kind: AgentKind,
    title: String,
    /// The commit the chat's worktree started from.
    base_commit: String,
    branch: Option<String>,
    entries: Vec<SerializedEntry>,
    /// Notes on the chat's files; their paths are relative to the worktree.
    notes: Vec<Annotation>,
    /// What the worktree changed since `base_commit`, as a patch `git apply` takes.
    patch: String,
}

/// The transcript as it may be shared: unsent messages are dropped, and attached files, which
/// are paths on this machine, are forgotten. So is what tools gave back, which can be the content
/// of any file the agent read.
fn shareable(entries: Vec<SerializedEntry>) -> Vec<SerializedEntry> {
    entries
        .into_iter()
        .filter(|entry| !matches!(entry, SerializedEntry::User { undelivered: true, .. }))
        .map(|entry| match entry {
            SerializedEntry::User {
                text,
                at,
                skills,
                undelivered,
                ..
            } => SerializedEntry::User {
                text,
                at,
                attachments: Vec::new(),
                skills,
                undelivered,
                prompt_id: None,
            },
            SerializedEntry::Tool {
                id,
                call,
                status,
                diff,
                started_at,
                ended_at,
                output: _,
            } => SerializedEntry::Tool {
                id,
                call,
                status,
                output: None,
                diff,
                started_at,
                ended_at,
            },
            other => other,
        })
        .collect()
}

/// The notes under `worktree`, with paths relative to it.
fn notes_in(worktree: &Path, all: &[Annotation]) -> Vec<Annotation> {
    all.iter()
        .filter_map(|note| {
            let relative = note.path.strip_prefix(worktree).ok()?;
            Some(Annotation {
                path: relative.to_path_buf(),
                ..note.clone()
            })
        })
        .collect()
}

/// The bundle's notes for a worktree at `root`: new ids, so importing twice makes two sets.
fn notes_at(root: &Path, notes: Vec<Annotation>) -> Vec<Annotation> {
    notes
        .into_iter()
        .map(|note| Annotation {
            id: uuid::Uuid::new_v4().to_string(),
            path: root.join(&note.path),
            ..note
        })
        .collect()
}

/// Everything the worktree changed since `base_commit` that git does not ignore, new files
/// included, as one patch.
async fn changes_since(worktree: &Path, base_commit: &str) -> Result<String> {
    let tree = snapshot_tree(worktree).await?;
    let patch = run_git(
        worktree,
        None,
        &["diff", "--binary", "--no-color", "--no-ext-diff", base_commit, &tree],
    )
    .await?;
    String::from_utf8(patch).context("the changes contain text that is not valid UTF-8")
}

/// Applies `patch` to `worktree` completely or not at all.
async fn apply_changes(worktree: &Path, patch: &str) -> Result<()> {
    if patch.trim().is_empty() {
        return Ok(());
    }
    let directory = tempfile::tempdir()?;
    let file = directory.path().join("changes.patch");
    std::fs::write(&file, patch)?;
    let file = file.to_string_lossy().to_string();
    run_git(worktree, None, &["apply", "--check", &file])
        .await
        .context("the changes do not apply to the commit the thread started from")?;
    run_git(worktree, None, &["apply", &file]).await?;
    Ok(())
}

async fn has_commit(repository: &Path, commit: &str) -> bool {
    run_git(
        repository,
        None,
        &["cat-file", "-e", &format!("{commit}^{{commit}}")],
    )
    .await
    .is_ok()
}

fn toast(workspace: &mut Workspace, message: String, cx: &mut Context<Workspace>) {
    struct BundleToast;
    workspace.show_toast(
        Toast::new(NotificationId::unique::<BundleToast>(), message).autohide(),
        cx,
    );
}

fn active_chat(workspace: &Workspace, cx: &App) -> Option<Entity<AgentSession>> {
    let chat = workspace
        .active_item_as::<ChatView>(cx)
        .or_else(|| workspace.panel::<ChatPanel>(cx)?.read(cx).active_chat(cx))?;
    Some(chat.read(cx).session().clone())
}

/// Saves the active chat as a thread bundle file.
pub(crate) fn export_chat(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(session) = active_chat(workspace, cx) else {
        toast(workspace, t!("Open a chat first.").to_string(), cx);
        return;
    };
    let (metadata, entries) = {
        let session = session.read(cx);
        (session.metadata().clone(), session.serialized_entries(cx))
    };
    let Some(base_commit) = metadata
        .base_commit
        .clone()
        .filter(|_| metadata.cwd != metadata.project_root())
    else {
        toast(
            workspace,
            t!("Only a chat running in its own worktree can be exported.").to_string(),
            cx,
        );
        return;
    };
    let suggested = format!(
        "{}.{EXTENSION}",
        if metadata.title.is_empty() {
            "chat"
        } else {
            metadata.title.as_str()
        }
        .replace(['/', '\\', ':'], "-")
    );
    let picked = cx.prompt_for_new_path(metadata.project_root(), Some(&suggested));
    let directory = store_for(workspace, cx).read(cx).directory();
    cx.spawn_in(window, async move |workspace, cx| {
        let Some(path) = picked.await.ok().and_then(|path| path.log_err()).flatten() else {
            return;
        };
        let worktree = metadata.cwd.clone();
        let exporting = cx.background_spawn(async move {
            let patch = changes_since(&worktree, &base_commit).await?;
            let notes = notes_in(&worktree, &annotations::load(&directory).unwrap_or_default());
            let bundle = Bundle {
                version: VERSION,
                kind: metadata.kind,
                title: metadata.title.clone(),
                base_commit,
                branch: metadata.branch.clone(),
                entries: shareable(entries),
                notes,
                patch,
            };
            std::fs::write(&path, serde_json::to_vec(&bundle)?)?;
            anyhow::Ok(path)
        });
        let result = exporting.await;
        workspace
            .update(cx, |workspace, cx| {
                let message = match result {
                    Ok(path) => t!(
                        "Saved the thread to {path}",
                        path = path.display().to_string()
                    )
                    .to_string(),
                    Err(error) => t!(
                        "Couldn't export the thread: {error}",
                        error = format!("{error:#}")
                    )
                    .to_string(),
                };
                toast(workspace, message, cx);
            })
            .log_err();
    })
    .detach();
}

/// Opens a thread bundle file as a new chat in its own worktree.
pub(crate) fn import_chat(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let picked = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some(t!("Open")),
    });
    let project = workspace.project().clone();
    let store = store_for(workspace, cx);
    cx.spawn_in(window, async move |workspace, cx| {
        let Some(path) = picked
            .await
            .ok()
            .and_then(|paths| paths.log_err())
            .flatten()
            .and_then(|paths| paths.into_iter().next())
        else {
            return;
        };
        let importing = cx.update(|_, cx| import_bundle(project, store, path, cx));
        let Ok(importing) = importing else { return };
        match importing.await {
            Ok(session) => {
                workspace
                    .update_in(cx, |workspace, window, cx| {
                        open_chat(workspace, session, window, cx)
                    })
                    .log_err();
            }
            Err(error) => {
                workspace
                    .update(cx, |workspace, cx| {
                        toast(
                            workspace,
                            t!(
                                "Couldn't import the thread: {error}",
                                error = format!("{error:#}")
                            )
                            .to_string(),
                            cx,
                        )
                    })
                    .log_err();
            }
        }
    })
    .detach();
}

fn import_bundle(
    project: Entity<Project>,
    store: Entity<AgentStore>,
    path: PathBuf,
    cx: &mut App,
) -> Task<Result<Entity<AgentSession>>> {
    let Some(repository) = project.read(cx).active_repository(cx) else {
        return Task::ready(Err(anyhow::anyhow!(
            t!("This project is not a git repository.").to_string()
        )));
    };
    let repository_directory = repository.read(cx).work_directory_abs_path.to_path_buf();
    let project_root = chat_roots(&project, cx).into_iter().next();
    let notes_directory = store.read(cx).directory();
    cx.spawn(async move |cx| {
        let bytes = cx
            .background_spawn(async move { std::fs::read(&path) })
            .await?;
        let bundle: Bundle =
            serde_json::from_slice(&bytes).context("this is not a thread bundle")?;
        ensure!(
            bundle.version == VERSION,
            "this thread bundle was made by a different version of Crab"
        );
        if !has_commit(&repository_directory, &bundle.base_commit).await {
            bail!(
                "{}",
                t!(
                    "This repository doesn't have the commit this thread started from ({commit}). Fetch it first.",
                    commit = bundle.base_commit.clone()
                )
            );
        }
        let worktree =
            create_session_worktree_at(repository.clone(), bundle.base_commit.clone(), cx).await?;
        if let Err(error) = apply_changes(&worktree.path, &bundle.patch).await {
            // Nothing was applied, so the new worktree is clean and can go.
            remove_session_worktree(repository, worktree.path.clone(), |_| false, cx)
                .await
                .log_err();
            return Err(error);
        }
        let notes = notes_at(&worktree.path, bundle.notes);
        cx.background_spawn(async move {
            for note in notes {
                annotations::add(&notes_directory, note).log_err();
            }
        })
        .await;
        Ok(store.update(cx, |store, cx| {
            store.import_session(
                bundle.kind,
                worktree.path,
                project_root,
                Some(worktree.branch),
                worktree.base_commit,
                bundle.title,
                bundle.entries,
                cx,
            )
        }))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::turn_history::tests::git;

    fn head(directory: &Path) -> String {
        git(directory, &["rev-parse", "HEAD"])
    }

    fn user(text: &str, undelivered: bool) -> SerializedEntry {
        SerializedEntry::User {
            text: text.into(),
            at: 1,
            attachments: vec!["/Users/me/secret.png".into()],
            skills: Vec::new(),
            undelivered,
            prompt_id: None,
        }
    }

    #[test]
    fn a_bundle_keeps_sent_messages_and_forgets_unsent_ones_and_attachments() {
        let shared = shareable(vec![
            user("sent", false),
            user("typed but never delivered", true),
            SerializedEntry::Assistant {
                text: "ok".into(),
                at: 2,
            },
        ]);
        assert_eq!(shared.len(), 2);
        let SerializedEntry::User {
            text, attachments, ..
        } = &shared[0]
        else {
            panic!("the first entry is the sent message");
        };
        assert_eq!(text, "sent");
        assert!(attachments.is_empty());
    }

    #[test]
    fn notes_travel_with_paths_relative_to_the_worktree() {
        let note = |path: &str| {
            Annotation::new(
                "id".into(),
                path.into(),
                "a\nb\n",
                1,
                1,
                "why".into(),
                0,
            )
        };
        let packed = notes_in(
            Path::new("/work/one"),
            &[note("/work/one/src/a.rs"), note("/elsewhere/b.rs")],
        );
        assert_eq!(packed.len(), 1);
        assert_eq!(packed[0].path, Path::new("src/a.rs"));

        let unpacked = notes_at(Path::new("/other/place"), packed.clone());
        assert_eq!(unpacked[0].path, Path::new("/other/place/src/a.rs"));
        assert_ne!(unpacked[0].id, packed[0].id);
        assert_eq!(unpacked[0].quoted, packed[0].quoted);
    }

    #[gpui::test]
    async fn changes_are_carried_to_another_checkout_whole_or_not_at_all(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();
        let source = tempfile::tempdir().unwrap();
        let root = source.path();
        git(root, &["init", "-b", "main"]);
        std::fs::write(root.join(".gitignore"), "secret.txt\n").unwrap();
        std::fs::write(root.join("kept.txt"), "one\ntwo\n").unwrap();
        std::fs::write(root.join("gone.txt"), "bye\n").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-m", "base"]);
        let base = head(root);

        // The chat edits a file, adds one (and a binary one), removes one, and has a secret.
        std::fs::write(root.join("kept.txt"), "one\ntwo\nthree\n").unwrap();
        std::fs::write(root.join("new.txt"), "fresh\n").unwrap();
        std::fs::write(root.join("blob.bin"), [0u8, 159, 146, 150, 0, 1]).unwrap();
        std::fs::remove_file(root.join("gone.txt")).unwrap();
        std::fs::write(root.join("secret.txt"), "password\n").unwrap();
        let patch = changes_since(root, &base).await.unwrap();
        assert!(!patch.contains("password"), "ignored files stay out");

        // Another checkout of the same commit gets exactly those changes.
        let other = tempfile::tempdir().unwrap();
        let target = other.path().join("copy");
        git(root, &["worktree", "add", "--detach", &target.to_string_lossy(), &base]);
        apply_changes(&target, &patch).await.unwrap();
        assert_eq!(std::fs::read_to_string(target.join("kept.txt")).unwrap(), "one\ntwo\nthree\n");
        assert_eq!(std::fs::read_to_string(target.join("new.txt")).unwrap(), "fresh\n");
        assert_eq!(
            std::fs::read(target.join("blob.bin")).unwrap(),
            [0u8, 159, 146, 150, 0, 1]
        );
        assert!(!target.join("gone.txt").exists());
        assert!(!target.join("secret.txt").exists());

        // A checkout that has moved on refuses the patch and is left as it was.
        let moved = other.path().join("moved");
        git(root, &["worktree", "add", "--detach", &moved.to_string_lossy(), &base]);
        std::fs::write(moved.join("kept.txt"), "something else\n").unwrap();
        git(&moved, &["commit", "-am", "diverged"]);
        let error = apply_changes(&moved, &patch).await.unwrap_err();
        assert!(format!("{error:#}").contains("do not apply"));
        assert_eq!(std::fs::read_to_string(moved.join("kept.txt")).unwrap(), "something else\n");
        assert!(!moved.join("new.txt").exists(), "nothing was applied");

        assert!(has_commit(root, &base).await);
        assert!(!has_commit(root, "0123456789abcdef0123456789abcdef01234567").await);
        assert!(apply_changes(&target, "").await.is_ok());
    }

    #[test]
    fn a_bundle_is_read_back_as_written() {
        let bundle = Bundle {
            version: VERSION,
            kind: AgentKind::Codex,
            title: "Add login".into(),
            base_commit: "abc".into(),
            branch: Some("crab/x".into()),
            entries: shareable(vec![user("hi", false)]),
            notes: Vec::new(),
            patch: "diff".into(),
        };
        let bytes = serde_json::to_vec(&bundle).unwrap();
        let read: Bundle = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(read.kind, AgentKind::Codex);
        assert_eq!(read.title, "Add login");
        assert_eq!(read.entries.len(), 1);
        assert!(serde_json::from_slice::<Bundle>(b"{\"nope\":1}").is_err());
    }
}
