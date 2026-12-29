//! Removes the worktrees workflow tasks worked in once they are not needed any more, and brings
//! one back when its task is opened again. What a worktree holds is on the chat's hidden ref (see
//! [`crate::turn_history`]) before it goes, the commits made in it included, so its branch can go
//! with it. Whatever cannot be checked keeps the worktree.

use crate::{
    agent_panel::chat_view_for,
    scratch_repo::is_scratch_path,
    session::{AgentStore, SessionMetadata},
    turn_history::{self, WorktreeState, run_git},
};
use anyhow::{Context as _, Result, ensure};
use collections::HashSet;
use futures::{FutureExt as _, channel::oneshot};
use git_ui_core::created_worktrees;
use gpui::{App, AppContext as _, AsyncApp, Entity, Task};
use i18n::t;
use orchestrator::{Run, Status};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    time::SystemTime,
};
use util::ResultExt as _;

/// Ignored folders that tools make again, so losing them with a worktree loses nothing.
const REBUILT: &[&str] = &[
    ".cache",
    ".codegraph",
    ".gradle",
    ".mypy_cache",
    ".next",
    ".nuxt",
    ".parcel-cache",
    ".pytest_cache",
    ".ruff_cache",
    ".svelte-kit",
    ".turbo",
    ".venv",
    "DerivedData",
    "__pycache__",
    "build",
    "coverage",
    "dist",
    "node_modules",
    "out",
    "target",
    "venv",
];

/// Whether an ignored file is made again by tools, wherever it is.
fn is_rebuilt_file(worktree: &Path, entry: &str) -> bool {
    let name = entry.rsplit('/').next().unwrap_or(entry);
    name == ".DS_Store"
        || name.ends_with(".pyc")
        // What Claude Code was allowed to do in this folder; it means nothing without the folder.
        || entry.ends_with(".claude/settings.local.json")
        // Such as a `node_modules` that is a link to the project's own.
        || (REBUILT.contains(&name) && worktree.join(entry).is_symlink())
}

/// The folders `entry` is in, or is, that have the name of one tools make: the outermost first.
fn rebuilt_folders(entry: &str) -> impl Iterator<Item = &str> {
    entry
        .match_indices('/')
        .filter_map(|(end, _)| entry.get(..end))
        .filter(|folder| REBUILT.contains(&folder.rsplit('/').next().unwrap_or(folder)))
}

/// Leaves out of `entries`, ignored paths as git lists them, what tools make again. A folder such
/// as `build` only counts when git ignores the folder itself: one that is part of the project may
/// hold an ignored file that nothing makes again.
async fn without_rebuilt(worktree: &Path, entries: Vec<String>) -> Vec<String> {
    let mut left: Vec<String> = entries
        .into_iter()
        .filter(|entry| !is_rebuilt_file(worktree, entry))
        .collect();
    let mut depth = 0;
    loop {
        let folders: BTreeSet<&str> = left
            .iter()
            .filter_map(|entry| rebuilt_folders(entry).nth(depth))
            .collect();
        if folders.is_empty() {
            return left;
        }
        let ignored = ignored_folders(worktree, folders.into_iter().collect()).await;
        left.retain(|entry| {
            rebuilt_folders(entry)
                .nth(depth)
                .is_none_or(|folder| !ignored.contains(folder))
        });
        depth += 1;
    }
}

/// Those of `folders` in which git ignores whatever there is. Asking about a file nobody has also
/// finds a folder that is ignored from the inside, as Python's tools make them, and not one that
/// only happens to hold ignored files.
async fn ignored_folders(worktree: &Path, folders: Vec<&str>) -> HashSet<String> {
    // Some projects ignore every file without an extension, wherever it is.
    let probes_in = |folder: &str| ["crab-probe", "crab-probe.txt"].map(|name| format!("{folder}/{name}"));
    let probes: Vec<String> = folders.iter().flat_map(|folder| probes_in(folder)).collect();
    let probes: Vec<&str> = probes.iter().map(String::as_str).collect();
    let mut ignored: HashSet<String> = HashSet::default();
    for probes in probes.chunks(200) {
        let mut arguments = vec![
            "-c",
            "core.quotePath=false",
            "check-ignore",
            "--no-index",
            "--",
        ];
        arguments.extend(probes);
        // Git fails when it ignores none of them. Any other failure counts as that too, which
        // keeps the worktree.
        if let Ok(output) = run_git(worktree, None, &arguments).await {
            ignored.extend(
                String::from_utf8_lossy(&output)
                    .lines()
                    .map(str::to_string),
            );
        }
    }
    folders
        .into_iter()
        .filter(|folder| probes_in(folder).iter().all(|probe| ignored.contains(probe)))
        .map(str::to_string)
        .collect()
}

/// The first of `entries`, ignored paths as git lists them, that would be lost with the worktree.
async fn irreplaceable(worktree: &Path, entries: Vec<String>) -> Result<Option<String>> {
    let left = without_rebuilt(worktree, entries).await;
    let (folders, files): (Vec<_>, Vec<_>) =
        left.into_iter().partition(|entry| entry.ends_with('/'));
    if let Some(file) = files.into_iter().next() {
        return Ok(Some(file));
    }
    // Git names a folder with nothing but ignored files in it instead of the files.
    for folder in folders {
        let inside = run_git(
            worktree,
            None,
            &[
                "--literal-pathspecs",
                "ls-files",
                "-z",
                "--others",
                "--ignored",
                "--exclude-standard",
                "--",
                &folder,
            ],
        )
        .await?;
        let inside: Vec<String> = String::from_utf8_lossy(&inside)
            .split('\0')
            .filter(|entry| !entry.is_empty())
            .map(str::to_string)
            .collect();
        if inside.is_empty() {
            return Ok(Some(folder));
        }
        if let Some(entry) = without_rebuilt(worktree, inside).await.into_iter().next() {
            return Ok(Some(entry));
        }
    }
    Ok(None)
}

/// What to do with files that changed since the chat's last snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unsaved {
    /// Someone worked on after the task ended: the worktree stays.
    Keep,
    /// The task failed or was superseded: they are saved to the chat's hidden ref first.
    Save,
    /// The chat goes too, and its hidden ref with it: the worktree stays when it holds anything
    /// the task did not leave there, even if it is only committed or staged.
    Refuse,
}

/// A chat that carried out a task of a run, whose worktree may go.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TaskChat {
    pub chat: String,
    /// The task's result, which must stay reachable.
    pub result: Option<String>,
    /// The commit the worktree was at when the task was done, if that is known.
    pub head: Option<String>,
    pub unsaved: Unsaved,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Scope {
    /// The run just ended: what is worth looking at stays, which is each task that failed and
    /// each result nothing else took in.
    Ended,
    /// A newer run took its place, or its diagram is deleted.
    Superseded,
}

/// The chats of `run` whose worktrees may go. Each retry and each round of a loop had a chat, and
/// a worktree, of its own.
pub(crate) fn chats_to_clean(run: &Run, scope: Scope) -> Vec<TaskChat> {
    let mut chats: Vec<TaskChat> = Vec::new();
    for (id, state) in &run.states {
        let done = state.status == Status::Done;
        let latest = state.chat.as_deref();
        for chat in state.tries.iter().filter_map(|attempt| attempt.chat.as_deref()) {
            if Some(chat) != latest && !chats.iter().any(|known| known.chat == chat) {
                chats.push(TaskChat {
                    chat: chat.to_string(),
                    result: None,
                    head: None,
                    unsaved: Unsaved::Save,
                });
            }
        }
        let Some(latest) = latest else {
            continue;
        };
        if scope == Scope::Ended && (!done || !was_taken_in(run, id)) {
            continue;
        }
        let result = state.result.as_ref().filter(|_| done);
        chats.push(TaskChat {
            chat: latest.to_string(),
            result: result.map(|result| result.commit.clone()),
            head: result.and_then(|result| result.head.clone()),
            unsaved: if done { Unsaved::Keep } else { Unsaved::Save },
        });
    }
    chats
}

/// Whether another task started from what task `id` left, or its coordinator was given it.
fn was_taken_in(run: &Run, id: &str) -> bool {
    run.reported.contains(id)
        || run.workflow.tasks.iter().any(|task| {
            task.waits_for().any(|earlier| earlier == id)
                && run
                    .states
                    .get(&task.id)
                    .is_some_and(|state| state.attempts > 0)
        })
}

/// Why a worktree stays.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Kept {
    InUse,
    NotCreatedByCrab,
    OtherBranch,
    ChangedSince,
    /// A merge, a rebase or the like is going on in it.
    Unfinished,
    IgnoredFile(String),
    NestedRepository(String),
    /// Looking at it failed; the log says why.
    Unchecked,
}

impl Kept {
    pub(crate) fn reason(&self) -> String {
        match self {
            Kept::InUse => t!("in use").to_string(),
            Kept::NotCreatedByCrab => t!("not created by Crab").to_string(),
            Kept::OtherBranch => t!("on another branch").to_string(),
            Kept::ChangedSince => t!("changed after the task was done").to_string(),
            Kept::Unfinished => t!("in the middle of a merge or rebase").to_string(),
            Kept::Unchecked => t!("couldn't be checked").to_string(),
            Kept::IgnoredFile(file) => {
                t!("holds {file}, which git ignores", file = file).to_string()
            }
            Kept::NestedRepository(folder) => {
                t!("holds another repository in {folder}", folder = folder).to_string()
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Removed,
    /// There was no folder.
    Gone,
    Kept(Kept),
}

/// The worktree of a chat, as its metadata says.
#[derive(Clone, Debug)]
pub(crate) struct TaskWorktree {
    pub task: TaskChat,
    pub path: PathBuf,
    pub branch: Option<String>,
    /// The commit the task started from.
    pub base: Option<String>,
    /// The project the workflow ran in.
    pub project: PathBuf,
}

impl TaskWorktree {
    /// `None` for a chat that is not a workflow's, or that works in the project's own folder.
    fn new(task: TaskChat, metadata: &SessionMetadata) -> Option<Self> {
        (metadata.workflow && metadata.cwd != metadata.project_root()).then(|| Self {
            task,
            path: metadata.cwd.clone(),
            branch: metadata.branch.clone(),
            base: metadata.base_commit.clone(),
            project: metadata.project_root().to_path_buf(),
        })
    }

    /// What to call it in a list.
    pub(crate) fn name(&self) -> String {
        self.branch
            .clone()
            .unwrap_or_else(|| self.path.display().to_string())
    }
}

/// How it is known that Crab made a worktree.
#[derive(Clone, Copy, Debug)]
enum Origin {
    /// It is in a scratchpad, which only Crab writes to.
    Scratch,
    /// When its git directory was made, as noted when Crab made it.
    Recorded(Option<SystemTime>),
}

impl Origin {
    fn of(path: &Path, cx: &App) -> Self {
        if is_scratch_path(path) {
            Origin::Scratch
        } else {
            Origin::Recorded(created_worktrees::recorded_created_at(path, None, cx))
        }
    }
}

enum Check {
    Gone,
    Kept(Kept),
    Removable(Removable),
}

struct Removable {
    state: WorktreeState,
    head: String,
    /// The git directory of its repository.
    repository: PathBuf,
    /// It holds more than the task left there.
    holds_later_work: bool,
}

/// Decides whether the worktree may go. Changes nothing but adding objects to the repository.
async fn check(worktree: &TaskWorktree, origin: Origin) -> Result<Check> {
    let path = &worktree.path;
    if !path.is_dir() {
        return Ok(Check::Gone);
    }
    let directories = run_git(
        path,
        None,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-dir",
            "--git-common-dir",
            "--show-toplevel",
        ],
    )
    .await?;
    let directories = String::from_utf8_lossy(&directories).into_owned();
    let mut directories = directories.lines().map(PathBuf::from);
    let (Some(git_directory), Some(repository), Some(top)) =
        (directories.next(), directories.next(), directories.next())
    else {
        anyhow::bail!("git gave no directories for {}", path.display());
    };
    // A folder inside another checkout, or a main checkout, is not a worktree made for a task.
    if git_directory == repository || top.canonicalize()? != path.canonicalize()? {
        return Ok(Check::Kept(Kept::NotCreatedByCrab));
    }
    if let Origin::Recorded(recorded) = origin
        && (recorded.is_none() || recorded != Some(created_at(&git_directory)?))
    {
        return Ok(Check::Kept(Kept::NotCreatedByCrab));
    }
    let branch = run_git(path, None, &["symbolic-ref", "--quiet", "--short", "HEAD"])
        .await
        .ok()
        .map(|branch| String::from_utf8_lossy(&branch).trim().to_string());
    if branch.is_none() || branch != worktree.branch {
        return Ok(Check::Kept(Kept::OtherBranch));
    }
    if turn_history::is_unfinished(path, &git_directory).await? {
        return Ok(Check::Kept(Kept::Unfinished));
    }
    let state = turn_history::worktree_state(path).await?;
    if let Some(file) = irreplaceable(path, state.left_out.clone()).await? {
        return Ok(Check::Kept(Kept::IgnoredFile(file)));
    }
    if let Some(folder) = state.nested_repositories.first() {
        return Ok(Check::Kept(Kept::NestedRepository(folder.clone())));
    }
    let head = turn_history::merged_head(path).await?;
    let left = what_is_left(worktree, &state, &head).await?;
    let is_refused = match worktree.task.unsaved {
        Unsaved::Save => false,
        Unsaved::Keep => left == Left::OtherFiles,
        Unsaved::Refuse => left != Left::AsTheTaskLeftIt,
    };
    if is_refused {
        return Ok(Check::Kept(Kept::ChangedSince));
    }
    Ok(Check::Removable(Removable {
        state,
        head,
        repository,
        holds_later_work: left != Left::AsTheTaskLeftIt,
    }))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Left {
    AsTheTaskLeftIt,
    /// The files are as they were last saved, but someone went on after the task: in its chat,
    /// each turn of which is saved, or by committing or staging something.
    SavedSince,
    OtherFiles,
}

/// Compares the worktree with what was last saved of it, or when nothing was, such as for an agent
/// that never started, with what the task started from; and that with what the task left.
async fn what_is_left(worktree: &TaskWorktree, state: &WorktreeState, head: &str) -> Result<Left> {
    let path = &worktree.path;
    let task = &worktree.task;
    let saved = turn_history::saved_commit(path, &task.chat).await;
    let Some(left) = saved.as_ref().or(worktree.base.as_ref()) else {
        return Ok(Left::OtherFiles);
    };
    if turn_history::tree_of(path, left).await? != state.tree {
        return Ok(Left::OtherFiles);
    }
    if state.staged.is_some() {
        return Ok(Left::SavedSince);
    }
    if let Some(result) = &task.result
        && turn_history::tree_of(path, result).await? != state.tree
    {
        return Ok(Left::SavedSince);
    }
    // A worktree that was made again is at the snapshot itself.
    let is_known = saved.as_deref() == Some(head)
        || match task.head.as_ref().or(worktree.base.as_ref()) {
            Some(known) => turn_history::is_ancestor(path, head, known).await,
            None => false,
        };
    Ok(if is_known {
        Left::AsTheTaskLeftIt
    } else {
        Left::SavedSince
    })
}

fn created_at(git_directory: &Path) -> Result<SystemTime> {
    std::fs::metadata(git_directory)
        .and_then(|metadata| metadata.created())
        .with_context(|| format!("reading when {} was made", git_directory.display()))
}

/// Removes the folder of a checked worktree, whose content is saved, and its branch. Puts it back
/// and returns `false` when it changed since it was checked.
async fn remove_checked(
    worktree: &TaskWorktree,
    removable: &Removable,
    origin: Origin,
) -> Result<bool> {
    let repository = &removable.repository;
    // Deleting takes a while and cannot be undone halfway. Out of the way first, nothing finds the
    // folder to write to any more, and what was written until then shows.
    let aside = free_name_beside(&worktree.path)?;
    std::fs::rename(&worktree.path, &aside)
        .with_context(|| format!("moving {} out of the way", worktree.path.display()))?;
    let forgotten = async {
        if turn_history::worktree_state(&aside).await? != removable.state {
            return Ok(false);
        }
        // Git takes a folder that is gone as removed already. A locked worktree still refuses.
        let path = worktree.path.to_string_lossy();
        run_git(
            repository,
            None,
            &["worktree", "remove", "--force", path.as_ref()],
        )
        .await?;
        anyhow::Ok(true)
    }
    .await;
    if !matches!(forgotten, Ok(true)) {
        std::fs::rename(&aside, &worktree.path)
            .with_context(|| format!("moving {} back", aside.display()))?;
        return forgotten;
    }
    // What cannot be deleted stays under its other name, where it is in nobody's way.
    std::fs::remove_dir_all(&aside)
        .with_context(|| format!("deleting {}", aside.display()))
        .log_err();
    // A scratchpad keeps its branches: nobody sees them, and they keep a task that runs again
    // from being given the folder of an earlier one.
    if let (Origin::Recorded(_), Some(branch)) = (origin, &worktree.branch) {
        // Refused by git when the branch has moved on since it was checked.
        run_git(
            repository,
            None,
            &[
                "update-ref",
                "-d",
                &format!("refs/heads/{branch}"),
                &removable.head,
            ],
        )
        .await
        .log_err();
    }
    if let Some(parent) = worktree.path.parent()
        && std::fs::read_dir(parent).is_ok_and(|mut entries| entries.next().is_none())
    {
        std::fs::remove_dir(parent).log_err();
    }
    Ok(true)
}

/// A name nothing has yet, in the folder `path` is in.
fn free_name_beside(path: &Path) -> Result<PathBuf> {
    let parent = path.parent().context("a worktree is in a folder")?;
    let name = path.file_name().context("a worktree has a name")?;
    let mut number = 0;
    loop {
        let free = parent.join(format!(".removing-{number}-{}", name.to_string_lossy()));
        if !free.try_exists()? {
            return Ok(free);
        }
        number += 1;
    }
}

/// Whether anything open in Crab works in the worktree.
fn is_in_use(worktree: &TaskWorktree, store: &Entity<AgentStore>, cx: &App) -> bool {
    let folders: Vec<PathBuf> = std::iter::once(worktree.path.clone())
        .chain(worktree.path.canonicalize().log_err())
        .collect();
    let is_inside = |path: &Path| folders.iter().any(|folder| path.starts_with(folder));
    let chat = &worktree.task.chat;
    if store
        .read(cx)
        .sessions_metadata()
        .any(|metadata| metadata.id != *chat && is_inside(&metadata.cwd))
    {
        return true;
    }
    if store.read(cx).is_opening(chat) {
        return true;
    }
    let session = store.read(cx).live_session(chat);
    if session
        .as_ref()
        .is_some_and(|session| session.read(cx).is_busy())
    {
        return true;
    }
    for window in crate::workspace_windows(cx) {
        // A window that cannot be read right now may show anything.
        let Ok(window) = window.read(cx) else {
            return true;
        };
        for workspace in window.workspaces() {
            let workspace = workspace.read(cx);
            if session
                .as_ref()
                .is_some_and(|session| chat_view_for(workspace, session, cx).is_some())
            {
                return true;
            }
            let project = workspace.project().read(cx);
            // Opened as a project, or a single file of it, which the project then has too.
            if project
                .worktrees(cx)
                .any(|worktree| is_inside(&worktree.read(cx).abs_path()))
            {
                return true;
            }
            if project
                .dirty_buffers(cx)
                .filter_map(|path| project.absolute_path(&path, cx))
                .any(|path| is_inside(&path))
            {
                return true;
            }
            if project
                .local_terminal_handles()
                .iter()
                .filter_map(|terminal| terminal.upgrade()?.read(cx).working_directory())
                .any(|folder| is_inside(&folder))
            {
                return true;
            }
        }
    }
    false
}

async fn remove(
    worktree: TaskWorktree,
    store: &Entity<AgentStore>,
    cx: &mut AsyncApp,
) -> Result<Outcome> {
    // Two clean-ups may come upon the same worktree: they take turns.
    let turn = store.read_with(cx, |store, _| store.clean_up_turn());
    let _turn = turn.lock().await;
    // A removal goes on when its clean-up is dropped. It has the folder out of the way, and may
    // yet put it back.
    if let Some(removal) = store.read_with(cx, |store, _| store.removal(&worktree.task.chat)) {
        removal.await;
    }
    if !worktree.path.is_dir() {
        return Ok(Outcome::Gone);
    }
    if cx.update(|cx| is_in_use(&worktree, store, cx)) {
        return Ok(Outcome::Kept(Kept::InUse));
    }
    // An agent waits for the next message in the folder it was started in.
    if let Some(session) = store.read_with(cx, |store, _| store.live_session(&worktree.task.chat)) {
        session
            .update(cx, |session, _| session.end_idle_agent())
            .await;
    }
    let origin = cx.update(|cx| Origin::of(&worktree.path, cx));
    let (worktree, checked) = cx
        .background_spawn(async move {
            let checked = async {
                let checked = check(&worktree, origin).await?;
                if let Check::Removable(removable) = &checked {
                    turn_history::save_everything(
                        &worktree.path,
                        &worktree.task.chat,
                        &removable.state.tree,
                        removable.state.staged.as_deref(),
                        &removable.head,
                        worktree.task.result.as_deref(),
                    )
                    .await?;
                }
                anyhow::Ok(checked)
            }
            .await;
            (worktree, checked)
        })
        .await;
    let removable = match checked? {
        Check::Gone => return Ok(Outcome::Gone),
        Check::Kept(kept) => return Ok(Outcome::Kept(kept)),
        Check::Removable(removable) => removable,
    };
    let removing = cx.update(|cx| {
        // Checking takes a while: the chat may have been opened meanwhile.
        (!is_in_use(&worktree, store, cx))
            .then(|| start_removing(worktree, removable, origin, store.clone(), cx))
    });
    match removing {
        Some(removing) => removing.await.context("the removal was dropped")?,
        None => Ok(Outcome::Kept(Kept::InUse)),
    }
}

/// Removes a checked worktree. It goes on when nobody waits for it: half removed, a worktree could
/// neither be used nor be made again. Opening the chat waits until it is over.
fn start_removing(
    worktree: TaskWorktree,
    removable: Removable,
    origin: Origin,
    store: Entity<AgentStore>,
    cx: &mut App,
) -> oneshot::Receiver<Result<Outcome>> {
    let (outcome_sender, outcome) = oneshot::channel();
    let (over, until_over) = oneshot::channel::<()>();
    let chat = worktree.task.chat.clone();
    let path = worktree.path.clone();
    store.update(cx, |store, cx| {
        let repository = removable.repository.clone();
        store.update_session_metadata(
            &chat,
            |metadata| {
                metadata.removed_worktree = Some(repository);
                metadata.holds_later_work |= removable.holds_later_work;
            },
            cx,
        );
        store.started_removing(chat.clone(), until_over.map(|_| ()).boxed().shared());
    });
    let removing =
        cx.background_spawn(async move { remove_checked(&worktree, &removable, origin).await });
    cx.spawn(async move |cx| {
        let removed = removing.await;
        if matches!(removed, Ok(true)) && matches!(origin, Origin::Recorded(_)) {
            cx.update(|cx| created_worktrees::forget_created_worktree(&path, None, cx))
                .await
                .log_err();
        }
        let is_back = !matches!(removed, Ok(true)) && path.is_dir();
        store.update(cx, |store, cx| {
            if is_back {
                store.update_session_metadata(
                    &chat,
                    |metadata| metadata.removed_worktree = None,
                    cx,
                );
            }
            store.stopped_removing(&chat);
        });
        drop(over);
        let outcome = removed.map(|removed| {
            if removed {
                Outcome::Removed
            } else {
                Outcome::Kept(Kept::ChangedSince)
            }
        });
        if let Err(Err(error)) = outcome_sender.send(outcome) {
            log::error!("removing {}: {error:#}", path.display());
        }
    })
    .detach();
    outcome
}

/// The worktrees of `chats`, leaving out chats that are gone or have none.
pub(crate) fn worktrees_of(
    chats: Vec<TaskChat>,
    store: &Entity<AgentStore>,
    cx: &App,
) -> Vec<TaskWorktree> {
    let store = store.read(cx);
    chats
        .into_iter()
        .filter_map(|task| {
            let metadata = store
                .sessions_metadata()
                .find(|metadata| metadata.id == task.chat)?;
            TaskWorktree::new(task, metadata)
        })
        .collect()
}

/// Removes those of `worktrees` that may go, one after the other. One that fails is logged and
/// left out of what comes back, and does not hold up the others.
pub(crate) fn remove_worktrees(
    worktrees: Vec<TaskWorktree>,
    store: Entity<AgentStore>,
    cx: &App,
) -> Task<Vec<(TaskWorktree, Outcome)>> {
    cx.spawn(async move |cx| {
        let mut outcomes = Vec::new();
        for worktree in worktrees {
            let outcome = remove(worktree.clone(), &store, cx)
                .await
                .with_context(|| format!("cleaning up {}", worktree.path.display()))
                .log_err();
            if let Some(outcome) = outcome {
                if outcome != Outcome::Gone {
                    log::info!("worktree {}: {outcome:?}", worktree.path.display());
                }
                outcomes.push((worktree, outcome));
            }
        }
        outcomes
    })
}

/// What [`remove_worktrees`] would do with each of `worktrees` now, for asking first.
/// [`Outcome::Removed`] means it may go.
pub(crate) fn preview(
    worktrees: Vec<TaskWorktree>,
    store: Entity<AgentStore>,
    cx: &App,
) -> Task<Vec<(TaskWorktree, Outcome)>> {
    cx.spawn(async move |cx| {
        let mut outcomes = Vec::new();
        for worktree in worktrees {
            if !worktree.path.is_dir() {
                continue;
            }
            if cx.update(|cx| is_in_use(&worktree, &store, cx)) {
                outcomes.push((worktree, Outcome::Kept(Kept::InUse)));
                continue;
            }
            let origin = cx.update(|cx| Origin::of(&worktree.path, cx));
            let (worktree, checked) = cx
                .background_spawn(async move {
                    let checked = check(&worktree, origin).await;
                    (worktree, checked)
                })
                .await;
            match checked.log_err() {
                Some(Check::Removable(_)) => outcomes.push((worktree, Outcome::Removed)),
                Some(Check::Kept(kept)) => outcomes.push((worktree, Outcome::Kept(kept))),
                Some(Check::Gone) => {}
                None => outcomes.push((worktree, Outcome::Kept(Kept::Unchecked))),
            }
        }
        outcomes
    })
}

/// The chats of old runs whose worktrees may go: of each workflow's latest run in a project (told
/// by `project_of`) as when it ended, of the runs before it all. A run in `going` is left alone.
/// Workflow chats no run knows any more are superseded too.
pub(crate) fn chats_of_saved_runs(
    runs: &[orchestrator::SavedRun],
    going: &HashSet<PathBuf>,
    workflow_chats: impl IntoIterator<Item = String>,
    project_of: impl Fn(&Run) -> Option<PathBuf>,
) -> Vec<TaskChat> {
    let mut seen: HashSet<(Option<PathBuf>, (Option<&str>, &str))> = HashSet::default();
    let mut known: HashSet<&str> = HashSet::default();
    let mut chats = Vec::new();
    // They are read by when they were saved, which a note written about an old run changes.
    let mut runs: Vec<&orchestrator::SavedRun> = runs.iter().collect();
    runs.sort_by_key(|saved| std::cmp::Reverse(saved.started()));
    for saved in runs {
        let run = &saved.run;
        for state in run.states.values() {
            known.extend(state.chat.as_deref());
            known.extend(state.tries.iter().filter_map(|attempt| attempt.chat.as_deref()));
        }
        let is_latest = seen.insert((project_of(run), workflow_of(run)));
        if going.contains(&saved.path) {
            continue;
        }
        chats.extend(chats_to_clean(
            run,
            if is_latest {
                Scope::Ended
            } else {
                Scope::Superseded
            },
        ));
    }
    chats.extend(
        workflow_chats
            .into_iter()
            .filter(|chat| !known.contains(chat.as_str()))
            .map(|chat| TaskChat {
                chat,
                result: None,
                head: None,
                unsaved: Unsaved::Save,
            }),
    );
    chats
}

/// Tells the runs of one workflow from those of others: by its diagram, or by its name for a
/// workflow file, which leaves nothing else to know it by.
pub(crate) fn workflow_of(run: &Run) -> (Option<&str>, &str) {
    match run.source.as_deref() {
        Some(source) => (Some(source), ""),
        None => (None, run.workflow.name.as_str()),
    }
}

/// Makes the worktree of a chat again where it was, with the files it had. Returns when its git
/// directory was made, for noting that Crab made it.
pub(crate) async fn restore(
    repository: &Path,
    path: &Path,
    branch: &str,
    chat: &str,
) -> Result<SystemTime> {
    let commit = turn_history::saved_commit(repository, chat)
        .await
        .context("what the worktree held was not saved")?;
    let reference = format!("refs/heads/{branch}");
    if let Ok(existing) = run_git(
        repository,
        None,
        &["rev-parse", "--verify", "--quiet", &reference],
    )
    .await
    {
        let existing = String::from_utf8_lossy(&existing).trim().to_string();
        ensure!(
            turn_history::is_ancestor(repository, &existing, &commit).await,
            "the branch {branch} is used for something else now"
        );
    }
    let folder = path.to_string_lossy();
    // Crab may have been closed after the folder went and before git forgot the worktree, which
    // then is in the way of a new one.
    let known = run_git(repository, None, &["worktree", "list", "--porcelain"]).await?;
    if String::from_utf8_lossy(&known)
        .lines()
        .any(|line| line.strip_prefix("worktree ") == Some(folder.as_ref()))
    {
        run_git(
            repository,
            None,
            &["worktree", "remove", "--force", folder.as_ref()],
        )
        .await?;
    }
    run_git(
        repository,
        None,
        &[
            // A hook of the project that fails would leave a worktree that is taken for broken.
            "-c",
            "core.hooksPath=/dev/null",
            "worktree",
            "add",
            "--quiet",
            "-B",
            branch,
            folder.as_ref(),
            &commit,
        ],
    )
    .await?;
    let git_directory = run_git(
        path,
        None,
        &["rev-parse", "--path-format=absolute", "--git-dir"],
    )
    .await?;
    created_at(Path::new(String::from_utf8_lossy(&git_directory).trim()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        session::OPENING_GRACE,
        turn_history::tests::{git, git_output},
    };
    use futures::executor::block_on;
    use orchestrator::{TaskResult, TaskSpec, Workflow};

    const CHAT: &str = "chat-1";

    /// A repository with a task's worktree beside it.
    struct Fixture {
        _directory: tempfile::TempDir,
        repository: PathBuf,
        worktree: TaskWorktree,
    }

    impl Fixture {
        fn new(unsaved: Unsaved) -> Self {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path().canonicalize().unwrap();
            let repository = root.join("project");
            std::fs::create_dir(&repository).unwrap();
            git(&repository, &["init", "-b", "main"]);
            std::fs::write(repository.join(".gitignore"), "target/\n.env\n").unwrap();
            git(&repository, &["add", "--all"]);
            git(&repository, &["commit", "-m", "initial"]);
            let path = root.join("worktrees/agate-hill/project");
            git(
                &repository,
                &["worktree", "add", "-b", "agate-hill", path.to_str().unwrap()],
            );
            Self {
                _directory: directory,
                repository,
                worktree: TaskWorktree {
                    task: TaskChat {
                        chat: CHAT.into(),
                        result: None,
                        head: None,
                        unsaved,
                    },
                    path,
                    branch: Some("agate-hill".into()),
                    base: Some(git(&root.join("project"), &["rev-parse", "HEAD"])),
                    project: root.join("project"),
                },
            }
        }

        fn path(&self) -> &Path {
            &self.worktree.path
        }

        fn write(&self, file: &str, text: &str) {
            let file = self.path().join(file);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        }

        /// As when the task is done: its files are saved, and not committed.
        fn finish(&mut self) {
            let commit =
                block_on(turn_history::snapshot_commit(self.path(), CHAT, None, "Result")).unwrap();
            self.worktree.task.result = Some(commit);
            self.worktree.task.head = Some(git(self.path(), &["rev-parse", "HEAD"]));
        }

        fn origin(&self) -> Origin {
            let git_directory = git(
                self.path(),
                &["rev-parse", "--path-format=absolute", "--git-dir"],
            );
            Origin::Recorded(Some(created_at(Path::new(&git_directory)).unwrap()))
        }

        fn remove(&self) -> Outcome {
            let origin = self.origin();
            block_on(async {
                match check(&self.worktree, origin).await.unwrap() {
                    Check::Gone => Outcome::Gone,
                    Check::Kept(kept) => Outcome::Kept(kept),
                    Check::Removable(removable) => {
                        turn_history::save_everything(
                            self.path(),
                            CHAT,
                            &removable.state.tree,
                            removable.state.staged.as_deref(),
                            &removable.head,
                            self.worktree.task.result.as_deref(),
                        )
                        .await
                        .unwrap();
                        assert!(
                            remove_checked(&self.worktree, &removable, origin)
                                .await
                                .unwrap()
                        );
                        Outcome::Removed
                    }
                }
            })
        }

        fn restore(&self) {
            block_on(restore(
                &self.repository.join(".git"),
                self.path(),
                "agate-hill",
                CHAT,
            ))
            .unwrap();
        }

        fn saved(&self, file: &str) -> String {
            git(
                &self.repository,
                &["show", &format!("refs/crab/chats/{CHAT}:{file}")],
            )
        }

        fn has_branch(&self) -> bool {
            !git(&self.repository, &["branch", "--list", "agate-hill"]).is_empty()
        }
    }

    #[test]
    fn a_done_task_s_uncommitted_files_do_not_keep_its_worktree() {
        let mut fixture = Fixture::new(Unsaved::Keep);
        fixture.write("hello.txt", "hello");
        fixture.write("target/debug/big", "built");
        fixture.finish();

        assert_eq!(fixture.remove(), Outcome::Removed);
        assert!(!fixture.path().exists());
        assert!(!fixture.path().parent().unwrap().exists(), "no empty folder is left");
        assert!(!fixture.has_branch());
        assert_eq!(fixture.saved("hello.txt"), "hello");
    }

    #[test]
    fn a_done_task_s_worktree_changed_since_stays() {
        let mut fixture = Fixture::new(Unsaved::Keep);
        fixture.write("hello.txt", "hello");
        fixture.finish();
        fixture.write("hello.txt", "hello, edited by the user");

        assert_eq!(fixture.remove(), Outcome::Kept(Kept::ChangedSince));
        assert!(fixture.path().exists());
        assert!(fixture.has_branch());
    }

    #[test]
    fn a_failed_task_s_files_are_saved_before_its_worktree_goes() {
        let fixture = Fixture::new(Unsaved::Save);
        fixture.write("half.txt", "half done");

        assert_eq!(fixture.remove(), Outcome::Removed);
        assert_eq!(fixture.saved("half.txt"), "half done");
    }

    #[test]
    fn commits_made_in_the_worktree_and_the_result_stay_reachable() {
        let mut fixture = Fixture::new(Unsaved::Keep);
        fixture.write("hello.txt", "hello");
        git(fixture.path(), &["add", "--all"]);
        git(fixture.path(), &["commit", "-m", "by the agent"]);
        let head = git(fixture.path(), &["rev-parse", "HEAD"]);
        fixture.finish();
        let result = fixture.worktree.task.result.clone().unwrap();
        // Another snapshot of the same turn won the ref, so the result is not behind it.
        let tree = git(fixture.path(), &["rev-parse", "HEAD^{tree}"]);
        let other = git(fixture.path(), &["commit-tree", &tree, "-m", "turn"]);
        let reference = format!("refs/crab/chats/{CHAT}");
        git(fixture.path(), &["update-ref", &reference, &other]);

        assert_eq!(fixture.remove(), Outcome::Removed);
        for commit in [head, result, other] {
            let reached = git_output(
                &fixture.repository,
                &["merge-base", "--is-ancestor", &commit, &reference],
            );
            assert!(reached.status.success(), "{commit} is lost");
        }
    }

    #[test]
    fn files_that_are_not_saved_and_not_rebuilt_keep_the_worktree() {
        let mut fixture = Fixture::new(Unsaved::Save);
        fixture.write(".env", "SECRET=1");
        fixture.finish();
        assert_eq!(
            fixture.remove(),
            Outcome::Kept(Kept::IgnoredFile(".env".into()))
        );

        let nested = Fixture::new(Unsaved::Save);
        nested.write("vendor/lib/a.txt", "a");
        let vendor = nested.path().join("vendor/lib");
        git(&vendor, &["init"]);
        git(&vendor, &["add", "--all"]);
        git(&vendor, &["commit", "-m", "nested"]);
        assert_eq!(
            nested.remove(),
            Outcome::Kept(Kept::NestedRepository("vendor/lib".into()))
        );
    }

    #[test]
    fn a_secret_in_a_folder_named_like_a_build_keeps_the_worktree() {
        let tracked = Fixture::new(Unsaved::Save);
        tracked.write("build/ci.sh", "run");
        git(tracked.path(), &["add", "--all"]);
        git(tracked.path(), &["commit", "-m", "a script"]);
        tracked.write("build/.env", "SECRET=1");
        assert_eq!(
            tracked.remove(),
            Outcome::Kept(Kept::IgnoredFile("build/.env".into()))
        );
        // As in a project whose programs have no extension.
        tracked.write(".gitignore", "*\n!*/\n!*.*\n.env\n");
        assert_eq!(
            tracked.remove(),
            Outcome::Kept(Kept::IgnoredFile("build/.env".into()))
        );

        // Git names the folder, which holds nothing else.
        let alone = Fixture::new(Unsaved::Save);
        alone.write("out/.env", "SECRET=1");
        assert_eq!(
            alone.remove(),
            Outcome::Kept(Kept::IgnoredFile("out/.env".into()))
        );
    }

    #[test]
    fn a_folder_with_nothing_but_rebuilt_files_in_it_goes() {
        let fixture = Fixture::new(Unsaved::Save);
        fixture.write(".gitignore", "target/\n.claude/settings.local.json\n*.pyc\n");
        fixture.write("tool/target/debug/big", "built");
        fixture.write("tool/target/node_modules/a.js", "built");
        fixture.write("scripts/a.pyc", "built");
        fixture.write(".claude/settings.local.json", "{}");
        assert_eq!(fixture.remove(), Outcome::Removed);

        // Ignored from the inside, or all but one file of it.
        let python = Fixture::new(Unsaved::Save);
        python.write(".gitignore", "/build/*\n!/build/keep\n");
        python.write("build/keep", "");
        python.write("build/big", "built");
        python.write(".pytest_cache/.gitignore", "*\n");
        python.write(".pytest_cache/v/cache", "built");
        python.write("tool/.venv/.gitignore", "*\n");
        python.write("tool/.venv/bin/python", "built");
        assert_eq!(python.remove(), Outcome::Removed);
    }

    #[test]
    fn deleting_the_chat_too_keeps_what_the_task_did_not_leave() {
        let finished = || {
            let mut fixture = Fixture::new(Unsaved::Refuse);
            fixture.write("by-agent.txt", "committed");
            git(fixture.path(), &["add", "--all"]);
            git(fixture.path(), &["commit", "-m", "by the agent"]);
            fixture.write("one.txt", "staged");
            git(fixture.path(), &["add", "one.txt"]);
            fixture.write("two.txt", "not staged");
            fixture.finish();
            fixture
        };
        assert_eq!(finished().remove(), Outcome::Removed);

        // The same files, in a commit only the branch leads to.
        let mut committed = finished();
        git(committed.path(), &["add", "--all"]);
        git(committed.path(), &["commit", "-m", "the user's"]);
        assert_eq!(committed.remove(), Outcome::Kept(Kept::ChangedSince));
        // In a clean-up the chat, and so the commit, stays. The chat is told what it holds then.
        committed.worktree.task.unsaved = Unsaved::Keep;
        let holds_later_work = |fixture: &Fixture| {
            match block_on(check(&fixture.worktree, fixture.origin())).unwrap() {
                Check::Removable(removable) => removable.holds_later_work,
                _ => panic!("it may go"),
            }
        };
        assert!(holds_later_work(&committed));
        assert_eq!(committed.remove(), Outcome::Removed);

        let again = finished();
        assert!(!holds_later_work(&again));
        assert_eq!(again.remove(), Outcome::Removed);
        again.restore();
        assert!(!holds_later_work(&again), "it was only made again");

        // Another turn in its chat, which is saved like the task's own.
        let mut chatted = finished();
        chatted.write("three.txt", "asked for later");
        block_on(turn_history::snapshot_commit(chatted.path(), CHAT, None, "turn")).unwrap();
        assert_eq!(chatted.remove(), Outcome::Kept(Kept::ChangedSince));
        chatted.worktree.task.unsaved = Unsaved::Keep;
        assert!(holds_later_work(&chatted));
        assert_eq!(chatted.remove(), Outcome::Removed);

        let mut old = finished();
        old.worktree.task.head = None;
        assert_eq!(old.remove(), Outcome::Kept(Kept::ChangedSince));
    }

    #[test]
    fn what_is_only_staged_is_not_lost() {
        let stage_and_go_back = |fixture: &Fixture| {
            fixture.write("plan.txt", "only staged");
            git(fixture.path(), &["add", "plan.txt"]);
            fixture.write("plan.txt", "as saved");
        };
        let mut done = Fixture::new(Unsaved::Refuse);
        done.write("plan.txt", "as saved");
        done.finish();
        stage_and_go_back(&done);
        assert_eq!(done.remove(), Outcome::Kept(Kept::ChangedSince));
        done.worktree.task.unsaved = Unsaved::Keep;

        let failed = Fixture::new(Unsaved::Save);
        stage_and_go_back(&failed);
        for fixture in [done, failed] {
            let staged = git(fixture.path(), &["rev-parse", ":plan.txt"]);
            assert_eq!(fixture.remove(), Outcome::Removed);
            assert_eq!(fixture.saved("plan.txt"), "as saved");
            let reached = git(
                &fixture.repository,
                &["rev-list", "--objects", &format!("refs/crab/chats/{CHAT}")],
            );
            assert!(reached.contains(&staged), "what was staged is lost");
        }
    }

    #[test]
    fn a_merge_that_is_not_finished_keeps_the_worktree() {
        let fixture = Fixture::new(Unsaved::Save);
        fixture.write("a.txt", "ours");
        git(fixture.path(), &["add", "--all"]);
        git(fixture.path(), &["commit", "-m", "ours"]);
        git(&fixture.repository, &["commit", "--allow-empty", "-m", "theirs"]);
        git(fixture.path(), &["merge", "--no-ff", "--no-commit", "main"]);
        assert_eq!(fixture.remove(), Outcome::Kept(Kept::Unfinished));
    }

    #[test]
    fn a_worktree_that_was_never_worked_in_goes_and_one_that_was_stays() {
        let untouched = Fixture::new(Unsaved::Keep);
        assert_eq!(untouched.remove(), Outcome::Removed);

        let edited = Fixture::new(Unsaved::Keep);
        edited.write("by-hand.txt", "the user's");
        assert_eq!(edited.remove(), Outcome::Kept(Kept::ChangedSince));
        git(edited.path(), &["add", "--all"]);
        git(edited.path(), &["commit", "-m", "the user's"]);
        assert_eq!(edited.remove(), Outcome::Kept(Kept::ChangedSince));
    }

    #[test]
    fn a_file_written_after_the_check_brings_the_worktree_back() {
        let mut fixture = Fixture::new(Unsaved::Keep);
        fixture.write("hello.txt", "hello");
        fixture.finish();
        let origin = fixture.origin();
        for late in ["late.txt", ".env"] {
            let Check::Removable(removable) =
                block_on(check(&fixture.worktree, origin)).unwrap()
            else {
                panic!("it may go");
            };
            fixture.write(late, "written meanwhile");
            assert!(!block_on(remove_checked(&fixture.worktree, &removable, origin)).unwrap());
            let late = fixture.path().join(late);
            assert_eq!(std::fs::read_to_string(&late).unwrap(), "written meanwhile");
            assert_eq!(git(fixture.path(), &["branch", "--show-current"]), "agate-hill");
            std::fs::remove_file(late).unwrap();
        }
        let beside = std::fs::read_dir(fixture.path().parent().unwrap()).unwrap();
        assert_eq!(beside.count(), 1, "nothing is left out of the way");
    }

    #[test]
    fn a_worktree_comes_back_when_a_hook_fails_or_git_still_knows_the_old_one() {
        let mut fixture = Fixture::new(Unsaved::Keep);
        fixture.write("hello.txt", "hello");
        fixture.finish();
        let hook = fixture.repository.join(".git/hooks/post-checkout");
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert_eq!(fixture.remove(), Outcome::Removed);
        fixture.restore();
        // As when Crab is closed between the two steps of removing it.
        std::fs::remove_dir_all(fixture.path()).unwrap();
        fixture.restore();
        assert_eq!(
            std::fs::read_to_string(fixture.path().join("hello.txt")).unwrap(),
            "hello"
        );
    }

    #[test]
    fn only_an_untouched_worktree_crab_made_goes() {
        let mut fixture = Fixture::new(Unsaved::Save);
        for origin in [
            Origin::Recorded(None),
            Origin::Recorded(Some(SystemTime::UNIX_EPOCH)),
        ] {
            assert!(matches!(
                block_on(check(&fixture.worktree, origin)).unwrap(),
                Check::Kept(Kept::NotCreatedByCrab)
            ));
        }
        git(fixture.path(), &["switch", "-c", "mine"]);
        assert_eq!(fixture.remove(), Outcome::Kept(Kept::OtherBranch));

        fixture.worktree.path = fixture.repository.clone();
        fixture.worktree.branch = Some("main".into());
        assert_eq!(fixture.remove(), Outcome::Kept(Kept::NotCreatedByCrab));
    }

    #[test]
    fn a_removed_worktree_comes_back_where_it_was_and_can_go_again() {
        let mut fixture = Fixture::new(Unsaved::Keep);
        fixture.write("hello.txt", "hello");
        fixture.finish();
        assert_eq!(fixture.remove(), Outcome::Removed);

        fixture.restore();
        let hello = fixture.path().join("hello.txt");
        assert_eq!(std::fs::read_to_string(&hello).unwrap(), "hello");
        assert_eq!(git(fixture.path(), &["branch", "--show-current"]), "agate-hill");

        assert_eq!(fixture.remove(), Outcome::Removed);
        fixture.restore();
        assert_eq!(std::fs::read_to_string(&hello).unwrap(), "hello");
    }

    #[test]
    fn a_worktree_does_not_come_back_over_someone_else_s_branch() {
        let mut fixture = Fixture::new(Unsaved::Keep);
        fixture.finish();
        assert_eq!(fixture.remove(), Outcome::Removed);
        let repository = &fixture.repository;
        git(repository, &["switch", "-c", "agate-hill"]);
        git(repository, &["commit", "--allow-empty", "-m", "the user's"]);
        git(repository, &["switch", "main"]);
        let users = git(repository, &["rev-parse", "agate-hill"]);

        block_on(restore(
            &repository.join(".git"),
            fixture.path(),
            "agate-hill",
            CHAT,
        ))
        .unwrap_err();
        assert_eq!(git(repository, &["rev-parse", "agate-hill"]), users);
    }

    #[test]
    fn a_scratchpad_s_worktree_goes_and_comes_back() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let scratch = crate::scratch_repo::ScratchRepo::new(root.join("diagram-a"));
        let base = block_on(scratch.snapshot(None)).unwrap();
        let (path, branch) = block_on(scratch.add_worktree("run", "plan", &base)).unwrap();
        std::fs::write(path.join("plan.md"), "the plan").unwrap();
        let worktree = TaskWorktree {
            task: TaskChat {
                chat: CHAT.into(),
                result: None,
                head: None,
                unsaved: Unsaved::Save,
            },
            path: path.clone(),
            branch: Some(branch.clone()),
            base: Some(base.clone()),
            project: root,
        };
        block_on(async {
            let Check::Removable(removable) = check(&worktree, Origin::Scratch).await.unwrap()
            else {
                panic!("it may go");
            };
            turn_history::save_everything(
                &path,
                CHAT,
                &removable.state.tree,
                None,
                &removable.head,
                None,
            )
            .await
            .unwrap();
            assert!(
                remove_checked(&worktree, &removable, Origin::Scratch)
                    .await
                    .unwrap()
            );
            assert!(!path.exists());
            // The task runs again in the same run: it must not get the folder of the first one.
            let (again, _) = scratch.add_worktree("run", "plan", &base).await.unwrap();
            assert_ne!(again, path);
            restore(&removable.repository, &path, &branch, CHAT)
                .await
                .unwrap();
        });
        assert_eq!(
            std::fs::read_to_string(path.join("plan.md")).unwrap(),
            "the plan"
        );
    }

    #[gpui::test]
    async fn opening_a_task_s_chat_brings_its_worktree_back(cx: &mut gpui::TestAppContext) {
        let mut fixture = Fixture::new(Unsaved::Keep);
        let chats = tempfile::tempdir().unwrap();
        let store = crate::session::tests::new_store(chats.path(), cx);
        let create = |cx: &mut gpui::TestAppContext| {
            store.update(cx, |store, cx| {
                store.create_session_in(
                    crate::AgentKind::Claude,
                    fixture.path().to_path_buf(),
                    Some(fixture.repository.clone()),
                    Some("agate-hill".into()),
                    None,
                    cx,
                )
            })
        };
        let session = create(cx);
        session.update(cx, |session, cx| {
            session.update_metadata(|metadata| metadata.workflow = true, cx)
        });
        let chat = session.read_with(cx, |session, _| session.metadata().id.clone());
        let other = create(cx);
        let other = other.read_with(cx, |session, _| session.metadata().id.clone());
        cx.run_until_parked();
        fixture.write("hello.txt", "hello");
        let commit = turn_history::snapshot_commit(fixture.path(), &chat, None, "Result")
            .await
            .unwrap();
        let Origin::Recorded(Some(made)) = fixture.origin() else {
            panic!("it is dated");
        };
        cx.update(|cx| created_worktrees::record_created_worktree(fixture.path(), None, made, cx))
            .await
            .unwrap();
        fixture.worktree.task = TaskChat {
            chat: chat.clone(),
            result: Some(commit),
            head: None,
            unsaved: Unsaved::Keep,
        };

        async fn clean(
            task: &TaskChat,
            store: &Entity<AgentStore>,
            cx: &mut gpui::TestAppContext,
        ) -> Vec<Outcome> {
            let (previewing, count) = cx.update(|cx| {
                let worktrees = worktrees_of(vec![task.clone()], store, cx);
                let count = worktrees.len();
                (preview(worktrees, store.clone(), cx), count)
            });
            assert_eq!(count, 1);
            let previewed: Vec<_> = previewing.await.into_iter().map(|(_, o)| o).collect();
            let removing = cx.update(|cx| {
                remove_worktrees(worktrees_of(vec![task.clone()], store, cx), store.clone(), cx)
            });
            let removed: Vec<_> = removing.await.into_iter().map(|(_, o)| o).collect();
            assert_eq!(previewed, removed, "the preview says what happens");
            removed
        }

        let task = fixture.worktree.task.clone();
        assert_eq!(
            clean(&task, &store, cx).await,
            [Outcome::Kept(Kept::InUse)],
            "another chat works there"
        );
        store.update(cx, |store, cx| store.delete_session(&other, cx));
        // Once as it was made, and once as it came back.
        for _ in 0..2 {
            assert_eq!(clean(&task, &store, cx).await, [Outcome::Removed]);
            assert!(!fixture.path().exists());
            cx.run_until_parked();
            // Two things open it at once: it is made again once.
            let (first, second) = store.update(cx, |store, cx| {
                (store.open_session(&chat, cx), store.open_session(&chat, cx))
            });
            first.await.unwrap();
            second.await.unwrap();
            assert_eq!(
                std::fs::read_to_string(fixture.path().join("hello.txt")).unwrap(),
                "hello"
            );
            assert_eq!(
                clean(&task, &store, cx).await,
                [Outcome::Kept(Kept::InUse)],
                "it was only just opened"
            );
            cx.executor().advance_clock(OPENING_GRACE);
        }

        // Whichever comes first, the folder is there for whoever opened the chat.
        for opened_first in [true, false] {
            let opening = opened_first
                .then(|| store.update(cx, |store, cx| store.open_session(&chat, cx)));
            let removing = cx.update(|cx| {
                let worktrees = worktrees_of(vec![task.clone()], &store, cx);
                remove_worktrees(worktrees, store.clone(), cx)
            });
            while !opened_first
                && store.read_with(cx, |store, _| store.removal(&chat).is_none())
            {
                assert!(!removing.is_ready(), "it ended before it was seen to begin");
                if !cx.executor().tick() {
                    // Git, which runs outside of the executor, is at work.
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            }
            let opening = opening
                .unwrap_or_else(|| store.update(cx, |store, cx| store.open_session(&chat, cx)));
            opening.await.unwrap();
            assert_eq!(
                std::fs::read_to_string(fixture.path().join("hello.txt")).unwrap(),
                "hello"
            );
            let outcomes: Vec<_> = removing.await.into_iter().map(|(_, o)| o).collect();
            let expected = if opened_first {
                Outcome::Kept(Kept::InUse)
            } else {
                Outcome::Removed
            };
            assert_eq!(outcomes, [expected]);
            assert!(fixture.path().join("hello.txt").exists());
            cx.executor().advance_clock(OPENING_GRACE);
        }

        // Two clean-ups at once: the second waits for what becomes of the first.
        cx.run_until_parked();
        let (first, second) = cx.update(|cx| {
            let worktrees = worktrees_of(vec![task.clone()], &store, cx);
            (
                remove_worktrees(worktrees.clone(), store.clone(), cx),
                remove_worktrees(worktrees, store.clone(), cx),
            )
        });
        let (first, second) = futures::join!(first, second);
        let mut outcomes: Vec<_> = first.into_iter().chain(second).map(|(_, o)| o).collect();
        outcomes.sort_by_key(|outcome| *outcome == Outcome::Gone);
        assert_eq!(outcomes, [Outcome::Removed, Outcome::Gone]);
    }

    #[gpui::test]
    async fn deleting_a_workflow_keeps_what_someone_did_in_its_worktree(
        cx: &mut gpui::TestAppContext,
    ) {
        let edited = Fixture::new(Unsaved::Keep);
        let untouched = Fixture::new(Unsaved::Keep);
        let cleaned = Fixture::new(Unsaved::Keep);
        let chats = tempfile::tempdir().unwrap();
        let store = crate::session::tests::new_store(chats.path(), cx);
        let mut run = run_of(vec![
            task("edited", &[]),
            task("untouched", &[]),
            task("cleaned", &[]),
        ]);
        let mut ids = Vec::new();
        for (name, fixture) in [
            ("edited", &edited),
            ("untouched", &untouched),
            ("cleaned", &cleaned),
        ] {
            let session = store.update(cx, |store, cx| {
                store.create_session_in(
                    crate::AgentKind::Claude,
                    fixture.path().to_path_buf(),
                    Some(fixture.repository.clone()),
                    Some("agate-hill".into()),
                    None,
                    cx,
                )
            });
            session.update(cx, |session, cx| {
                session.update_metadata(|metadata| metadata.workflow = true, cx)
            });
            let chat = session.read_with(cx, |session, _| session.metadata().id.clone());
            let commit = turn_history::snapshot_commit(fixture.path(), &chat, None, "Result")
                .await
                .unwrap();
            let Origin::Recorded(Some(made)) = fixture.origin() else {
                panic!("it is dated");
            };
            cx.update(|cx| {
                created_worktrees::record_created_worktree(fixture.path(), None, made, cx)
            })
            .await
            .unwrap();
            start(&mut run, name, &chat);
            run.set_result(
                name,
                TaskResult {
                    commit,
                    head: Some(git(fixture.path(), &["rev-parse", "HEAD"])),
                    ..Default::default()
                },
            )
            .unwrap();
            run.finish(name).unwrap();
            ids.push(chat);
        }
        edited.write("by-hand.txt", "the user's");
        cleaned.write("by-hand.txt", "the user's");
        cx.run_until_parked();
        // An earlier clean-up saved what it held to the chat's hidden ref, and nowhere else.
        let superseded = TaskChat {
            chat: ids[2].clone(),
            result: None,
            head: None,
            unsaved: Unsaved::Save,
        };
        let removing = cx.update(|cx| {
            remove_worktrees(worktrees_of(vec![superseded], &store, cx), store.clone(), cx)
        });
        assert_eq!(removing.await[0].1, Outcome::Removed);

        let path = chats.path().join("run.json");
        std::fs::write(&path, "{}").unwrap();
        let saved = orchestrator::SavedRun {
            path: path.clone(),
            modified: SystemTime::now(),
            run,
        };
        let in_use = cx.update(|cx| crate::workflow_run::RunsInUse::new(cx));
        let kept = crate::workflow_api::delete_saved_runs(
            vec![saved],
            in_use,
            store.clone(),
            &mut cx.to_async(),
        )
        .await
        .unwrap();

        assert_eq!(kept, 2);
        assert!(!path.exists());
        assert!(edited.path().join("by-hand.txt").exists());
        assert!(!untouched.path().exists());
        let mut left: Vec<_> = store.read_with(cx, |store, _| {
            let left = store.sessions_metadata();
            left.map(|metadata| (metadata.id.clone(), metadata.workflow)).collect()
        });
        let mut expected = [(ids[0].clone(), false), (ids[2].clone(), false)];
        left.sort();
        expected.sort();
        assert_eq!(left, expected, "they are ordinary chats now");
        store
            .update(cx, |store, cx| store.open_session(&ids[2], cx))
            .await
            .unwrap();
        assert!(cleaned.path().join("by-hand.txt").exists(), "it comes back");
    }

    fn task(id: &str, depends_on: &[&str]) -> TaskSpec {
        TaskSpec {
            id: id.into(),
            prompt: "work".into(),
            agent: None,
            depends_on: depends_on.iter().map(|id| id.to_string()).collect(),
            after: Vec::new(),
            retries: 0,
            coordinator: false,
            integrator: false,
            settings: Default::default(),
            start: None,
            waits: Default::default(),
        }
    }

    fn run_of(tasks: Vec<TaskSpec>) -> Run {
        Run::new(Workflow {
            name: "Release".into(),
            tasks,
            loops: Vec::new(),
        })
        .unwrap()
    }

    fn start(run: &mut Run, id: &str, chat: &str) {
        run.start(id).unwrap();
        run.set_chat(id, chat).unwrap();
    }

    fn finish(run: &mut Run, id: &str, chat: &str) {
        start(run, id, chat);
        run.set_result(
            id,
            TaskResult {
                commit: format!("result of {chat}"),
                ..Default::default()
            },
        )
        .unwrap();
        run.finish(id).unwrap();
    }

    fn names(chats: &[TaskChat]) -> Vec<&str> {
        let mut names: Vec<&str> = chats.iter().map(|chat| chat.chat.as_str()).collect();
        names.sort_unstable();
        names
    }

    #[test]
    fn a_run_that_ended_keeps_its_last_result_and_what_failed() {
        let mut run = run_of(vec![
            task("plan", &[]),
            task("build", &["plan"]),
            task("test", &["plan"]),
            task("ship", &["test"]),
        ]);
        finish(&mut run, "plan", "plan-chat");
        finish(&mut run, "build", "build-chat");
        start(&mut run, "test", "test-chat");
        run.fail("test", "broken").unwrap();

        let ended = chats_to_clean(&run, Scope::Ended);
        assert_eq!(names(&ended), ["plan-chat"]);
        assert_eq!(ended[0].result.as_deref(), Some("result of plan-chat"));
        assert_eq!(ended[0].unsaved, Unsaved::Keep);

        let superseded = chats_to_clean(&run, Scope::Superseded);
        assert_eq!(names(&superseded), ["build-chat", "plan-chat", "test-chat"]);
        let failed = superseded.iter().find(|chat| chat.chat == "test-chat");
        assert_eq!(failed.map(|chat| chat.unsaved), Some(Unsaved::Save));
    }

    #[test]
    fn a_result_whose_next_task_never_started_stays() {
        let mut run = run_of(vec![
            task("plan", &[]),
            task("other", &[]),
            task("build", &["plan", "other"]),
        ]);
        finish(&mut run, "plan", "plan-chat");
        start(&mut run, "other", "other-chat");
        run.fail("other", "broken").unwrap();

        assert!(chats_to_clean(&run, Scope::Ended).is_empty());
    }

    #[test]
    fn the_chats_of_earlier_attempts_go_with_the_run_that_made_them() {
        let mut flaky = task("plan", &[]);
        flaky.retries = 1;
        let mut run = run_of(vec![flaky]);
        start(&mut run, "plan", "first");
        run.fail("plan", "broken").unwrap();
        finish(&mut run, "plan", "second");

        assert_eq!(names(&chats_to_clean(&run, Scope::Ended)), ["first"]);
    }

    #[test]
    fn what_a_coordinator_was_given_goes_and_what_it_was_not_stays() {
        let mut lead = task("lead", &[]);
        lead.coordinator = true;
        let mut run = run_of(vec![lead]);
        start(&mut run, "lead", "lead-chat");
        run.add_task_by("lead", task("given", &[])).unwrap();
        run.add_task_by("lead", task("late", &[])).unwrap();
        finish(&mut run, "given", "given-chat");
        finish(&mut run, "late", "late-chat");
        run.reported.insert("given".into());

        assert_eq!(names(&chats_to_clean(&run, Scope::Ended)), ["given-chat"]);
    }

    #[test]
    fn old_runs_are_cleaned_whole_the_latest_as_when_it_ended_and_a_going_one_not_at_all() {
        let saved = |name: &str, source: Option<&str>| {
            let mut run = run_of(vec![task("plan", &[]), task("build", &["plan"])]);
            run.source = source.map(str::to_string);
            finish(&mut run, "plan", &format!("{name}-plan"));
            finish(&mut run, "build", &format!("{name}-build"));
            orchestrator::SavedRun {
                run,
                path: PathBuf::from(name),
                modified: SystemTime::UNIX_EPOCH,
            }
        };
        // Newest first, as they are read.
        let runs = [
            saved("going", Some("diagram:a")),
            saved("a-old", Some("diagram:a")),
            saved("b-new", Some("diagram:b")),
            saved("file-new", None),
            saved("file-old", None),
        ];
        let going = HashSet::from_iter([PathBuf::from("going")]);
        let chats = chats_of_saved_runs(
            &runs,
            &going,
            ["going-plan".to_string(), "forgotten".to_string()],
            |_| None,
        );
        assert_eq!(
            names(&chats),
            [
                "a-old-build",
                "a-old-plan",
                "b-new-plan",
                "file-new-plan",
                "file-old-build",
                "file-old-plan",
                "forgotten",
            ]
        );
    }

    #[test]
    fn the_latest_run_is_the_one_started_last_in_each_project() {
        let saved = |name: &str, started_at: u64, modified: u64| {
            let mut run = run_of(vec![task("plan", &[]), task("build", &["plan"])]);
            run.source = Some("diagram:a".into());
            run.started_at = Some(started_at);
            finish(&mut run, "plan", &format!("{name}-plan"));
            finish(&mut run, "build", &format!("{name}-build"));
            orchestrator::SavedRun {
                run,
                path: PathBuf::from(name),
                modified: SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(modified),
            }
        };
        // A note was written about the old run of project one after everything else.
        let runs = [
            saved("one-old", 10, 100),
            saved("two", 30, 40),
            saved("one-new", 20, 30),
        ];
        let chats = chats_of_saved_runs(&runs, &HashSet::default(), [], |run| {
            let chat = run.states["plan"].chat.as_deref()?;
            Some(PathBuf::from(chat.split('-').next()?))
        });
        assert_eq!(
            names(&chats),
            ["one-new-plan", "one-old-build", "one-old-plan", "two-plan"]
        );
    }
}
