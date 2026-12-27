//! A scratchpad for workflow runs in a project that has no git history (no repository, or one
//! with no commit yet), or with no folder open. Each task of a run works in a git worktree of its
//! own, so the run keeps a repository of its own in the app's data folder, never in the project:
//! it snapshots the project's files into it once per run, and the tasks' worktrees start from
//! that snapshot. The project is left untouched, so what the agents change stays in the
//! scratchpad. The scratchpad goes when its diagram is deleted (see
//! [`orchestrator::DiagramStore::delete`]).

use anyhow::{Context as _, Result, bail, ensure};
use std::path::{Path, PathBuf};
use util::command::new_command;

/// The most files a snapshot takes. A bigger folder is most likely not a project (a home folder,
/// a disk) and copying it would take long and use a lot of space.
pub(crate) const MAX_SNAPSHOT_FILES: usize = 20_000;

/// Folders that are rebuilt rather than written, left out of a snapshot even without a
/// `.gitignore` saying so.
const EXCLUDED: &str = "node_modules/\ntarget/\n.venv/\n__pycache__/\n";

/// The branch of the scratchpad repository that holds the snapshots, one after the other.
const SNAPSHOTS: &str = "refs/heads/snapshots";

/// How many worktrees the scratchpad `directory` holds, which are in a folder for each run.
pub(crate) fn worktrees_in(directory: &Path) -> Result<usize> {
    let runs = directory.join("worktrees");
    if !runs.try_exists()? {
        return Ok(0);
    }
    let mut count = 0;
    for run in std::fs::read_dir(&runs)? {
        let run = run?;
        if run.file_type()?.is_dir() {
            for worktree in std::fs::read_dir(run.path())? {
                count += usize::from(worktree?.file_type()?.is_dir());
            }
        }
    }
    Ok(count)
}

pub(crate) struct ScratchRepo {
    directory: PathBuf,
}

impl ScratchRepo {
    pub(crate) fn new(directory: PathBuf) -> Self {
        Self { directory }
    }

    fn repository(&self) -> PathBuf {
        self.directory.join("repo.git")
    }

    /// Runs git on the scratchpad repository. `work_tree` makes `add` and `ls-files` look at a
    /// folder, through an index of the scratchpad's own: the folder gets no `.git`.
    async fn git(&self, work_tree: Option<&Path>, arguments: &[&str]) -> Result<String> {
        let system_git = which::which("git").context("git was not found on PATH")?;
        let mut command = new_command(&system_git);
        command
            .args(arguments)
            .current_dir(&self.directory)
            .env("GIT_DIR", self.repository())
            .env("GIT_INDEX_FILE", self.directory.join("index"))
            .env("GIT_AUTHOR_NAME", "Crab")
            .env("GIT_AUTHOR_EMAIL", "crab@localhost")
            .env("GIT_COMMITTER_NAME", "Crab")
            .env("GIT_COMMITTER_EMAIL", "crab@localhost");
        match work_tree {
            Some(work_tree) => command.env("GIT_WORK_TREE", work_tree),
            None => command.env_remove("GIT_WORK_TREE"),
        };
        let output = command.output().await?;
        ensure!(
            output.status.success(),
            "git {arguments:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    async fn ensure_repository(&self) -> Result<()> {
        if self.repository().join("HEAD").exists() {
            return Ok(());
        }
        std::fs::create_dir_all(&self.directory)
            .with_context(|| format!("creating {}", self.directory.display()))?;
        let system_git = which::which("git").context("git was not found on PATH")?;
        let output = new_command(&system_git)
            .args(["init", "--bare", "--quiet"])
            .arg(self.repository())
            .current_dir(&self.directory)
            .output()
            .await?;
        ensure!(
            output.status.success(),
            "git init failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let info = self.repository().join("info");
        std::fs::create_dir_all(&info)?;
        std::fs::write(info.join("exclude"), EXCLUDED)?;
        Ok(())
    }

    /// Commits the files of `project` (or nothing, with no folder open) to the scratchpad and
    /// returns the commit. Refused for the home folder, the root of the disk, and a folder with
    /// more than [`MAX_SNAPSHOT_FILES`] files.
    pub(crate) async fn snapshot(&self, project: Option<&Path>) -> Result<String> {
        if let Some(project) = project
            && (project.parent().is_none() || project == paths::home_dir().as_path())
        {
            bail!(
                "{} is not a project folder: open the project's own folder to run a workflow",
                project.display()
            );
        }
        self.ensure_repository().await?;
        let tree = match project {
            None => {
                self.git(None, &["read-tree", "--empty"]).await?;
                self.git(None, &["write-tree"]).await?
            }
            Some(project) => {
                let listed = self
                    .git(
                        Some(project),
                        &["ls-files", "-z", "--cached", "--others", "--exclude-standard"],
                    )
                    .await?;
                let count = listed.split('\0').filter(|path| !path.is_empty()).count();
                ensure!(
                    count <= MAX_SNAPSHOT_FILES,
                    "{} has {count} files, more than the {MAX_SNAPSHOT_FILES} a workflow copies; \
                     make it a git repository or open a smaller folder",
                    project.display()
                );
                self.git(Some(project), &["add", "--all"]).await?;
                self.git(Some(project), &["write-tree"]).await?
            }
        };
        let tree = tree.trim().to_string();
        let previous = self
            .git(None, &["rev-parse", "--verify", "--quiet", SNAPSHOTS])
            .await
            .ok()
            .map(|sha| sha.trim().to_string())
            .filter(|sha| !sha.is_empty());
        let mut arguments = vec![
            "commit-tree",
            tree.as_str(),
            "-m",
            "Snapshot of the project for a workflow run",
        ];
        if let Some(previous) = previous.as_deref() {
            arguments.extend(["-p", previous]);
        }
        let commit = self.git(None, &arguments).await?.trim().to_string();
        self.git(None, &["update-ref", SNAPSHOTS, &commit]).await?;
        Ok(commit)
    }

    /// A new worktree for task `task` of run `run`, on a branch of its own, checked out at
    /// `base`. A task tried again gets a new one. Returns its folder and branch.
    pub(crate) async fn add_worktree(
        &self,
        run: &str,
        task: &str,
        base: &str,
    ) -> Result<(PathBuf, String)> {
        let parent = self.directory.join("worktrees").join(run);
        std::fs::create_dir_all(&parent)?;
        let mut name = task.to_string();
        let mut attempt = 1;
        // A worktree that was removed leaves its branch, and may be made again in its folder.
        while parent.join(&name).exists()
            || self
                .git(
                    None,
                    &[
                        "rev-parse",
                        "--verify",
                        "--quiet",
                        &format!("refs/heads/{run}/{name}"),
                    ],
                )
                .await
                .is_ok()
        {
            attempt += 1;
            name = format!("{task}-{attempt}");
        }
        let path = parent.join(&name);
        let branch = format!("{run}/{name}");
        let system_git = which::which("git").context("git was not found on PATH")?;
        let output = new_command(&system_git)
            .args(["worktree", "add", "--quiet", "-b", &branch])
            .arg(&path)
            .arg(base)
            .current_dir(&self.directory)
            .env("GIT_DIR", self.repository())
            .env_remove("GIT_INDEX_FILE")
            .env_remove("GIT_WORK_TREE")
            .output()
            .await?;
        ensure!(
            output.status.success(),
            "git worktree add failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok((path, branch))
    }
}

/// Whether `path` is inside the scratchpads of workflow runs.
pub(crate) fn is_scratch_path(path: &Path) -> bool {
    path.starts_with(orchestrator::scratch_root(paths::data_dir()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block_on<T>(future: impl std::future::Future<Output = T>) -> T {
        futures::executor::block_on(future)
    }

    #[test]
    fn a_folder_without_git_is_copied_into_the_scratchpad_and_left_as_it_was() {
        let project = tempfile::tempdir().unwrap();
        std::fs::write(project.path().join("notes.txt"), "hello").unwrap();
        std::fs::create_dir(project.path().join("node_modules")).unwrap();
        std::fs::write(project.path().join("node_modules/big.js"), "x").unwrap();
        let data = tempfile::tempdir().unwrap();
        let scratch = ScratchRepo::new(data.path().join("diagram-abc"));

        let base = block_on(scratch.snapshot(Some(project.path()))).unwrap();
        let (worktree, branch) = block_on(scratch.add_worktree("run1", "plan", &base)).unwrap();
        assert_eq!(
            std::fs::read_to_string(worktree.join("notes.txt")).unwrap(),
            "hello"
        );
        assert!(!worktree.join("node_modules").exists(), "rebuilt folders stay out");
        assert_eq!(branch, "run1/plan");
        assert!(!project.path().join(".git").exists(), "the project gets no repository");

        // A retry gets a worktree of its own; a second snapshot builds on the first.
        let (again, _) = block_on(scratch.add_worktree("run1", "plan", &base)).unwrap();
        assert_eq!(again.file_name().unwrap(), "plan-2");
        std::fs::write(project.path().join("notes.txt"), "changed").unwrap();
        let next = block_on(scratch.snapshot(Some(project.path()))).unwrap();
        assert_ne!(next, base);
    }

    #[test]
    fn with_no_folder_open_the_tasks_start_from_an_empty_worktree() {
        let data = tempfile::tempdir().unwrap();
        let scratch = ScratchRepo::new(data.path().join("run-1"));
        let base = block_on(scratch.snapshot(None)).unwrap();
        let (worktree, _) = block_on(scratch.add_worktree("1", "write", &base)).unwrap();
        let entries: Vec<_> = std::fs::read_dir(&worktree)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name())
            .filter(|name| name != ".git")
            .collect();
        assert!(entries.is_empty(), "{entries:?}");
    }

    #[test]
    fn the_home_folder_and_the_root_are_not_snapshotted() {
        let data = tempfile::tempdir().unwrap();
        let scratch = ScratchRepo::new(data.path().join("x"));
        assert!(block_on(scratch.snapshot(Some(paths::home_dir().as_path()))).is_err());
        assert!(block_on(scratch.snapshot(Some(Path::new("/")))).is_err());
    }
}
