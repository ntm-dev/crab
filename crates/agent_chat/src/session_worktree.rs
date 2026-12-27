use anyhow::{Context as _, Result};
use fs::{Fs, RemoveOptions};
use git::repository::{CreateWorktreeTarget, RepoPath};
use git_ui_core::{created_worktrees, worktree_names::generate_worktree_name};
use gpui::{AsyncApp, Entity};
use i18n::t;
use project::{git_store::Repository, project_settings::ProjectSettings};
use rand::Rng;
use settings::Settings as _;
use std::path::{Path, PathBuf};
use util::{ResultExt as _, command::new_command, paths::PathStyle, rel_path::RelPath};

pub(crate) struct SessionWorktree {
    pub path: PathBuf,
    pub branch: String,
    /// HEAD of the repository when the worktree was created; `None` for a repository without commits.
    pub base_commit: Option<String>,
}

pub(crate) async fn create_session_worktree(
    repository: Entity<Repository>,
    cx: &mut AsyncApp,
) -> Result<SessionWorktree> {
    create_with_rng(repository, None, &mut rand::rng(), cx).await
}

/// Creates the worktree checked out at `base_sha` instead of the repository's HEAD.
pub(crate) async fn create_session_worktree_at(
    repository: Entity<Repository>,
    base_sha: String,
    cx: &mut AsyncApp,
) -> Result<SessionWorktree> {
    create_with_rng(repository, Some(base_sha), &mut rand::rng(), cx).await
}

async fn create_with_rng(
    repository: Entity<Repository>,
    base_sha: Option<String>,
    rng: &mut impl Rng,
    cx: &mut AsyncApp,
) -> Result<SessionWorktree> {
    let worktrees = repository
        .update(cx, |repository, _| repository.worktrees())
        .await
        .context("listing worktrees was canceled")??;
    let branches = repository
        .update(cx, |repository, _| repository.branches())
        .await
        .context("listing branches was canceled")??;
    // `git worktree remove` keeps the branch, so removed worktrees still reserve their name.
    let existing_names: Vec<String> = worktrees
        .iter()
        .filter_map(|worktree| worktree.ref_name.as_ref())
        .chain(branches.branches.iter().map(|branch| &branch.ref_name))
        .map(|reference| {
            reference
                .strip_prefix("refs/heads/")
                .unwrap_or(reference)
                .to_string()
        })
        .chain(cx.update(|cx| crate::session::AgentStore::branches_of_chats(cx)))
        .collect();
    let existing_refs: Vec<&str> = existing_names.iter().map(String::as_str).collect();
    let branch = generate_worktree_name(&existing_refs, rng)
        .context("could not find an unused worktree name")?;

    let base_commit = match &base_sha {
        Some(sha) => Some(sha.clone()),
        None => repository
            .update(cx, |repository, _| repository.head_sha())
            .await
            .context("reading HEAD was canceled")??,
    };

    let directory_setting = cx.update(|cx| {
        ProjectSettings::get_global(cx)
            .git
            .worktree_directory
            .clone()
    });
    let (path, receiver) = repository.update(cx, |repository, _| {
        let path = repository.path_for_new_linked_worktree(&branch, &directory_setting)?;
        let receiver = repository.create_worktree(
            CreateWorktreeTarget::NewBranch {
                branch_name: branch.clone(),
                base_sha: base_sha.clone(),
            },
            path.clone(),
        );
        anyhow::Ok((path, receiver))
    })?;
    let created = receiver
        .await
        .context("creating the worktree was canceled")?;
    if let Err(error) = created {
        // `git worktree add` creates the parent directory first and leaves it behind on failure.
        if let Some(parent) = path.parent() {
            let fs = cx.update(|cx| <dyn Fs>::global(cx));
            remove_empty_directory(fs.as_ref(), parent).await;
        }
        return Err(error);
    }

    created_worktrees::record_created_worktree_for_repo(&repository, &path, None, cx).await;

    Ok(SessionWorktree {
        path,
        branch,
        base_commit,
    })
}

/// Removes `path` only when it is an empty directory.
async fn remove_empty_directory(fs: &dyn Fs, path: &Path) {
    fs.remove_dir(
        path,
        RemoveOptions {
            recursive: false,
            ignore_if_not_exists: true,
        },
    )
    .await
    .log_err();
}

/// Lists files and directories git ignores in the worktree (build output, local `.env`).
/// `git worktree remove` deletes them without asking.
async fn ignored_entries(fs: &dyn Fs, worktree_path: &Path) -> Result<Vec<String>> {
    if fs.is_fake() {
        return Ok(Vec::new());
    }
    let system_git = which::which("git").context("git was not found on PATH")?;
    let output = new_command(&system_git)
        .args([
            "ls-files",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
        ])
        .current_dir(worktree_path)
        .output()
        .await?;
    anyhow::ensure!(
        output.status.success(),
        "git ls-files failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::to_string)
        .collect())
}

/// Opens the worktree's repository with the system git: unlike the repositories the
/// project opens, `Fs::open_repo` has no bundled git outside a macOS release build.
async fn has_uncommitted_changes(fs: &dyn Fs, worktree_path: &Path) -> Result<bool> {
    Ok(changed_file_count(fs, worktree_path).await? > 0)
}

/// Number of files with uncommitted changes (including untracked) in the worktree.
pub(crate) async fn changed_file_count(fs: &dyn Fs, worktree_path: &Path) -> Result<usize> {
    let system_git = which::which("git").context("git was not found on PATH")?;
    // An empty prefix list matches nothing; "." selects the whole worktree.
    let whole_worktree = RepoPath::from_rel_path(&RelPath::new(".".as_ref(), PathStyle::local())?);
    let status = fs
        .open_repo(&worktree_path.join(".git"), Some(&system_git))?
        .status(&[whole_worktree])
        .await?;
    Ok(status.entries.len())
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RemovalOutcome {
    Removed,
    KeptUncommittedChanges,
    KeptIgnoredFiles,
    KeptInUse,
    KeptNotCreatedByCrab,
}

impl RemovalOutcome {
    /// Why the worktree stays; `None` when it does not.
    pub(crate) fn reason(&self) -> Option<String> {
        match self {
            RemovalOutcome::Removed => None,
            RemovalOutcome::KeptUncommittedChanges => {
                Some(t!("has uncommitted changes").to_string())
            }
            RemovalOutcome::KeptIgnoredFiles => Some(t!("holds files git ignores").to_string()),
            RemovalOutcome::KeptInUse => Some(t!("in use").to_string()),
            RemovalOutcome::KeptNotCreatedByCrab => Some(t!("not created by Crab").to_string()),
        }
    }
}

/// Whether what the worktree holds lets it go: [`RemovalOutcome::Removed`] when it does.
async fn check_session_worktree(
    repository: &Entity<Repository>,
    worktree_path: &Path,
    cx: &mut AsyncApp,
) -> Result<RemovalOutcome> {
    let Some(recorded_at) =
        cx.update(|cx| created_worktrees::recorded_created_at(worktree_path, None, cx))
    else {
        return Ok(RemovalOutcome::KeptNotCreatedByCrab);
    };
    let fs = cx.update(|cx| <dyn Fs>::global(cx));
    // The directory is already gone: nothing can be lost, only git's record of it and ours remain.
    if !fs.is_dir(worktree_path).await {
        return Ok(RemovalOutcome::Removed);
    }
    let current_created_at = repository
        .update(cx, |repository, _| {
            repository.worktree_created_at(worktree_path.to_path_buf())
        })
        .await
        .context("reading the worktree creation time was canceled")??;
    if current_created_at != Some(recorded_at) {
        return Ok(RemovalOutcome::KeptNotCreatedByCrab);
    }

    if has_uncommitted_changes(fs.as_ref(), worktree_path).await? {
        return Ok(RemovalOutcome::KeptUncommittedChanges);
    }
    if !ignored_entries(fs.as_ref(), worktree_path)
        .await?
        .is_empty()
    {
        return Ok(RemovalOutcome::KeptIgnoredFiles);
    }
    Ok(RemovalOutcome::Removed)
}

/// Every check that cannot be completed keeps the worktree: deleting someone's
/// uncommitted work is worse than leaving a stale directory behind.
pub(crate) async fn remove_session_worktree(
    repository: Entity<Repository>,
    worktree_path: PathBuf,
    is_in_use: impl Fn(&mut AsyncApp) -> bool,
    cx: &mut AsyncApp,
) -> Result<RemovalOutcome> {
    let checked = check_session_worktree(&repository, &worktree_path, cx).await?;
    if checked != RemovalOutcome::Removed {
        return Ok(checked);
    }
    // The checks above are asynchronous: a chat may have started in this worktree meanwhile.
    if is_in_use(cx) {
        return Ok(RemovalOutcome::KeptInUse);
    }

    forget_worktree(repository, worktree_path, cx).await
}

/// Never forces: `git worktree remove` without `--force` refuses a worktree with changes.
async fn forget_worktree(
    repository: Entity<Repository>,
    worktree_path: PathBuf,
    cx: &mut AsyncApp,
) -> Result<RemovalOutcome> {
    repository
        .update(cx, |repository, _| {
            repository.remove_worktree(worktree_path.clone(), false)
        })
        .await
        .context("removing the worktree was canceled")??;
    cx.update(|cx| created_worktrees::forget_created_worktree(&worktree_path, None, cx))
        .await?;
    Ok(RemovalOutcome::Removed)
}

/// An orphan is a worktree Crab created (registry record) that no chat uses any more, for example
/// after a crash between deleting a chat and removing its worktree. Each comes with what
/// [`remove_session_worktree`] would do with it now.
pub(crate) async fn orphaned_session_worktrees(
    repository: Entity<Repository>,
    is_in_use: impl Fn(&mut AsyncApp, &Path) -> bool,
    cx: &mut AsyncApp,
) -> Result<Vec<(PathBuf, RemovalOutcome)>> {
    let worktrees = repository
        .update(cx, |repository, _| repository.worktrees())
        .await
        .context("listing worktrees was canceled")??;
    let mut results = Vec::new();
    for worktree in worktrees {
        let path = worktree.path;
        let created_by_crab =
            cx.update(|cx| created_worktrees::recorded_created_at(&path, None, cx).is_some());
        if !created_by_crab || is_in_use(cx, &path) {
            continue;
        }
        let outcome = check_session_worktree(&repository, &path, cx).await?;
        results.push((path, outcome));
    }
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;
    use fs::FakeFs;
    use gpui::TestAppContext;
    use project::Project;
    use rand::{SeedableRng as _, rngs::StdRng};
    use serde_json::json;
    use settings::SettingsStore;
    use std::{path::Path, sync::Arc};
    use util::path;

    /// Removes the orphans the way the command to clean up does once the user agreed.
    async fn remove_orphaned_session_worktrees(
        repository: Entity<Repository>,
        is_in_use: impl Fn(&mut AsyncApp, &Path) -> bool,
        cx: &mut AsyncApp,
    ) -> Result<Vec<(PathBuf, RemovalOutcome)>> {
        let mut results = Vec::new();
        for (path, checked) in
            orphaned_session_worktrees(repository.clone(), &is_in_use, cx).await?
        {
            let outcome = remove_session_worktree(
                repository.clone(),
                path.clone(),
                |cx| is_in_use(cx, &path),
                cx,
            )
            .await?;
            assert_eq!(checked, outcome, "the check says what the removal does");
            results.push((path, outcome));
        }
        Ok(results)
    }

    fn init_test(cx: &mut TestAppContext) {
        zlog::init_test();
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
            // Tests share one database otherwise, and their worktrees can have the same path.
            cx.set_global(db::AppDatabase::test_new());
            ProjectSettings::register(cx);
        });
    }

    async fn repository_in_fake_project(
        cx: &mut TestAppContext,
    ) -> (Arc<FakeFs>, Entity<Project>, Entity<Repository>) {
        let fs = FakeFs::new(cx.background_executor.clone());
        cx.update(|cx| <dyn Fs>::set_global(fs.clone(), cx));
        fs.insert_tree(
            path!("/root"),
            json!({ "project": { ".git": {}, "src": { "main.rs": "fn main() {}" } } }),
        )
        .await;
        let project = Project::test(fs.clone(), [path!("/root/project").as_ref()], cx).await;
        cx.run_until_parked();
        let repository = project
            .read_with(cx, |project, cx| project.active_repository(cx))
            .expect("project has an active repository");
        (fs, project, repository)
    }

    async fn worktree_paths(
        repository: &Entity<Repository>,
        cx: &mut TestAppContext,
    ) -> Vec<PathBuf> {
        repository
            .update(cx, |repository, _| repository.worktrees())
            .await
            .expect("listing is not canceled")
            .expect("listing succeeds")
            .into_iter()
            .map(|worktree| worktree.path)
            .collect()
    }

    #[gpui::test]
    async fn removes_clean_worktree_created_by_crab(cx: &mut TestAppContext) {
        init_test(cx);
        let (_fs, _project, repository) = repository_in_fake_project(cx).await;
        let worktree = create_session_worktree(repository.clone(), &mut cx.to_async())
            .await
            .expect("worktree is created");

        let outcome = remove_session_worktree(
            repository.clone(),
            worktree.path.clone(),
            |_| false,
            &mut cx.to_async(),
        )
        .await
        .expect("removal does not error");

        assert_eq!(outcome, RemovalOutcome::Removed);
        assert!(
            !worktree_paths(&repository, cx)
                .await
                .contains(&worktree.path)
        );
        let recorded =
            cx.update(|cx| created_worktrees::recorded_created_at(&worktree.path, None, cx));
        assert!(recorded.is_none());
    }

    #[gpui::test]
    async fn keeps_worktree_with_uncommitted_changes(cx: &mut TestAppContext) {
        init_test(cx);
        let (fs, _project, repository) = repository_in_fake_project(cx).await;
        let worktree = create_session_worktree(repository.clone(), &mut cx.to_async())
            .await
            .expect("worktree is created");
        fs.insert_file(worktree.path.join("notes.txt"), b"agent work".to_vec())
            .await;

        let outcome = remove_session_worktree(
            repository.clone(),
            worktree.path.clone(),
            |_| false,
            &mut cx.to_async(),
        )
        .await
        .expect("removal does not error");

        assert_eq!(outcome, RemovalOutcome::KeptUncommittedChanges);
        assert!(
            worktree_paths(&repository, cx)
                .await
                .contains(&worktree.path)
        );
        assert!(fs.is_file(&worktree.path.join("notes.txt")).await);
    }

    #[gpui::test]
    async fn keeps_worktree_that_another_chat_started_using(cx: &mut TestAppContext) {
        init_test(cx);
        let (_fs, _project, repository) = repository_in_fake_project(cx).await;
        let worktree = create_session_worktree(repository.clone(), &mut cx.to_async())
            .await
            .expect("worktree is created");

        let outcome = remove_session_worktree(
            repository.clone(),
            worktree.path.clone(),
            |_| true,
            &mut cx.to_async(),
        )
        .await
        .expect("removal does not error");

        assert_eq!(outcome, RemovalOutcome::KeptInUse);
        assert!(
            worktree_paths(&repository, cx)
                .await
                .contains(&worktree.path)
        );
    }

    #[gpui::test]
    async fn sweep_removes_only_unused_worktrees_created_by_crab(cx: &mut TestAppContext) {
        init_test(cx);
        let (fs, _project, repository) = repository_in_fake_project(cx).await;
        let orphan = create_session_worktree(repository.clone(), &mut cx.to_async())
            .await
            .expect("orphan is created");
        let used = create_session_worktree(repository.clone(), &mut cx.to_async())
            .await
            .expect("used is created");
        let dirty = create_session_worktree(repository.clone(), &mut cx.to_async())
            .await
            .expect("dirty is created");
        fs.insert_file(dirty.path.join("notes.txt"), b"agent work".to_vec())
            .await;
        let used_path = used.path.clone();

        let results = remove_orphaned_session_worktrees(
            repository.clone(),
            move |_, path| path == used_path,
            &mut cx.to_async(),
        )
        .await
        .expect("sweep does not error");

        assert_eq!(results.len(), 2, "{results:?}");
        assert!(results.contains(&(orphan.path.clone(), RemovalOutcome::Removed)));
        assert!(results.contains(&(dirty.path.clone(), RemovalOutcome::KeptUncommittedChanges)));
        let remaining = worktree_paths(&repository, cx).await;
        assert!(!remaining.contains(&orphan.path));
        assert!(remaining.contains(&used.path));
        assert!(remaining.contains(&dirty.path));
    }

    #[gpui::test]
    async fn sweep_forgets_a_worktree_whose_directory_is_gone(cx: &mut TestAppContext) {
        init_test(cx);
        let (fs, _project, repository) = repository_in_fake_project(cx).await;
        let worktree = create_session_worktree(repository.clone(), &mut cx.to_async())
            .await
            .expect("worktree is created");
        fs.remove_dir(
            &worktree.path,
            RemoveOptions {
                recursive: true,
                ignore_if_not_exists: false,
            },
        )
        .await
        .expect("directory is removed");

        let results =
            remove_orphaned_session_worktrees(repository.clone(), |_, _| false, &mut cx.to_async())
                .await
                .expect("sweep does not error");

        assert_eq!(results, [(worktree.path.clone(), RemovalOutcome::Removed)]);
        assert!(
            !worktree_paths(&repository, cx)
                .await
                .contains(&worktree.path)
        );
        let recorded =
            cx.update(|cx| created_worktrees::recorded_created_at(&worktree.path, None, cx));
        assert!(recorded.is_none());
    }

    #[gpui::test]
    async fn removes_only_empty_directories(cx: &mut TestAppContext) {
        let fs = FakeFs::new(cx.background_executor.clone());
        fs.insert_tree(
            path!("/root"),
            json!({ "empty": {}, "filled": { "a.txt": "kept" } }),
        )
        .await;

        remove_empty_directory(fs.as_ref(), Path::new(path!("/root/empty"))).await;
        remove_empty_directory(fs.as_ref(), Path::new(path!("/root/filled"))).await;

        assert!(!fs.is_dir(Path::new(path!("/root/empty"))).await);
        assert!(fs.is_file(Path::new(path!("/root/filled/a.txt"))).await);
    }

    #[gpui::test]
    async fn real_git_reports_ignored_files(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let directory = tempfile::tempdir().expect("temporary directory");
        let root = directory.path().canonicalize().expect("canonical path");
        let git = |arguments: &[&str]| crate::turn_history::tests::git(&root, arguments);
        git(&["init", "-b", "main"]);
        std::fs::write(root.join(".gitignore"), "target/\n").expect("gitignore is written");
        git(&["add", ".gitignore"]);
        git(&["commit", "-m", "initial"]);
        let fs = fs::RealFs::new(None, cx.background_executor.clone());

        let before = ignored_entries(&fs, &root).await.expect("listing succeeds");
        std::fs::create_dir(root.join("target")).expect("directory is created");
        std::fs::write(root.join("target/output"), "build").expect("file is written");
        let after = ignored_entries(&fs, &root).await.expect("listing succeeds");

        assert!(before.is_empty());
        assert_eq!(after, ["target/"]);
    }

    #[gpui::test]
    async fn keeps_worktree_without_registry_record(cx: &mut TestAppContext) {
        init_test(cx);
        let (_fs, _project, repository) = repository_in_fake_project(cx).await;
        let path = PathBuf::from(path!("/root/manual-worktree"));
        repository
            .update(cx, |repository, _| {
                repository.create_worktree(
                    CreateWorktreeTarget::NewBranch {
                        branch_name: "manual".to_string(),
                        base_sha: None,
                    },
                    path.clone(),
                )
            })
            .await
            .expect("creation is not canceled")
            .expect("creation succeeds");

        let outcome = remove_session_worktree(
            repository.clone(),
            path.clone(),
            |_| false,
            &mut cx.to_async(),
        )
        .await
        .expect("removal does not error");

        assert_eq!(outcome, RemovalOutcome::KeptNotCreatedByCrab);
        assert!(worktree_paths(&repository, cx).await.contains(&path));
    }

    #[gpui::test]
    async fn creates_worktree_on_new_branch_and_records_it(cx: &mut TestAppContext) {
        init_test(cx);
        let (_fs, _project, repository) = repository_in_fake_project(cx).await;

        let worktree = create_session_worktree(repository.clone(), &mut cx.to_async())
            .await
            .expect("worktree is created");

        assert!(!worktree.branch.is_empty());
        let listed = repository
            .update(cx, |repository, _| repository.worktrees())
            .await
            .expect("listing is not canceled")
            .expect("listing succeeds");
        assert!(listed.iter().any(|listed| listed.path == worktree.path));
        let recorded =
            cx.update(|cx| created_worktrees::recorded_created_at(&worktree.path, None, cx));
        assert!(recorded.is_some());
    }

    #[gpui::test]
    async fn skips_names_of_existing_branches(cx: &mut TestAppContext) {
        init_test(cx);
        let (fs, _project, repository) = repository_in_fake_project(cx).await;
        let taken = generate_worktree_name(&[], &mut StdRng::seed_from_u64(7))
            .expect("a name is generated");
        fs.with_git_state(Path::new(path!("/root/project/.git")), false, |state| {
            state.branches.insert(taken.clone());
        })
        .expect("git state is reachable");

        let worktree = create_with_rng(
            repository,
            None,
            &mut StdRng::seed_from_u64(7),
            &mut cx.to_async(),
        )
        .await
        .expect("worktree is created");

        assert_ne!(worktree.branch, taken);
    }

    #[gpui::test]
    async fn real_git_sees_untracked_file_in_linked_worktree(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let directory = tempfile::tempdir().expect("temporary directory");
        let root = directory.path().canonicalize().expect("canonical path");
        let git = |arguments: &[&str], working_directory: &Path| {
            crate::turn_history::tests::git(working_directory, arguments)
        };
        git(&["init", "-b", "main"], &root);
        git(&["commit", "--allow-empty", "-m", "initial"], &root);
        let worktree_path = root.join("linked");
        git(
            &[
                "worktree",
                "add",
                "-b",
                "linked",
                worktree_path.to_str().expect("utf8 path"),
            ],
            &root,
        );
        let fs = fs::RealFs::new(None, cx.background_executor.clone());

        let clean = has_uncommitted_changes(&fs, &worktree_path)
            .await
            .expect("status succeeds");
        std::fs::write(worktree_path.join("notes.txt"), "agent work").expect("file is written");
        let dirty = has_uncommitted_changes(&fs, &worktree_path)
            .await
            .expect("status succeeds");

        assert!(!clean);
        assert!(dirty);

        std::fs::write(worktree_path.join("more.txt"), "more").expect("file is written");
        assert_eq!(
            changed_file_count(&fs, &worktree_path)
                .await
                .expect("status succeeds"),
            2
        );
    }

    #[gpui::test]
    async fn three_threads_writing_the_same_file_do_not_overwrite_each_other(
        cx: &mut TestAppContext,
    ) {
        init_test(cx);
        let (fs, _project, repository) = repository_in_fake_project(cx).await;
        let mut worktrees = Vec::new();
        for _ in 0..3 {
            worktrees.push(
                create_session_worktree(repository.clone(), &mut cx.to_async())
                    .await
                    .expect("worktree is created"),
            );
        }

        for (index, worktree) in worktrees.iter().enumerate() {
            fs.insert_file(
                worktree.path.join("shared.rs"),
                format!("thread {index}").into_bytes(),
            )
            .await;
        }

        for (index, worktree) in worktrees.iter().enumerate() {
            let contents = fs
                .load(&worktree.path.join("shared.rs"))
                .await
                .expect("file is readable");
            assert_eq!(contents, format!("thread {index}"));
        }
        let original = fs
            .load(Path::new(path!("/root/project/src/main.rs")))
            .await
            .expect("original file is readable");
        assert_eq!(original, "fn main() {}");
        let branches: std::collections::HashSet<_> =
            worktrees.iter().map(|worktree| &worktree.branch).collect();
        assert_eq!(branches.len(), 3);
    }

    #[gpui::test]
    async fn names_do_not_collide_with_existing_worktrees(cx: &mut TestAppContext) {
        init_test(cx);
        let (_fs, _project, repository) = repository_in_fake_project(cx).await;

        let first = create_session_worktree(repository.clone(), &mut cx.to_async())
            .await
            .expect("first worktree is created");
        let second = create_session_worktree(repository, &mut cx.to_async())
            .await
            .expect("second worktree is created");

        assert_ne!(first.branch, second.branch);
        assert_ne!(first.path, second.path);
    }
}
