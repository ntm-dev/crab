//! Removes the sessions agents keep of the chats of workflow nodes, when the user turned that on
//! (`agent_chat.clean_up_agent_sessions`). Crab has its own copy of every chat, so the agent's is
//! only good for carrying on with it: a chat without one is carried on with from Crab's copy,
//! sent as text (see [`crate::session::SessionMetadata::agent_session_removed`]).

use crate::{
    AgentChatSettings,
    session::{AgentStore, SessionMetadata},
    workflow_run::{RunsInUse, runs_directory},
};
use collections::{HashMap, HashSet};
use gpui::{App, AppContext as _, AsyncApp, Entity};
use orchestrator::{Run, SavedRun, Status};
use settings::Settings as _;
use std::time::Duration;
use util::ResultExt as _;

/// How long a chat must have been left alone, in seconds. The setting's description says it.
const LEFT_ALONE: i64 = 7 * 24 * 60 * 60;
const FIRST_LOOK: Duration = Duration::from_secs(60);
const LOOK_EVERY: Duration = Duration::from_secs(60 * 60);

pub(crate) fn is_on(cx: &App) -> bool {
    let settings = AgentChatSettings::get_global(cx);
    settings.enabled && settings.clean_up_agent_sessions
}

/// Looks for sessions to remove for as long as the app runs, while the setting is on.
pub(crate) fn watch(store: &Entity<AgentStore>, cx: &mut App) {
    let store = store.downgrade();
    cx.spawn(async move |cx| {
        cx.background_executor().timer(FIRST_LOOK).await;
        while let Some(store) = store.upgrade() {
            if cx.update(|cx| is_on(cx)) {
                clean_up(&store, cx).await.log_err();
            }
            drop(store);
            cx.background_executor().timer(LOOK_EVERY).await;
        }
    })
    .detach();
}

/// The chats whose agent sessions may go: those of done nodes in runs that ended, left alone for
/// long enough. A chat no run knows, and one another chat is still to be forked from, keeps its.
fn chats_to_clean<'a>(
    runs: &[Run],
    chats: impl Iterator<Item = &'a SessionMetadata> + Clone,
    now: i64,
) -> Vec<String> {
    // By chat: whether every node it worked for is done with it.
    let mut settled: HashMap<&str, bool> = HashMap::default();
    for run in runs {
        let has_ended = run.is_finished();
        for state in run.states.values() {
            let done = has_ended && state.status == Status::Done;
            let tried = state.tries.iter().filter_map(|attempt| attempt.chat.as_deref());
            for chat in tried.chain(state.chat.as_deref()) {
                *settled.entry(chat).or_insert(true) &= done;
            }
        }
    }
    let forked: HashSet<&str> = chats
        .clone()
        .filter_map(|chat| chat.fork_source.as_deref())
        .collect();
    chats
        .filter(|chat| {
            chat.workflow
                && settled.get(chat.id.as_str()) == Some(&true)
                && now.saturating_sub(chat.updated_at) >= LEFT_ALONE
                && chat
                    .native_session_id
                    .as_deref()
                    .is_some_and(|session| !forked.contains(session))
        })
        .map(|chat| chat.id.clone())
        .collect()
}

async fn clean_up(store: &Entity<AgentStore>, cx: &mut AsyncApp) -> anyhow::Result<()> {
    store
        .update(cx, |store, cx| store.saved_chats_loaded(cx))
        .await?;
    let runs: Vec<SavedRun> = cx
        .background_spawn(async move { Run::saved_runs(&runs_directory()) })
        .await;
    let chats = cx.update(|cx| {
        let in_use = RunsInUse::new(cx);
        let runs: Vec<Run> = runs
            .into_iter()
            .filter(|saved| !in_use.contains(&saved.path))
            .map(|saved| saved.run)
            .collect();
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        chats_to_clean(&runs, store.read(cx).sessions_metadata(), now)
    });
    for chat in chats {
        // It may have been turned off while the earlier ones were removed.
        if !cx.update(|cx| is_on(cx)) {
            break;
        }
        store
            .update(cx, |store, cx| store.remove_agent_session(&chat, cx))
            .await
            .log_err();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AgentKind, session::RunSettings};
    use orchestrator::Workflow;

    fn chat(id: &str, updated_at: i64) -> SessionMetadata {
        let mut chat = SessionMetadata::new(
            AgentKind::Claude,
            "/project".into(),
            RunSettings::default(),
        );
        chat.id = id.into();
        chat.updated_at = updated_at;
        chat.native_session_id = Some(format!("session-of-{id}"));
        chat.workflow = true;
        chat
    }

    /// "api" done in its second chat and "ui" failed.
    fn run() -> Run {
        let mut run = Run::new(
            Workflow::parse(
                "name = \"w\"\n[[task]]\nid = \"api\"\nprompt = \"a\"\nretries = 1\n\
                 [[task]]\nid = \"ui\"\nprompt = \"b\"\n",
            )
            .unwrap(),
        )
        .unwrap();
        run.start("api").unwrap();
        run.set_chat("api", "api-1").unwrap();
        run.fail("api", "flaky").unwrap();
        run.start("api").unwrap();
        run.set_chat("api", "api-2").unwrap();
        run.finish("api").unwrap();
        run.start("ui").unwrap();
        run.set_chat("ui", "ui-1").unwrap();
        run
    }

    #[test]
    fn only_done_nodes_of_ended_runs_left_alone_for_a_week_lose_their_session() {
        let now = 100 * LEFT_ALONE;
        let old = now - LEFT_ALONE;
        let mut chats = vec![
            chat("api-1", old),
            chat("api-2", old),
            chat("ui-1", old),
            chat("of-no-run", old),
        ];
        let mut run = run();
        let clean = |run: &Run, chats: &[SessionMetadata]| {
            chats_to_clean(std::slice::from_ref(run), chats.iter(), now)
        };
        assert!(clean(&run, &chats).is_empty(), "the run goes on");
        run.fail("ui", "broke").unwrap();
        assert_eq!(clean(&run, &chats), ["api-1", "api-2"], "not the failed one");

        chats[1].updated_at = old + 1;
        assert_eq!(clean(&run, &chats), ["api-1"], "talked to since");
        let mut fork = chat("fork", now);
        fork.workflow = false;
        fork.native_session_id = None;
        fork.fork_source = Some("session-of-api-1".into());
        chats.push(fork);
        assert!(clean(&run, &chats).is_empty(), "a fork is still to copy it");
        chats.pop();
        chats[0].workflow = false;
        assert!(clean(&run, &chats).is_empty(), "the user's own chat");
        chats[0].workflow = true;
        chats[0].native_session_id = None;
        assert!(clean(&run, &chats).is_empty(), "it has none");
    }
}
