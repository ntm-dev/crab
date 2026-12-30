mod activity;
mod agent_chat_settings;
mod agent_panel;
mod annotate_line;
mod annotations;
mod chat_panel;
mod chat_style;
mod chat_view;
mod cloud_sessions;
mod commit_message;
mod model_picker;
mod note_blocks;
mod notifications;
mod saved_chats;
mod scratch_repo;
mod session;
mod session_worktree;
mod slash_commands;
mod terminal_chats;
mod thread_bundle;
mod trace_line;
mod turn_history;
mod usage_rings;
mod workflow_api;
mod workflow_canvas;
mod workflow_run;
mod workflow_sessions;
mod workflow_worktrees;

mod outside_sessions;

pub use activity::{
    ActivityFeed, ActivityFile, ActivityStep, AgentActivity, AgentState, Artifact, StepDetail,
    StepKind, chat_activity,
};
pub use agent_chat_settings::{AgentChatSettings, CommitMessageSettings};
pub use session::ToolStatus;
pub use agent_panel::AgentPanel;
pub use chat_panel::ChatPanel;
pub use chat_view::ChatView;
pub use commit_message::{
    commit_message_agent_label, commit_message_menu, generate_commit_message,
};
pub use workflow_api::{
    ChangedFile, DiagramRuns, FileStatus, PastRun, RunHandle, WorkflowAgent, WorkflowChoice,
    WorkflowModel,
    WorkflowOption, continue_paused_run, delete_runs_of_diagram, delete_scratchpad, diagram_is_running, load_workflow_models, observe_live_runs,
    observe_workflow_agents, open_chat_by_id, open_chat_with_prompt,
    open_task_chat, open_task_file_diff, open_task_terminal, run_changed_files, run_diagram,
    run_for_diagram, run_loaded_workflow,
    runs_of_diagram, runs_of_diagrams, task_changed_files, workflow_agent_ids, workflow_agents,
    live_run_of_diagram, why_not_run,
};
pub use workflow_run::{pause_label, watch_paused_workflows};

use command_palette_hooks::CommandPaletteFilter;
use futures::FutureExt as _;
use gpui::{
    AnyView, App, AppContext as _, Entity, EntityId, Global, PromptButton, PromptLevel,
    TaskExt as _, WeakEntity, Window, WindowHandle, actions,
};
use i18n::t;
use language::LanguageRegistry;
use serde::{Deserialize, Serialize};
use settings::{Settings as _, SettingsStore};
use std::sync::Arc;
use util::ResultExt as _;
use workspace::{MultiWorkspace, Pane, SaveIntent, Workspace};

actions!(
    agent_chat,
    [
        /// Toggles focus on the agent panel.
        ToggleFocus,
        /// Starts a new Claude Code chat.
        NewClaudeChat,
        /// Starts a new Codex chat.
        NewCodexChat,
        /// Starts a new OpenCode chat.
        NewOpencodeChat,
        /// Starts a new chat in its own git worktree, using the first enabled agent.
        NewChatInWorktree,
        /// Removes git worktrees Crab created that no chat uses and that hold no changes.
        CleanUpWorktrees,
        /// Opens the chat message whose agent turn wrote the line at the cursor.
        TraceLineToChat,
        /// Writes a note on the lines at the cursor or in the selection.
        AnnotateLine,
        /// Shows the notes on the lines at the cursor.
        ShowLineNotes,
        /// Marks the notes on the lines at the cursor as resolved.
        ResolveLineNotes,
        /// Runs the workflow written in the open TOML file: one chat per task, in dependency order.
        RunWorkflow,
        /// Carries on with the last workflow that was left unfinished.
        ResumeWorkflow,
        /// Shows how each task of the latest workflow is doing.
        ShowWorkflowStatus,
        /// Draws the tasks of the latest workflow as boxes joined by their dependencies.
        ShowWorkflowCanvas,
        /// Opens a chat that turns the spec in the open file into a workflow file.
        GenerateWorkflowFromSpec,
        /// Saves the active chat, its notes and its changes as a file another machine can open.
        ExportChatBundle,
        /// Opens a saved thread file as a new chat in its own worktree.
        ImportChatBundle,
        /// Continues a chat started in Claude Code, Codex or OpenCode.
        ContinueSavedChat,
        /// Sends the message in the chat box.
        Send,
        /// Stops the agent's current turn.
        Stop,
        /// Answers the agent's question and moves to the next one, or submits on the last.
        SubmitAnswer,
        /// Highlights the previous command in the slash command menu.
        SelectPreviousCommand,
        /// Highlights the next command in the slash command menu.
        SelectNextCommand,
        /// Picks the highlighted command in the slash command menu.
        AcceptCommand,
        /// Closes the slash command menu.
        DismissCommands,
        /// Starts or stops dictation in the chat box.
        ToggleDictation,
        /// Renames the chat from its tab.
        RenameChat,
        /// Shows or hides what the agent of the chat did, beside the chat.
        ToggleChatDetails,
        /// Shows or hides the chat panel.
        ToggleChatPanel,
        /// Moves the chat out of its tab and into the chat panel.
        MoveChatToPanel,
        /// Moves a chat from the chat panel back into a tab.
        MoveChatToTab,
    ]
);

/// Shows what a chat does as a diagram, in a tab: its agent and the subagents it starts as
/// nodes. Handled by the crate that draws diagrams, which depends on this one.
#[derive(Clone, Debug, PartialEq, gpui::Action)]
#[action(namespace = agent_chat, no_json)]
pub struct OpenChatLive {
    pub chat: String,
}

/// Makes the view of what chat `chat` did that opens beside it. Set by the crate that draws
/// diagrams, for the same reason.
pub struct ChatDetails(
    pub fn(Arc<LanguageRegistry>, &str, WeakEntity<Workspace>, &mut App) -> Option<AnyView>,
);

impl Global for ChatDetails {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentKind {
    Claude,
    Codex,
    Opencode,
}

impl AgentKind {
    pub const ALL: [AgentKind; 3] = [AgentKind::Claude, AgentKind::Codex, AgentKind::Opencode];

    pub fn label(self) -> &'static str {
        match self {
            AgentKind::Claude => "Claude Code",
            AgentKind::Codex => "Codex",
            AgentKind::Opencode => "OpenCode",
        }
    }

    pub(crate) fn has_plan_usage(self) -> bool {
        match self {
            AgentKind::Claude | AgentKind::Codex => true,
            AgentKind::Opencode => false,
        }
    }
}

/// `shell_env_loaded` resolves once the login shell's PATH is applied, so agent CLIs can be found.
pub fn init(shell_env_loaded: Option<futures::channel::oneshot::Receiver<()>>, cx: &mut App) {
    if let Some(loaded) = shell_env_loaded {
        cx.set_global(session::ShellEnvLoaded(loaded.shared()));
    }
    cx.set_global(workspace::QuitWarning(session::quit_warning));
    let changes = cx.new(|_| workspace::AgentActivityChanges);
    cx.set_global(workspace::ProjectAgentActivity {
        activity: session::project_agent_activity,
        changes,
    });
    agent_panel::init(cx);
    chat_panel::init(cx);
    note_blocks::init(cx);
    watch_enabled(cx);
}

fn watch_enabled(cx: &mut App) {
    let mut enabled = AgentChatSettings::get_global(cx).enabled;
    show_commands(enabled, cx);
    cx.observe_global::<SettingsStore>(move |cx| {
        let now = AgentChatSettings::get_global(cx).enabled;
        if now == enabled {
            return;
        }
        enabled = now;
        show_commands(now, cx);
        if now {
            session::load_saved_chats(cx);
        } else {
            turn_off(cx);
        }
    })
    .detach();
}

fn show_commands(shown: bool, cx: &mut App) {
    CommandPaletteFilter::update_global(cx, |filter, _| {
        if shown {
            filter.show_namespace("agent_chat");
        } else {
            filter.hide_namespace("agent_chat");
        }
    });
}

fn workspace_windows(cx: &App) -> Vec<WindowHandle<MultiWorkspace>> {
    cx.windows()
        .into_iter()
        .filter_map(|window| window.downcast::<MultiWorkspace>())
        .collect()
}

fn turn_off(cx: &mut App) {
    let working = session::working_agent_count(cx);
    let prompt_window = cx
        .active_window()
        .or_else(|| workspace_windows(cx).first().map(|window| (*window).into()));
    let (true, Some(prompt_window)) = (working > 0, prompt_window) else {
        close_agent_chats(cx);
        return;
    };
    let message = if working == 1 {
        t!("An agent is still working.")
    } else {
        t!("{count} agents are still working.", count = working)
    };
    let answer = prompt_window.update(cx, |_, window, cx| {
        window.prompt(
            PromptLevel::Warning,
            &message,
            Some(t!("Turning off Agent Chat stops it.").as_str()),
            &[
                PromptButton::cancel(t!("Cancel")),
                PromptButton::new(t!("Turn Off")),
            ],
            cx,
        )
    });
    match answer {
        Ok(answer) => cx
            .spawn(async move |cx| {
                if answer.await.ok() == Some(1) {
                    cx.update(close_agent_chats);
                } else {
                    cx.update(turn_back_on);
                }
            })
            .detach(),
        Err(error) => {
            log::error!("couldn't ask before turning off agent chat: {error:#}");
            close_agent_chats(cx);
        }
    }
}

fn turn_back_on(cx: &mut App) {
    settings::update_settings_file(<dyn fs::Fs>::global(cx), cx, |content, _| {
        content.agent_chat.get_or_insert_default().enabled = None;
    });
}

fn close_agent_chats(cx: &mut App) {
    session::stop_all_agents(cx);
    for window in workspace_windows(cx) {
        window
            .update(cx, |multi, window, cx| {
                let workspaces: Vec<_> = multi.workspaces().cloned().collect();
                for workspace in workspaces {
                    for (other, moved) in workspace.read(cx).auxiliary_workspaces(cx) {
                        other
                            .update(cx, |_, window, cx| {
                                let panes = moved.read(cx).panes().to_vec();
                                close_chats_in(panes, window, cx);
                            })
                            .log_err();
                    }
                    workspace.update(cx, |workspace, cx| {
                        if workspace
                            .active_modal::<saved_chats::SavedChatPicker>(cx)
                            .is_some()
                        {
                            workspace.hide_modal(window, cx);
                        }
                        workspace.close_panel::<AgentPanel>(window, cx);
                        let mut panes = workspace.panes().to_vec();
                        if let Some(panel) = workspace.panel::<ChatPanel>(cx) {
                            panes.push(panel.read(cx).pane().clone());
                        }
                        close_chats_in(panes, window, cx);
                    });
                }
            })
            .log_err();
    }
}

fn close_chats_in(panes: Vec<Entity<Pane>>, window: &mut Window, cx: &mut App) {
    for pane in panes {
        pane.update(cx, |pane, cx| {
            let chats: collections::HashSet<EntityId> = pane
                .items_of_type::<ChatView>()
                .map(|chat| chat.entity_id())
                .collect();
            if !chats.is_empty() {
                pane.close_items(window, cx, SaveIntent::Skip, &|id| chats.contains(&id))
                    .detach_and_log_err(cx);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::tests::new_store;
    use gpui::{TestAppContext, UpdateGlobal as _};
    use project::FakeFs;

    fn set_enabled(enabled: bool, cx: &mut gpui::VisualTestContext) {
        cx.update(|_, cx| {
            SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |content| {
                    content.agent_chat.get_or_insert_default().enabled = Some(enabled);
                })
            })
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    async fn turning_agent_chat_off_closes_chats_and_hides_its_commands(cx: &mut TestAppContext) {
        cx.update(|cx| {
            workspace::AppState::test(cx);
            editor::init(cx);
            command_palette_hooks::init(cx);
        });
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        store.update(cx, |store, _| store.skip_plan_usage());
        cx.update(watch_enabled);
        let project = project::Project::test(FakeFs::new(cx.executor()), [], cx).await;
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
        workspace.update_in(cx, |workspace, window, cx| {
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
            workspace.add_item_to_active_pane(Box::new(chat), None, true, window, cx);
        });
        let chat_count = |cx: &mut gpui::VisualTestContext| {
            workspace.read_with(cx, |workspace, cx| {
                workspace.items_of_type::<ChatView>(cx).count()
            })
        };
        let hidden = |cx: &mut gpui::VisualTestContext| {
            cx.update(|_, cx| {
                CommandPaletteFilter::try_global(cx)
                    .is_some_and(|filter| filter.is_hidden(&NewClaudeChat))
            })
        };
        assert_eq!(chat_count(cx), 1);
        assert!(!hidden(cx));

        set_enabled(false, cx);
        assert_eq!(chat_count(cx), 0);
        assert!(hidden(cx));

        set_enabled(true, cx);
        assert!(!hidden(cx));
    }
}
