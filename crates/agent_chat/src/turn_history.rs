use anyhow::{Context as _, Result, ensure};
use language::BufferEvent;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use util::command::new_command;

/// Lines added and removed in one file during a turn; `None` counts mean a binary file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FileChange {
    pub path: String,
    pub added: Option<u32>,
    pub removed: Option<u32>,
}

/// What one agent turn changed in the chat's worktree, as two commits on the chat's hidden ref:
/// the worktree before the turn and after it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TurnRecord {
    pub started_at: i64,
    pub base_commit: String,
    pub commit: String,
    pub files: Vec<FileChange>,
}

pub(crate) fn turn_history_path(directory: &Path, session_id: &str) -> PathBuf {
    directory.join(format!("{session_id}.turns.json"))
}

async fn run_git(
    worktree: &Path,
    index_file: Option<&Path>,
    arguments: &[&str],
) -> Result<Vec<u8>> {
    let system_git = which::which("git").context("git was not found on PATH")?;
    let mut command = new_command(&system_git);
    command
        .args(arguments)
        .current_dir(worktree)
        .env("GIT_AUTHOR_NAME", "Crab")
        .env("GIT_AUTHOR_EMAIL", "crab@localhost")
        .env("GIT_COMMITTER_NAME", "Crab")
        .env("GIT_COMMITTER_EMAIL", "crab@localhost");
    if let Some(index_file) = index_file {
        command.env("GIT_INDEX_FILE", index_file);
    }
    let output = command.output().await?;
    ensure!(
        output.status.success(),
        "git {arguments:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(output.stdout)
}

/// Writes a tree object for everything in the worktree that git does not ignore, using a
/// throwaway index so the worktree's own index (what the user staged) is untouched.
pub(crate) async fn snapshot_tree(worktree: &Path) -> Result<String> {
    let index_directory = tempfile::tempdir().context("creating a temporary index directory")?;
    let index_file = index_directory.path().join("index");
    run_git(worktree, Some(&index_file), &["add", "--all"]).await?;
    let tree = run_git(worktree, Some(&index_file), &["write-tree"]).await?;
    Ok(String::from_utf8_lossy(&tree).trim().to_string())
}

pub(crate) fn history_ref(session_id: &str) -> String {
    format!("refs/crab/chats/{session_id}")
}

/// Saves the worktree as a commit on the chat's hidden ref, chained after the chat's previous
/// snapshot (or `fallback_parent` for the first one). A bare tree object would be unreachable and
/// `git gc` would delete it; a commit on a ref survives, even after the worktree itself is removed.
pub(crate) async fn snapshot_commit(
    worktree: &Path,
    session_id: &str,
    fallback_parent: Option<&str>,
    message: &str,
) -> Result<String> {
    let tree = snapshot_tree(worktree).await?;
    let reference = history_ref(session_id);
    let previous = run_git(
        worktree,
        None,
        &["rev-parse", "--verify", "--quiet", &reference],
    )
    .await
    .ok()
    .map(|output| String::from_utf8_lossy(&output).trim().to_string())
    .filter(|sha| !sha.is_empty());
    let parent = previous.or_else(|| fallback_parent.map(str::to_string));
    let mut arguments = vec!["commit-tree", tree.as_str(), "-m", message];
    if let Some(parent) = parent.as_deref() {
        arguments.extend(["-p", parent]);
    }
    let commit = run_git(worktree, None, &arguments).await?;
    let commit = String::from_utf8_lossy(&commit).trim().to_string();
    run_git(worktree, None, &["update-ref", &reference, &commit]).await?;
    Ok(commit)
}

/// Removes the chat's hidden ref; the commits become ordinary garbage for `git gc`.
pub(crate) async fn delete_history_ref(worktree: &Path, session_id: &str) -> Result<()> {
    run_git(
        worktree,
        None,
        &["update-ref", "-d", &history_ref(session_id)],
    )
    .await?;
    Ok(())
}

pub(crate) async fn diff_trees(
    worktree: &Path,
    before: &str,
    after: &str,
) -> Result<Vec<FileChange>> {
    let output = run_git(
        worktree,
        None,
        &["diff", "--numstat", "-z", "--no-renames", before, after],
    )
    .await?;
    let text = String::from_utf8_lossy(&output);
    let mut changes = Vec::new();
    for record in text.split('\0').filter(|record| !record.is_empty()) {
        let mut fields = record.splitn(3, '\t');
        let (Some(added), Some(removed), Some(path)) =
            (fields.next(), fields.next(), fields.next())
        else {
            anyhow::bail!("unexpected numstat record {record:?}");
        };
        changes.push(FileChange {
            path: path.to_string(),
            added: added.parse().ok(),
            removed: removed.parse().ok(),
        });
    }
    Ok(changes)
}

/// Snapshots the worktree at the end of a turn and records what changed since `base_commit`.
pub(crate) async fn record_turn(
    directory: &Path,
    session_id: &str,
    worktree: &Path,
    started_at: i64,
    base_commit: String,
) -> Result<()> {
    let commit = snapshot_commit(
        worktree,
        session_id,
        Some(&base_commit),
        &format!("Crab: end of turn started at {started_at} in chat {session_id}"),
    )
    .await?;
    let files = diff_trees(worktree, &base_commit, &commit).await?;
    append_turn(
        directory,
        session_id,
        TurnRecord {
            started_at,
            base_commit,
            commit,
            files,
        },
    )
}

/// Snapshots the worktree at the start of a turn.
pub(crate) async fn begin_turn(
    worktree: &Path,
    session_id: &str,
    chat_base_commit: Option<&str>,
    started_at: i64,
) -> Result<String> {
    snapshot_commit(
        worktree,
        session_id,
        chat_base_commit,
        &format!("Crab: start of turn at {started_at} in chat {session_id}"),
    )
    .await
}

/// Appends the turn to the chat's history file. A turn that changed nothing is not recorded.
pub(crate) fn append_turn(directory: &Path, session_id: &str, record: TurnRecord) -> Result<()> {
    if record.files.is_empty() {
        return Ok(());
    }
    let path = turn_history_path(directory, session_id);
    let mut turns = load_turns(directory, session_id)?;
    turns.push(record);
    std::fs::create_dir_all(directory)?;
    let temporary = path.with_extension("tmp");
    std::fs::write(&temporary, serde_json::to_vec_pretty(&turns)?)?;
    std::fs::rename(&temporary, &path)?;
    Ok(())
}

/// Turns that changed `path` (relative to the worktree), oldest first: the data behind
/// "which conversation turn wrote this file".
pub(crate) fn turns_touching_file(
    directory: &Path,
    session_id: &str,
    path: &str,
) -> Result<Vec<TurnRecord>> {
    Ok(load_turns(directory, session_id)?
        .into_iter()
        .filter(|turn| turn.files.iter().any(|file| file.path == path))
        .collect())
}

pub(crate) fn load_turns(directory: &Path, session_id: &str) -> Result<Vec<TurnRecord>> {
    match std::fs::read(turn_history_path(directory, session_id)) {
        Ok(json) => Ok(serde_json::from_slice(&json)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error.into()),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum EditOrigin {
    Disk,
    Human,
}

/// A buffer reports edits applied from a changed file on disk as `User` edits, so the origin
/// is taken from what follows the edit: a `Reloaded` before the next edit means it came from disk.
pub(crate) fn classify_edits(events: &[BufferEvent]) -> Vec<EditOrigin> {
    events
        .iter()
        .enumerate()
        .filter(|(_, event)| matches!(event, BufferEvent::Edited { .. }))
        .map(|(index, _)| {
            let following = events[index + 1..]
                .iter()
                .take_while(|event| !matches!(event, BufferEvent::Edited { .. }));
            if following
                .into_iter()
                .any(|event| matches!(event, BufferEvent::Reloaded))
            {
                EditOrigin::Disk
            } else {
                EditOrigin::Human
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use fs::FakeFs;
    use gpui::TestAppContext;
    use project::Project;
    use serde_json::json;
    use settings::SettingsStore;
    use std::{cell::RefCell, rc::Rc};
    use util::path;

    fn git_repository() -> tempfile::TempDir {
        let directory = tempfile::tempdir().expect("temporary directory");
        for arguments in [
            &["init", "-b", "main"][..],
            &[
                "-c",
                "user.name=test",
                "-c",
                "user.email=t@example.com",
                "commit",
                "--allow-empty",
                "-m",
                "initial",
            ],
        ] {
            let output = std::process::Command::new("git")
                .args(arguments)
                .current_dir(directory.path())
                .output()
                .expect("git runs");
            assert!(output.status.success(), "{output:?}");
        }
        directory
    }

    #[gpui::test]
    async fn turn_diff_lists_changed_files_and_skips_ignored_ones(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let repository = git_repository();
        let root = repository.path();
        std::fs::write(root.join(".gitignore"), "target/\n").expect("write");
        std::fs::write(root.join("kept.txt"), "one\n").expect("write");
        let before = snapshot_tree(root).await.expect("snapshot before");

        std::fs::write(root.join("kept.txt"), "one\ntwo\n").expect("write");
        std::fs::write(root.join("new.txt"), "a\nb\nc\n").expect("write");
        std::fs::write(root.join("blob.bin"), [0u8, 159, 146, 150, 0, 1]).expect("write");
        std::fs::create_dir(root.join("target")).expect("mkdir");
        std::fs::write(root.join("target/out.o"), "ignored").expect("write");
        let after = snapshot_tree(root).await.expect("snapshot after");
        let mut files = diff_trees(root, &before, &after).await.expect("diff");
        files.sort_by(|left, right| left.path.cmp(&right.path));

        assert_eq!(
            files,
            [
                FileChange {
                    path: "blob.bin".into(),
                    added: None,
                    removed: None
                },
                FileChange {
                    path: "kept.txt".into(),
                    added: Some(1),
                    removed: Some(0)
                },
                FileChange {
                    path: "new.txt".into(),
                    added: Some(3),
                    removed: Some(0)
                },
            ]
        );
        let unchanged = snapshot_tree(root).await.expect("snapshot again");
        assert_eq!(unchanged, after);
        assert!(
            diff_trees(root, &after, &unchanged)
                .await
                .expect("diff")
                .is_empty()
        );
    }

    #[test]
    fn turn_history_skips_empty_turns_and_appends_in_order() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let turn = |started_at, files: Vec<FileChange>| TurnRecord {
            started_at,
            base_commit: "a".into(),
            commit: "b".into(),
            files,
        };
        let change = FileChange {
            path: "x".into(),
            added: Some(1),
            removed: Some(0),
        };

        append_turn(directory.path(), "chat", turn(1, Vec::new())).expect("empty turn");
        assert!(
            load_turns(directory.path(), "chat")
                .expect("load")
                .is_empty()
        );
        assert!(!turn_history_path(directory.path(), "chat").exists());

        append_turn(directory.path(), "chat", turn(2, vec![change.clone()])).expect("first");
        append_turn(directory.path(), "chat", turn(3, vec![change])).expect("second");
        let turns = load_turns(directory.path(), "chat").expect("load");
        assert_eq!(
            turns.iter().map(|turn| turn.started_at).collect::<Vec<_>>(),
            [2, 3]
        );

        let touching = |path| {
            turns_touching_file(directory.path(), "chat", path)
                .expect("lookup")
                .iter()
                .map(|turn| turn.started_at)
                .collect::<Vec<_>>()
        };
        assert_eq!(touching("x"), [2, 3]);
        assert!(touching("other").is_empty());
    }

    #[gpui::test]
    async fn disk_write_is_distinguishable_from_human_edit(cx: &mut TestAppContext) {
        zlog::init_test();
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
        });
        let fs = FakeFs::new(cx.background_executor.clone());
        fs.insert_tree(path!("/root"), json!({ "a.rs": "fn main() {}\n" }))
            .await;
        let project = Project::test(fs.clone(), [path!("/root").as_ref()], cx).await;
        let buffer = project
            .update(cx, |project, cx| {
                project.open_local_buffer(path!("/root/a.rs"), cx)
            })
            .await
            .expect("buffer opens");
        let events = Rc::new(RefCell::new(Vec::new()));
        let _subscription = cx.update(|cx| {
            let events = events.clone();
            cx.subscribe(&buffer, move |_, event: &BufferEvent, _| {
                events.borrow_mut().push(event.clone())
            })
        });

        fs.insert_file(path!("/root/a.rs"), b"fn changed() {}\n".to_vec())
            .await;
        cx.run_until_parked();
        let disk_events = std::mem::take(&mut *events.borrow_mut());
        assert_eq!(
            classify_edits(&disk_events),
            [EditOrigin::Disk],
            "{disk_events:?}"
        );

        buffer.update(cx, |buffer, cx| {
            buffer.edit([(0..0, "// human\n")], None, cx)
        });
        project
            .update(cx, |project, cx| project.save_buffer(buffer.clone(), cx))
            .await
            .expect("buffer saves");
        cx.run_until_parked();
        let human_events = std::mem::take(&mut *events.borrow_mut());
        assert_eq!(
            classify_edits(&human_events),
            [EditOrigin::Human],
            "{human_events:?}"
        );
    }
}
