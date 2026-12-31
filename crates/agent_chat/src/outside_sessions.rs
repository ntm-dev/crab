//! Sessions an agent runs outside Crab, such as in a terminal: which there are, reading along in
//! one, and taking one over, which ends it there and goes on with the same chat here.
//!
//! A chat that is only read along in is an [`AgentSession`] too, so it looks like any other, but
//! the store does not know it and nothing of it is saved (see [`AgentSession::outside`]).

use crate::{
    AgentChatSettings, AgentKind,
    session::{AgentSession, AgentStore},
};
use agent_harness::{RunningSession, RunningState, SessionProcess, view};
use anyhow::Result;
use gpui::{App, Entity, SharedString, Task, TaskExt as _};
use i18n::t;
use settings::Settings as _;
use std::{collections::HashSet, path::PathBuf, time::Duration};

/// How often the running sessions are asked for, which starts a process each time.
const LIST_INTERVAL: Duration = Duration::from_secs(5);
/// How often a chat that is read along in is looked at for something new.
const READ_INTERVAL: Duration = Duration::from_secs(1);
/// How many operations are named before the rest is only counted.
const NAMED_OPERATIONS: usize = 3;

/// The agents that say which sessions they run.
const KINDS: [AgentKind; 2] = [AgentKind::Claude, AgentKind::Opencode];

/// Keeps [`AgentStore::outside_sessions_in`] up to date for as long as the user wants to see them
/// or reads along in one, and looks at a window.
pub(crate) fn watch(store: &Entity<AgentStore>, cx: &mut App) {
    let store = store.downgrade();
    cx.spawn(async move |cx| {
        let mut failed = HashSet::new();
        loop {
            let Ok(wanted) = store.update(cx, |store, cx| {
                let settings = AgentChatSettings::get_global(cx);
                let looks = settings.enabled
                    && (settings.show_outside_sessions || store.reads_along())
                    && cx.active_window().is_some();
                KINDS
                    .into_iter()
                    .filter(|kind| looks && settings.agents().contains(kind))
                    .collect::<Vec<_>>()
            }) else {
                return;
            };
            for kind in wanted {
                let Some(store) = store.upgrade() else {
                    return;
                };
                match cx.update(|cx| refresh(&store, kind, cx)).await {
                    Ok(()) => {
                        failed.remove(&kind);
                    }
                    // An older version of the agent cannot say: it is logged once.
                    Err(error) => {
                        if failed.insert(kind) {
                            log::info!("running {} sessions unavailable: {error:#}", kind.label());
                        }
                    }
                }
            }
            cx.background_executor().timer(LIST_INTERVAL).await;
        }
    })
    .detach();
}

/// Asks now which sessions `kind` runs, and what they do.
pub(crate) fn refresh(
    store: &Entity<AgentStore>,
    kind: AgentKind,
    cx: &mut App,
) -> Task<Result<()>> {
    let listing = store.update(cx, |store, cx| store.list_running(kind, cx));
    let store = store.downgrade();
    cx.spawn(async move |cx| {
        let sessions = listing.await?;
        store.update(cx, |store, cx| store.set_running(kind, sessions, cx))
    })
}

/// Asks every agent now, so that sessions the user just chose to see do not wait for [`watch`].
pub(crate) fn refresh_all(store: &Entity<AgentStore>, cx: &mut App) {
    for kind in KINDS {
        if AgentChatSettings::get_global(cx).agents().contains(&kind) {
            let refreshing = refresh(store, kind, cx);
            store
                .update(cx, |store, cx| store.show_waiting(refreshing, None, cx))
                .detach_and_log_err(cx);
        }
    }
}

/// Ends `session`, or stops what it does if [`SessionProcess::Service`] runs it, and asks again
/// which there are.
pub(crate) fn end(
    store: &Entity<AgentStore>,
    session: &RunningSession,
    cx: &mut App,
) -> Task<Result<()>> {
    let kind = AgentKind::of(session.agent);
    let harness = store.update(cx, |store, _| store.harness(kind));
    let id = session.id.clone();
    let ending =
        gpui_tokio::Tokio::spawn(cx, async move { harness.end_running_session(&id).await });
    let store = store.clone();
    cx.spawn(async move |cx| {
        ending.await??;
        cx.update(|cx| refresh(&store, kind, cx)).await
    })
}

/// The folder of `roots` that `session` works in or under.
pub(crate) fn root_of(session: &RunningSession, roots: &[PathBuf]) -> Option<PathBuf> {
    roots
        .iter()
        .filter(|root| session.cwd.starts_with(root))
        .max_by_key(|root| root.components().count())
        .cloned()
}

/// Where `session` runs, in a word or two.
pub(crate) fn place(session: &RunningSession) -> SharedString {
    match session.process {
        SessionProcess::Foreground(_) => t!("In a terminal"),
        SessionProcess::Background(_) => t!("In the background"),
        SessionProcess::Service => t!("In {agent}", agent = AgentKind::of(session.agent).label()),
    }
}

/// Reads `running`, and goes on reading it for as long as the chat this returns is kept.
pub(crate) fn follow(
    store: &Entity<AgentStore>,
    running: RunningSession,
    cx: &mut App,
) -> Task<Result<Entity<AgentSession>>> {
    let kind = AgentKind::of(running.agent);
    let (harness, reading) = store.update(cx, |store, cx| {
        let harness = store.harness(kind);
        (harness, store.read_running(kind, &running, cx))
    });
    let store = store.downgrade();
    cx.spawn(async move |cx| {
        let stamp = {
            let (harness, running) = (harness.clone(), running.clone());
            cx.update(|cx| {
                gpui_tokio::Tokio::spawn(cx, async move {
                    harness.external_stamp(&running.cwd, &running.id).await
                })
            })
            .await?
        };
        let events = reading.await?;
        let session = store.update(cx, |store, cx| {
            store.add_outside(kind, running.clone(), events, cx)
        })?;
        let following = session.downgrade();
        let task = cx.spawn(async move |cx| {
            let mut read = stamp;
            loop {
                cx.background_executor().timer(READ_INTERVAL).await;
                if following.upgrade().is_none() {
                    return;
                }
                let stamp = cx
                    .update(|cx| {
                        let (harness, running) = (harness.clone(), running.clone());
                        gpui_tokio::Tokio::spawn(cx, async move {
                            harness.external_stamp(&running.cwd, &running.id).await
                        })
                    })
                    .await
                    .unwrap_or_default();
                if stamp.is_none() || stamp == read {
                    continue;
                }
                let Ok(reading) =
                    store.update(cx, |store, cx| store.read_running(kind, &running, cx))
                else {
                    return;
                };
                match reading.await {
                    Ok(events) => {
                        read = stamp;
                        if following
                            .update(cx, |session, cx| session.show_outside(events, cx))
                            .is_err()
                        {
                            return;
                        }
                    }
                    Err(error) => log::warn!("reading along in {}: {error:#}", running.id),
                }
            }
        });
        session.update(cx, |session, _| session.keep_following(task));
        Ok(session)
    })
}

/// What ending `session` would cut off, for the user to decide: `None` when it is doing nothing.
pub(crate) fn what_it_does(session: &AgentSession) -> Option<String> {
    let running = session.outside()?;
    if session.outside_ended() {
        return None;
    }
    let mut operations: Vec<String> = session
        .running_tools()
        .map(|call| {
            let (label, detail) = view::tool_chip_content(call);
            let detail = detail.lines().next().unwrap_or_default().to_string();
            if detail.is_empty() {
                label.to_string()
            } else {
                format!("{label}: {detail}")
            }
        })
        .collect();
    let more = operations.len().saturating_sub(NAMED_OPERATIONS);
    operations.truncate(NAMED_OPERATIONS);
    let mut list: String = operations
        .iter()
        .map(|operation| format!("\n• {operation}"))
        .collect();
    if more > 0 {
        list.push_str(&format!("\n• {}", t!("{count} other operations", count = more)));
    }
    match &running.state {
        RunningState::Working if operations.is_empty() => {
            Some(t!("It is writing a reply right now, which will be cut off.").to_string())
        }
        RunningState::Working => Some(format!(
            "{}{list}",
            t!("It is doing this right now, which will be cut off:")
        )),
        RunningState::Waiting { .. } if operations.is_empty() => {
            Some(t!("It is waiting for your answer there, which will be dropped.").to_string())
        }
        RunningState::Waiting { .. } => Some(format!(
            "{}{list}",
            t!("It is waiting for your answer there about this, which will not be done:")
        )),
        RunningState::Idle => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{ChatOutcome, tests::new_store};
    use agent_harness::{AgentEvent, DoneStatus, ToolCall};
    use gpui::{AppContext as _, TestAppContext};
    use std::path::Path;

    const KIND: AgentKind = AgentKind::Claude;

    #[gpui::test]
    async fn each_agent_says_only_which_sessions_of_its_own_run(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let (store, claude) = read_along(directory.path(), says("Hello"), cx);
        let other = RunningSession {
            id: "other".into(),
            agent: AgentKind::Opencode.harness_id(),
            process: SessionProcess::Service,
            ..running(RunningState::Working)
        };
        assert_eq!(place(&other), "In OpenCode");
        let opencode = store.update(cx, |store, cx| {
            store.set_running(AgentKind::Opencode, vec![other.clone()], cx);
            store.add_outside(AgentKind::Opencode, other, says("Hi"), cx)
        });
        let ended = |cx: &mut TestAppContext| {
            [&claude, &opencode]
                .map(|session| session.read_with(cx, |session, _| session.outside_ended()))
        };
        assert_eq!(ended(cx), [false, false]);
        cx.update(|cx| {
            let mut settings = AgentChatSettings::get_global(cx).clone();
            settings.show_outside_sessions = true;
            AgentChatSettings::override_global(settings, cx);
        });
        let listed = |cx: &mut TestAppContext| {
            store.read_with(cx, |store, cx| {
                store.outside_sessions_in(&["/app".into()], cx).len()
            })
        };
        assert_eq!(listed(cx), 2);
        store.update(cx, |store, cx| store.set_running(KIND, Vec::new(), cx));
        assert_eq!(ended(cx), [true, false]);
        assert_eq!(listed(cx), 1);
    }

    fn running(state: RunningState) -> RunningSession {
        RunningSession {
            id: "native".into(),
            agent: KIND.harness_id(),
            title: "Fix the login".into(),
            cwd: "/app/web".into(),
            state,
            process: SessionProcess::Foreground(77),
            started_at: 1,
            web_id: None,
        }
    }

    fn says(text: &str) -> Vec<AgentEvent> {
        vec![
            AgentEvent::TextDelta { text: text.into() },
            AgentEvent::AssistantMessageCompleted {
                assistant_message_id: String::new(),
            },
        ]
    }

    fn runs(id: &str, command: &str) -> AgentEvent {
        AgentEvent::ToolCall {
            id: id.into(),
            call: ToolCall::Exec {
                command: command.into(),
            },
        }
    }

    fn read_along(
        directory: &Path,
        events: Vec<AgentEvent>,
        cx: &mut TestAppContext,
    ) -> (Entity<AgentStore>, Entity<AgentSession>) {
        let store = new_store(directory, cx);
        let session = store.update(cx, |store, cx| {
            store.set_running(KIND, vec![running(RunningState::Working)], cx);
            store.add_outside(KIND, running(RunningState::Working), events, cx)
        });
        (store, session)
    }

    fn lines(session: &Entity<AgentSession>, cx: &mut TestAppContext) -> Vec<String> {
        session.read_with(cx, |session, cx| {
            session
                .serialized_entries(cx)
                .iter()
                .filter_map(|entry| {
                    let value = serde_json::to_value(entry).unwrap();
                    Some(value.get("text")?.as_str()?.to_string())
                })
                .collect()
        })
    }

    #[test]
    fn a_session_belongs_to_the_nearest_folder_it_works_under() {
        let session = running(RunningState::Idle);
        let roots = ["/app", "/app/web", "/app/we"].map(PathBuf::from);
        assert_eq!(root_of(&session, &roots), Some("/app/web".into()));
        assert_eq!(root_of(&session, &roots[..1]), Some("/app".into()));
        assert_eq!(root_of(&session, &roots[2..]), None);
    }

    #[gpui::test]
    async fn what_is_new_is_added_and_a_rewind_starts_over(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let mut events = vec![AgentEvent::UserMessage { text: "Hi".into() }];
        events.extend(says("Hello"));
        let (store, session) = read_along(directory.path(), events.clone(), cx);
        assert_eq!(lines(&session, cx), ["Hi", "Hello"]);
        assert!(session.read_with(cx, |session, _| session.is_working()));

        events.extend(says("More"));
        session.update(cx, |session, cx| session.show_outside(events, cx));
        assert_eq!(lines(&session, cx), ["Hi", "Hello", "More"]);

        let other = vec![AgentEvent::UserMessage { text: "Else".into() }];
        session.update(cx, |session, cx| session.show_outside(other, cx));
        assert_eq!(lines(&session, cx), ["Else"]);

        store.update(cx, |store, cx| store.set_running(KIND, Vec::new(), cx));
        session.read_with(cx, |session, _| {
            assert!(session.outside_ended() && !session.is_working());
        });
    }

    #[gpui::test]
    async fn the_subagents_of_a_session_outside_are_shown_while_they_work(
        cx: &mut TestAppContext,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let spawns = |id: &str| AgentEvent::ToolCall {
            id: id.into(),
            call: ToolCall::Unknown {
                name: format!("Agent: {id}"),
                input: None,
            },
        };
        let within = |parent: &str, event: AgentEvent| AgentEvent::Subagent {
            parent_tool_use_id: parent.into(),
            event: Box::new(event),
        };
        let done = AgentEvent::Done {
            status: DoneStatus::Completed,
            result: None,
            error: None,
            session_id: None,
        };
        let own = [
            AgentEvent::HappenedAt { at_ms: 5_000 },
            AgentEvent::UserMessage { text: "Hi".into() },
            spawns("first"),
            spawns("second"),
        ];
        let first = [
            within("first", AgentEvent::HappenedAt { at_ms: 7_000 }),
            within("first", runs("one", "ls")),
        ];
        let second = [within("second", runs("two", "pwd"))];
        let all = |first: &[AgentEvent]| [&own[..], first, &second[..]].concat();
        let (store, session) = read_along(directory.path(), all(&first), cx);
        let working = |cx: &mut TestAppContext| -> Vec<String> {
            session.read_with(cx, |session, _| {
                let running = session.running_subagents();
                running.into_iter().map(|(tool, _)| tool.id.clone()).collect()
            })
        };
        assert_eq!(working(cx), ["first", "second"]);
        session.read_with(cx, |session, _| {
            let Some(crate::session::Entry::User { at, .. }) = session.entries().first() else {
                panic!("the message is shown");
            };
            assert_eq!(*at, 5);
        });

        let chat = session.read_with(cx, |session, _| session.metadata().id.clone());
        let feed = cx.new(|cx| crate::activity::ActivityFeed::new(chat, store.clone(), cx));
        cx.run_until_parked();
        feed.read_with(cx, |feed, _| {
            let titles: Vec<_> = feed.agents().iter().skip(1).map(|agent| &agent.title).collect();
            assert_eq!(titles, ["first", "second"], "it can be watched live");
        });

        let ended = [
            &first[..],
            &[
                within("first", AgentEvent::HappenedAt { at_ms: 9_000 }),
                within("first", done),
            ],
        ]
        .concat();
        session.update(cx, |session, cx| session.show_outside(all(&ended), cx));
        assert_eq!(working(cx), ["second"]);
        session.read_with(cx, |session, _| {
            let (_, first) = session.subagents().find(|(id, _)| *id == "first").unwrap();
            assert_eq!(first.entries().len(), 1, "what was shown is not added again");
            assert_eq!(first.ended_at(), Some(9_000));
        });

        store.update(cx, |store, cx| store.set_running(KIND, Vec::new(), cx));
        assert!(working(cx).is_empty());
    }

    #[gpui::test]
    async fn reading_along_saves_nothing_and_sends_nothing(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let (store, session) = read_along(directory.path(), says("Hello"), cx);
        session.update(cx, |session, cx| {
            session.send_message("not here", cx);
            session.touch(cx);
        });
        cx.executor().advance_clock(Duration::from_secs(60));
        cx.run_until_parked();
        assert_eq!(lines(&session, cx), ["Hello"]);
        assert_eq!(store.read_with(cx, |store, _| store.sessions_metadata().count()), 0);
        let id = session.read_with(cx, |session, _| session.metadata().id.clone());
        let saved = std::fs::read_dir(directory.path())
            .unwrap()
            .flatten()
            .any(|entry| entry.file_name().to_string_lossy().contains(&id));
        assert!(!saved);
    }

    #[gpui::test]
    async fn the_user_is_told_what_ending_it_cuts_off(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let (store, session) = read_along(directory.path(), says("Hello"), cx);
        let told = |cx: &mut TestAppContext| {
            session.read_with(cx, |session, _| what_it_does(session))
        };
        assert!(told(cx).unwrap().contains("writing a reply"));

        let mut events = says("Hello");
        events.push(runs("one", "cargo test"));
        session.update(cx, |session, cx| session.show_outside(events.clone(), cx));
        let working = told(cx).unwrap();
        assert!(working.contains("cargo test") && working.contains("cut off"), "{working}");

        let waiting = running(RunningState::Waiting { on: None });
        store.update(cx, |store, cx| store.set_running(KIND, vec![waiting], cx));
        let waiting = told(cx).unwrap();
        assert!(waiting.contains("cargo test") && waiting.contains("your answer"), "{waiting}");

        let idle = running(RunningState::Idle);
        store.update(cx, |store, cx| store.set_running(KIND, vec![idle], cx));
        assert_eq!(told(cx), None);

        events.push(runs("two", "cargo build"));
        session.update(cx, |session, cx| session.show_outside(events, cx));
        assert_eq!(told(cx), None, "it was still idle when last listed");
        let working = running(RunningState::Working);
        store.update(cx, |store, cx| store.set_running(KIND, vec![working], cx));
        let working = told(cx).unwrap();
        assert!(working.contains("cargo build"), "{working}");
    }

    #[gpui::test]
    async fn crabs_own_sessions_are_not_listed_as_outside(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let store = new_store(directory.path(), cx);
        let listed = |cx: &mut TestAppContext| {
            store.read_with(cx, |store, cx| {
                store
                    .outside_sessions_in(&["/app".into()], cx)
                    .into_iter()
                    .map(|session| session.id)
                    .collect::<Vec<_>>()
            })
        };
        let ended = |cwd: &str| RunningSession {
            id: "ended".into(),
            cwd: cwd.into(),
            ..running(RunningState::Idle)
        };
        let elsewhere = RunningSession {
            id: "elsewhere".into(),
            cwd: "/other".into(),
            ..running(RunningState::Idle)
        };
        let all = vec![running(RunningState::Idle), ended("/app"), elsewhere];
        store.update(cx, |store, cx| store.set_running(KIND, all, cx));
        assert!(listed(cx).is_empty(), "off until the user turns it on");
        cx.update(|cx| {
            let mut settings = AgentChatSettings::get_global(cx).clone();
            settings.show_outside_sessions = true;
            AgentChatSettings::override_global(settings, cx);
        });
        assert_eq!(listed(cx), ["native", "ended"]);

        let shown = store.update(cx, |store, cx| {
            store.add_outside(KIND, ended("/crab/outside"), Vec::new(), cx)
        });
        let taking = store.update(cx, |store, cx| store.take_over(&shown, None, cx));
        let taken = taking.await.unwrap();
        let outcome = |chat: &Entity<AgentSession>, cx: &mut TestAppContext| {
            chat.read_with(cx, |chat, _| chat.metadata().outcome)
        };
        assert_eq!(outcome(&taken, cx), Some(ChatOutcome::Completed));
        let shown = store.update(cx, |store, cx| {
            let working = RunningSession {
                state: RunningState::Working,
                ..ended("/crab/outside")
            };
            store.add_outside(KIND, working, Vec::new(), cx)
        });
        let taking = store.update(cx, |store, cx| store.take_over(&shown, None, cx));
        let taken = taking.await.unwrap();
        assert_eq!(outcome(&taken, cx), None);
        let again = vec![running(RunningState::Idle), ended("/app")];
        store.update(cx, |store, cx| store.set_running(KIND, again, cx));
        assert_eq!(listed(cx), ["native"], "it is a chat of Crab now");
    }

    /// The test agent lists the session `stays` and fails to stop it.
    #[gpui::test]
    async fn a_session_that_could_not_be_ended_says_so(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let store = new_store(directory.path(), cx);
        let named = |id: &str| RunningSession {
            id: id.into(),
            ..running(RunningState::Idle)
        };
        let error = cx.update(|cx| end(&store, &named("stays"), cx)).await;
        let error = error.unwrap_err().to_string();
        assert!(error.contains("stop stays"), "{error}");
        cx.update(|cx| end(&store, &named("gone"), cx))
            .await
            .expect("already gone");
    }

    /// The test agent lists the session `stays` and fails to stop it.
    #[gpui::test]
    async fn a_session_that_may_still_run_is_not_taken_over(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let store = new_store(directory.path(), cx);
        let stays = RunningSession {
            id: "stays".into(),
            cwd: "/crab/outside".into(),
            ..running(RunningState::Working)
        };
        let session = store.update(cx, |store, cx| {
            store.add_outside(KIND, stays, Vec::new(), cx)
        });
        let taking = store.update(cx, |store, cx| store.take_over(&session, None, cx));
        let error = taking.await.map(drop).unwrap_err().to_string();
        assert!(error.contains("stop stays"), "{error}");
        assert_eq!(store.read_with(cx, |store, _| store.sessions_metadata().count()), 0);
    }
}
