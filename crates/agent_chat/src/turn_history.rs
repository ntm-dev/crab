use anyhow::{Context as _, Result, ensure};
use collections::HashSet;
#[cfg(test)]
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

pub(crate) async fn run_git(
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

/// The git directory a worktree's commits are kept in: its repository's, shared by all of its
/// worktrees, so it is still there once the worktree is removed.
pub(crate) async fn git_common_directory(worktree: &Path) -> Result<PathBuf> {
    let output = run_git(
        worktree,
        None,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .await?;
    let directory = String::from_utf8_lossy(&output).trim().to_string();
    ensure!(!directory.is_empty(), "git gave no directory for {worktree:?}");
    Ok(PathBuf::from(directory))
}

/// Writes a tree object for everything in the worktree that git does not ignore, using a
/// throwaway index so the worktree's own index (what the user staged) is untouched.
pub(crate) async fn snapshot_tree(worktree: &Path) -> Result<String> {
    let (_directory, index_file) = snapshot_index(worktree).await?;
    write_tree(worktree, &index_file).await
}

async fn write_tree(worktree: &Path, index_file: &Path) -> Result<String> {
    let tree = run_git(worktree, Some(index_file), &["write-tree"]).await?;
    Ok(String::from_utf8_lossy(&tree).trim().to_string())
}

/// The throwaway index of [`snapshot_tree`], which goes with the directory it is in.
async fn snapshot_index(worktree: &Path) -> Result<(tempfile::TempDir, PathBuf)> {
    let index_directory = tempfile::tempdir().context("creating a temporary index directory")?;
    let index_file = index_directory.path().join("index");
    // A file that is tracked although a `.gitignore` names it is only added to an index that has
    // it already. There is no HEAD to start from in a repository without commits.
    if merged_head(worktree).await.is_ok() {
        run_git(worktree, Some(&index_file), &["read-tree", "HEAD"]).await?;
    }
    run_git(worktree, Some(&index_file), &["add", "--all"]).await?;
    Ok((index_directory, index_file))
}

/// What a worktree holds: what a snapshot of it saves, and what one leaves out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WorktreeState {
    pub tree: String,
    /// The ignored files, and the folders that hold nothing else, as git lists them.
    pub left_out: Vec<String>,
    /// Folders that are repositories of their own: a snapshot has only the commit each is at.
    pub nested_repositories: Vec<String>,
    /// What is staged, as a tree, when some file in it is neither in `tree` nor in the HEAD commit.
    pub staged: Option<String>,
}

/// Whether the worktree with git directory `git_directory` is in the middle of a merge, a rebase
/// or the like, which no snapshot can bring back.
pub(crate) async fn is_unfinished(worktree: &Path, git_directory: &Path) -> Result<bool> {
    let in_progress = [
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "rebase-merge",
        "rebase-apply",
    ]
    .iter()
    .any(|name| git_directory.join(name).exists());
    if in_progress {
        return Ok(true);
    }
    let unmerged = run_git(worktree, None, &["ls-files", "--unmerged"]).await?;
    Ok(!unmerged.is_empty())
}

pub(crate) async fn worktree_state(worktree: &Path) -> Result<WorktreeState> {
    let (_directory, index_file) = snapshot_index(worktree).await?;
    let left_out = run_git(
        worktree,
        Some(&index_file),
        &[
            "ls-files",
            "-z",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
            "--no-empty-directory",
        ],
    )
    .await?;
    let entries = run_git(worktree, Some(&index_file), &["ls-files", "-z", "--stage"]).await?;
    let nested_repositories = String::from_utf8_lossy(&entries)
        .split('\0')
        .filter(|entry| entry.starts_with("160000 "))
        .filter_map(|entry| Some(entry.split_once('\t')?.1.to_string()))
        // A submodule that was never checked out is an empty folder.
        .filter(|folder| {
            std::fs::read_dir(worktree.join(folder))
                .is_ok_and(|mut entries| entries.next().is_some())
        })
        .collect();
    let tree = write_tree(worktree, &index_file).await?;
    let staged = run_git(worktree, None, &["write-tree"]).await?;
    let staged = String::from_utf8_lossy(&staged).trim().to_string();
    // An agent that stages some of its files leaves a tree like no other, with nothing in it that
    // the files do not have.
    let not_in_files = files_not_in(worktree, &staged, &tree).await?;
    let is_elsewhere = not_in_files.is_empty()
        || files_not_in(worktree, &staged, "HEAD")
            .await?
            .is_disjoint(&not_in_files);
    Ok(WorktreeState {
        tree,
        staged: (!is_elsewhere).then_some(staged),
        left_out: String::from_utf8_lossy(&left_out)
            .split('\0')
            .filter(|entry| !entry.is_empty())
            .map(str::to_string)
            .collect(),
        nested_repositories,
    })
}

pub(crate) fn history_ref(session_id: &str) -> String {
    format!("refs/crab/chats/{session_id}")
}

/// The chat's latest snapshot, if it has one.
pub(crate) async fn saved_commit(repository: &Path, session_id: &str) -> Option<String> {
    run_git(
        repository,
        None,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &history_ref(session_id),
        ],
    )
    .await
    .ok()
    .map(|output| String::from_utf8_lossy(&output).trim().to_string())
    .filter(|commit| !commit.is_empty())
}

/// The files of `tree` that `other` does not have, or has with another content.
async fn files_not_in(repository: &Path, tree: &str, other: &str) -> Result<HashSet<String>> {
    let output = run_git(
        repository,
        None,
        &[
            "diff-tree",
            "-r",
            "-z",
            "--name-only",
            "--no-renames",
            "--diff-filter=d",
            other,
            tree,
        ],
    )
    .await?;
    Ok(String::from_utf8_lossy(&output)
        .split('\0')
        .filter(|file| !file.is_empty())
        .map(str::to_string)
        .collect())
}

/// The files of the chat's latest snapshot, if it has one.
pub(crate) async fn saved_tree(repository: &Path, session_id: &str) -> Result<Option<String>> {
    let Some(commit) = saved_commit(repository, session_id).await else {
        return Ok(None);
    };
    tree_of(repository, &commit).await.map(Some)
}

/// The files of `commit`.
pub(crate) async fn tree_of(repository: &Path, commit: &str) -> Result<String> {
    let tree = run_git(
        repository,
        None,
        &["rev-parse", &format!("{commit}^{{tree}}")],
    )
    .await?;
    Ok(String::from_utf8_lossy(&tree).trim().to_string())
}

pub(crate) async fn is_ancestor(repository: &Path, earlier: &str, later: &str) -> bool {
    run_git(
        repository,
        None,
        &["merge-base", "--is-ancestor", earlier, later],
    )
    .await
    .is_ok()
}

/// Makes the chat's hidden ref reach everything its worktree has, so the worktree and its branch
/// can go: its files as `tree`, what is only `staged`, its `head` with the commits made there, and
/// `result`. Two snapshots taken at once chain after the same one, and the ref then misses either.
pub(crate) async fn save_everything(
    worktree: &Path,
    session_id: &str,
    tree: &str,
    staged: Option<&str>,
    head: &str,
    result: Option<&str>,
) -> Result<()> {
    let saved = saved_commit(worktree, session_id).await;
    let staged = match staged {
        Some(staged) => {
            let message = "Crab: what was staged in a workflow task's worktree";
            let commit =
                run_git(worktree, None, &["commit-tree", staged, "-m", message, "-p", head])
                    .await?;
            Some(String::from_utf8_lossy(&commit).trim().to_string())
        }
        None => None,
    };
    let mut parents: Vec<&str> = saved.as_deref().into_iter().chain(staged.as_deref()).collect();
    for commit in std::iter::once(head).chain(result) {
        let mut reached = false;
        for parent in &parents {
            reached |= is_ancestor(worktree, commit, parent).await;
        }
        if !reached {
            parents.push(commit);
        }
    }
    let is_saved = saved.is_some()
        && staged.is_none()
        && parents.len() == 1
        && saved_tree(worktree, session_id).await?.as_deref() == Some(tree);
    if is_saved {
        return Ok(());
    }
    let mut arguments = vec![
        "commit-tree",
        tree,
        "-m",
        "Crab: a workflow task's worktree before it was removed",
    ];
    for parent in &parents {
        arguments.extend(["-p", parent]);
    }
    let commit = run_git(worktree, None, &arguments).await?;
    let commit = String::from_utf8_lossy(&commit).trim().to_string();
    // Refused when another snapshot moved the ref meanwhile.
    run_git(
        worktree,
        None,
        &[
            "update-ref",
            &history_ref(session_id),
            &commit,
            saved.as_deref().unwrap_or_default(),
        ],
    )
    .await?;
    Ok(())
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

/// Like [`snapshot_commit`], but the commit also has the worktree's HEAD as a parent, so it
/// descends from every result merged into the worktree (see [`merge_into_working`]) as well as
/// from the chat's earlier snapshots, which stay reachable from its hidden ref.
pub(crate) async fn snapshot_from_head(
    worktree: &Path,
    session_id: &str,
    message: &str,
) -> Result<String> {
    let tree = snapshot_tree(worktree).await?;
    let head = merged_head(worktree).await?;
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
    let mut arguments = vec!["commit-tree", tree.as_str(), "-m", message];
    if let Some(previous) = previous.as_deref() {
        arguments.extend(["-p", previous]);
    }
    arguments.extend(["-p", head.as_str()]);
    let commit = run_git(worktree, None, &arguments).await?;
    let commit = String::from_utf8_lossy(&commit).trim().to_string();
    run_git(worktree, None, &["update-ref", &reference, &commit]).await?;
    Ok(commit)
}

/// Merges `commits` into the worktree's branch, one after the other. A merge that conflicts is
/// committed as it stands, conflict markers and all, so the worktree is ready for an agent to
/// resolve them. A chat that starts from the merged HEAD (see [`merged_head`]) leaves results
/// descending from both sides, so later merges of the same results do not conflict again.
/// Returns the files left with markers. A merge that fails for another reason is undone and is
/// an error.
pub(crate) async fn merge_keeping_conflicts(
    worktree: &Path,
    commits: impl IntoIterator<Item = String>,
) -> Result<Vec<String>> {
    let mut conflicted: Vec<String> = Vec::new();
    for commit in commits {
        let merged = run_git(
            worktree,
            None,
            &["merge", "--no-edit", "-m", "Merge a finished task", &commit],
        )
        .await;
        let Err(error) = merged else {
            continue;
        };
        let files = run_git(worktree, None, &["diff", "--name-only", "--diff-filter=U"])
            .await
            .map(|output| String::from_utf8_lossy(&output).into_owned())
            .unwrap_or_default();
        let files: Vec<String> = files.lines().map(str::to_string).collect();
        if files.is_empty() {
            run_git(worktree, None, &["merge", "--abort"]).await.ok();
            return Err(error.context("the results of the tasks this one waits for do not merge"));
        }
        run_git(worktree, None, &["add", "--all"]).await?;
        // The project's hooks would refuse the markers; signing would ask for a passphrase.
        run_git(
            worktree,
            None,
            &[
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--no-edit",
                "--no-verify",
                "--quiet",
            ],
        )
        .await?;
        for file in files {
            if !conflicted.contains(&file) {
                conflicted.push(file);
            }
        }
    }
    Ok(conflicted)
}

/// Merges `commits` into a worktree an agent may still be editing. Whatever the worktree holds,
/// untracked files included, is committed first so the merge cannot refuse or lose it; a clean
/// worktree gets no extra commit. Returns the files left with markers, as
/// [`merge_keeping_conflicts`] does.
pub(crate) async fn merge_into_working(
    worktree: &Path,
    commits: Vec<String>,
) -> Result<Vec<String>> {
    run_git(worktree, None, &["add", "--all"]).await?;
    let dirty = run_git(worktree, None, &["status", "--porcelain"]).await?;
    if !dirty.iter().all(u8::is_ascii_whitespace) {
        // The project's hooks must not run here and signing would ask for a passphrase.
        run_git(
            worktree,
            None,
            &[
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--all",
                "--no-verify",
                "--quiet",
                "-m",
                "Coordinator's work so far",
            ],
        )
        .await?;
    }
    merge_keeping_conflicts(worktree, commits).await
}

/// The commit the worktree is at, for a chat to count its changes from after merges.
pub(crate) async fn merged_head(worktree: &Path) -> Result<String> {
    let head = run_git(worktree, None, &["rev-parse", "HEAD"]).await?;
    Ok(String::from_utf8_lossy(&head).trim().to_string())
}

/// The files among `files` that still hold a conflict marker.
pub(crate) fn still_conflicted(worktree: &Path, files: &[String]) -> Vec<String> {
    files
        .iter()
        .filter(|file| {
            std::fs::read_to_string(worktree.join(file)).is_ok_and(|text| {
                text.lines()
                    .any(|line| line.starts_with("<<<<<<< ") || line.starts_with(">>>>>>> "))
            })
        })
        .cloned()
        .collect()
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
    String::from_utf8_lossy(&output)
        .split('\0')
        .filter(|record| !record.is_empty())
        .map(numstat_change)
        .collect()
}

fn numstat_change(record: &str) -> Result<FileChange> {
    let mut fields = record.splitn(3, '\t');
    let (Some(added), Some(removed), Some(path)) = (fields.next(), fields.next(), fields.next())
    else {
        anyhow::bail!("unexpected numstat record {record:?}");
    };
    Ok(FileChange {
        path: path.to_string(),
        added: added.parse().ok(),
        removed: removed.parse().ok(),
    })
}

/// Like [`diff_trees`], each change with git's letter for it: `A`, `M`, `D` or `T`.
pub(crate) async fn diff_trees_with_status(
    repository: &Path,
    before: &str,
    after: &str,
) -> Result<Vec<(FileChange, char)>> {
    let output = run_git(
        repository,
        None,
        &[
            "diff",
            "--raw",
            "--numstat",
            "-z",
            "--no-renames",
            before,
            after,
        ],
    )
    .await?;
    let text = String::from_utf8_lossy(&output);
    let mut letters: Vec<(&str, char)> = Vec::new();
    let mut changes = Vec::new();
    // Every raw record (":modes hashes letter", then the path) comes before the numstat ones.
    let mut records = text.split('\0').filter(|record| !record.is_empty());
    while let Some(record) = records.next() {
        if record.starts_with(':') {
            let letter = record
                .rsplit(' ')
                .next()
                .and_then(|status| status.chars().next());
            let (Some(letter), Some(path)) = (letter, records.next()) else {
                anyhow::bail!("unexpected raw record {record:?}");
            };
            letters.push((path, letter));
        } else {
            changes.push(numstat_change(record)?);
        }
    }
    let letters: collections::HashMap<&str, char> = letters.into_iter().collect();
    Ok(changes
        .into_iter()
        .map(|change| {
            let letter = letters.get(change.path.as_str()).copied().unwrap_or('M');
            (change, letter)
        })
        .collect())
}

/// Those of `commits` that no other of them descends from.
pub(crate) async fn latest_of(repository: &Path, commits: &[String]) -> Result<Vec<String>> {
    let mut arguments = vec!["merge-base", "--independent"];
    arguments.extend(commits.iter().map(String::as_str));
    let output = run_git(repository, None, &arguments).await?;
    Ok(String::from_utf8_lossy(&output)
        .lines()
        .map(str::to_string)
        .collect())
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

/// Whether the agent said it edited a file, judged from its own tool calls in the turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FileAttribution {
    /// The agent used its edit or write tool on this file.
    Agent,
    /// The agent applied a patch without saying which files, so it may be the author.
    PatchUnknown,
    /// The agent ran shell commands, which can change files, or the user did.
    ShellOrUser,
    /// The agent neither edited this file nor ran commands: most likely the user.
    NotAgent,
}

/// The file edits an agent declared during a turn: what its edit, write and patch tools named.
#[derive(Default, Debug)]
pub(crate) struct DeclaredEdits {
    files: std::collections::HashSet<String>,
    unknown_patch: bool,
    ran_commands: bool,
}

impl DeclaredEdits {
    /// Paths may be absolute or relative to the worktree; both are matched against worktree-relative
    /// changed paths. Works the same for every agent: the harness turns Claude, Codex and OpenCode
    /// tool calls into the same `ToolCall`.
    pub(crate) fn from_calls<'a>(
        calls: impl IntoIterator<Item = &'a agent_harness::ToolCall>,
        worktree: &Path,
    ) -> Self {
        use agent_harness::ToolCall;
        let mut declared = Self::default();
        let relative = |path: &str| {
            Path::new(path)
                .strip_prefix(worktree)
                .unwrap_or(Path::new(path))
                .to_string_lossy()
                .trim_start_matches("./")
                .replace('\\', "/")
        };
        for call in calls {
            match call {
                ToolCall::WriteFile { path, .. } | ToolCall::EditFile { path, .. } => {
                    declared.files.insert(relative(path));
                }
                ToolCall::ApplyPatch { path: Some(path) } => {
                    declared.files.insert(relative(path));
                }
                ToolCall::ApplyPatch { path: None } => declared.unknown_patch = true,
                ToolCall::Exec { .. } => declared.ran_commands = true,
                _ => {}
            }
        }
        declared
    }

    pub(crate) fn attribute(&self, path: &str) -> FileAttribution {
        if self.files.contains(path) {
            FileAttribution::Agent
        } else if self.unknown_patch {
            FileAttribution::PatchUnknown
        } else if self.ran_commands {
            FileAttribution::ShellOrUser
        } else {
            FileAttribution::NotAgent
        }
    }
}

/// Puts the worktree's files back to how they were at `target_commit`, a snapshot of this chat.
///
/// What is there now is saved first as a snapshot commit on the chat's ref, so nothing is lost:
/// the returned commit is the way back (`rewind` to it). Only files git tracks in either state are
/// touched; ignored files (build output) stay. The user's own index and branch are not moved.
pub(crate) async fn rewind(
    worktree: &Path,
    session_id: &str,
    target_commit: &str,
) -> Result<String> {
    let reference = history_ref(session_id);
    run_git(
        worktree,
        None,
        &["merge-base", "--is-ancestor", target_commit, &reference],
    )
    .await
    .context("that point is not part of this chat's history")?;

    let before_rewind = snapshot_commit(
        worktree,
        session_id,
        None,
        &format!("Crab: state before rewinding chat {session_id} to {target_commit}"),
    )
    .await?;

    // Files that exist now but not at the target are removed; everything else is rewritten from
    // the target. Both lists come from the snapshot, so ignored files are never involved.
    let added = run_git(
        worktree,
        None,
        &[
            "diff",
            "--name-only",
            "-z",
            "--diff-filter=A",
            "--no-renames",
            target_commit,
            &before_rewind,
        ],
    )
    .await?;
    let index_directory = tempfile::tempdir().context("creating a temporary index directory")?;
    let index_file = index_directory.path().join("index");
    run_git(worktree, Some(&index_file), &["read-tree", target_commit]).await?;
    run_git(
        worktree,
        Some(&index_file),
        &["checkout-index", "--all", "--force"],
    )
    .await?;
    for path in String::from_utf8_lossy(&added)
        .split('\0')
        .filter(|path| !path.is_empty())
    {
        let file = worktree.join(path);
        match std::fs::remove_file(&file) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("removing {}", file.display()));
            }
        }
    }
    Ok(before_rewind)
}

/// Everything the agent changed between two points of a chat: one or more consecutive turns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TurnChanges {
    pub base_commit: String,
    pub commit: String,
    pub files: Vec<FileChange>,
}

/// Merges the turns that started in `[from, until)` into one set of changes. A message sent while
/// the agent is working starts no turn of its own, so one chat message can span several records.
pub(crate) fn changes_started_between(
    turns: &[TurnRecord],
    from: i64,
    until: Option<i64>,
) -> Option<TurnChanges> {
    let selected: Vec<&TurnRecord> = turns
        .iter()
        .filter(|turn| turn.started_at >= from && until.is_none_or(|until| turn.started_at < until))
        .collect();
    let (first, last) = (selected.first()?, selected.last()?);
    let mut files: Vec<FileChange> = Vec::new();
    for change in selected.iter().flat_map(|turn| &turn.files) {
        match files.iter_mut().find(|file| file.path == change.path) {
            Some(file) => {
                file.added = file
                    .added
                    .zip(change.added)
                    .map(|(left, right)| left + right);
                file.removed = file
                    .removed
                    .zip(change.removed)
                    .map(|(left, right)| left + right);
            }
            None => files.push(change.clone()),
        }
    }
    Some(TurnChanges {
        base_commit: first.base_commit.clone(),
        commit: last.commit.clone(),
        files,
    })
}

/// The file's text before and after a range of turns, for showing a diff. Binary files have none.
pub(crate) async fn file_before_after(
    worktree: &Path,
    base_commit: &str,
    commit: &str,
    path: &str,
) -> Result<(Option<String>, String)> {
    async fn show(worktree: &Path, commit: &str, path: &str) -> Result<Option<String>> {
        let object = format!("{commit}:{path}");
        match run_git(worktree, None, &["show", &object]).await {
            Ok(bytes) => {
                ensure!(!bytes.contains(&0), "{path} is a binary file");
                Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
            }
            // A file the turn created has no earlier version, and a deleted one has no later one.
            Err(_) if !tree_has(worktree, commit, path).await => Ok(None),
            Err(error) => Err(error),
        }
    }
    async fn tree_has(worktree: &Path, commit: &str, path: &str) -> bool {
        run_git(
            worktree,
            None,
            &["cat-file", "-e", &format!("{commit}:{path}")],
        )
        .await
        .is_ok()
    }
    let before = show(worktree, base_commit, path).await?;
    let after = show(worktree, commit, path).await?.unwrap_or_default();
    Ok((before, after))
}

/// Who last changed a line, as far as the chat's history can tell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LineOrigin {
    /// Written during the turn that started at this time.
    Turn { started_at: i64 },
    /// Changed after the previous turn ended and before the turn that started at this time began:
    /// not by the agent in a recorded turn, so most likely by the user.
    BetweenTurns { before_turn_started_at: i64 },
    /// Changed since the last recorded turn and not yet part of any snapshot.
    SinceLastTurn,
    /// Already in the worktree when the chat began.
    BeforeChat,
}

/// Makes a commit after `parent` that only takes `path` as the worktree has it now. Blaming it
/// stands for `git blame --contents <path> <parent>`, which git before 2.41 (such as the one that
/// comes with macOS) refuses. No ref points to the commit, so git cleans it up in time.
async fn commit_file_as_it_is(worktree: &Path, parent: &str, path: &str) -> Result<String> {
    let index_directory = tempfile::tempdir().context("creating a temporary index directory")?;
    let index_file = index_directory.path().join("index");
    let index = Some(index_file.as_path());
    run_git(worktree, index, &["read-tree", parent]).await?;
    run_git(worktree, index, &["add", "--force", "--", path]).await?;
    let tree = run_git(worktree, index, &["write-tree"]).await?;
    let tree = String::from_utf8_lossy(&tree).trim().to_string();
    let commit = run_git(
        worktree,
        None,
        &["commit-tree", &tree, "-p", parent, "-m", "Current file"],
    )
    .await?;
    Ok(String::from_utf8_lossy(&commit).trim().to_string())
}

/// Finds which turn wrote `line` (1-based) of `path`, by blaming the worktree file against the
/// chat's chain of snapshot commits. Lines edited after the last snapshot show as `SinceLastTurn`.
pub(crate) async fn line_origin(
    worktree: &Path,
    session_id: &str,
    turns: &[TurnRecord],
    path: &str,
    line: u32,
) -> Result<LineOrigin> {
    ensure!(line >= 1, "lines are numbered from 1");
    let range = format!("{line},{line}");
    let current = commit_file_as_it_is(worktree, &history_ref(session_id), path).await?;
    let output = run_git(
        worktree,
        None,
        &["blame", "--porcelain", "-L", &range, &current, "--", path],
    )
    .await?;
    let text = String::from_utf8_lossy(&output);
    let sha = text
        .split_whitespace()
        .next()
        .context("git blame printed nothing")?;
    if sha == current {
        return Ok(LineOrigin::SinceLastTurn);
    }
    for turn in turns {
        if turn.commit == sha {
            return Ok(LineOrigin::Turn {
                started_at: turn.started_at,
            });
        }
        if turn.base_commit == sha {
            return Ok(LineOrigin::BetweenTurns {
                before_turn_started_at: turn.started_at,
            });
        }
    }
    Ok(LineOrigin::BeforeChat)
}

/// Turns that changed `path` (relative to the worktree), oldest first: the data behind
/// "which conversation turn wrote this file".
#[cfg(test)]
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

#[cfg(test)]
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum EditOrigin {
    Disk,
    Human,
}

/// A buffer reports edits applied from a changed file on disk as `User` edits, so the origin
/// is taken from what follows the edit: a `Reloaded` before the next edit means it came from disk.
#[cfg(test)]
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
pub(crate) mod tests {
    use super::*;
    use fs::FakeFs;
    use gpui::TestAppContext;
    use project::Project;
    use serde_json::json;
    use settings::SettingsStore;
    use std::{cell::RefCell, process::Output, rc::Rc};
    use util::path;

    /// Runs the real git in `directory` and gives back how it ended.
    pub(crate) fn git_output(directory: &Path, arguments: &[&str]) -> Output {
        futures::executor::block_on(
            new_command("git")
                .args(["-c", "user.name=test", "-c", "user.email=t@example.com"])
                .args(arguments)
                .current_dir(directory)
                .output(),
        )
        .expect("git runs")
    }

    /// Runs the real git in `directory`, which must succeed, and gives back what it printed.
    pub(crate) fn git(directory: &Path, arguments: &[&str]) -> String {
        let output = git_output(directory, arguments);
        assert!(output.status.success(), "git {arguments:?}: {output:?}");
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn git_repository() -> tempfile::TempDir {
        let directory = tempfile::tempdir().expect("temporary directory");
        git(directory.path(), &["init", "-b", "main"]);
        git(
            directory.path(),
            &["commit", "--allow-empty", "-m", "initial"],
        );
        directory
    }

    #[test]
    fn a_conflicting_merge_is_kept_with_its_markers_for_an_agent_to_resolve() {
        let repository = git_repository();
        let root = repository.path();
        let git = |arguments: &[&str]| git(root, arguments);
        let commit_on = |branch: &str, app: Option<&str>| {
            git(&["checkout", "--quiet", "-B", branch, "main"]);
            if let Some(app) = app {
                std::fs::write(root.join("app.txt"), app).expect("write");
            }
            std::fs::write(root.join(format!("{branch}.txt")), branch).expect("write");
            git(&["add", "--all"]);
            git(&["commit", "--quiet", "-m", branch]);
            git(&["rev-parse", "HEAD"])
        };
        let ours = commit_on("ours", Some("fn run() { ours() }\n"));
        let theirs = commit_on("theirs", Some("fn run() { theirs() }\n"));
        let clean = commit_on("clean", None);
        git(&["checkout", "--quiet", "-B", "task", &ours]);

        let conflicted =
            futures::executor::block_on(merge_keeping_conflicts(root, [theirs, clean]))
                .expect("a conflict is not an error");
        assert_eq!(conflicted, ["app.txt"]);
        let text = std::fs::read_to_string(root.join("app.txt")).unwrap();
        assert!(text.contains("<<<<<<< ") && text.contains(">>>>>>> "), "{text}");
        assert!(root.join("theirs.txt").exists() && root.join("clean.txt").exists());
        assert_eq!(git(&["status", "--porcelain"]), "", "every merge is committed");
        let merge = git(&["log", "--merges", "--format=%P", "-1", "HEAD~1"]);
        assert_eq!(merge.split(' ').count(), 2, "the conflicted merge has both parents");

        assert_eq!(still_conflicted(root, &conflicted), ["app.txt"]);
        std::fs::write(root.join("app.txt"), "fn run() { ours(); theirs() }\n").unwrap();
        assert!(still_conflicted(root, &conflicted).is_empty());

        // What the task leaves, counted from the merge, holds both sides: merging `theirs`
        // into it later has nothing to do.
        let base = futures::executor::block_on(merged_head(root)).unwrap();
        let result = futures::executor::block_on(snapshot_commit(
            root,
            "merge-test",
            Some(&base),
            "result",
        ))
        .unwrap();
        let theirs = git(&["rev-parse", "theirs"]);
        git(&["merge-base", "--is-ancestor", &theirs, &result]);
    }

    /// A repository on `task` holding `a.txt`, with a commit on another branch that sets `b.txt`
    /// and, when given, `a.txt`. Returns the repository, a git runner and that commit.
    fn task_with_result_commit(
        result_a: Option<&str>,
    ) -> (tempfile::TempDir, impl Fn(&[&str]) -> String, String) {
        let repository = git_repository();
        let root = repository.path().to_path_buf();
        let git = move |arguments: &[&str]| git(&root, arguments);
        std::fs::write(repository.path().join("a.txt"), "one\n").unwrap();
        git(&["add", "--all"]);
        git(&["commit", "--quiet", "-m", "a"]);
        git(&["checkout", "--quiet", "-B", "result", "main"]);
        if let Some(result_a) = result_a {
            std::fs::write(repository.path().join("a.txt"), result_a).unwrap();
        }
        std::fs::write(repository.path().join("b.txt"), "result\n").unwrap();
        git(&["add", "--all"]);
        git(&["commit", "--quiet", "-m", "result"]);
        let result = git(&["rev-parse", "HEAD"]);
        git(&["checkout", "--quiet", "-B", "task", "main"]);
        (repository, git, result)
    }

    #[test]
    fn merging_into_a_worktree_with_unsaved_edits_keeps_them() {
        let (repository, git, result) = task_with_result_commit(None);
        let root = repository.path();
        std::fs::write(root.join("a.txt"), "one\ntwo\n").unwrap();
        std::fs::write(root.join("new.txt"), "untracked\n").unwrap();

        let conflicted =
            futures::executor::block_on(merge_into_working(root, vec![result.clone()]))
                .expect("merges");
        assert!(conflicted.is_empty());
        assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "one\ntwo\n");
        assert_eq!(std::fs::read_to_string(root.join("new.txt")).unwrap(), "untracked\n");
        assert!(root.join("b.txt").exists());
        assert_eq!(git(&["status", "--porcelain"]), "");
        git(&["merge-base", "--is-ancestor", &result, "HEAD"]);
    }

    #[test]
    fn a_snapshot_from_head_keeps_the_chats_turns_and_the_merged_results() {
        let (repository, git, result) = task_with_result_commit(None);
        let root = repository.path();
        let base = futures::executor::block_on(merged_head(root)).unwrap();
        std::fs::write(root.join("a.txt"), "one\nturn\n").unwrap();
        let turn =
            futures::executor::block_on(snapshot_commit(root, "lead", Some(&base), "a turn"))
                .unwrap();
        futures::executor::block_on(merge_into_working(root, vec![result.clone()])).unwrap();
        std::fs::write(root.join("c.txt"), "after the merge\n").unwrap();

        let snapshot =
            futures::executor::block_on(snapshot_from_head(root, "lead", "result")).unwrap();
        assert_eq!(git(&["rev-parse", &history_ref("lead")]), snapshot);
        let head = git(&["rev-parse", "HEAD"]);
        for ancestor in [&turn, &head, &result] {
            git(&["merge-base", "--is-ancestor", ancestor, &snapshot]);
        }
        assert_eq!(git(&["show", &format!("{snapshot}:c.txt")]), "after the merge");

        // A chat with no snapshot yet: HEAD is the only parent.
        let first = futures::executor::block_on(snapshot_from_head(root, "fresh", "result")).unwrap();
        assert_eq!(git(&["rev-parse", &format!("{first}^@")]), head);
    }

    #[test]
    fn merging_a_conflicting_result_into_unsaved_edits_leaves_markers() {
        let (repository, _git, result) = task_with_result_commit(Some("result\n"));
        let root = repository.path();
        std::fs::write(root.join("a.txt"), "mine\n").unwrap();

        let conflicted = futures::executor::block_on(merge_into_working(root, vec![result]))
            .expect("a conflict is not an error");
        assert_eq!(conflicted, ["a.txt"]);
        let text = std::fs::read_to_string(root.join("a.txt")).unwrap();
        assert!(text.contains("<<<<<<< ") && text.contains(">>>>>>> "), "{text}");
    }

    #[gpui::test]
    async fn a_diff_with_status_tells_added_modified_and_deleted_files_apart(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let repository = git_repository();
        let root = repository.path();
        std::fs::write(root.join("kept.txt"), "one\n").expect("write");
        std::fs::write(root.join("gone.txt"), "bye\n").expect("write");
        let before = snapshot_tree(root).await.expect("snapshot before");
        std::fs::write(root.join("kept.txt"), "one\ntwo\n").expect("write");
        std::fs::write(root.join("with a space.txt"), "new\n").expect("write");
        std::fs::write(root.join("blob.bin"), [0u8, 159, 146]).expect("write");
        std::fs::remove_file(root.join("gone.txt")).expect("remove");
        let after = snapshot_tree(root).await.expect("snapshot after");

        let mut files: Vec<(String, Option<u32>, char)> =
            diff_trees_with_status(root, &before, &after)
                .await
                .expect("diff")
                .into_iter()
                .map(|(change, letter)| (change.path, change.added, letter))
                .collect();
        files.sort();
        assert_eq!(
            files,
            [
                ("blob.bin".to_string(), None, 'A'),
                ("gone.txt".to_string(), Some(0), 'D'),
                ("kept.txt".to_string(), Some(1), 'M'),
                ("with a space.txt".to_string(), Some(1), 'A'),
            ]
        );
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
    async fn blame_traces_each_line_to_its_turn_the_user_or_the_past(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let repository = git_repository();
        let root = repository.path();
        let git = |arguments: &[&str]| git(root, arguments);
        std::fs::write(root.join("f.txt"), "a\nb\nc\nz\n").expect("write");
        git(&["add", "f.txt"]);
        git(&["commit", "-m", "add f"]);
        let head = git(&["rev-parse", "HEAD"]);
        let history = tempfile::tempdir().expect("temporary directory");

        let first_base = begin_turn(root, "chat", Some(&head), 100)
            .await
            .expect("begin");
        std::fs::write(root.join("f.txt"), "a\nB\nc\nz\n").expect("agent edits line 2");
        record_turn(history.path(), "chat", root, 100, first_base)
            .await
            .expect("record");
        std::fs::write(root.join("f.txt"), "a\nB\nC\nz\n").expect("user edits line 3");
        let second_base = begin_turn(root, "chat", Some(&head), 200)
            .await
            .expect("begin");
        std::fs::write(root.join("f.txt"), "a\nB\nC\nz\nd\n").expect("agent appends line 5");
        record_turn(history.path(), "chat", root, 200, second_base)
            .await
            .expect("record");
        std::fs::write(root.join("f.txt"), "A\nB\nC\nz\nd\n").expect("user edits line 1 after");
        let turns = load_turns(history.path(), "chat").expect("load");

        let mut origins = Vec::new();
        for line in 1..=5 {
            origins.push(
                line_origin(root, "chat", &turns, "f.txt", line)
                    .await
                    .expect("blame"),
            );
        }

        assert_eq!(
            origins,
            [
                LineOrigin::SinceLastTurn,
                LineOrigin::Turn { started_at: 100 },
                LineOrigin::BetweenTurns {
                    before_turn_started_at: 200
                },
                LineOrigin::BeforeChat,
                LineOrigin::Turn { started_at: 200 },
            ]
        );
    }

    #[gpui::test]
    async fn rewinding_restores_the_turn_start_and_can_be_undone(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        // A scratch repository: rewinding overwrites files, so it never runs on a real checkout.
        let repository = git_repository();
        let root = repository.path();
        let history = tempfile::tempdir().expect("temporary directory");
        std::fs::write(root.join(".gitignore"), "build/\n").expect("write");
        std::fs::write(root.join("a.txt"), "original\n").expect("write");
        std::fs::write(root.join("keep.txt"), "untouched\n").expect("write");
        std::fs::create_dir(root.join("build")).expect("mkdir");
        std::fs::write(root.join("build/out.o"), "artifact").expect("write");
        let base = begin_turn(root, "chat", None, 100).await.expect("begin");
        std::fs::write(root.join("a.txt"), "agent version\n").expect("agent edits");
        std::fs::write(root.join("b.txt"), "agent added\n").expect("agent adds");
        std::fs::remove_file(root.join("keep.txt")).expect("agent deletes");
        record_turn(history.path(), "chat", root, 100, base.clone())
            .await
            .expect("record");
        std::fs::write(root.join("a.txt"), "agent version\nuser line\n").expect("user edit");

        let undo = rewind(root, "chat", &base).await.expect("rewind");

        let read = |name: &str| std::fs::read_to_string(root.join(name)).ok();
        assert_eq!(read("a.txt").as_deref(), Some("original\n"));
        assert_eq!(read("keep.txt").as_deref(), Some("untouched\n"));
        assert_eq!(read("b.txt"), None, "files the agent added are removed");
        assert_eq!(
            read("build/out.o").as_deref(),
            Some("artifact"),
            "ignored files stay"
        );

        // The state before the rewind, including the user's own line, was saved and comes back.
        rewind(root, "chat", &undo).await.expect("undo");
        assert_eq!(read("a.txt").as_deref(), Some("agent version\nuser line\n"));
        assert_eq!(read("b.txt").as_deref(), Some("agent added\n"));
        assert_eq!(read("keep.txt"), None);

        let unknown = rewind(root, "chat", "0000000000000000000000000000000000000001").await;
        assert!(
            unknown.is_err(),
            "commits outside the chat's history are refused"
        );
        assert_eq!(read("a.txt").as_deref(), Some("agent version\nuser line\n"));
    }

    #[test]
    fn declared_edits_tell_agent_files_from_the_users_for_every_agent() {
        use agent_harness::ToolCall;
        let worktree = Path::new("/work/tree");
        let calls = [
            ToolCall::EditFile {
                path: "/work/tree/src/a.rs".into(),
                old_string: None,
                new_string: None,
            },
            ToolCall::WriteFile {
                path: "./b.txt".into(),
                content: None,
            },
            ToolCall::ApplyPatch {
                path: Some("c.txt".into()),
            },
        ];

        let only_edits = DeclaredEdits::from_calls(&calls, worktree);
        assert_eq!(only_edits.attribute("src/a.rs"), FileAttribution::Agent);
        assert_eq!(only_edits.attribute("b.txt"), FileAttribution::Agent);
        assert_eq!(only_edits.attribute("c.txt"), FileAttribution::Agent);
        assert_eq!(only_edits.attribute("d.txt"), FileAttribution::NotAgent);

        let with_shell = DeclaredEdits::from_calls(
            calls.iter().chain([&ToolCall::Exec {
                command: "sed -i s/a/b/ d.txt".into(),
            }]),
            worktree,
        );
        assert_eq!(with_shell.attribute("d.txt"), FileAttribution::ShellOrUser);
        assert_eq!(with_shell.attribute("src/a.rs"), FileAttribution::Agent);

        let with_unknown_patch = DeclaredEdits::from_calls(
            [&ToolCall::ApplyPatch { path: None }],
            worktree,
        );
        assert_eq!(with_unknown_patch.attribute("any.txt"), FileAttribution::PatchUnknown);
    }

    #[test]
    fn changes_merge_the_turns_of_one_message_and_exclude_the_next() {
        let change = |path: &str, added| FileChange {
            path: path.into(),
            added: Some(added),
            removed: Some(0),
        };
        let turn = |started_at, base: &str, commit: &str, files| TurnRecord {
            started_at,
            base_commit: base.into(),
            commit: commit.into(),
            files,
        };
        let turns = [
            turn(10, "a", "b", vec![change("x", 1)]),
            turn(12, "b", "c", vec![change("x", 2), change("y", 5)]),
            turn(20, "c", "d", vec![change("z", 1)]),
        ];

        let merged = changes_started_between(&turns, 10, Some(20)).expect("two turns match");

        assert_eq!(merged.base_commit, "a");
        assert_eq!(merged.commit, "c");
        assert_eq!(merged.files, [change("x", 3), change("y", 5)]);
        assert!(changes_started_between(&turns, 21, None).is_none());
        assert_eq!(
            changes_started_between(&turns, 20, None)
                .expect("last")
                .files,
            [change("z", 1)]
        );
    }

    #[gpui::test]
    async fn a_task_s_changes_can_be_read_from_the_git_directory_once_its_worktree_is_gone(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let repository = git_repository();
        let root = repository.path();
        std::fs::write(root.join("a.txt"), "one\n").expect("write");
        let before = snapshot_commit(root, "chat", None, "before")
            .await
            .expect("before");
        std::fs::write(root.join("a.txt"), "one\ntwo\n").expect("write");
        let after = snapshot_commit(root, "chat", None, "after")
            .await
            .expect("after");

        let directory = git_common_directory(root).await.expect("git directory");
        assert!(directory.is_absolute(), "{directory:?}");
        assert_eq!(
            directory.canonicalize().unwrap(),
            root.join(".git").canonicalize().unwrap()
        );
        let changes = diff_trees(&directory, &before, &after).await.expect("diff");
        assert_eq!(
            changes,
            vec![FileChange {
                path: "a.txt".into(),
                added: Some(1),
                removed: Some(0),
            }]
        );
        let (old, new) = file_before_after(&directory, &before, &after, "a.txt")
            .await
            .expect("both sides");
        assert_eq!((old.as_deref(), new.as_str()), (Some("one\n"), "one\ntwo\n"));
    }

    #[gpui::test]
    async fn file_before_after_reads_both_versions_and_handles_new_and_deleted_files(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let repository = git_repository();
        let root = repository.path();
        std::fs::write(root.join("old.txt"), "one\n").expect("write");
        std::fs::write(root.join("gone.txt"), "bye\n").expect("write");
        let before = snapshot_commit(root, "chat", None, "before")
            .await
            .expect("before");
        std::fs::write(root.join("old.txt"), "one\ntwo\n").expect("write");
        std::fs::write(root.join("new.txt"), "fresh\n").expect("write");
        std::fs::write(root.join("blob.bin"), [0u8, 1, 2]).expect("write");
        std::fs::remove_file(root.join("gone.txt")).expect("remove");
        let after = snapshot_commit(root, "chat", None, "after")
            .await
            .expect("after");

        let edited = file_before_after(root, &before, &after, "old.txt").await;
        let created = file_before_after(root, &before, &after, "new.txt").await;
        let deleted = file_before_after(root, &before, &after, "gone.txt").await;
        let binary = file_before_after(root, &before, &after, "blob.bin").await;

        assert_eq!(
            edited.expect("edited"),
            (Some("one\n".to_string()), "one\ntwo\n".to_string())
        );
        assert_eq!(created.expect("created"), (None, "fresh\n".to_string()));
        assert_eq!(
            deleted.expect("deleted"),
            (Some("bye\n".to_string()), String::new())
        );
        assert!(binary.is_err());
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
