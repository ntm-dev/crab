use crate::{
    AgentChatSettings, AgentKind, CleanUpWorktrees, ContinueSavedChat, NewChatInWorktree,
    AnnotateLine, ExportChatBundle, GenerateWorkflowFromSpec, ImportChatBundle, NewClaudeChat,
    NewCodexChat, NewOpencodeChat, ResolveLineNotes, ResumeWorkflow, RunWorkflow, ShowLineNotes,
    ShowWorkflowCanvas, ShowWorkflowStatus, ToggleFocus, TraceLineToChat,
    chat_style::{accent, ink, selected_row, text_faint, ui, wash},
    chat_view::ChatView,
    cloud_sessions, outside_sessions,
    session::{
        AgentSession, AgentStore, ChatListPrefs, ChatOutcome, ChatStatusFilter, ForkWorktree,
        SessionSummary,
    },
    session_worktree::{
        RemovalOutcome, changed_file_count, create_session_worktree, create_session_worktree_at,
        orphaned_session_worktrees, remove_session_worktree,
    },
    terminal_chats,
    workflow_worktrees::{self, TaskWorktree},
};
use agent_harness::{
    CloudSession, ExternalSession, RunningSession, RunningState, SessionProcess, TerminalChat,
    claude::cloud::web_url,
};
use anyhow::{Result, anyhow};
use collections::{HashMap, HashSet};
use editor::{Editor, EditorEvent};
use fs::Fs;
use gpui::{
    Action, Animation, AnimationExt as _, AnyElement, App, AsyncWindowContext, Bounds, ClickEvent,
    ClipboardItem, Context, CursorStyle, DismissEvent, EdgeFade, Element, ElementId, Entity,
    EntityId, EventEmitter, FocusHandle, Focusable, FontWeight, Global, GlobalElementId, Hsla,
    InspectorElementId, IntoElement, LayoutId, MouseButton, MouseDownEvent, ParentElement, Pixels,
    Point, PromptButton, PromptLevel, Render, RenderOnce, ScrollHandle, SharedString, Styled,
    Subscription, Svg, Task, TextStyleRefinement, Transformation, WeakEntity, Window, anchored,
    deferred, div, percentage, point, px, rgb, svg,
};
use i18n::{n, t, tc};
use project::{Project, git_store::Repository};
use settings::{DockSide, Settings as _};
use std::{
    cell::Cell,
    path::{Path, PathBuf},
    time::Duration,
};
use time::OffsetDateTime;
use ui::{Clickable, ContextMenu, IconName, PopoverMenu, Toggleable, Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::{
    SaveIntent, SplitDirection, Toast, Workspace,
    dock::{DockPosition, Panel, PanelEvent},
    notifications::NotificationId,
};

mod saved_messages;

const AGENT_PANEL_KEY: &str = "AgentPanel";
const OUTSIDE_KEY: &str = "outside";
const CLOUD_KEY: &str = "cloud";

const SPACE_SM: f32 = 8.0;
const LIST_GAP: f32 = 2.0;
const LIST_PAD_TOP: f32 = 4.0;
const SECTION_GAP: f32 = 12.0;
const DISCLOSURE_HEADER_HEIGHT: f32 = 28.0;
const DISCLOSURE_BODY_INSET: f32 = 4.0;
pub(crate) const HEADER_CONTROL_SIZE: f32 = 29.0;
const HARNESS_ICON_SIZE: f32 = 13.0;
const COMPACT_TIME_WIDTH: f32 = 33.0;
const LABEL_FADE_BAND: f32 = 20.0;
const LIST_FADE_BAND: f32 = 24.0;
const CLAUDE_BRAND: u32 = 0xD97757;
const SPINNER_PERIOD: Duration = Duration::from_millis(750);
const SPINNER_DIM: f32 = 0.1;
const SPINNER_CELL: f32 = 2.0;
const SPINNER_RING: [[f32; 2]; 3] = [[0.0, 1.0], [5.0, 2.0], [4.0, 3.0]];

pub fn init(cx: &mut App) {
    workspace::register_serializable_item::<ChatView>(cx);
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace
            .register_action(|workspace, _: &ToggleFocus, window, cx| {
                if agent_chat_enabled(cx) {
                    workspace.toggle_panel_focus::<AgentPanel>(window, cx);
                }
            })
            .register_action(|workspace, _: &NewClaudeChat, window, cx| {
                if agent_chat_enabled(cx) {
                    new_chat(workspace, AgentKind::Claude, window, cx);
                }
            })
            .register_action(|workspace, _: &NewCodexChat, window, cx| {
                if agent_chat_enabled(cx) {
                    new_chat(workspace, AgentKind::Codex, window, cx);
                }
            })
            .register_action(|workspace, _: &NewOpencodeChat, window, cx| {
                if agent_chat_enabled(cx) {
                    new_chat(workspace, AgentKind::Opencode, window, cx);
                }
            })
            .register_action(|workspace, _: &NewChatInWorktree, window, cx| {
                if agent_chat_enabled(cx) {
                    new_chat_in_worktree(workspace, window, cx);
                }
            })
            .register_action(|workspace, _: &CleanUpWorktrees, window, cx| {
                if agent_chat_enabled(cx) {
                    clean_up_worktrees_action(workspace, window, cx);
                }
            })
            .register_action(|workspace, _: &TraceLineToChat, window, cx| {
                if agent_chat_enabled(cx) {
                    crate::trace_line::trace_line_to_chat(workspace, window, cx);
                }
            })
            .register_action(|workspace, _: &AnnotateLine, window, cx| {
                crate::annotate_line::annotate_line(workspace, window, cx);
            })
            .register_action(|workspace, _: &RunWorkflow, window, cx| {
                if agent_chat_enabled(cx) {
                    crate::workflow_run::run_workflow(workspace, window, cx);
                }
            })
            .register_action(|workspace, _: &ShowWorkflowCanvas, window, cx| {
                crate::workflow_canvas::show_workflow_canvas(workspace, window, cx);
            })
            .register_action(|workspace, _: &GenerateWorkflowFromSpec, window, cx| {
                if agent_chat_enabled(cx) {
                    crate::workflow_run::generate_workflow_from_spec(workspace, window, cx);
                }
            })
            .register_action(|workspace, _: &ExportChatBundle, window, cx| {
                if agent_chat_enabled(cx) {
                    crate::thread_bundle::export_chat(workspace, window, cx);
                }
            })
            .register_action(|workspace, _: &ImportChatBundle, window, cx| {
                if agent_chat_enabled(cx) {
                    crate::thread_bundle::import_chat(workspace, window, cx);
                }
            })
            .register_action(|workspace, _: &ResumeWorkflow, window, cx| {
                if agent_chat_enabled(cx) {
                    crate::workflow_run::resume_workflow(workspace, window, cx);
                }
            })
            .register_action(|workspace, _: &ShowWorkflowStatus, window, cx| {
                crate::workflow_run::show_workflow_status(workspace, window, cx);
            })
            .register_action(|workspace, _: &ShowLineNotes, window, cx| {
                crate::annotate_line::show_line_notes(workspace, false, window, cx);
            })
            .register_action(|workspace, _: &ResolveLineNotes, window, cx| {
                crate::annotate_line::show_line_notes(workspace, true, window, cx);
            })
            .register_action(|workspace, _: &ContinueSavedChat, window, cx| {
                if agent_chat_enabled(cx) {
                    crate::saved_chats::toggle(workspace, window, cx);
                }
            });
    })
    .detach();
}

pub(crate) fn agent_chat_enabled(cx: &App) -> bool {
    AgentChatSettings::get_global(cx).enabled
}

pub(crate) fn chat_roots(project: &Entity<Project>, cx: &App) -> Vec<PathBuf> {
    let roots: Vec<PathBuf> = project
        .read(cx)
        .visible_worktrees(cx)
        .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
        .collect();
    if roots.is_empty() {
        vec![paths::home_dir().clone()]
    } else {
        roots
    }
}

pub(crate) fn store_for(workspace: &Workspace, cx: &mut App) -> Entity<AgentStore> {
    AgentStore::global(workspace.app_state().languages.clone(), cx)
}

fn new_chat(
    workspace: &mut Workspace,
    kind: AgentKind,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if let Some(session) = create_session(workspace, kind, cx) {
        open_chat(workspace, session, window, cx);
    }
}

fn new_chat_in_worktree(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(kind) = AgentChatSettings::get_global(cx).agents().first().copied() else {
        return;
    };
    let workspace_id = cx.entity_id();
    if !begin_creating_worktree_chat(workspace_id, cx) {
        workspace.show_toast(
            Toast::new(
                NotificationId::unique::<AgentPanel>(),
                t!("A chat is already being created in a new worktree.").to_string(),
            )
            .autohide(),
            cx,
        );
        return;
    }
    let project = workspace.project().clone();
    let store = store_for(workspace, cx);
    let creating = create_session_in_worktree(project, store, kind, cx);
    cx.spawn_in(window, async move |workspace, cx| {
        let result = creating.await;
        cx.update(|_, cx| finish_creating_worktree_chat(workspace_id, cx))?;
        match result {
            Ok(session) => {
                workspace.update_in(cx, |workspace, window, cx| {
                    open_chat(workspace, session, window, cx)
                })?;
            }
            Err(error) => {
                workspace.update(cx, |workspace, cx| {
                    workspace.show_toast(
                        Toast::new(
                            NotificationId::unique::<AgentPanel>(),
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
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct CleanUpSummary {
    pub removed: usize,
    pub kept: usize,
}

/// The worktrees that may be removed, for the user to agree to, and those that stay.
#[derive(Default)]
pub(crate) struct CleanUpPlan {
    /// Worktrees no chat uses any more, with the repository each is of.
    orphans: Vec<(Entity<Repository>, PathBuf)>,
    /// Worktrees of workflow tasks that are over (see [`crate::workflow_worktrees`]).
    tasks: Vec<TaskWorktree>,
    /// What stays, with why.
    kept: Vec<(String, String)>,
}

/// How many worktrees the question names; a longer list would not fit in it.
const LISTED_WORKTREES: usize = 12;

impl CleanUpPlan {
    fn removable(&self) -> usize {
        self.orphans.len() + self.tasks.len()
    }

    /// Names what goes and what stays, with why.
    fn describe(&self) -> String {
        fn list(heading: SharedString, lines: Vec<String>) -> String {
            let more = lines.len().saturating_sub(LISTED_WORKTREES);
            let mut text = heading.to_string();
            for line in lines.iter().take(LISTED_WORKTREES) {
                text.push('\n');
                text.push_str(line);
            }
            if more > 0 {
                text.push('\n');
                text.push_str(&t!("and {count} more", count = more));
            }
            text
        }
        let names = self
            .orphans
            .iter()
            .map(|(_, path)| path.display().to_string())
            .chain(self.tasks.iter().map(TaskWorktree::name))
            .collect();
        let mut parts = vec![
            t!(
                "The work in them is saved first, and opening a workflow task's chat or terminal makes its worktree again. The failed tasks and last results of each workflow's latest run keep theirs."
            )
            .to_string(),
            list(t!("To remove:"), names),
        ];
        if !self.kept.is_empty() {
            let kept = self
                .kept
                .iter()
                .map(|(name, reason)| format!("{name}: {reason}"))
                .collect();
            parts.push(list(t!("Kept:"), kept));
        }
        parts.join("\n\n")
    }
}

/// Finds the worktrees of the project that Crab created and that nothing needs any more. Runs only
/// on request: at startup the chat store may not be loaded yet, and every worktree would then look
/// unused.
pub(crate) fn plan_clean_up(
    project: Entity<Project>,
    store: Entity<AgentStore>,
    cx: &mut App,
) -> Task<Result<CleanUpPlan>> {
    let repositories: Vec<_> = project
        .read(cx)
        .repositories(cx)
        .values()
        .cloned()
        .collect();
    let roots = chat_roots(&project, cx);
    let runs_directory = store
        .read(cx)
        .directory()
        .join(crate::session::WORKFLOW_RUNS_DIRECTORY);
    cx.spawn(async move |cx| {
        let mut plan = CleanUpPlan::default();
        for repository in repositories {
            let store = store.clone();
            let orphans = orphaned_session_worktrees(
                repository.clone(),
                move |cx, path| is_used_by_a_chat(&store, path, cx),
                cx,
            )
            .await?;
            for (path, checked) in orphans {
                match checked.reason() {
                    None => plan.orphans.push((repository.clone(), path)),
                    Some(reason) => plan.kept.push((path.display().to_string(), reason)),
                }
            }
        }

        let runs = cx
            .background_spawn(async move { orchestrator::Run::saved_runs(&runs_directory) })
            .await;
        let previewing = cx.update(|cx| {
            let in_use = crate::workflow_run::RunsInUse::new(cx);
            let going = runs
                .iter()
                .map(|saved| saved.path.clone())
                .filter(|path| in_use.contains(path))
                .collect();
            let of_project: HashSet<String> = store
                .read(cx)
                .sessions_metadata()
                .filter(|metadata| {
                    metadata.workflow && roots.iter().any(|root| root == metadata.project_root())
                })
                .map(|metadata| metadata.id.clone())
                .collect();
            let projects: HashMap<&str, &Path> = store
                .read(cx)
                .sessions_metadata()
                .map(|metadata| (metadata.id.as_str(), metadata.project_root()))
                .collect();
            let mut chats = workflow_worktrees::chats_of_saved_runs(
                &runs,
                &going,
                of_project.iter().cloned(),
                |run| {
                    run.states
                        .values()
                        .filter_map(|state| projects.get(state.chat.as_deref()?))
                        .map(|project| project.to_path_buf())
                        .next()
                },
            );
            chats.retain(|chat| of_project.contains(&chat.chat));
            let worktrees = workflow_worktrees::worktrees_of(chats, &store, cx);
            workflow_worktrees::preview(worktrees, store.clone(), cx)
        });
        for (worktree, outcome) in previewing.await {
            match outcome {
                workflow_worktrees::Outcome::Kept(kept) => {
                    plan.kept.push((worktree.name(), kept.reason()))
                }
                workflow_worktrees::Outcome::Removed => plan.tasks.push(worktree),
                workflow_worktrees::Outcome::Gone => {}
            }
        }
        Ok(plan)
    })
}

/// Removes what `plan` says may go, each checked again first.
pub(crate) fn carry_out_clean_up(
    plan: CleanUpPlan,
    store: Entity<AgentStore>,
    cx: &mut App,
) -> Task<Result<CleanUpSummary>> {
    cx.spawn(async move |cx| {
        let planned = plan.removable();
        let mut removed = 0;
        for (repository, path) in plan.orphans {
            let outcome = remove_session_worktree(
                repository,
                path.clone(),
                |cx| is_used_by_a_chat(&store, &path, cx),
                cx,
            )
            .await?;
            removed += usize::from(outcome == RemovalOutcome::Removed);
        }
        let removing = cx
            .update(|cx| workflow_worktrees::remove_worktrees(plan.tasks, store.clone(), cx));
        removed += removing
            .await
            .iter()
            .filter(|(_, outcome)| *outcome == workflow_worktrees::Outcome::Removed)
            .count();
        Ok(CleanUpSummary {
            removed,
            kept: plan.kept.len() + planned.saturating_sub(removed),
        })
    })
}

fn is_used_by_a_chat(
    store: &Entity<AgentStore>,
    path: &Path,
    cx: &mut gpui::AsyncApp,
) -> bool {
    store.read_with(cx, |store, _| {
        store
            .sessions_metadata()
            .any(|metadata| metadata.cwd == path)
    })
}

fn clean_up_worktrees_action(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let project = workspace.project().clone();
    let store = store_for(workspace, cx);
    let planning = plan_clean_up(project, store.clone(), cx);
    cx.spawn_in(window, async move |workspace, cx| {
        let cleaned = async {
            let plan = planning.await?;
            if plan.removable() > 0 {
                let answer = cx.update(|window, cx| {
                    window.prompt(
                        PromptLevel::Warning,
                        &t!("Remove {count} worktrees?", count = plan.removable()),
                        Some(&plan.describe()),
                        &[
                            PromptButton::new(t!("Remove")),
                            PromptButton::cancel(t!("Cancel")),
                        ],
                        cx,
                    )
                })?;
                if answer.await.ok() != Some(0) {
                    return anyhow::Ok(None);
                }
            }
            let cleaning = cx.update(|_, cx| carry_out_clean_up(plan, store, cx))?;
            Ok(Some(cleaning.await?))
        }
        .await;
        let message = match cleaned {
            Ok(None) => return anyhow::Ok(()),
            Ok(Some(CleanUpSummary { removed, kept })) => t!(
                "Removed {removed} unused worktrees, kept {kept} with changes or other uses.",
                removed = removed,
                kept = kept
            )
            .to_string(),
            Err(error) => t!(
                "Couldn't clean up worktrees: {error}",
                error = format!("{error:#}")
            )
            .to_string(),
        };
        workspace.update(cx, |workspace, cx| {
            workspace.show_toast(
                Toast::new(NotificationId::unique::<AgentPanel>(), message).autohide(),
                cx,
            )
        })
    })
    .detach_and_log_err(cx);
}

#[derive(Default)]
struct WorktreeChatsInProgress(HashSet<EntityId>);

impl Global for WorktreeChatsInProgress {}

/// Creating a worktree can take seconds on a large repository; a second trigger meanwhile
/// would create a second worktree.
fn begin_creating_worktree_chat(workspace: EntityId, cx: &mut App) -> bool {
    cx.default_global::<WorktreeChatsInProgress>()
        .0
        .insert(workspace)
}

fn finish_creating_worktree_chat(workspace: EntityId, cx: &mut App) {
    cx.default_global::<WorktreeChatsInProgress>()
        .0
        .remove(&workspace);
}

pub(crate) fn create_session_in_worktree(
    project: Entity<Project>,
    store: Entity<AgentStore>,
    kind: AgentKind,
    cx: &mut App,
) -> Task<Result<Entity<AgentSession>>> {
    let creating = create_session_in_worktree_from(project, store, kind, Vec::new(), cx);
    cx.spawn(async move |_| creating.await.map(|(session, _)| session))
}

/// Like `create_session_in_worktree`, but the new worktree starts from the first of `commits`
/// (the repository's HEAD when there are none), with the others merged in. A conflict is
/// committed with its markers (see [`crate::turn_history::merge_keeping_conflicts`]); the files
/// it left come back with the chat. A merge that fails otherwise fails the whole call and
/// removes nothing: the half-made worktree stays for the user to look at.
pub(crate) fn create_session_in_worktree_from(
    project: Entity<Project>,
    store: Entity<AgentStore>,
    kind: AgentKind,
    commits: Vec<String>,
    cx: &mut App,
) -> Task<Result<(Entity<AgentSession>, Vec<String>)>> {
    if project.read(cx).is_via_remote_server() {
        return Task::ready(Err(anyhow!(
            t!("Agent chats only work in local projects for now.").to_string()
        )));
    }
    let Some(repository) = project.read(cx).active_repository(cx) else {
        return Task::ready(Err(anyhow!(
            t!("This project is not a git repository.").to_string()
        )));
    };
    // The chat lists filter by the project's visible roots, which can differ from the
    // repository root (a linked worktree or a subdirectory of the repository is open).
    let project_root = chat_roots(&project, cx)
        .into_iter()
        .next()
        .unwrap_or_else(|| paths::home_dir().clone());
    cx.spawn(async move |cx| {
        let mut commits = commits.into_iter();
        let worktree = match commits.next() {
            Some(first) => create_session_worktree_at(repository, first, cx).await?,
            None => create_session_worktree(repository, cx).await?,
        };
        let commits: Vec<String> = commits.collect();
        let merging = !commits.is_empty();
        let conflicted =
            crate::turn_history::merge_keeping_conflicts(&worktree.path, commits).await?;
        // After merges the chat counts from the merge, so what it leaves descends from both.
        let base_commit = if merging {
            Some(crate::turn_history::merged_head(&worktree.path).await?)
        } else {
            worktree.base_commit
        };
        let session = store.update(cx, |store, cx| {
            store.create_session_in(
                kind,
                worktree.path,
                Some(project_root),
                Some(worktree.branch),
                base_commit,
                cx,
            )
        });
        Ok((session, conflicted))
    })
}

/// Forks a chat into its own new worktree, branched from the repository's current HEAD.
/// The parent's uncommitted changes stay in the parent's worktree and are not carried over.
pub(crate) fn fork_session_in_worktree(
    project: Entity<Project>,
    store: Entity<AgentStore>,
    parent_id: String,
    cx: &mut App,
) -> Task<Result<Entity<AgentSession>>> {
    fork_session_from_turn(project, store, parent_id, None, cx)
}

/// Where to fork a chat from: the worktree as it was at the end of a turn, and the transcript up to it.
#[derive(Clone)]
pub(crate) struct TurnFork {
    pub commit: String,
    pub keep_entries: usize,
}

/// Like `fork_session_in_worktree`, but with a `turn` the new worktree starts at the commit the
/// turn ended on and the transcript is cut after that turn: the chat as it was then.
pub(crate) fn fork_session_from_turn(
    project: Entity<Project>,
    store: Entity<AgentStore>,
    parent_id: String,
    turn: Option<TurnFork>,
    cx: &mut App,
) -> Task<Result<Entity<AgentSession>>> {
    if project.read(cx).is_via_remote_server() {
        return Task::ready(Err(anyhow!(
            t!("Agent chats only work in local projects for now.").to_string()
        )));
    }
    let Some(repository) = project.read(cx).active_repository(cx) else {
        return Task::ready(Err(anyhow!(
            t!("This project is not a git repository.").to_string()
        )));
    };
    cx.spawn(async move |cx| {
        let (worktree, keep_entries) = match turn {
            Some(TurnFork {
                commit,
                keep_entries,
            }) => (
                create_session_worktree_at(repository, commit, cx).await?,
                Some(keep_entries),
            ),
            None => (create_session_worktree(repository, cx).await?, None),
        };
        let forking = store.update(cx, |store, cx| {
            store.fork_session_in(
                &parent_id,
                false,
                Some(ForkWorktree {
                    path: worktree.path,
                    branch: worktree.branch,
                    base_commit: worktree.base_commit,
                    keep_entries,
                }),
                cx,
            )
        });
        forking.await
    })
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct WorktreeRemoval {
    pub path: PathBuf,
    pub outcome: RemovalOutcome,
}

/// Deletes the chat, then its worktree when no other chat still uses it.
/// Resolves to `None` when the chat had no worktree of its own to remove.
pub(crate) fn delete_chat(
    project: Entity<Project>,
    store: Entity<AgentStore>,
    id: String,
    cx: &mut App,
) -> Task<Result<Option<WorktreeRemoval>>> {
    let Some(metadata) = store
        .read(cx)
        .sessions_metadata()
        .find(|metadata| metadata.id == id)
        .cloned()
    else {
        return Task::ready(Ok(None));
    };
    store.update(cx, |store, cx| store.delete_session(&id, cx));

    let worktree_path = metadata.cwd.clone();
    let project_root = metadata.project_root().to_path_buf();
    let shared = store
        .read(cx)
        .sessions_metadata()
        .any(|other| other.cwd == worktree_path);
    // A workflow's scratchpad worktree goes with its scratchpad (see `scratch_repo`).
    if worktree_path == project_root || shared || crate::scratch_repo::is_scratch_path(&worktree_path)
    {
        return Task::ready(Ok(None));
    }
    let repository = project
        .read(cx)
        .repositories(cx)
        .values()
        .filter(|repository| {
            project_root.starts_with(repository.read(cx).work_directory_abs_path.as_ref())
        })
        .max_by_key(|repository| {
            repository
                .read(cx)
                .work_directory_abs_path
                .as_os_str()
                .len()
        })
        .cloned();
    let Some(repository) = repository else {
        return Task::ready(Err(anyhow!(
            t!(
                "The project does not contain a repository for {path}",
                path = project_root.display()
            )
            .to_string()
        )));
    };
    cx.spawn(async move |cx| {
        let is_in_use = {
            let store = store.clone();
            let worktree_path = worktree_path.clone();
            move |cx: &mut gpui::AsyncApp| {
                store.read_with(cx, |store, _| {
                    store
                        .sessions_metadata()
                        .any(|metadata| metadata.cwd == worktree_path)
                })
            }
        };
        let outcome =
            remove_session_worktree(repository, worktree_path.clone(), is_in_use, cx).await?;
        Ok(Some(WorktreeRemoval {
            path: worktree_path,
            outcome,
        }))
    })
}

pub(crate) fn create_session(
    workspace: &mut Workspace,
    kind: AgentKind,
    cx: &mut Context<Workspace>,
) -> Option<Entity<AgentSession>> {
    let project = workspace.project().clone();
    if project.read(cx).is_via_remote_server() {
        workspace.show_toast(
            Toast::new(
                NotificationId::unique::<AgentPanel>(),
                t!("Agent chats only work in local projects for now.").to_string(),
            )
            .autohide(),
            cx,
        );
        return None;
    }
    let cwd = chat_roots(&project, cx)
        .into_iter()
        .next()
        .unwrap_or_else(|| paths::home_dir().clone());
    let store = store_for(workspace, cx);
    Some(store.update(cx, |store, cx| store.create_session(kind, cwd, cx)))
}

pub(crate) fn chat_view_for(
    workspace: &Workspace,
    session: &Entity<AgentSession>,
    cx: &App,
) -> Option<Entity<ChatView>> {
    let docked = |workspace| crate::chat_panel::docked_chat_for(workspace, session, cx);
    workspace
        .find_item_in_windows::<ChatView>(cx, |view, _| {
            view.session() == session && !view.is_subagent()
        })
        .or_else(|| docked(workspace))
        .or_else(|| {
            let main = workspace
                .is_auxiliary()
                .then(|| workspace.main_handle().upgrade())??;
            docked(main.read(cx))
        })
}

/// Goes to the open chat `view`, in whichever window of the project it is.
fn go_to_chat(
    workspace: &mut Workspace,
    view: Entity<ChatView>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if view.read(cx).is_docked() {
        workspace.in_main_window(window, cx, move |workspace, window, cx| {
            crate::chat_panel::reveal_chat(workspace, &view, window, cx)
        });
    } else {
        workspace.activate_item_in_windows(&view, window, cx);
    }
}

pub(crate) fn open_chat(
    workspace: &mut Workspace,
    session: Entity<AgentSession>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    open_chat_in(workspace, session, false, window, cx)
}

fn open_chat_in(
    workspace: &mut Workspace,
    session: Entity<AgentSession>,
    split: bool,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if !agent_chat_enabled(cx) {
        return;
    }
    let kind = session.read(cx).kind();
    let store = store_for(workspace, cx);
    store.update(cx, |store, cx| store.update_agent_if_due(kind, cx));
    if let Some(view) = chat_view_for(workspace, &session, cx) {
        go_to_chat(workspace, view, window, cx);
        return;
    }
    let project = workspace.project().clone();
    let weak_workspace = cx.entity().downgrade();
    let view = cx.new(|cx| ChatView::new(session, store, project, weak_workspace, window, cx));
    if split {
        workspace.split_item(SplitDirection::Right, Box::new(view), window, cx);
    } else {
        workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx);
    }
}

/// Goes to the tab that shows the session `running` outside Crab. Returns whether there is one.
fn activate_outside(
    workspace: &mut Workspace,
    running: &str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> bool {
    let open = store_for(workspace, cx)
        .read(cx)
        .chat_showing(running, cx)
        .and_then(|session| chat_view_for(workspace, &session, cx));
    let Some(view) = open else {
        return false;
    };
    go_to_chat(workspace, view, window, cx);
    true
}

/// Shows `session`, which reads along in a session outside Crab, in a tab unless it is open.
pub(crate) fn show_outside_chat(
    workspace: &mut Workspace,
    session: Entity<AgentSession>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let running = session.read(cx).outside().map(|running| running.id.clone());
    if running.is_some_and(|running| activate_outside(workspace, &running, window, cx)) {
        return;
    }
    let store = store_for(workspace, cx);
    let project = workspace.project().clone();
    let weak_workspace = cx.entity().downgrade();
    let view = cx.new(|cx| ChatView::new(session, store, project, weak_workspace, window, cx));
    workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx);
}

/// What the chat list can do with a session outside Crab.
#[derive(Clone, Copy)]
enum OutsideAction {
    Open,
    OpenInPanel,
    WatchLive,
    Fork,
}

impl OutsideAction {
    fn apply(
        self,
        workspace: &mut Workspace,
        session: Entity<AgentSession>,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        match self {
            Self::Open | Self::Fork => show_outside_chat(workspace, session, window, cx),
            Self::OpenInPanel => {
                let store = store_for(workspace, cx);
                crate::chat_panel::show_chat_in_panel(workspace, session, store, window, cx);
            }
            Self::WatchLive => {
                let chat = session.read(cx).metadata().id.clone();
                window.dispatch_action(Box::new(crate::OpenChatLive { chat }), cx);
                // Nothing else may show it yet: kept until the live view does.
                window.defer(cx, move |window, cx| window.defer(cx, move |_, _| drop(session)));
            }
        }
    }
}

/// Has a chat read along in `running`, a session outside Crab, and does `action` with it.
fn open_outside(
    workspace: &mut Workspace,
    running: RunningSession,
    action: OutsideAction,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let store = store_for(workspace, cx);
    let is_fork = matches!(action, OutsideAction::Fork);
    if !is_fork && let Some(session) = store.read(cx).chat_showing(&running.id, cx) {
        action.apply(workspace, session, window, cx);
        return;
    }
    let opening = if is_fork {
        let root = outside_sessions::root_of(&running, &chat_roots(workspace.project(), cx));
        let saved = ExternalSession {
            id: running.id,
            title: running.title,
            updated_at: running.started_at,
        };
        let kind = AgentKind::of(running.agent);
        store.update(cx, |store, cx| {
            store.continue_external(kind, running.cwd, root, saved, cx)
        })
    } else {
        outside_sessions::follow(&store, running, cx)
    };
    cx.spawn_in(window, async move |workspace, cx| {
        let opened = opening.await;
        workspace
            .update_in(cx, |workspace, window, cx| match opened {
                Ok(session) if is_fork => open_chat(workspace, session, window, cx),
                Ok(session) => action.apply(workspace, session, window, cx),
                Err(error) => crate::workflow_run::show(
                    workspace,
                    t!(
                        "Couldn't open the chat: {error}",
                        error = format!("{error:#}")
                    )
                    .to_string(),
                    cx,
                ),
            })
            .log_err();
    })
    .detach();
}

enum Renaming {
    Chat(SharedString),
}

struct RenameField {
    target: Renaming,
    editor: Entity<Editor>,
    _subscription: Subscription,
}

struct RowMenu {
    menu: Entity<ContextMenu>,
    position: Point<Pixels>,
    _dismiss: Subscription,
}

pub struct AgentPanel {
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    store: Entity<AgentStore>,
    focus_handle: FocusHandle,
    search: Entity<Editor>,
    renaming: Option<RenameField>,
    row_menu: Option<RowMenu>,
    hovered_row: Option<SharedString>,
    list_scroll: ScrollHandle,
    showing_saved: bool,
    /// Changed-file count per chat worktree; `None` when git could not report it.
    changed_files: HashMap<PathBuf, Option<usize>>,
    /// Chats that were running at the last store update; a chat that stops has probably changed files.
    was_working: HashSet<String>,
    _subscriptions: Vec<Subscription>,
}

impl AgentPanel {
    /// Counts changed files for chat worktrees not counted yet, and again for chats that just
    /// stopped. Not on every store update: each count runs `git status`.
    fn refresh_changed_files(&mut self, cx: &mut Context<Self>) {
        let summaries = self
            .store
            .read(cx)
            .listed_sessions_in(&chat_roots(&self.project, cx), cx);
        let working: HashSet<String> = summaries
            .iter()
            .filter(|summary| summary.working)
            .map(|summary| summary.id.clone())
            .collect();
        let stale: Vec<PathBuf> = summaries
            .iter()
            .filter_map(|summary| {
                let worktree = summary.worktree.clone()?;
                let just_stopped =
                    self.was_working.contains(&summary.id) && !working.contains(&summary.id);
                (just_stopped || !self.changed_files.contains_key(&worktree)).then_some(worktree)
            })
            .collect();
        self.was_working = working;
        if stale.is_empty() {
            return;
        }
        // Mark as known so the next store update does not start the same count again.
        for path in &stale {
            self.changed_files.entry(path.clone()).or_insert(None);
        }
        let fs = <dyn Fs>::global(cx);
        cx.spawn(async move |this, cx| {
            for path in stale {
                let count = changed_file_count(fs.as_ref(), &path).await.log_err();
                this.update(cx, |this, cx| {
                    this.changed_files.insert(path, count);
                    cx.notify();
                })?;
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    pub async fn load(
        workspace: WeakEntity<Workspace>,
        mut cx: AsyncWindowContext,
    ) -> Result<Entity<Self>> {
        workspace.update_in(&mut cx, |workspace, window, cx| {
            let store = store_for(workspace, cx);
            let project = workspace.project().clone();
            let workspace_entity = cx.entity();
            let weak_workspace = workspace_entity.downgrade();
            cx.new(|cx| {
                let search = cx.new(|cx| {
                    let mut editor = Editor::single_line(window, cx);
                    editor.set_placeholder_text(&t!("Search chats…"), window, cx);
                    editor.set_text_style_refinement(TextStyleRefinement {
                        font_size: Some(ui(14.).into()),
                        ..Default::default()
                    });
                    editor
                });
                let mut panel = Self {
                    _subscriptions: vec![
                        cx.observe(&store, |this: &mut Self, _, cx| {
                            this.refresh_changed_files(cx);
                            cx.notify()
                        }),
                        cx.observe(&project, |_, _, cx| cx.notify()),
                        cx.observe_global::<settings::SettingsStore>(|_, cx| cx.notify()),
                        cx.subscribe(&search, |_, _, event: &EditorEvent, cx| {
                            if matches!(event, EditorEvent::BufferEdited) {
                                cx.notify();
                            }
                        }),
                        cx.subscribe(&workspace_entity, |_, _, event: &workspace::Event, cx| {
                            if matches!(event, workspace::Event::ActiveItemChanged) {
                                cx.notify();
                            }
                        }),
                    ],
                    workspace: weak_workspace,
                    project,
                    store,
                    focus_handle: cx.focus_handle(),
                    search,
                    renaming: None,
                    row_menu: None,
                    hovered_row: None,
                    list_scroll: ScrollHandle::new(),
                    showing_saved: false,
                    changed_files: HashMap::default(),
                    was_working: HashSet::default(),
                };
                panel.refresh_changed_files(cx);
                panel
            })
        })
    }

    fn open_session(&mut self, id: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        let task = self
            .store
            .update(cx, |store, cx| store.open_session(&id, cx));
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |_, cx| {
            let session = task.await?;
            workspace.update_in(cx, |workspace, window, cx| {
                open_chat(workspace, session, window, cx)
            })
        })
        .detach_and_log_err(cx);
    }

    fn fork(&mut self, id: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        let task = self
            .store
            .update(cx, |store, cx| store.fork_session(&id, false, cx));
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |_, cx| {
            let session = task.await?;
            workspace.update_in(cx, |workspace, window, cx| {
                open_chat_in(workspace, session, false, window, cx)
            })
        })
        .detach_and_log_err(cx);
    }

    fn fork_in_worktree(&mut self, id: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        let task =
            fork_session_in_worktree(self.project.clone(), self.store.clone(), id.to_string(), cx);
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |_, cx| {
            match task.await {
                Ok(session) => workspace.update_in(cx, |workspace, window, cx| {
                    open_chat_in(workspace, session, false, window, cx)
                })?,
                Err(error) => workspace.update(cx, |workspace, cx| {
                    workspace.show_toast(
                        Toast::new(
                            NotificationId::unique::<AgentPanel>(),
                            t!(
                                "Couldn't start a chat in a new worktree: {error}",
                                error = format!("{error:#}")
                            )
                            .to_string(),
                        )
                        .autohide(),
                        cx,
                    )
                })?,
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    fn close_views(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.workspace
            .update(cx, |workspace, cx| {
                let open_views: Vec<_> = workspace
                    .items_of_type::<ChatView>(cx)
                    .filter(|view| view.read(cx).session().read(cx).metadata().id == id)
                    .collect();
                for view in open_views {
                    for pane in workspace.panes().to_vec() {
                        pane.update(cx, |pane, cx| {
                            if pane.index_for_item(&view).is_some() {
                                pane.close_item_by_id(
                                    view.entity_id(),
                                    SaveIntent::Skip,
                                    window,
                                    cx,
                                )
                                .detach_and_log_err(cx);
                            }
                        });
                    }
                }
            })
            .log_err();
    }

    fn confirm_delete(
        &mut self,
        id: SharedString,
        title: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let answer = window.prompt(
            PromptLevel::Warning,
            &t!("Delete \"{title}\"?", title = title),
            Some(&t!(
                "The chat and its history are removed from Crab. This can't be undone."
            )),
            &[
                PromptButton::new(t!("Delete")),
                PromptButton::cancel(t!("Cancel")),
            ],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await.ok() != Some(0) {
                return;
            }
            let removing = this
                .update_in(cx, |this, window, cx| {
                    this.close_views(&id, window, cx);
                    delete_chat(this.project.clone(), this.store.clone(), id.to_string(), cx)
                })
                .log_err();
            let Some(removing) = removing else {
                return;
            };
            let message = match removing.await {
                Ok(Some(WorktreeRemoval {
                    path,
                    outcome: RemovalOutcome::KeptUncommittedChanges,
                })) => Some(
                    t!(
                        "The chat's worktree at {path} was kept because it has uncommitted changes.",
                        path = path.display()
                    )
                    .to_string(),
                ),
                Ok(Some(WorktreeRemoval {
                    path,
                    outcome: RemovalOutcome::KeptNotCreatedByCrab,
                })) => Some(
                    t!(
                        "The chat's worktree at {path} was kept because Crab did not create it.",
                        path = path.display()
                    )
                    .to_string(),
                ),
                Ok(Some(WorktreeRemoval {
                    path,
                    outcome: RemovalOutcome::KeptIgnoredFiles,
                })) => Some(
                    t!(
                        "The chat's worktree at {path} was kept because it contains ignored files.",
                        path = path.display()
                    )
                    .to_string(),
                ),
                Ok(Some(WorktreeRemoval {
                    outcome: RemovalOutcome::Removed | RemovalOutcome::KeptInUse,
                    ..
                }) | None) => None,
                Err(error) => Some(
                    t!(
                        "Couldn't remove the chat's worktree: {error}",
                        error = format!("{error:#}")
                    )
                    .to_string(),
                ),
            };
            let Some(message) = message else {
                return;
            };
            this.update(cx, |this, cx| {
                this.workspace
                    .update(cx, |workspace, cx| {
                        workspace.show_toast(
                            Toast::new(NotificationId::unique::<AgentPanel>(), message).autohide(),
                            cx,
                        )
                    })
                    .log_err();
            })
            .log_err();
        })
        .detach();
    }

    fn start_rename(
        &mut self,
        target: Renaming,
        current: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let font_size = match target {
            Renaming::Chat(_) => ui(14.),
        };
        let editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_text_style_refinement(TextStyleRefinement {
                font_size: Some(font_size.into()),
                ..Default::default()
            });
            editor.set_text(current, window, cx);
            editor.select_all(&Default::default(), window, cx);
            editor
        });
        let subscription = cx.subscribe_in(
            &editor,
            window,
            |this, _, event: &EditorEvent, window, cx| {
                if matches!(event, EditorEvent::Blurred) {
                    this.finish_rename(true, window, cx);
                }
            },
        );
        window.focus(&editor.focus_handle(cx), cx);
        self.renaming = Some(RenameField {
            target,
            editor,
            _subscription: subscription,
        });
        cx.notify();
    }

    fn finish_rename(&mut self, save: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(field) = self.renaming.take() else {
            return;
        };
        if save {
            let text = field.editor.read(cx).text(cx);
            self.store.update(cx, |store, cx| match &field.target {
                Renaming::Chat(id) => store.rename_session(id, text, cx),
            });
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn show_row_menu(
        &mut self,
        session: &SessionSummary,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id: SharedString = session.id.clone().into();
        let title = session.title.clone();
        let pinned = session.pinned;
        let native_id = session.native_session_id.clone();
        let web_page = session.web_id.as_deref().and_then(web_url);
        let opens_in_terminal = session.kind == terminal_chats::KIND
            && native_id.is_some()
            && !session.busy
            && !session.in_terminal;
        let (working, has_agent) = (session.working, session.has_agent);
        // One that waits for an answer would wait unseen.
        let can_archive = session.archived || !session.busy;
        let archived = session.archived;
        let summary = session.clone();
        let workspace = self.workspace.clone();
        let panel = cx.entity().downgrade();
        let menu = ContextMenu::build(window, cx, move |menu, _, _| {
            let action = |panel: &WeakEntity<AgentPanel>,
                          handler: Box<
                dyn Fn(&mut AgentPanel, &mut Window, &mut Context<AgentPanel>),
            >| {
                let panel = panel.clone();
                move |window: &mut Window, cx: &mut App| {
                    panel
                        .update(cx, |panel, cx| handler(panel, window, cx))
                        .log_err();
                }
            };
            let pin_label = if pinned {
                tc!("chat", "Unpin")
            } else {
                tc!("chat", "Pin")
            };
            let menu = menu
                .entry(t!("Rename"), None, {
                    let (id, title) = (id.clone(), title.clone());
                    action(
                        &panel,
                        Box::new(move |panel, window, cx| {
                            panel.start_rename(
                                Renaming::Chat(id.clone()),
                                title.to_string(),
                                window,
                                cx,
                            )
                        }),
                    )
                })
                .entry(pin_label, None, {
                    let id = id.clone();
                    action(
                        &panel,
                        Box::new(move |panel, _, cx| {
                            panel
                                .store
                                .update(cx, |store, cx| store.set_pinned(&id, !pinned, cx))
                        }),
                    )
                })
                .entry(t!("Watch Live"), None, {
                    let chat = id.to_string();
                    move |window, cx| {
                        window.dispatch_action(
                            Box::new(crate::OpenChatLive { chat: chat.clone() }),
                            cx,
                        )
                    }
                })
                .when(opens_in_terminal, |menu| {
                    let (id, workspace) = (id.clone(), workspace.clone());
                    menu.entry(t!("Open in Terminal"), None, move |window, cx| {
                        workspace
                            .update(cx, |workspace, cx| {
                                terminal_chats::open_own(workspace, &id, window, cx)
                            })
                            .log_err();
                    })
                })
                .when_some(web_page, open_on_web)
                .separator()
                .when(working, |menu| {
                    let id = id.clone();
                    menu.entry(
                        t!("Stop"),
                        None,
                        action(
                            &panel,
                            Box::new(move |panel, _, cx| {
                                let session = panel.store.read(cx).live_session(&id);
                                if let Some(session) = session {
                                    session.update(cx, |session, cx| session.stop(cx));
                                }
                            }),
                        ),
                    )
                })
                .when(has_agent, |menu| {
                    let summary = summary.clone();
                    menu.entry(
                        t!("End Session"),
                        None,
                        action(
                            &panel,
                            Box::new(move |panel, window, cx| {
                                panel.end_chat(&summary, window, cx)
                            }),
                        ),
                    )
                })
                .when(can_archive, |menu| {
                    let id = id.clone();
                    menu.entry(
                        archive_label(archived),
                        None,
                        action(
                            &panel,
                            Box::new(move |panel, _, cx| {
                                panel
                                    .store
                                    .update(cx, |store, cx| store.set_archived(&id, !archived, cx))
                            }),
                        ),
                    )
                })
                .separator()
                .entry(t!("Fork Chat"), None, {
                    let id = id.clone();
                    action(
                        &panel,
                        Box::new(move |panel, window, cx| panel.fork(id.clone(), window, cx)),
                    )
                })
                .entry(t!("Fork Chat in New Worktree"), None, {
                    let id = id.clone();
                    action(
                        &panel,
                        Box::new(move |panel, window, cx| {
                            panel.fork_in_worktree(id.clone(), window, cx)
                        }),
                    )
                });
            let menu = match native_id.clone() {
                Some(native_id) => menu.entry(t!("Copy Agent Session ID"), None, move |_, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(native_id.clone()))
                }),
                None => menu,
            };
            menu.separator().entry(t!("Delete…"), None, {
                let (id, title) = (id.clone(), title.clone());
                action(
                    &panel,
                    Box::new(move |panel, window, cx| {
                        panel.confirm_delete(id.clone(), title.clone(), window, cx)
                    }),
                )
            })
        });
        self.show_menu(menu, position, window, cx);
    }

    /// The entries of a chat's menu that make sense for a session Crab does not run: its name and
    /// whether it is kept are up to the agent.
    fn show_outside_menu(
        &mut self,
        running: &RunningSession,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let panel = cx.entity().downgrade();
        let shown_in = terminal_chats::terminal_of(&self.workspace, running, cx)
            .map(|terminal| terminal.downgrade());
        let menu = ContextMenu::build(window, cx, |menu, _, _| {
            let entry = |menu: ContextMenu, label: SharedString, action: OutsideAction| {
                let (workspace, running) = (self.workspace.clone(), running.clone());
                menu.entry(label, None, move |window, cx| {
                    let running = running.clone();
                    workspace
                        .update(cx, |workspace, cx| {
                            open_outside(workspace, running, action, window, cx)
                        })
                        .log_err();
                })
            };
            let menu = entry(menu, t!("Open"), OutsideAction::Open);
            let menu = entry(menu, t!("Open in Side Panel"), OutsideAction::OpenInPanel);
            let menu = entry(menu, t!("Watch Live"), OutsideAction::WatchLive);
            // One that a terminal shows already must not be written from a second one.
            let menu = if let SessionProcess::Background(_) = &running.process {
                let (workspace, running) = (self.workspace.clone(), running.clone());
                menu.entry(t!("Open in Terminal"), None, move |window, cx| {
                    let SessionProcess::Background(id) = &running.process else {
                        return;
                    };
                    workspace
                        .update(cx, |workspace, cx| {
                            terminal_chats::open(
                                workspace,
                                TerminalChat::Background(id),
                                &running.title,
                                running.cwd.clone(),
                                window,
                                cx,
                            )
                        })
                        .log_err();
                })
            } else {
                menu.when_some(shown_in, |menu, terminal| {
                    let workspace = self.workspace.clone();
                    menu.entry(t!("Show Terminal"), None, move |window, cx| {
                        terminal_chats::show_terminal(&workspace, &terminal, window, cx)
                    })
                })
            };
            let page = running.web_id.as_deref().and_then(web_url);
            let menu = menu.when_some(page, open_on_web).separator();
            let is_service = running.process == SessionProcess::Service;
            let end_label = if is_service {
                t!("Stop")
            } else {
                t!("End Session")
            };
            let menu = menu.entry(end_label, None, {
                let running = running.clone();
                move |window, cx| {
                    panel
                        .update(cx, |panel, cx| panel.end_outside(&running, window, cx))
                        .log_err();
                }
            });
            let menu = entry(menu.separator(), t!("Fork Chat"), OutsideAction::Fork);
            let id = running.id.clone();
            menu.entry(t!("Copy Agent Session ID"), None, move |_, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(id.clone()))
            })
        });
        self.show_menu(menu, position, window, cx);
    }

    fn show_cloud_menu(
        &mut self,
        session: &CloudSession,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let panel = cx.entity().downgrade();
        let folder = chat_roots(&self.project, cx)
            .into_iter()
            .next()
            .filter(|_| !session.is_remote_control && !session.archived);
        let workspace = self.workspace.clone();
        let session = session.clone();
        let menu = ContextMenu::build(window, cx, move |menu, _, _| {
            let menu = menu.when_some(web_url(&session.id), open_on_web);
            let menu = menu.when_some(folder, |menu, folder| {
                let session = session.clone();
                menu.entry(t!("Open in Terminal"), None, move |window, cx| {
                    workspace
                        .update(cx, |workspace, cx| {
                            terminal_chats::open(
                                workspace,
                                TerminalChat::Cloud(&session.id),
                                &session.title,
                                folder.clone(),
                                window,
                                cx,
                            )
                        })
                        .log_err();
                })
            });
            let id = session.id.clone();
            menu.separator()
                .entry(archive_label(session.archived), None, move |window, cx| {
                    panel
                        .update(cx, |panel, cx| panel.archive_cloud(&session, window, cx))
                        .log_err();
                })
                .entry(t!("Copy Agent Session ID"), None, move |_, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(id.clone()))
                })
        });
        self.show_menu(menu, position, window, cx);
    }

    /// Does `action` once the user agreed to it.
    fn confirm(
        &self,
        question: SharedString,
        detail: SharedString,
        button: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
        action: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
    ) {
        let answer = window.prompt(
            PromptLevel::Warning,
            &question,
            Some(&detail),
            &[
                PromptButton::new(button),
                PromptButton::cancel(t!("Cancel")),
            ],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await.ok() == Some(0) {
                this.update(cx, action).log_err();
            }
        })
        .detach();
    }

    /// Says so when `task` fails.
    fn report_failure(&self, task: Task<Result<()>>, cx: &mut Context<Self>) {
        let workspace = self.workspace.clone();
        cx.spawn(async move |_, cx| {
            let Err(error) = task.await else {
                return;
            };
            let message = t!("That didn't work: {error}", error = format!("{error:#}"));
            workspace
                .update(cx, |workspace, cx| {
                    crate::workflow_run::show(workspace, message.to_string(), cx)
                })
                .log_err();
        })
        .detach();
    }

    fn end_chat(&mut self, chat: &SessionSummary, window: &mut Window, cx: &mut Context<Self>) {
        let id = chat.id.clone();
        let end = move |this: &mut Self, cx: &mut Context<Self>| {
            let session = this.store.read(cx).live_session(&id);
            if let Some(session) = session {
                session.update(cx, |session, cx| session.end_agent(cx));
            }
        };
        if !chat.busy {
            end(self, cx);
            return;
        }
        self.confirm(
            t!("End \"{title}\"?", title = chat.title),
            t!("What the agent is doing is cut off, and so are the tasks it left running in the background. The conversation stays, and your next message starts the agent again."),
            t!("End Session"),
            window,
            cx,
            end,
        );
    }

    fn end_outside(
        &mut self,
        running: &RunningSession,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ended = running.clone();
        let end = move |this: &mut Self, cx: &mut Context<Self>| {
            let ending = outside_sessions::end(&this.store, &ended, cx);
            this.report_failure(ending, cx);
        };
        if running.process == SessionProcess::Service {
            end(self, cx);
            return;
        }
        let detail = match running.state {
            RunningState::Idle => t!(
                "It is closed where it runs. The conversation is kept, and the agent can go on with it later."
            ),
            RunningState::Working | RunningState::Waiting { .. } => t!(
                "It is closed where it runs, and what it is doing is cut off. The conversation is kept, and the agent can go on with it later."
            ),
        };
        self.confirm(
            t!(
                "End \"{title}\"?",
                title = crate::session::display_title(&running.title)
            ),
            detail,
            t!("End Session"),
            window,
            cx,
            end,
        );
    }

    fn archive_cloud(
        &mut self,
        session: &CloudSession,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let archived = session.clone();
        let archive = move |this: &mut Self, cx: &mut Context<Self>| {
            let archiving =
                cloud_sessions::archive(&this.store, &archived, !archived.archived, cx);
            this.report_failure(archiving, cx);
        };
        if session.state == RunningState::Idle {
            archive(self, cx);
            return;
        }
        self.confirm(
            t!(
                "Archive \"{title}\"?",
                title = crate::session::display_title(&session.title)
            ),
            t!("It is still at work, which may be cut off."),
            t!("Archive"),
            window,
            cx,
            archive,
        );
    }

    fn show_menu(
        &mut self,
        menu: Entity<ContextMenu>,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dismiss = cx.subscribe_in(&menu, window, |this, _, _: &DismissEvent, _, cx| {
            this.row_menu = None;
            cx.notify();
        });
        window.focus(&menu.focus_handle(cx), cx);
        self.row_menu = Some(RowMenu {
            menu,
            position,
            _dismiss: dismiss,
        });
        cx.notify();
    }

    fn filter_menu(&self, cx: &Context<Self>) -> impl IntoElement {
        let store = self.store.clone();
        PopoverMenu::new("agent-panel-filter")
            .trigger(
                HeaderButton::new(
                    "agent-panel-filter-trigger",
                    IconName::Filter,
                    t!("Filter Chats"),
                )
                .in_use(self.store.read(cx).list_prefs().is_filtering()),
            )
            .anchor(gpui::Anchor::TopRight)
            .menu(move |window, cx| Some(build_filter_menu(store.clone(), window, cx)))
    }

    fn options_menu(&self) -> impl IntoElement {
        let store = self.store.clone();
        PopoverMenu::new("agent-panel-options")
            .trigger(HeaderButton::new(
                "agent-panel-options-trigger",
                IconName::Ellipsis,
                t!("Options"),
            ))
            .anchor(gpui::Anchor::TopRight)
            .menu(move |window, cx| Some(build_options_menu(store.clone(), window, cx)))
    }

    fn new_chat_menu(&self) -> impl IntoElement {
        let workspace = self.workspace.clone();
        PopoverMenu::new("agent-panel-new-chat")
            .trigger(HeaderButton::new(
                "agent-panel-new-chat-trigger",
                IconName::Plus,
                t!("New Chat"),
            ))
            .anchor(gpui::Anchor::TopRight)
            .menu(move |window, cx| {
                let workspace = workspace.clone();
                let agents = AgentChatSettings::get_global(cx).agents().to_vec();
                Some(ContextMenu::build(window, cx, move |menu, _, _| {
                    let menu = agents.into_iter().fold(menu, |menu, kind| {
                        let workspace = workspace.clone();
                        menu.entry(
                            kind.label(),
                            Some(new_chat_action(kind)),
                            move |window, cx| {
                                workspace
                                    .update(cx, |workspace, cx| {
                                        new_chat(workspace, kind, window, cx)
                                    })
                                    .log_err();
                            },
                        )
                    });
                    menu.separator().entry(
                        t!("Continue Saved Chat…"),
                        Some(ContinueSavedChat.boxed_clone()),
                        move |window, cx| {
                            workspace
                                .update(cx, |workspace, cx| {
                                    crate::saved_chats::toggle(workspace, window, cx)
                                })
                                .log_err();
                        },
                    )
                }))
            })
    }

    fn toggle_saved_messages(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.showing_saved = !self.showing_saved;
        let placeholder = if self.showing_saved {
            t!("Search saved messages…")
        } else {
            t!("Search chats…")
        };
        self.search.update(cx, |editor, cx| {
            editor.set_placeholder_text(&placeholder, window, cx)
        });
        cx.notify();
    }

    fn render_toolbar(&self, cx: &Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        v_flex()
            .flex_none()
            .child(
                h_flex()
                    .gap(px(4.))
                    .px(px(SPACE_SM))
                    .pt(px(8.))
                    .pb(px(4.))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .h(px(HEADER_CONTROL_SIZE))
                            .gap(px(SPACE_SM))
                            .px(px(SPACE_SM))
                            .text_size(ui(14.))
                            .text_color(colors.text)
                            .child(faded_label(
                                "agent-panel-title",
                                false,
                                if self.showing_saved {
                                    t!("Saved Messages")
                                } else {
                                    t!("Chats")
                                },
                            )),
                    )
                    .child(
                        HeaderButton::new(
                            "agent-panel-saved-messages",
                            IconName::Bookmark,
                            if self.showing_saved {
                                t!("Back to Chats")
                            } else {
                                t!("Saved Messages")
                            },
                        )
                        .toggle_state(self.showing_saved)
                        .on_click(
                            cx.listener(|this, _, window, cx| {
                                this.toggle_saved_messages(window, cx)
                            }),
                        ),
                    )
                    .when(!self.showing_saved, |this| {
                        this.child(self.filter_menu(cx)).child(self.options_menu())
                    })
                    .child(self.new_chat_menu()),
            )
            .child(
                div().px(px(SPACE_SM)).pb(px(4.)).child(
                    h_flex()
                        .gap(px(SPACE_SM))
                        .px(px(10.))
                        .py(px(6.))
                        .rounded(px(7.))
                        .bg(ink(0.04, cx))
                        .text_size(ui(14.))
                        .child(glyph(IconName::AgentMagnifer, 16., colors.text_muted))
                        .child(div().flex_1().min_w_0().child(self.search.clone())),
                ),
            )
    }

    fn render_empty_state(&self, cx: &Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let text = colors.text;
        let hover = colors.element_hover;
        let muted = colors.text_muted.opacity(0.75);
        let new_chat_row = |kind: AgentKind| {
            let workspace = self.workspace.clone();
            let group = SharedString::from(format!("agent-panel-empty-{}", kind.label()));
            h_flex()
                .id(group.clone())
                .group(group.clone())
                .h(px(36.))
                .gap(px(10.))
                .px(px(SPACE_SM))
                .rounded(px(6.))
                .text_size(ui(14.))
                .text_color(muted)
                .cursor_pointer()
                .hover(move |style| style.bg(hover).text_color(text))
                .on_click(move |_, window, cx| {
                    workspace
                        .update(cx, |workspace, cx| new_chat(workspace, kind, window, cx))
                        .log_err();
                })
                .child(
                    glyph(IconName::Plus, 14., muted)
                        .group_hover(group, move |style| style.text_color(text)),
                )
                .child(t!("New {agent} chat", agent = kind.label()))
        };
        v_flex()
            .px(px(SPACE_SM))
            .pt(px(LIST_PAD_TOP))
            .child(
                div()
                    .px(px(SPACE_SM))
                    .pb(px(SPACE_SM))
                    .text_size(ui(12.))
                    .text_color(text_faint(cx))
                    .child(t!("No chats in this project yet.")),
            )
            .child(
                v_flex().gap(px(LIST_GAP)).children(
                    AgentChatSettings::get_global(cx)
                        .agents()
                        .iter()
                        .map(|kind| new_chat_row(*kind)),
                ),
            )
    }

    fn active_chat_id(&self, cx: &App) -> Option<String> {
        let workspace = self.workspace.upgrade()?;
        let workspace = workspace.read(cx);
        let view = workspace
            .active_item(cx)
            .and_then(|item| item.downcast::<ChatView>())
            .or_else(|| crate::chat_panel::visible_chat(workspace, cx))?;
        let id = view.read(cx).session().read(cx).metadata().id.clone();
        Some(id)
    }

    fn rename_field(&self, editor: &Entity<Editor>, cx: &Context<Self>) -> AnyElement {
        div()
            .flex_1()
            .min_w_0()
            .h(px(21.))
            .my(px(-2.))
            .px(px(4.))
            .flex()
            .items_center()
            .rounded(px(4.))
            .border_1()
            .border_color(accent(cx))
            .bg(ink(0.03, cx))
            .text_color(cx.theme().colors().text)
            .cursor_text()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| {
                this.finish_rename(true, window, cx)
            }))
            .on_action(cx.listener(|this, _: &menu::Cancel, window, cx| {
                this.finish_rename(false, window, cx)
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .child(editor.clone()),
            )
            .into_any_element()
    }

    fn row_action(
        &self,
        session_id: &SharedString,
        action: RowAction,
        compact: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors();
        let text_muted = colors.text_muted;
        let (key, icon, text, show_label, icon_color) = match action {
            RowAction::Pin { pinned } => (
                "pin",
                IconName::AgentPin,
                if pinned {
                    tc!("chat", "Unpin")
                } else {
                    tc!("chat", "Pin")
                },
                false,
                if pinned { colors.text } else { text_muted },
            ),
        };
        let rest = wash(0.10, cx);
        let pressed = wash(0.18, cx);
        let id = session_id.clone();
        h_flex()
            .id(SharedString::from(format!(
                "agent-session-{key}-{session_id}"
            )))
            .flex_none()
            .h(px(18.))
            .gap(px(4.))
            .cursor_pointer()
            .map(|this| {
                if compact {
                    this.w(px(18.)).justify_center()
                } else {
                    this.px(px(4.))
                        .rounded(px(5.))
                        .bg(rest)
                        .hover(move |style| style.bg(pressed))
                }
            })
            .child(glyph(
                icon,
                if compact { HARNESS_ICON_SIZE } else { 11. },
                icon_color,
            ))
            .when(show_label, |this| {
                this.child(
                    div()
                        .text_size(ui(10.))
                        .text_color(text_muted)
                        .child(text.clone()),
                )
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.hovered_row = None;
                this.store.update(cx, |store, cx| match action {
                    RowAction::Pin { pinned } => store.set_pinned(&id, !pinned, cx),
                });
            }))
            .tooltip(Tooltip::text(text))
            .into_any_element()
    }

    fn render_session(
        &self,
        session: SessionSummary,
        nested: bool,
        now: i64,
        compact: bool,
        selected: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let id: SharedString = session.id.clone().into();
        let colors = cx.theme().colors();
        let text = colors.text;
        let subline = colors.text_muted.opacity(0.5);
        let time_color = colors.text_muted.opacity(0.8);
        let hovered = self.hovered_row.as_ref() == Some(&id);
        let status = RowStatus::of(&session);
        let status_color = status.color(cx);
        let time_ago: SharedString = format_time_ago(session.updated_at, now).into();
        let branch = session.branch.clone().map(SharedString::from);
        let changed_files = session
            .worktree
            .as_ref()
            .and_then(|worktree| self.changed_files.get(worktree).copied().flatten())
            .filter(|count| *count > 0);
        let row_height = row_height(compact, branch.is_some());
        let renaming = self.renaming.as_ref().filter(
            |field| matches!(&field.target, Renaming::Chat(renaming_id) if *renaming_id == id),
        );
        let title = session.title.clone();
        let menu_session = session.clone();
        let status_glyph = || -> AnyElement {
            match status {
                RowStatus::Working => {
                    mini_spinner(format!("agent-session-working-{id}").into(), cx)
                        .into_any_element()
                }
                RowStatus::Done => {
                    glyph(IconName::AgentCheck, 11., status_color).into_any_element()
                }
                _ => div()
                    .size(px(6.))
                    .flex_none()
                    .rounded_full()
                    .bg(status_color)
                    .into_any_element(),
            }
        };
        let compact_status = compact.then(|| {
            div()
                .size(px(HARNESS_ICON_SIZE))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .child(status_glyph())
        });
        let corner_body: AnyElement = if hovered {
            h_flex()
                .gap(px(4.))
                .when(!compact, |this| this.mr(px(-4.)))
                .child(self.row_action(
                    &id,
                    RowAction::Pin {
                        pinned: session.pinned,
                    },
                    compact,
                    cx,
                ))
                .into_any_element()
        } else {
            match status.label() {
                Some(label) => h_flex()
                    .gap(px(4.))
                    .child(status_glyph())
                    .child(
                        div()
                            .text_size(ui(10.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(status_color)
                            .child(label),
                    )
                    .into_any_element(),
                None => div()
                    .text_size(ui(10.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(time_color)
                    .child(time_ago.clone())
                    .into_any_element(),
            }
        };
        let mut corner = Some(
            div()
                .flex_none()
                .h(px(14.))
                .flex()
                .items_center()
                .text_color(subline)
                .child(corner_body),
        );
        let harness_icon = match session.kind {
            AgentKind::Claude => IconName::AgentClaude,
            AgentKind::Codex => IconName::AgentCodex,
            AgentKind::Opencode => IconName::AgentOpencode,
        };
        let harness_tint: Option<Hsla> = match session.kind {
            AgentKind::Claude => Some(rgb(CLAUDE_BRAND).into()),
            AgentKind::Codex | AgentKind::Opencode => None,
        };
        let title_content = match renaming {
            Some(field) => self.rename_field(&field.editor, cx),
            None => faded_label(
                SharedString::from(format!("agent-session-title-{id}")),
                true,
                div().text_size(ui(14.)).line_height(ui(18.)).child(title),
            )
            .into_any_element(),
        };
        let hover_bg = if selected {
            selected_row(cx)
        } else {
            colors.element_hover
        };
        let row = div()
            .id(SharedString::from(format!("agent-session-row-{id}")))
            .h(ui(row_height))
            .flex()
            .flex_col()
            .gap(px(2.))
            .rounded(px(8.))
            .px(px(SPACE_SM))
            .py(px(6.))
            .text_color(text)
            .when(selected, |this| this.bg(selected_row(cx)))
            .hover(move |style| style.bg(hover_bg))
            .cursor_pointer()
            .on_hover(cx.listener({
                let id = id.clone();
                move |this, hovered: &bool, _, cx| {
                    if *hovered {
                        if this.hovered_row.as_ref() != Some(&id) {
                            this.hovered_row = Some(id.clone());
                            cx.notify();
                        }
                    } else if this.hovered_row.as_ref() == Some(&id) {
                        this.hovered_row = None;
                        cx.notify();
                    }
                }
            }))
            .on_click(cx.listener({
                let id = id.clone();
                move |this, _, window, cx| this.open_session(id.clone(), window, cx)
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.show_row_menu(&menu_session, event.position, window, cx)
                }),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap(px(if compact { 4. } else { SPACE_SM }))
                    .children(compact_status)
                    .child(glyph(
                        harness_icon,
                        HARNESS_ICON_SIZE,
                        harness_tint.map_or(colors.text_muted, |tint| tint.opacity(0.8)),
                    ))
                    .child(title_content)
                    .when(session.in_terminal, |this| {
                        this.child(
                            div()
                                .id(SharedString::from(format!("agent-in-terminal-{}", session.id)))
                                .flex_none()
                                .child(glyph(
                                    IconName::Terminal,
                                    HARNESS_ICON_SIZE,
                                    cx.theme().status().warning,
                                ))
                                .tooltip(Tooltip::text(t!("Open in a terminal"))),
                        )
                    })
                    .when(session.web_id.is_some(), |this| {
                        this.child(remote_mark(&session.id, cx))
                    })
                    .when(!compact || hovered, |this| this.children(corner.take()))
                    .when(compact, |this| {
                        this.child(
                            div()
                                .w(ui(COMPACT_TIME_WIDTH))
                                .flex_none()
                                .whitespace_nowrap()
                                .text_right()
                                .text_size(ui(12.))
                                .text_color(time_color)
                                .child(time_ago.clone()),
                        )
                    }),
            )
            .when_some(branch.filter(|_| !compact), |this, branch| {
                this.child(
                    h_flex()
                        .w_full()
                        .gap(px(4.))
                        .child(glyph(IconName::AgentGitBranch, 11., subline))
                        .child(faded_label(
                            SharedString::from(format!("agent-session-branch-{id}")),
                            false,
                            div()
                                .text_size(ui(12.))
                                .line_height(ui(16.))
                                .text_color(subline)
                                .child(branch),
                        ))
                        .child(div().flex_1().min_w_0())
                        .when_some(changed_files, |this, count| {
                            this.child(
                                div()
                                    .flex_none()
                                    .whitespace_nowrap()
                                    .text_size(ui(12.))
                                    .text_color(subline)
                                    .child(t!("{count} changed", count = count).to_string()),
                            )
                        }),
                )
            });
        if nested {
            div()
                .pl(px(HARNESS_ICON_SIZE + SPACE_SM))
                .child(row)
                .into_any_element()
        } else {
            row.into_any_element()
        }
    }

    fn section_header(
        &self,
        key: SharedString,
        label: SharedString,
        collapsed: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors();
        let faint = colors.text_muted.opacity(0.5);
        let label_element = faded_label(
            SharedString::from(format!("{key}-label")),
            false,
            div()
                .text_size(ui(14.))
                .text_color(colors.text_muted)
                .child(label),
        );
        h_flex()
            .id(key.clone())
            .h(px(DISCLOSURE_HEADER_HEIGHT))
            .px(px(SPACE_SM))
            .gap(px(SPACE_SM))
            .cursor_pointer()
            .child(label_element)
            .child(div().flex_1())
            .child(disclosure_chevron(!collapsed, faint))
            .on_click(cx.listener({
                let key = key.to_string();
                move |this, _, _, cx| {
                    let key = key.clone();
                    this.store.update(cx, |store, cx| {
                        store.update_list_prefs(
                            |prefs| {
                                if let Some(position) =
                                    prefs.collapsed_sections.iter().position(|id| *id == key)
                                {
                                    prefs.collapsed_sections.remove(position);
                                } else {
                                    prefs.collapsed_sections.push(key);
                                }
                            },
                            cx,
                        )
                    })
                }
            }))
            .into_any_element()
    }

    fn matches_search(session: &SessionSummary, query: &str) -> bool {
        if query.is_empty() {
            return true;
        }
        let project = session
            .project_root
            .file_name()
            .map(|name| name.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        session.title.to_lowercase().contains(query)
            || project.contains(query)
            || session
                .branch
                .as_ref()
                .is_some_and(|branch| branch.to_lowercase().contains(query))
    }

    fn outside_sessions(&self, cx: &App) -> Vec<RunningSession> {
        let query = self.search.read(cx).text(cx).trim().to_lowercase();
        let mut sessions = self
            .store
            .read(cx)
            .outside_sessions_in(&chat_roots(&self.project, cx), cx);
        sessions.retain(|session| query.is_empty() || session.title.to_lowercase().contains(&query));
        sessions
    }

    /// The sessions running outside Crab, under a heading of their own and each with a dashed
    /// border and a terminal, so none is taken for a chat of Crab.
    fn render_outside_sessions(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let sessions = self.outside_sessions(cx);
        let shown = self.workspace.upgrade().and_then(|workspace| {
            let workspace = workspace.read(cx);
            let view = workspace
                .active_item(cx)
                .and_then(|item| item.downcast::<ChatView>())
                .or_else(|| crate::chat_panel::visible_chat(workspace, cx))?;
            Some(view.read(cx).session().read(cx).outside()?.id.clone())
        });
        self.render_elsewhere(OUTSIDE_KEY, t!("Running outside"), sessions, cx, |session| {
            let selected = shown.as_ref() == Some(&session.id);
            self.render_outside_session(session, selected, cx)
        })
    }

    /// The owners and names of the project's repositories.
    fn repositories(&self, cx: &App) -> Vec<(String, String)> {
        self.project
            .read(cx)
            .repositories(cx)
            .values()
            .filter_map(|repository| {
                cloud_sessions::repository_of(repository.read(cx).remote_origin_url.as_deref()?)
            })
            .collect()
    }

    fn render_cloud_sessions(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let query = self.search.read(cx).text(cx).trim().to_lowercase();
        let mut sessions =
            cloud_sessions::listed(self.store.read(cx), &self.repositories(cx), cx);
        sessions.retain(|session| {
            query.is_empty()
                || session.title.to_lowercase().contains(&query)
                || session
                    .branch
                    .as_ref()
                    .is_some_and(|branch| branch.to_lowercase().contains(&query))
        });
        self.render_elsewhere(CLOUD_KEY, t!("On claude.ai"), sessions, cx, |session| {
            self.render_cloud_session(session, cx)
        })
    }

    /// A section of sessions that are not Crab's; `None` when there are none.
    fn render_elsewhere<T>(
        &self,
        key: &'static str,
        label: SharedString,
        sessions: Vec<T>,
        cx: &Context<Self>,
        render: impl Fn(T) -> AnyElement,
    ) -> Option<AnyElement> {
        if sessions.is_empty() {
            return None;
        }
        let collapsed = self
            .store
            .read(cx)
            .list_prefs()
            .collapsed_sections
            .iter()
            .any(|collapsed| collapsed == key);
        let label = disclosure_label(&label, collapsed, sessions.len());
        let header = self.section_header(key.into(), label, collapsed, cx);
        let rows = sessions.into_iter().filter(|_| !collapsed).map(render);
        Some(
            v_flex()
                .debug_selector(move || format!("agent-{key}-sessions"))
                .w_full()
                .pt(px(SECTION_GAP))
                .child(header)
                .child(
                    v_flex()
                        .w_full()
                        .pt(px(DISCLOSURE_BODY_INSET))
                        .gap(px(SPACE_SM / 2.))
                        .children(rows),
                )
                .into_any_element(),
        )
    }

    fn render_outside_session(
        &self,
        session: RunningSession,
        selected: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let folder = project_name(&session.cwd);
        let place = outside_sessions::place(&session);
        let menu_session = session.clone();
        elsewhere_row(
            ElsewhereRow {
                id: session.id.clone().into(),
                title: &session.title,
                icon: glyph(
                    IconName::Terminal,
                    HARNESS_ICON_SIZE,
                    cx.theme().status().warning,
                ),
                state: &session.state,
                idle: t!("Idle"),
                is_remote: session.web_id.is_some(),
                subline: format!("{place} · {folder}"),
                selected,
            },
            cx,
        )
        .tooltip(Tooltip::text(t!(
            "Runs outside. Click to read along, and to continue it here."
        )))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                this.show_outside_menu(&menu_session, event.position, window, cx)
            }),
        )
        .on_click(cx.listener(move |this, _, window, cx| {
            let workspace = this.workspace.clone();
            let session = session.clone();
            window.defer(cx, move |window, cx| {
                workspace
                    .update(cx, |workspace, cx| {
                        open_outside(workspace, session, OutsideAction::Open, window, cx)
                    })
                    .log_err();
            });
        }))
        .into_any_element()
    }

    fn render_cloud_session(&self, session: CloudSession, cx: &Context<Self>) -> AnyElement {
        let mut subline = cloud_sessions::place(&session).to_string();
        let repository = session.repository.as_ref().map(|(_, name)| name);
        for part in repository.into_iter().chain(&session.branch) {
            subline.push_str(" · ");
            subline.push_str(part);
        }
        let idle = if session.archived {
            t!("Archived")
        } else {
            let now = OffsetDateTime::now_utc().unix_timestamp();
            format_time_ago(session.updated_at, now).into()
        };
        let row = elsewhere_row(
            ElsewhereRow {
                id: session.id.clone().into(),
                title: &session.title,
                icon: glyph(
                    IconName::Cloud,
                    HARNESS_ICON_SIZE,
                    rgb(CLAUDE_BRAND).into(),
                ),
                state: &session.state,
                idle,
                is_remote: session.is_remote_control && session.is_connected,
                subline,
                selected: false,
            },
            cx,
        );
        let said = session.detail.clone().unwrap_or_else(|| session.title.clone());
        let page = web_url(&session.id);
        row.tooltip(move |_, cx| {
                Tooltip::with_meta(said.clone(), None, t!("Click to open it on claude.ai."), cx)
            })
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.show_cloud_menu(&session, event.position, window, cx)
                }),
            )
            .when_some(page, |this, page| {
                this.on_click(move |_, _, cx| cx.open_url(&page))
            })
            .into_any_element()
    }

    fn render_list(&self, cx: &Context<Self>) -> ChatList {
        let roots = chat_roots(&self.project, cx);
        let store = self.store.read(cx);
        let prefs = store.list_prefs().clone();
        let query = self.search.read(cx).text(cx).trim().to_lowercase();
        let searching = !query.is_empty() || prefs.is_filtering();
        let sessions: Vec<SessionSummary> = store
            .listed_sessions_in(&roots, cx)
            .into_iter()
            .filter(|session| Self::matches_search(session, &query))
            .filter(|session| {
                prefs.admits(
                    session.kind,
                    session.working,
                    session.needs_input,
                    session.archived,
                )
            })
            .collect();
        let layout = layout_list(&sessions, &prefs, searching);
        let rendered_rows: HashSet<String> = layout
            .active
            .iter()
            .flat_map(|group| group.rows.iter().map(|row| row.session.id.clone()))
            .collect();
        let row_context = RowContext {
            now: OffsetDateTime::now_utc().unix_timestamp(),
            compact: prefs.compact_rows,
            active_id: self.active_chat_id(cx),
        };
        let active = layout
            .active
            .into_iter()
            .enumerate()
            .map(|(index, group)| self.render_group(group, index > 0, &row_context, cx))
            .collect();
        ChatList {
            active,
            searching,
            rendered_rows,
        }
    }

    fn render_group(
        &self,
        group: ListGroup,
        follows_group: bool,
        row_context: &RowContext,
        cx: &Context<Self>,
    ) -> AnyElement {
        let collapsed = group.collapsed;
        let (key, label, top_gap): (SharedString, SharedString, bool) = match &group.kind {
            GroupKind::Pinned => (
                PINNED_KEY.into(),
                disclosure_label(&t!("Pinned"), collapsed, group.total),
                false,
            ),
            GroupKind::Project(project) => (
                project_key(project).into(),
                disclosure_label(&project_name(project), collapsed, group.total),
                true,
            ),
            GroupKind::Chats => (
                CHATS_KEY.into(),
                disclosure_label(&t!("Chats"), collapsed, group.total),
                follows_group,
            ),
        };
        let header = self.section_header(key.clone(), label, collapsed, cx);
        let body: Vec<AnyElement> = group
            .rows
            .iter()
            .map(|row| {
                let selected = row_context.active_id.as_deref() == Some(row.session.id.as_str());
                self.render_session(
                    row.session.clone(),
                    row.nested,
                    row_context.now,
                    row_context.compact,
                    selected,
                    cx,
                )
            })
            .collect();
        let section = v_flex()
            .id(SharedString::from(format!("{key}-section")))
            .w_full()
            .rounded(px(8.))
            .child(header)
            .when(!body.is_empty(), |this| {
                this.child(
                    v_flex()
                        .w_full()
                        .pt(px(DISCLOSURE_BODY_INSET))
                        .gap(px(LIST_GAP))
                        .children(body),
                )
            });
        div()
            .w_full()
            .when(top_gap, |this| this.pt(px(SECTION_GAP)))
            .child(section)
            .into_any_element()
    }
}

fn archive_label(archived: bool) -> SharedString {
    if archived {
        t!("Take Out of Archive")
    } else {
        t!("Archive")
    }
}

fn open_on_web(menu: ContextMenu, page: String) -> ContextMenu {
    menu.entry(t!("Open in Web"), None, move |_, cx| cx.open_url(&page))
}

/// The mark of a session that has Remote Control on.
fn remote_mark(id: &str, cx: &App) -> impl IntoElement {
    div()
        .id(SharedString::from(format!("agent-remote-{id}")))
        .debug_selector({
            let id = id.to_string();
            move || format!("agent-remote-{id}")
        })
        .flex_none()
        .child(glyph(
            IconName::RemoteControl,
            HARNESS_ICON_SIZE,
            accent(cx),
        ))
        .tooltip(Tooltip::text(t!(
            "Remote Control is on: this session can also be used on claude.ai."
        )))
}

/// A session that is not Crab's, which its dashed border shows.
struct ElsewhereRow<'a> {
    id: SharedString,
    title: &'a str,
    icon: Svg,
    state: &'a RunningState,
    /// What is said of its state while it does nothing.
    idle: SharedString,
    is_remote: bool,
    subline: String,
    selected: bool,
}

fn elsewhere_row(row: ElsewhereRow, cx: &App) -> gpui::Stateful<gpui::Div> {
    let colors = cx.theme().colors();
    let (state, state_color) = match row.state {
        RunningState::Working => (t!("Working"), accent(cx)),
        RunningState::Waiting { .. } => (t!("Needs input"), cx.theme().status().warning),
        RunningState::Idle => (row.idle, colors.text_muted.opacity(0.8)),
    };
    let id = row.id;
    let hover = colors.element_hover;
    div()
        .id(SharedString::from(format!("agent-outside-row-{id}")))
        .debug_selector({
            let id = id.clone();
            move || format!("agent-outside-{id}")
        })
        .w_full()
        .flex()
        .flex_col()
        .gap(px(2.))
        .rounded(px(8.))
        .border_1()
        .border_dashed()
        .border_color(colors.border)
        .px(px(SPACE_SM))
        .py(px(6.))
        .cursor_pointer()
        .when(row.selected, |this| this.bg(selected_row(cx)))
        .hover(move |style| style.bg(hover))
        .child(
            h_flex()
                .w_full()
                .gap(px(SPACE_SM))
                .child(row.icon)
                .child(faded_label(
                    SharedString::from(format!("agent-outside-title-{id}")),
                    true,
                    div()
                        .text_size(ui(14.))
                        .line_height(ui(18.))
                        .text_color(colors.text)
                        .child(crate::session::display_title(row.title)),
                ))
                .when(row.is_remote, |this| this.child(remote_mark(&id, cx)))
                .child(
                    h_flex()
                        .flex_none()
                        .gap(px(4.))
                        .text_size(ui(10.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(state_color)
                        .when(*row.state == RunningState::Working, |this| {
                            this.child(mini_spinner(
                                format!("agent-outside-working-{id}").into(),
                                cx,
                            ))
                        })
                        .child(state),
                ),
        )
        .child(
            div()
                .text_size(ui(12.))
                .line_height(ui(16.))
                .text_color(colors.text_muted.opacity(0.7))
                .truncate()
                .child(row.subline),
        )
}

struct ChatList {
    active: Vec<AnyElement>,
    searching: bool,
    rendered_rows: HashSet<String>,
}

struct RowContext {
    now: i64,
    compact: bool,
    active_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
enum GroupKind {
    Pinned,
    Project(PathBuf),
    Chats,
}

struct ListGroup<'a> {
    kind: GroupKind,
    total: usize,
    collapsed: bool,
    rows: Vec<ListRow<'a>>,
}

struct ListRow<'a> {
    session: &'a SessionSummary,
    nested: bool,
}

struct ListLayout<'a> {
    active: Vec<ListGroup<'a>>,
}

fn needs_attention(session: &SessionSummary) -> bool {
    session.working || session.needs_input || session.unseen
}

fn layout_list<'a>(
    sessions: &'a [SessionSummary],
    prefs: &ChatListPrefs,
    searching: bool,
) -> ListLayout<'a> {
    let is_collapsed = |key: &str| prefs.collapsed_sections.iter().any(|id| id == key);
    let children_of = |parent: &SessionSummary| -> Vec<&'a SessionSummary> {
        sessions
            .iter()
            .filter(|session| {
                session.side_chat && session.parent_id.as_deref() == Some(parent.id.as_str())
            })
            .collect()
    };
    let is_top_level = |session: &SessionSummary| {
        !(session.side_chat
            && session
                .parent_id
                .as_ref()
                .is_some_and(|parent| sessions.iter().any(|other| other.id == *parent)))
    };
    let group = |kind: GroupKind, members: &[&'a SessionSummary], collapsed: bool| {
        let collapsed = collapsed && !searching;
        let mut rows = Vec::new();
        for &session in members {
            let mut children = children_of(session);
            if collapsed {
                children.retain(|child| needs_attention(child));
                if !needs_attention(session) && children.is_empty() {
                    continue;
                }
            }
            rows.push(ListRow {
                session,
                nested: false,
            });
            rows.extend(children.into_iter().map(|session| ListRow {
                session,
                nested: true,
            }));
        }
        ListGroup {
            kind,
            total: members.len(),
            collapsed,
            rows,
        }
    };
    let live: Vec<&SessionSummary> = sessions
        .iter()
        .filter(|session| is_top_level(session))
        .collect();
    let mut active = Vec::new();
    let pinned: Vec<&SessionSummary> = live
        .iter()
        .copied()
        .filter(|session| session.pinned)
        .collect();
    if !pinned.is_empty() {
        active.push(group(GroupKind::Pinned, &pinned, is_collapsed(PINNED_KEY)));
    }
    let rest: Vec<&SessionSummary> = live
        .iter()
        .copied()
        .filter(|session| !session.pinned)
        .collect();
    if prefs.group_by_project && !rest.is_empty() {
        let mut projects: Vec<&Path> = Vec::new();
        for session in &rest {
            if !projects.contains(&session.project_root.as_path()) {
                projects.push(&session.project_root);
            }
        }
        for project in projects {
            let members: Vec<&SessionSummary> = rest
                .iter()
                .copied()
                .filter(|session| session.project_root == project)
                .collect();
            active.push(group(
                GroupKind::Project(project.to_path_buf()),
                &members,
                is_collapsed(&project_key(project)),
            ));
        }
    } else if !rest.is_empty() {
        active.push(group(GroupKind::Chats, &rest, is_collapsed(CHATS_KEY)));
    }
    ListLayout { active }
}

const PINNED_KEY: &str = "agent-pinned";
const CHATS_KEY: &str = "agent-chats";

fn project_key(project: &Path) -> String {
    format!("agent-project:{}", project.to_string_lossy())
}

fn disclosure_label(label: &str, collapsed: bool, count: usize) -> SharedString {
    if collapsed {
        t!("{label} ({count})", label = label, count = count)
    } else {
        SharedString::from(label.to_string())
    }
}

fn disclosure_chevron(open: bool, color: Hsla) -> impl IntoElement {
    div().flex_none().size(px(12.)).child(
        glyph(IconName::AgentArrowRight, 12., color).with_transformation(Transformation::rotate(
            percentage(if open { 0.25 } else { 0. }),
        )),
    )
}

pub(crate) fn glyph(icon: IconName, size: f32, color: Hsla) -> Svg {
    svg()
        .path(icon.path())
        .size(px(size))
        .flex_none()
        .text_color(color)
}

fn row_height(compact: bool, shows_branch: bool) -> f32 {
    if shows_branch && !compact { 48. } else { 30. }
}

pub(crate) fn format_time_ago(then: i64, now: i64) -> String {
    let seconds = (now - then).max(0);
    if seconds < 60 {
        return t!("now").to_string();
    }
    let minutes = seconds / 60;
    if minutes < 60 {
        return t!("{count}m", count = minutes).to_string();
    }
    let hours = minutes / 60;
    if hours < 24 {
        return t!("{count}h", count = hours).to_string();
    }
    let days = hours / 24;
    if days < 7 {
        return t!("{count}d", count = days).to_string();
    }
    if days < 30 {
        return t!("{count}w", count = days / 7).to_string();
    }
    if days < 365 {
        return t!("{count}mo", count = days / 30).to_string();
    }
    t!("{count}y", count = days / 365).to_string()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RowStatus {
    Working,
    Input,
    Failed,
    Done,
    Idle,
}

impl RowStatus {
    fn of(session: &SessionSummary) -> Self {
        if session.needs_input {
            Self::Input
        } else if session.working {
            Self::Working
        } else {
            match (session.outcome, session.unseen) {
                (Some(ChatOutcome::Errored), _) => Self::Failed,
                (Some(ChatOutcome::Completed), true) => Self::Done,
                _ => Self::Idle,
            }
        }
    }

    fn label(self) -> Option<SharedString> {
        match self {
            Self::Working => Some(t!("Working")),
            Self::Input => Some(t!("Input")),
            Self::Failed => Some(t!("Failed")),
            Self::Done => Some(t!("Done")),
            Self::Idle => None,
        }
    }

    fn color(self, cx: &App) -> Hsla {
        let status = cx.theme().status();
        match self {
            Self::Working => accent(cx).opacity(0.55),
            Self::Input => accent(cx).opacity(0.6),
            Self::Failed => status.error.opacity(0.65),
            Self::Done => status.success.opacity(0.9),
            Self::Idle => ink(0.14, cx),
        }
    }
}

#[derive(Clone, Copy)]
enum RowAction {
    Pin { pinned: bool },
}

fn glyph_rows(cx: &App) -> [Hsla; 3] {
    let primary = accent(cx);
    let mut light = primary;
    let mut deep = primary;
    if cx.theme().appearance.is_light() {
        light.l = (light.l + 0.11).min(0.76);
        light.s *= 0.78;
        deep.l = (deep.l - 0.09).max(0.22);
    } else {
        light.l = (light.l + 0.14).min(0.90);
        light.s *= 0.72;
        deep.l = (deep.l - 0.08).max(0.);
    }
    [light, primary, deep]
}

fn spinner_opacity(phase: f32) -> f32 {
    let phase = phase.rem_euclid(1.0);
    if phase < 0.45 {
        1.0 + (SPINNER_DIM - 1.0) * (phase / 0.45)
    } else if phase < 0.92 {
        SPINNER_DIM
    } else {
        SPINNER_DIM + (1.0 - SPINNER_DIM) * ((phase - 0.92) / 0.08)
    }
}

pub(crate) fn mini_spinner(id: SharedString, cx: &App) -> impl IntoElement {
    let ring_length = (SPINNER_RING.len() * 2) as f32;
    v_flex().flex_none().gap(px(SPINNER_CELL / 2.)).children(
        SPINNER_RING
            .iter()
            .zip(glyph_rows(cx))
            .enumerate()
            .map(move |(row, (ring, tint))| {
                let id = id.clone();
                h_flex()
                    .gap(px(SPINNER_CELL / 2.))
                    .children(ring.iter().enumerate().map(move |(column, position)| {
                        let phase = position / ring_length;
                        div()
                            .size(px(SPINNER_CELL))
                            .rounded(px(SPINNER_CELL / 2.))
                            .bg(tint)
                            .with_animation(
                                ElementId::Name(format!("{id}-{row}-{column}").into()),
                                Animation::new(SPINNER_PERIOD).repeat(),
                                move |cell, delta| cell.opacity(spinner_opacity(delta + phase)),
                            )
                    }))
            }),
    )
}

thread_local! {
    static LIST_FADE: Cell<Option<EdgeFade>> = const { Cell::new(None) };
}

enum FadeTarget {
    Label,
    List,
}

struct EdgeFaded {
    child: AnyElement,
    scroll: ScrollHandle,
    target: FadeTarget,
}

fn faded_label(id: impl Into<ElementId>, fill: bool, label: impl IntoElement) -> EdgeFaded {
    let scroll = ScrollHandle::new();
    EdgeFaded {
        child: div()
            .id(id)
            .when(fill, |this| this.flex_1())
            .min_w_0()
            .overflow_hidden()
            .track_scroll(&scroll)
            .flex()
            .child(div().flex_none().whitespace_nowrap().child(label))
            .into_any_element(),
        scroll,
        target: FadeTarget::Label,
    }
}

fn faded_list(scroll: &ScrollHandle, list: impl IntoElement) -> EdgeFaded {
    EdgeFaded {
        child: list.into_any_element(),
        scroll: scroll.clone(),
        target: FadeTarget::List,
    }
}

impl EdgeFaded {
    fn fade(&self, bounds: Bounds<Pixels>) -> Option<EdgeFade> {
        let unfaded = EdgeFade {
            bounds,
            band: px(LABEL_FADE_BAND),
            band_top: None,
            band_bottom: None,
            band_left: None,
            band_right: None,
            top: false,
            bottom: false,
            left: false,
            right: false,
        };
        match self.target {
            FadeTarget::Label => {
                if self.scroll.max_offset().x <= px(0.5) {
                    return None;
                }
                Some(match LIST_FADE.with(Cell::get) {
                    Some(list) => EdgeFade {
                        bounds: Bounds::from_corners(
                            point(bounds.left(), list.bounds.top()),
                            point(bounds.right(), list.bounds.bottom()),
                        ),
                        band: list.band,
                        band_right: Some(px(LABEL_FADE_BAND)),
                        top: list.top,
                        bottom: list.bottom,
                        right: true,
                        ..unfaded
                    },
                    None => EdgeFade {
                        right: true,
                        ..unfaded
                    },
                })
            }
            FadeTarget::List => {
                let offset = self.scroll.offset().y;
                let top = offset < px(-0.5);
                let bottom = offset > -self.scroll.max_offset().y + px(0.5);
                (top || bottom).then_some(EdgeFade {
                    band: px(LIST_FADE_BAND),
                    top,
                    bottom,
                    ..unfaded
                })
            }
        }
    }
}

impl Element for EdgeFaded {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        _prepaint: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let fade = self.fade(bounds);
        match self.target {
            FadeTarget::Label => window.with_edge_fade(fade, |window| self.child.paint(window, cx)),
            FadeTarget::List => {
                let previous = LIST_FADE.with(|cell| cell.replace(fade));
                window.with_edge_fade(fade, |window| self.child.paint(window, cx));
                LIST_FADE.with(|cell| cell.set(previous));
            }
        }
    }
}

impl IntoElement for EdgeFaded {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

#[derive(IntoElement)]
pub(crate) struct HeaderButton {
    id: ElementId,
    icon: IconName,
    tooltip: SharedString,
    open: bool,
    in_use: bool,
    on_click: Option<Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>>,
}

impl HeaderButton {
    pub(crate) fn new(
        id: impl Into<ElementId>,
        icon: IconName,
        tooltip: impl Into<SharedString>,
    ) -> Self {
        Self {
            id: id.into(),
            icon,
            tooltip: tooltip.into(),
            open: false,
            in_use: false,
            on_click: None,
        }
    }

    /// Whether what its menu sets is in effect. The menu itself sets whether it is open.
    fn in_use(mut self, in_use: bool) -> Self {
        self.in_use = in_use;
        self
    }
}

impl Clickable for HeaderButton {
    fn on_click(mut self, handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }

    fn cursor_style(self, _: CursorStyle) -> Self {
        self
    }
}

impl Toggleable for HeaderButton {
    fn toggle_state(mut self, selected: bool) -> Self {
        self.open = selected;
        self
    }
}

impl RenderOnce for HeaderButton {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.theme().colors();
        let hover = colors.element_hover;
        let color = if self.in_use {
            accent(cx)
        } else {
            colors.text_muted.opacity(0.8)
        };
        div()
            .id(self.id)
            .size(px(HEADER_CONTROL_SIZE))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(8.))
            .cursor_pointer()
            .when(self.open, |this| this.bg(hover))
            .hover(move |style| style.bg(hover))
            .tooltip(Tooltip::text(self.tooltip))
            .when_some(self.on_click, |this, on_click| {
                this.on_click(move |event, window, cx| on_click(event, window, cx))
            })
            .child(glyph(self.icon, 16., color))
    }
}

/// What the chat list shows, for its options button and a right click beside the chats.
fn build_options_menu(
    store: Entity<AgentStore>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ContextMenu> {
    let settings = AgentChatSettings::get_global(cx);
    let shown = settings.show_outside_sessions;
    let shows_cloud = settings.show_cloud_sessions;
    let has_cloud = settings.agents().contains(&AgentKind::Claude);
    ContextMenu::build(window, cx, move |menu, _, _| {
        menu.toggleable_entry(
            t!("Show Sessions Outside Crab"),
            shown,
            IconPosition::Start,
            None,
            {
                let store = store.clone();
                move |_, cx| {
                    settings::update_settings_file(<dyn Fs>::global(cx), cx, move |content, _| {
                        content
                            .agent_chat
                            .get_or_insert_default()
                            .show_outside_sessions = Some(!shown);
                    });
                    if !shown {
                        outside_sessions::refresh_all(&store, cx);
                    }
                }
            },
        )
        .when(has_cloud, |menu| {
            menu.toggleable_entry(
                t!("Show Cloud Sessions"),
                shows_cloud,
                IconPosition::Start,
                None,
                move |_, cx| {
                    settings::update_settings_file(<dyn Fs>::global(cx), cx, move |content, _| {
                        content
                            .agent_chat
                            .get_or_insert_default()
                            .show_cloud_sessions = Some(!shows_cloud);
                    });
                    if !shows_cloud {
                        cloud_sessions::refresh(&store, cx).detach_and_log_err(cx);
                    }
                },
            )
        })
    })
}

fn build_filter_menu(
    store: Entity<AgentStore>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ContextMenu> {
    let prefs = store.read(cx).list_prefs().clone();
    let agents = AgentChatSettings::get_global(cx).agents().to_vec();
    ContextMenu::build(window, cx, move |menu, _, _| {
        let choice = |menu: ContextMenu,
                      label: SharedString,
                      chosen: bool,
                      change: Box<dyn Fn(&mut ChatListPrefs)>| {
            let store = store.clone();
            menu.toggleable_entry(label, chosen, IconPosition::Start, None, move |_, cx| {
                store.update(cx, |store, cx| store.update_list_prefs(&change, cx))
            })
        };
        let mut menu = menu.header(t!("Status"));
        for (label, status) in [
            (t!("All"), ChatStatusFilter::All),
            (t!("Working"), ChatStatusFilter::Working),
            (t!("Needs input"), ChatStatusFilter::NeedsInput),
            (t!("Archived"), ChatStatusFilter::Archived),
        ] {
            menu = choice(
                menu,
                label,
                prefs.status_filter == status,
                Box::new(move |prefs| prefs.status_filter = status),
            );
        }
        if agents.len() > 1 {
            menu = menu.separator().header(t!("Agent"));
            menu = choice(
                menu,
                t!("All Agents"),
                prefs.agent_filter.is_none(),
                Box::new(|prefs| prefs.agent_filter = None),
            );
            for kind in agents {
                menu = choice(
                    menu,
                    kind.label().into(),
                    prefs.agent_filter == Some(kind),
                    Box::new(move |prefs| prefs.agent_filter = Some(kind)),
                );
            }
        }
        menu = menu.separator().header(t!("Project"));
        for (label, all_projects) in [(t!("This Project"), false), (t!("All Projects"), true)] {
            menu = choice(
                menu,
                label,
                prefs.all_projects == all_projects,
                Box::new(move |prefs| prefs.all_projects = all_projects),
            );
        }
        menu
    })
}

fn project_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

pub(crate) fn new_chat_action(kind: AgentKind) -> Box<dyn Action> {
    match kind {
        AgentKind::Claude => Box::new(NewClaudeChat),
        AgentKind::Codex => Box::new(NewCodexChat),
        AgentKind::Opencode => Box::new(NewOpencodeChat),
    }
}

impl EventEmitter<PanelEvent> for AgentPanel {}

impl Focusable for AgentPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for AgentPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let list = self.render_list(cx);
        if self
            .hovered_row
            .as_ref()
            .is_some_and(|id| !list.rendered_rows.contains(id.as_ref()))
        {
            self.hovered_row = None;
        }
        let has_any = !self
            .store
            .read(cx)
            .listed_sessions_in(&chat_roots(&self.project, cx), cx)
            .is_empty();
        let outside = self.render_outside_sessions(cx);
        let cloud = self.render_cloud_sessions(cx);
        let is_filtering = self.store.read(cx).list_prefs().is_filtering();
        let has_any = has_any || outside.is_some() || cloud.is_some() || is_filtering;
        let body: AnyElement = if self.showing_saved {
            self.render_saved_messages(cx)
        } else if has_any {
            let active: Option<AnyElement> = if list.active.is_empty() {
                Some(
                    div()
                        .px(px(SPACE_SM))
                        .pb(px(SPACE_SM))
                        .text_size(ui(12.))
                        .text_color(text_faint(cx))
                        .child(if list.searching {
                            t!("No matching chats")
                        } else {
                            t!("No chats yet")
                        })
                        .when(is_filtering, |this| {
                            this.child(
                                div()
                                    .id("agent-clear-filters")
                                    .debug_selector(|| "agent-clear-filters".into())
                                    .pt(px(4.))
                                    .text_color(accent(cx))
                                    .cursor_pointer()
                                    .child(t!("Clear Filters"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.store.update(cx, |store, cx| {
                                            store.update_list_prefs(ChatListPrefs::clear_filters, cx)
                                        })
                                    })),
                            )
                        })
                        .into_any_element(),
                )
            } else {
                Some(
                    v_flex()
                        .gap(px(LIST_GAP))
                        .pb(px(SPACE_SM))
                        .children(list.active)
                        .into_any_element(),
                )
            };
            faded_list(
                &self.list_scroll,
                v_flex()
                    .id("agent-sessions")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.list_scroll)
                    .px(px(SPACE_SM))
                    .pt(px(LIST_PAD_TOP))
                    .children(active)
                    .children(outside)
                    .children(cloud),
            )
            .into_any_element()
        } else {
            self.render_empty_state(cx).into_any_element()
        };
        v_flex()
            .id("agent-panel")
            .key_context("AgentPanel")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().colors().panel_background)
            .child(self.render_toolbar(cx))
            .child(
                div()
                    .debug_selector(|| "agent-panel-body".into())
                    .flex_1()
                    .min_h_0()
                    .when(!self.showing_saved, |this| {
                        this.on_mouse_down(
                            MouseButton::Right,
                            cx.listener(|this, event: &MouseDownEvent, window, cx| {
                                let menu = build_options_menu(this.store.clone(), window, cx);
                                this.show_menu(menu, event.position, window, cx);
                            }),
                        )
                    })
                    .child(body),
            )
            .when_some(self.row_menu.as_ref(), |this, row_menu| {
                this.child(
                    deferred(
                        anchored()
                            .position(row_menu.position)
                            .anchor(gpui::Anchor::TopLeft)
                            .child(row_menu.menu.clone()),
                    )
                    .with_priority(1),
                )
            })
    }
}

impl Panel for AgentPanel {
    fn persistent_name() -> &'static str {
        "Agent Panel"
    }

    fn panel_key() -> &'static str {
        AGENT_PANEL_KEY
    }

    fn position(&self, _: &Window, cx: &App) -> DockPosition {
        match AgentChatSettings::get_global(cx).dock {
            DockSide::Left => DockPosition::Left,
            DockSide::Right => DockPosition::Right,
        }
    }

    fn position_is_valid(&self, position: DockPosition) -> bool {
        matches!(position, DockPosition::Left | DockPosition::Right)
    }

    fn set_position(&mut self, position: DockPosition, _: &mut Window, cx: &mut Context<Self>) {
        let dock = match position {
            DockPosition::Left | DockPosition::Bottom => DockSide::Left,
            DockPosition::Right => DockSide::Right,
        };
        settings::update_settings_file(<dyn fs::Fs>::global(cx), cx, move |content, _| {
            content.agent_chat.get_or_insert_default().dock = Some(dock);
        });
    }

    fn default_size(&self, _: &Window, _: &App) -> Pixels {
        px(300.)
    }

    fn icon(&self, _: &Window, cx: &App) -> Option<IconName> {
        agent_chat_enabled(cx).then_some(IconName::AgentChatSparkle)
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some(n!("Agent Chats"))
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }

    fn activation_priority(&self) -> u32 {
        8
    }

    fn enabled(&self, cx: &App) -> bool {
        agent_chat_enabled(cx)
    }

    fn set_active(&mut self, active: bool, _: &mut Window, cx: &mut Context<Self>) {
        if active && !agent_chat_enabled(cx) {
            cx.emit(PanelEvent::Close);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    async fn a_session_outside_is_listed_and_opens_in_one_tab(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            workspace::AppState::test(cx);
            editor::init(cx);
            crate::chat_panel::init(cx);
            let mut settings = AgentChatSettings::get_global(cx).clone();
            settings.show_outside_sessions = true;
            AgentChatSettings::override_global(settings, cx);
        });
        let directory = tempfile::tempdir().unwrap();
        let store = crate::session::tests::new_global_store(directory.path(), cx);
        let files = project::FakeFs::new(cx.executor());
        files.insert_tree("/crab/outside", serde_json::json!({})).await;
        let project = Project::test(files, [Path::new("/crab/outside")], cx).await;
        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project, window, cx)
        });
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
        let loading = workspace.update_in(cx, |_, window, cx| {
            cx.spawn_in(window, async move |workspace, cx| {
                AgentPanel::load(workspace, cx.clone()).await
            })
        });
        let panel = loading.await.unwrap();
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.add_panel(panel.clone(), window, cx);
            workspace.open_panel::<AgentPanel>(window, cx);
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("agent-outside-sessions").is_none());

        let running = RunningSession {
            id: "ended".into(),
            agent: AgentKind::Claude.harness_id(),
            title: "Fix the login".into(),
            cwd: "/crab/outside".into(),
            state: RunningState::Working,
            process: agent_harness::SessionProcess::Foreground(77),
            started_at: 1,
            web_id: Some("session_1".into()),
        };
        store.update(cx, |store, cx| store.set_running(AgentKind::Claude, vec![running], cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("agent-remote-ended").is_some(), "Remote Control is on");
        let filter = |status: ChatStatusFilter, cx: &mut gpui::VisualTestContext| {
            store.update(cx, |store, cx| {
                store.update_list_prefs(|prefs| prefs.status_filter = status, cx)
            });
            cx.run_until_parked();
            cx.debug_bounds("agent-outside-ended").is_some()
        };
        assert!(filter(ChatStatusFilter::Working, cx));
        assert!(!filter(ChatStatusFilter::Archived, cx));
        let clear = cx.debug_bounds("agent-clear-filters").expect("nothing is listed");
        cx.simulate_click(clear.center(), gpui::Modifiers::none());
        for _ in 0..2 {
            cx.run_until_parked();
            let row = cx.debug_bounds("agent-outside-ended").expect("it is listed");
            cx.simulate_click(row.center(), gpui::Modifiers::none());
            let mut tabs = Vec::new();
            for _ in 0..500 {
                cx.run_until_parked();
                tabs = workspace.read_with(cx, |workspace, cx| {
                    workspace.items_of_type::<ChatView>(cx).collect()
                });
                if !tabs.is_empty() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(tabs.len(), 1);
            tabs[0].read_with(cx, |view, cx| {
                assert!(view.is_outside(cx));
                let said = view.session().read(cx).serialized_entries(cx);
                let said = serde_json::to_string(&said).unwrap();
                assert!(said.contains("Looking at it."), "{said}");
            });
        }

        let chats = cx.new_window_entity(|window, cx| {
            crate::chat_panel::ChatPanel::for_test(&workspace, window, cx)
        });
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.add_panel(chats.clone(), window, cx)
        });
        let view = workspace.read_with(cx, |workspace, cx| {
            workspace.items_of_type::<ChatView>(cx).next().unwrap()
        });
        view.update_in(cx, |view, window, cx| {
            view.set_draft("/btw how is it going?".into(), window, cx);
            view.send_for_test(window, cx);
        });
        cx.run_until_parked();
        assert!(!cx.has_pending_prompt(), "it does not end the session there");
        view.read_with(cx, |view, cx| {
            assert!(view.is_outside(cx));
            assert_eq!(view.side_answers_for_test(cx).len(), 1);
            assert_eq!(view.draft_for_test(cx).0, "");
            let request = view.session().read(cx).context_request(cx);
            assert_eq!(request.and_then(|request| request.resume).as_deref(), Some("ended"));
        });
        view.update_in(cx, |view, window, cx| {
            view.move_to_panel(&crate::MoveChatToPanel, window, cx)
        });
        cx.run_until_parked();
        assert!(view.read_with(cx, |view, _| view.is_docked()));

        let row = cx.debug_bounds("agent-outside-ended").expect("it is listed");
        cx.simulate_mouse_down(row.center(), MouseButton::Right, gpui::Modifiers::none());
        cx.run_until_parked();
        let menu = panel.read_with(cx, |panel, _| {
            panel.row_menu.as_ref().expect("the menu is open").menu.clone()
        });
        menu.update_in(cx, |menu, window, cx| {
            menu.select_first(&menu::SelectFirst, window, cx);
            menu.confirm(&menu::Confirm, window, cx);
        });
        cx.run_until_parked();
        assert_eq!(
            chats.read_with(cx, |chats, cx| chats.active_chat(cx)),
            Some(view),
            "it goes to the one open already"
        );
    }

    #[gpui::test]
    async fn a_right_click_beside_the_chats_shows_sessions_outside(cx: &mut gpui::TestAppContext) {
        let files = cx.update(|cx| {
            let files = workspace::AppState::test(cx).fs.clone();
            editor::init(cx);
            crate::chat_panel::init(cx);
            files
        });
        let directory = tempfile::tempdir().unwrap();
        crate::session::tests::new_global_store(directory.path(), cx);
        let project = Project::test(files.clone(), [], cx).await;
        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project, window, cx)
        });
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
        let loading = workspace.update_in(cx, |_, window, cx| {
            cx.spawn_in(window, async move |workspace, cx| {
                AgentPanel::load(workspace, cx.clone()).await
            })
        });
        let panel = loading.await.unwrap();
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.add_panel(panel.clone(), window, cx);
            workspace.open_panel::<AgentPanel>(window, cx);
        });
        cx.run_until_parked();

        let body = cx.debug_bounds("agent-panel-body").expect("the panel is open");
        let below_the_list = point(body.center().x, body.bottom() - px(10.));
        cx.simulate_mouse_down(below_the_list, MouseButton::Right, gpui::Modifiers::none());
        cx.run_until_parked();
        let menu = panel.read_with(cx, |panel, _| {
            panel.row_menu.as_ref().expect("the menu is open").menu.clone()
        });
        menu.update_in(cx, |menu, window, cx| {
            menu.select_first(&menu::SelectFirst, window, cx);
            menu.confirm(&menu::Confirm, window, cx);
        });
        cx.run_until_parked();

        assert!(panel.read_with(cx, |panel, _| panel.row_menu.is_none()));
        let settings = files.load(paths::settings_file()).await.unwrap();
        assert!(settings.contains("\"show_outside_sessions\": true"), "{settings}");
    }

    #[test]
    fn time_ago_uses_compact_units() {
        assert_eq!(format_time_ago(1_000, 1_030), "now");
        assert_eq!(format_time_ago(0, 17 * 60), "17m");
        assert_eq!(format_time_ago(0, 5 * 3_600), "5h");
        assert_eq!(format_time_ago(0, 3 * 86_400), "3d");
        assert_eq!(format_time_ago(0, 14 * 86_400), "2w");
        assert_eq!(format_time_ago(0, 90 * 86_400), "3mo");
        assert_eq!(format_time_ago(0, 800 * 86_400), "2y");
        assert_eq!(format_time_ago(100, 0), "now");
    }

    #[test]
    fn time_ago_never_shows_zero_units() {
        const MINUTE: i64 = 60;
        const HOUR: i64 = 60 * MINUTE;
        const DAY: i64 = 24 * HOUR;
        let cases = [
            (59, "now"),
            (60, "1m"),
            (59 * MINUTE, "59m"),
            (60 * MINUTE, "1h"),
            (23 * HOUR, "23h"),
            (24 * HOUR, "1d"),
            (6 * DAY, "6d"),
            (7 * DAY, "1w"),
            (29 * DAY, "4w"),
            (30 * DAY, "1mo"),
            (359 * DAY, "11mo"),
            (360 * DAY, "12mo"),
            (364 * DAY, "12mo"),
            (365 * DAY, "1y"),
        ];
        for (elapsed, expected) in cases {
            assert_eq!(format_time_ago(0, elapsed), expected, "elapsed {elapsed}s");
        }
    }

    fn session(id: &str, project: &str) -> SessionSummary {
        SessionSummary {
            id: id.to_string(),
            kind: AgentKind::Claude,
            title: SharedString::from(id.to_string()),
            created_at: 0,
            updated_at: 0,
            working: false,
            needs_input: false,
            pinned: false,
            parent_id: None,
            side_chat: false,
            outcome: None,
            unseen: false,
            project_root: PathBuf::from(project),
            branch: None,
            worktree: None,
            native_session_id: None,
            workflow: false,
            archived: false,
            busy: false,
            has_agent: false,
            in_terminal: false,
            web_id: None,
        }
    }

    fn row_ids(group: &ListGroup) -> Vec<String> {
        group
            .rows
            .iter()
            .map(|row| row.session.id.clone())
            .collect()
    }

    #[test]
    fn collapsed_group_keeps_rows_that_need_attention() {
        let working = SessionSummary {
            working: true,
            ..session("working", "/a")
        };
        let waiting = SessionSummary {
            needs_input: true,
            ..session("waiting", "/a")
        };
        let unseen = SessionSummary {
            unseen: true,
            ..session("unseen", "/a")
        };
        let sessions = vec![working, session("idle", "/a"), waiting, unseen];
        let prefs = ChatListPrefs {
            collapsed_sections: vec![CHATS_KEY.to_string()],
            ..ChatListPrefs::default()
        };

        let layout = layout_list(&sessions, &prefs, false);
        let [chats] = layout.active.as_slice() else {
            panic!("expected only the Chats group");
        };
        assert_eq!(chats.kind, GroupKind::Chats);
        assert!(chats.collapsed);
        assert_eq!(chats.total, 4);
        assert_eq!(row_ids(chats), ["working", "waiting", "unseen"]);

        let layout = layout_list(&sessions, &prefs, true);
        let [chats] = layout.active.as_slice() else {
            panic!("expected only the Chats group");
        };
        assert!(!chats.collapsed);
        assert_eq!(row_ids(chats), ["working", "idle", "waiting", "unseen"]);
    }

    #[test]
    fn search_hides_the_chats_group_without_matches() {
        let prefs = ChatListPrefs::default();
        let sessions = vec![session("loose", "/a")];

        let matching = layout_list(&sessions, &prefs, true);
        let kinds: Vec<&GroupKind> = matching.active.iter().map(|group| &group.kind).collect();
        assert_eq!(kinds, [&GroupKind::Chats]);

        let no_match = layout_list(&[], &prefs, true);
        assert!(no_match.active.is_empty());
    }

    #[test]
    fn row_height_tracks_visible_lines() {
        assert_eq!(row_height(true, true), 30.);
        assert_eq!(row_height(false, false), 30.);
        assert_eq!(row_height(false, true), 48.);
    }

    mod worktree_chat {
        use super::*;
        use crate::session::tests::new_store;
        use gpui::TestAppContext;
        use project::{FakeFs, project_settings::ProjectSettings};
        use serde_json::json;
        use std::sync::Arc;
        use util::path;

        async fn project_with(
            tree: serde_json::Value,
            cx: &mut TestAppContext,
        ) -> (
            Arc<FakeFs>,
            Entity<AgentStore>,
            Entity<Project>,
            tempfile::TempDir,
        ) {
            project_opened_at(tree, path!("/root/project"), cx).await
        }

        async fn project_opened_at(
            tree: serde_json::Value,
            open_path: &str,
            cx: &mut TestAppContext,
        ) -> (
            Arc<FakeFs>,
            Entity<AgentStore>,
            Entity<Project>,
            tempfile::TempDir,
        ) {
            let directory = tempfile::tempdir().expect("temporary directory");
            let store = new_store(directory.path(), cx);
            let fs = FakeFs::new(cx.executor());
            cx.update(|cx| {
                ProjectSettings::register(cx);
                <dyn fs::Fs>::set_global(fs.clone(), cx);
            });
            fs.insert_tree(path!("/root"), tree).await;
            let project = Project::test(fs.clone(), [Path::new(open_path)], cx).await;
            cx.run_until_parked();
            (fs, store, project, directory)
        }

        async fn open_worktree_chat(
            project: &Entity<Project>,
            store: &Entity<AgentStore>,
            cx: &mut TestAppContext,
        ) -> Entity<AgentSession> {
            cx.update(|cx| {
                create_session_in_worktree(project.clone(), store.clone(), AgentKind::Claude, cx)
            })
            .await
            .expect("session is created")
        }

        async fn listed_worktrees(
            project: &Entity<Project>,
            cx: &mut TestAppContext,
        ) -> Vec<PathBuf> {
            let repository = project
                .read_with(cx, |project, cx| project.active_repository(cx))
                .expect("project has an active repository");
            repository
                .update(cx, |repository, _| repository.worktrees())
                .await
                .expect("listing is not canceled")
                .expect("listing succeeds")
                .into_iter()
                .map(|worktree| worktree.path)
                .collect()
        }

        fn session_id(session: &Entity<AgentSession>, cx: &mut TestAppContext) -> String {
            session.read_with(cx, |session, _| session.metadata().id.clone())
        }

        fn session_cwd(session: &Entity<AgentSession>, cx: &mut TestAppContext) -> PathBuf {
            session.read_with(cx, |session, _| session.metadata().cwd.clone())
        }

        #[gpui::test]
        async fn deleting_worktree_chat_removes_its_clean_worktree(cx: &mut TestAppContext) {
            let (_fs, store, project, _directory) =
                project_with(json!({ "project": { ".git": {}, "a.rs": "" } }), cx).await;
            let session = open_worktree_chat(&project, &store, cx).await;
            let (id, cwd) = (session_id(&session, cx), session_cwd(&session, cx));

            let outcome = cx
                .update(|cx| delete_chat(project.clone(), store.clone(), id, cx))
                .await
                .expect("deletion does not error");

            let removal = outcome.expect("a worktree removal was attempted");
            assert_eq!(removal.outcome, RemovalOutcome::Removed);
            assert_eq!(removal.path, cwd);
            assert!(!listed_worktrees(&project, cx).await.contains(&cwd));
            assert_eq!(
                store.read_with(cx, |store, _| store.sessions_metadata().count()),
                0
            );
        }

        #[gpui::test]
        async fn chat_from_nested_project_stays_listed_under_its_visible_root(
            cx: &mut TestAppContext,
        ) {
            let (_fs, store, project, _directory) = project_opened_at(
                json!({ "repo": { ".git": {}, "app": { "a.rs": "" } } }),
                path!("/root/repo/app"),
                cx,
            )
            .await;
            let session = open_worktree_chat(&project, &store, cx).await;
            let (id, cwd) = (session_id(&session, cx), session_cwd(&session, cx));

            session.read_with(cx, |session, _| {
                assert_eq!(
                    session.metadata().project_root(),
                    PathBuf::from(path!("/root/repo/app"))
                );
            });
            let outcome = cx
                .update(|cx| delete_chat(project.clone(), store.clone(), id, cx))
                .await
                .expect("deletion does not error");

            assert_eq!(
                outcome.map(|removal| removal.outcome),
                Some(RemovalOutcome::Removed)
            );
            assert!(!listed_worktrees(&project, cx).await.contains(&cwd));
        }

        #[gpui::test]
        async fn deleting_chat_with_uncommitted_changes_keeps_worktree(cx: &mut TestAppContext) {
            let (fs, store, project, _directory) =
                project_with(json!({ "project": { ".git": {}, "a.rs": "" } }), cx).await;
            let session = open_worktree_chat(&project, &store, cx).await;
            let (id, cwd) = (session_id(&session, cx), session_cwd(&session, cx));
            fs.insert_file(cwd.join("notes.txt"), b"agent work".to_vec())
                .await;

            let outcome = cx
                .update(|cx| delete_chat(project.clone(), store.clone(), id, cx))
                .await
                .expect("deletion does not error");

            assert_eq!(
                outcome.map(|removal| removal.outcome),
                Some(RemovalOutcome::KeptUncommittedChanges)
            );
            assert!(listed_worktrees(&project, cx).await.contains(&cwd));
            assert_eq!(
                store.read_with(cx, |store, _| store.sessions_metadata().count()),
                0
            );
        }

        #[gpui::test]
        async fn fork_in_worktree_runs_in_its_own_worktree_with_transcript_context(
            cx: &mut TestAppContext,
        ) {
            let (_fs, store, project, _directory) =
                project_with(json!({ "project": { ".git": {}, "a.rs": "" } }), cx).await;
            let parent = open_worktree_chat(&project, &store, cx).await;
            let parent_cwd = session_cwd(&parent, cx);
            let parent_id = session_id(&parent, cx);
            store.update(cx, |store, cx| {
                store.update_session_metadata(
                    &parent_id,
                    |metadata| metadata.native_session_id = Some("native-1".into()),
                    cx,
                )
            });
            let same_directory_fork = store
                .update(cx, |store, cx| store.fork_session(&parent_id, false, cx))
                .await
                .expect("plain fork is created");
            same_directory_fork.read_with(cx, |fork, _| {
                assert_eq!(fork.metadata().fork_source.as_deref(), Some("native-1"));
            });

            let fork = cx
                .update(|cx| {
                    fork_session_in_worktree(project.clone(), store.clone(), parent_id.clone(), cx)
                })
                .await
                .expect("fork is created");

            fork.read_with(cx, |fork, _| {
                let metadata = fork.metadata();
                assert_ne!(metadata.cwd, parent_cwd);
                assert_eq!(metadata.parent_id.as_deref(), Some(parent_id.as_str()));
                assert_eq!(
                    metadata.project_root(),
                    PathBuf::from(path!("/root/project"))
                );
                assert!(metadata.branch.is_some());
                assert!(metadata.fork_source.is_none());
            });
            let listed = listed_worktrees(&project, cx).await;
            assert!(listed.contains(&parent_cwd));
            assert!(listed.contains(&session_cwd(&fork, cx)));
        }

        #[gpui::test]
        async fn clean_up_removes_worktree_of_deleted_chat_but_not_of_live_chat(
            cx: &mut TestAppContext,
        ) {
            let (_fs, store, project, _directory) =
                project_with(json!({ "project": { ".git": {}, "a.rs": "" } }), cx).await;
            let live = open_worktree_chat(&project, &store, cx).await;
            let live_cwd = session_cwd(&live, cx);
            let orphaned = open_worktree_chat(&project, &store, cx).await;
            let orphan_cwd = session_cwd(&orphaned, cx);
            let orphan_id = session_id(&orphaned, cx);
            // A crash between deleting the chat and removing its worktree leaves this state.
            store.update(cx, |store, cx| store.delete_session(&orphan_id, cx));

            let plan = cx
                .update(|cx| plan_clean_up(project.clone(), store.clone(), cx))
                .await
                .expect("planning does not error");
            assert_eq!(plan.removable(), 1);
            assert!(plan.describe().contains(&orphan_cwd.display().to_string()));
            assert!(
                listed_worktrees(&project, cx).await.contains(&orphan_cwd),
                "nothing goes before the user agrees"
            );
            let summary = cx
                .update(|cx| carry_out_clean_up(plan, store.clone(), cx))
                .await
                .expect("cleanup does not error");

            assert_eq!(
                summary,
                CleanUpSummary {
                    removed: 1,
                    kept: 0
                }
            );
            let listed = listed_worktrees(&project, cx).await;
            assert!(listed.contains(&live_cwd));
            assert!(!listed.contains(&orphan_cwd));
        }

        #[gpui::test]
        async fn deleting_one_of_two_chats_sharing_a_worktree_keeps_it(cx: &mut TestAppContext) {
            let (_fs, store, project, _directory) =
                project_with(json!({ "project": { ".git": {}, "a.rs": "" } }), cx).await;
            let first = open_worktree_chat(&project, &store, cx).await;
            let cwd = session_cwd(&first, cx);
            let second = store.update(cx, |store, cx| {
                store.create_session_in(
                    AgentKind::Claude,
                    cwd.clone(),
                    Some(PathBuf::from(path!("/root/project"))),
                    None,
                    None,
                    cx,
                )
            });
            let (first_id, second_id) = (session_id(&first, cx), session_id(&second, cx));

            let after_first = cx
                .update(|cx| delete_chat(project.clone(), store.clone(), first_id, cx))
                .await
                .expect("first deletion does not error");
            assert_eq!(after_first, None);
            assert!(listed_worktrees(&project, cx).await.contains(&cwd));

            let after_second = cx
                .update(|cx| delete_chat(project.clone(), store.clone(), second_id, cx))
                .await
                .expect("second deletion does not error");
            assert_eq!(
                after_second.map(|removal| removal.outcome),
                Some(RemovalOutcome::Removed)
            );
            assert!(!listed_worktrees(&project, cx).await.contains(&cwd));
        }

        #[gpui::test]
        async fn deleting_chat_keeps_worktree_when_another_chat_starts_using_it_meanwhile(
            cx: &mut TestAppContext,
        ) {
            let (_fs, store, project, _directory) =
                project_with(json!({ "project": { ".git": {}, "a.rs": "" } }), cx).await;
            let session = open_worktree_chat(&project, &store, cx).await;
            let (id, cwd) = (session_id(&session, cx), session_cwd(&session, cx));

            let removing = cx.update(|cx| delete_chat(project.clone(), store.clone(), id, cx));
            store.update(cx, |store, cx| {
                store.create_session_in(
                    AgentKind::Claude,
                    cwd.clone(),
                    Some(PathBuf::from(path!("/root/project"))),
                    None,
                    None,
                    cx,
                );
            });
            let outcome = removing.await.expect("deletion does not error");

            assert_eq!(
                outcome.map(|removal| removal.outcome),
                Some(RemovalOutcome::KeptInUse)
            );
            assert!(listed_worktrees(&project, cx).await.contains(&cwd));
        }

        #[gpui::test]
        async fn deleting_chat_without_its_repository_open_reports_the_path(
            cx: &mut TestAppContext,
        ) {
            let (_fs, store, project, _directory) =
                project_with(json!({ "project": { ".git": {}, "a.rs": "" } }), cx).await;
            let session = open_worktree_chat(&project, &store, cx).await;
            let id = session_id(&session, cx);
            let unrelated = Project::test(FakeFs::new(cx.executor()), [], cx).await;

            let error = cx
                .update(|cx| delete_chat(unrelated, store.clone(), id, cx))
                .await
                .expect_err("the repository is not open");

            assert!(
                error.to_string().contains(path!("/root/project")),
                "{error}"
            );
        }

        #[gpui::test]
        async fn only_one_worktree_chat_is_created_per_workspace_at_a_time(
            cx: &mut TestAppContext,
        ) {
            let workspace = cx.new(|_| ());
            let id = workspace.entity_id();

            cx.update(|cx| {
                assert!(begin_creating_worktree_chat(id, cx));
                assert!(!begin_creating_worktree_chat(id, cx));
                finish_creating_worktree_chat(id, cx);
                assert!(begin_creating_worktree_chat(id, cx));
            });
        }

        #[gpui::test]
        async fn deleting_chat_in_project_root_never_touches_worktrees(cx: &mut TestAppContext) {
            let (_fs, store, project, _directory) =
                project_with(json!({ "project": { ".git": {}, "a.rs": "" } }), cx).await;
            let before = listed_worktrees(&project, cx).await;
            let session = store.update(cx, |store, cx| {
                store.create_session(AgentKind::Claude, PathBuf::from(path!("/root/project")), cx)
            });
            let id = session_id(&session, cx);

            let outcome = cx
                .update(|cx| delete_chat(project.clone(), store.clone(), id, cx))
                .await
                .expect("deletion does not error");

            assert_eq!(outcome, None);
            assert_eq!(listed_worktrees(&project, cx).await, before);
        }

        #[gpui::test]
        async fn new_chat_in_worktree_sets_cwd_root_and_branch(cx: &mut TestAppContext) {
            let (fs, store, project, _directory) =
                project_with(json!({ "project": { ".git": {}, "a.rs": "" } }), cx).await;
            fs.set_head_for_repo(
                Path::new(path!("/root/project/.git")),
                &[("a.rs", String::new())],
                "abc123",
            );
            cx.run_until_parked();

            let session = cx
                .update(|cx| {
                    create_session_in_worktree(project, store.clone(), AgentKind::Claude, cx)
                })
                .await
                .expect("session is created");

            session.read_with(cx, |session, _| {
                let metadata = session.metadata();
                assert_eq!(metadata.base_commit.as_deref(), Some("abc123"));
                assert_ne!(metadata.cwd, PathBuf::from(path!("/root/project")));
                assert_eq!(
                    metadata.project_root(),
                    PathBuf::from(path!("/root/project"))
                );
                let branch = metadata.branch.as_deref().expect("branch is set");
                assert!(!branch.is_empty());
                assert!(metadata.cwd.to_string_lossy().contains(branch));
            });
        }

        #[gpui::test]
        async fn new_chat_in_worktree_without_git_repo_creates_no_session(cx: &mut TestAppContext) {
            let (_fs, store, project, _directory) =
                project_with(json!({ "project": { "a.rs": "" } }), cx).await;

            let result = cx
                .update(|cx| {
                    create_session_in_worktree(project, store.clone(), AgentKind::Claude, cx)
                })
                .await;

            assert!(result.is_err());
            assert_eq!(
                store.read_with(cx, |store, _| store.sessions_metadata().count()),
                0
            );
        }
    }
}
