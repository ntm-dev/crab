//! Going on with a chat in a terminal of Crab, where the agent's own app shows it.

use crate::{
    AgentKind,
    agent_panel::store_for,
    session::{AgentSession, AgentStore, display_title},
    workflow_run::show,
};
use agent_harness::{AgentEvent, RunningSession, SessionProcess, TerminalChat};
use anyhow::{Context as _, Result, anyhow};
use collections::HashMap;
use gpui::{App, AsyncWindowContext, Context, Entity, Task, WeakEntity, Window};
use i18n::t;
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    process::ExitStatus,
};
use task::{ShellKind, SpawnInTerminal, TaskId};
use terminal_view::{TerminalView, terminal_panel};
use util::ResultExt as _;
use workspace::Workspace;

/// The agent whose chats can be opened in a terminal.
pub(crate) const KIND: AgentKind = AgentKind::Claude;

/// Opens `chat` in a new terminal tab. The task is over once the agent's app there is closed.
fn start(
    workspace: &mut Workspace,
    chat: TerminalChat,
    title: &str,
    folder: PathBuf,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Result<Task<Option<Result<ExitStatus>>>> {
    let harness = store_for(workspace, cx).update(cx, |store, _| store.harness(KIND));
    let (program, arguments) = harness
        .terminal_command(chat)
        .context("Claude Code can't open this chat")?;
    let program = program.to_string_lossy();
    let program = ShellKind::system()
        .try_quote_prefix_aware(&program)
        .context("the path of Claude Code can't be written in the shell")?
        .into_owned();
    let label = display_title(title).to_string();
    let task = SpawnInTerminal {
        id: TaskId(format!("agent-chat-{}", arguments.join("-"))),
        full_label: label.clone(),
        label,
        command_label: format!("claude {}", arguments.join(" ")),
        command: Some(program),
        args: arguments,
        cwd: Some(folder),
        use_new_terminal: true,
        allow_concurrent_runs: true,
        ..Default::default()
    };
    Ok(workspace.spawn_in_terminal(task, window, cx))
}

/// Opens `chat`, which Crab does not run, in a terminal.
pub(crate) fn open(
    workspace: &mut Workspace,
    chat: TerminalChat,
    title: &str,
    folder: PathBuf,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    match start(workspace, chat, title, folder, window, cx) {
        Ok(running) => cx
            .spawn(async move |workspace, cx| {
                if let Some(Err(error)) = running.await {
                    report(&workspace, &error, cx);
                }
            })
            .detach(),
        Err(error) => show(workspace, message(&error), cx),
    }
}

/// The terminal of Crab that `running` goes on in.
pub(crate) fn terminal_of(
    workspace: &WeakEntity<Workspace>,
    running: &RunningSession,
    cx: &App,
) -> Option<Entity<TerminalView>> {
    let SessionProcess::Foreground(process_id) = running.process else {
        return None;
    };
    let workspace = workspace.upgrade()?.read(cx).main_handle().upgrade()?;
    terminal_panel::terminal_running(workspace.read(cx), process_id, cx)
}

pub(crate) fn show_terminal(
    workspace: &WeakEntity<Workspace>,
    terminal: &WeakEntity<TerminalView>,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(terminal) = terminal.upgrade() else {
        return;
    };
    workspace
        .update(cx, |workspace, cx| {
            workspace.in_main_window(window, cx, move |workspace, window, cx| {
                terminal_panel::show_terminal(workspace, &terminal, window, cx);
            })
        })
        .log_err();
}

fn message(error: &anyhow::Error) -> String {
    t!(
        "Couldn't open the chat in a terminal: {error}",
        error = format!("{error:#}")
    )
    .to_string()
}

fn report(workspace: &WeakEntity<Workspace>, error: &anyhow::Error, cx: &mut gpui::AsyncApp) {
    workspace
        .update(cx, |workspace, cx| show(workspace, message(error), cx))
        .log_err();
}

/// Goes on with chat `id` of Crab in a terminal. Crab leaves it alone until it is closed there,
/// then takes in what was said: two processes writing one chat would spoil it.
pub(crate) fn open_own(
    workspace: &mut Workspace,
    id: &str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let store = store_for(workspace, cx);
    let workspace_id = cx.entity_id();
    let opening = store.update(cx, |store, cx| {
        let opening = store.open_session(id, cx);
        store.show_waiting(opening, Some(workspace_id), cx)
    });
    cx.spawn_in(window, async move |workspace, cx| {
        let went_on = async {
            let session = opening.await?;
            go_on(&workspace, &store, &session, cx).await
        }
        .await;
        if let Err(error) = went_on {
            report(&workspace, &error, cx);
        }
    })
    .detach();
}

async fn go_on(
    workspace: &WeakEntity<Workspace>,
    store: &Entity<AgentStore>,
    session: &Entity<AgentSession>,
    cx: &mut AsyncWindowContext,
) -> Result<()> {
    let ending = session
        .update(cx, |session, cx| session.leave_for_terminal(cx))
        .ok_or_else(|| anyhow!(t!("the agent is still at work in it").to_string()))?;
    let said = run(workspace, store, session, ending, cx).await;
    let (said, result) = match said {
        Ok(said) => (said, Ok(())),
        Err(error) => (Vec::new(), Err(error)),
    };
    session.update(cx, |session, cx| session.return_from_terminal(said, cx));
    result
}

/// Returns what was said in the terminal.
async fn run(
    workspace: &WeakEntity<Workspace>,
    store: &Entity<AgentStore>,
    session: &Entity<AgentSession>,
    ending: Task<()>,
    cx: &mut AsyncWindowContext,
) -> Result<Vec<AgentEvent>> {
    ending.await;
    let (id, title, folder) = session.read_with(cx, |session, _| {
        let metadata = session.metadata();
        (
            metadata.native_session_id.clone(),
            metadata.title.clone(),
            metadata.cwd.clone(),
        )
    });
    let id = id.context("the agent has not saved this chat yet")?;
    let before = saved(store, &folder, &id, cx).await?;
    let running = workspace.update_in(cx, |workspace, window, cx| {
        let chat = TerminalChat::Saved(&id);
        start(workspace, chat, &title, folder.clone(), window, cx)
    })??;
    if let Some(ended) = running.await {
        ended?;
    }
    let after = saved(store, &folder, &id, cx).await?;
    Ok(added(before, after))
}

/// What `after` has that `before` did not. What subagents did comes behind the chat itself, so
/// the chat and each subagent grow at an end of their own. After a rewind it is all that was said
/// from there on.
fn added(before: Vec<AgentEvent>, after: Vec<AgentEvent>) -> Vec<AgentEvent> {
    let mut known: HashMap<Option<String>, VecDeque<AgentEvent>> = HashMap::default();
    for event in before {
        known.entry(speaker(&event)).or_default().push_back(event);
    }
    after
        .into_iter()
        .filter(|event| {
            let Some(rest) = known.get_mut(&speaker(event)) else {
                return true;
            };
            let is_known = rest.pop_front().is_some_and(|known| known == *event);
            if !is_known {
                rest.clear();
            }
            !is_known
        })
        .collect()
}

/// The tool call that started the subagent `event` is about, or `None` for the chat itself.
fn speaker(event: &AgentEvent) -> Option<String> {
    match event {
        AgentEvent::Subagent {
            parent_tool_use_id, ..
        } => Some(parent_tool_use_id.clone()),
        _ => None,
    }
}

async fn saved(
    store: &Entity<AgentStore>,
    folder: &Path,
    id: &str,
    cx: &mut AsyncWindowContext,
) -> Result<Vec<AgentEvent>> {
    let harness = store.update(cx, |store, _| store.harness(KIND));
    let (folder, id) = (folder.to_path_buf(), id.to_string());
    let reading = cx.update(|_, cx| {
        gpui_tokio::Tokio::spawn(cx, async move {
            harness.external_history(&folder, &id).await
        })
    })?;
    Ok(reading.await??)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(text: &str) -> AgentEvent {
        AgentEvent::UserMessage { text: text.into() }
    }

    fn within(parent: &str, text: &str) -> AgentEvent {
        AgentEvent::Subagent {
            parent_tool_use_id: parent.into(),
            event: Box::new(said(text)),
        }
    }

    #[test]
    fn what_was_said_in_the_terminal_is_found_behind_each_speaker() {
        let before = vec![said("one"), said("one"), within("a", "x")];
        assert_eq!(added(before.clone(), before.clone()), []);
        let after = vec![
            said("one"),
            said("one"),
            said("one"),
            said("two"),
            within("a", "x"),
            within("a", "y"),
            within("b", "x"),
        ];
        assert_eq!(
            added(before, after),
            [
                said("one"),
                said("two"),
                within("a", "y"),
                within("b", "x"),
            ]
        );
    }

    #[test]
    fn after_a_rewind_all_from_there_on_is_new() {
        let before = vec![said("one"), said("two"), said("three")];
        let after = vec![said("one"), said("other"), said("three")];
        assert_eq!(added(before, after), [said("other"), said("three")]);
    }
}
