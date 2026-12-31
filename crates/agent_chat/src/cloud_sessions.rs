//! The sessions of the user's Claude Code account that have a page on the web: which there are,
//! and archiving one. What was said in one can only be read there, or in a terminal.

use crate::{
    AgentChatSettings, AgentKind,
    session::{AgentStore, ChatListPrefs},
};
use agent_harness::{CloudSession, RunningState};
use anyhow::Result;
use gpui::{App, Entity, SharedString, Task};
use i18n::t;
use settings::Settings as _;
use std::time::{Duration, Instant};

/// How often it is checked whether the user wants to see them.
const LOOK_INTERVAL: Duration = Duration::from_secs(5);
/// How often the sessions are asked for, which starts a process and asks a server each time.
const LIST_INTERVAL: Duration = Duration::from_secs(60);

/// The agent that has such sessions.
const KIND: AgentKind = AgentKind::Claude;

pub(crate) fn are_shown(cx: &App) -> bool {
    let settings = AgentChatSettings::get_global(cx);
    settings.enabled && settings.show_cloud_sessions && settings.agents().contains(&KIND)
}

/// Keeps [`listed`] up to date for as long as the user wants to see them and looks at a window.
pub(crate) fn watch(store: &Entity<AgentStore>, cx: &mut App) {
    let store = store.downgrade();
    cx.spawn(async move |cx| {
        let mut asked: Option<Instant> = None;
        let mut failed = false;
        loop {
            cx.background_executor().timer(LOOK_INTERVAL).await;
            let Some(store) = store.upgrade() else {
                return;
            };
            let wanted = cx.update(|cx| are_shown(cx) && cx.active_window().is_some());
            if !wanted || asked.is_some_and(|asked| asked.elapsed() < LIST_INTERVAL) {
                continue;
            }
            let is_first = asked.replace(Instant::now()).is_none();
            let refreshing = cx.update(|cx| {
                let refreshing = refresh(&store, cx);
                if is_first {
                    store.update(cx, |store, cx| store.show_waiting(refreshing, None, cx))
                } else {
                    refreshing
                }
            });
            match refreshing.await {
                Ok(()) => failed = false,
                // Signed out, offline, or an older version of the agent: it is logged once.
                Err(error) if !failed => {
                    failed = true;
                    log::info!("cloud sessions unavailable: {error:#}");
                }
                Err(_) => {}
            }
        }
    })
    .detach();
}

/// Asks now which sessions there are.
pub(crate) fn refresh(store: &Entity<AgentStore>, cx: &mut App) -> Task<Result<()>> {
    let harness = store.update(cx, |store, _| store.harness(KIND));
    let listing = gpui_tokio::Tokio::spawn(cx, async move { harness.cloud_sessions().await });
    let store = store.downgrade();
    cx.spawn(async move |cx| {
        let sessions = listing.await??;
        store.update(cx, |store, cx| store.set_cloud_sessions(sessions, cx))
    })
}

/// Archives `session`, or takes it out of the archive, and asks again which there are.
pub(crate) fn archive(
    store: &Entity<AgentStore>,
    session: &CloudSession,
    archived: bool,
    cx: &mut App,
) -> Task<Result<()>> {
    let harness = store.update(cx, |store, _| store.harness(KIND));
    let id = session.id.clone();
    let archiving = gpui_tokio::Tokio::spawn(cx, async move {
        harness.archive_cloud_session(&id, archived).await
    });
    let store = store.clone();
    cx.spawn(async move |cx| {
        archiving.await??;
        cx.update(|cx| refresh(&store, cx)).await
    })
}

/// The owner and name of the repository at `url`, however it is written.
pub(crate) fn repository_of(url: &str) -> Option<(String, String)> {
    let url = url.trim().trim_end_matches('/');
    let mut parts = url
        .strip_suffix(".git")
        .unwrap_or(url)
        .rsplit(['/', ':'])
        .filter(|part| !part.is_empty());
    let (name, owner) = (parts.next()?, parts.next()?);
    Some((owner.to_string(), name.to_string()))
}

/// The sessions to list, newest first: those that work in one of `repositories` unless the user
/// wants to see all projects. One that is listed already because it runs on this computer is
/// left out.
pub(crate) fn listed(
    store: &AgentStore,
    repositories: &[(String, String)],
    cx: &App,
) -> Vec<CloudSession> {
    if !are_shown(cx) {
        return Vec::new();
    }
    let prefs = store.list_prefs();
    let here = store.web_ids_here(cx);
    let mut sessions: Vec<CloudSession> = store
        .cloud_sessions()
        .iter()
        .filter(|session| is_in(session, repositories, prefs))
        .filter(|session| !here.contains(session.id.as_str()))
        .filter(|session| {
            prefs.admits(
                KIND,
                session.state == RunningState::Working,
                matches!(session.state, RunningState::Waiting { .. }),
                session.archived,
            )
        })
        .cloned()
        .collect();
    sessions.sort_by_key(|session| std::cmp::Reverse(session.updated_at));
    sessions
}

fn is_in(session: &CloudSession, repositories: &[(String, String)], prefs: &ChatListPrefs) -> bool {
    prefs.all_projects
        || session.repository.as_ref().is_some_and(|(owner, name)| {
            repositories.iter().any(|(own_owner, own_name)| {
                own_owner.eq_ignore_ascii_case(owner) && own_name.eq_ignore_ascii_case(name)
            })
        })
}

/// Where `session` runs, in a word or two.
pub(crate) fn place(session: &CloudSession) -> SharedString {
    if session.is_remote_control {
        t!("Remote Control")
    } else {
        t!("In the cloud")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{ChatStatusFilter, tests::new_store};
    use agent_harness::{RunningSession, SessionProcess};
    use gpui::TestAppContext;

    fn session(id: &str, name: &str, updated_at: i64) -> CloudSession {
        CloudSession {
            id: id.into(),
            title: id.into(),
            state: RunningState::Idle,
            is_remote_control: false,
            is_connected: false,
            repository: Some(("Me".into(), name.into())),
            branch: None,
            detail: None,
            archived: false,
            updated_at,
        }
    }

    #[test]
    fn repositories_are_known_however_their_address_is_written() {
        let expected = Some(("me".to_string(), "app".to_string()));
        for url in [
            "https://github.com/me/app.git",
            "https://github.com/me/app/",
            "git@github.com:me/app.git",
            "ssh://git@github.com:22/me/app",
        ] {
            assert_eq!(repository_of(url), expected, "{url}");
        }
        assert_eq!(repository_of("app"), None);
    }

    #[gpui::test]
    async fn only_sessions_of_the_project_that_pass_the_filter_are_listed(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let store = new_store(directory.path(), cx);
        let repositories = [("me".to_string(), "app".to_string())];
        let ids = |cx: &mut TestAppContext| {
            store.read_with(cx, |store, cx| {
                listed(store, &repositories, cx)
                    .into_iter()
                    .map(|session| session.id)
                    .collect::<Vec<_>>()
            })
        };
        let sessions = vec![
            session("session_1", "app", 1),
            CloudSession {
                state: RunningState::Working,
                ..session("session_2", "app", 2)
            },
            CloudSession {
                archived: true,
                ..session("session_3", "app", 3)
            },
            session("session_4", "other", 4),
            CloudSession {
                repository: None,
                ..session("session_5", "", 5)
            },
            CloudSession {
                is_remote_control: true,
                ..session("session_6", "app", 6)
            },
        ];
        store.update(cx, |store, cx| store.set_cloud_sessions(sessions, cx));
        assert!(ids(cx).is_empty(), "off until the user turns it on");

        cx.update(|cx| {
            let mut settings = AgentChatSettings::get_global(cx).clone();
            settings.show_cloud_sessions = true;
            settings.show_outside_sessions = true;
            AgentChatSettings::override_global(settings, cx);
        });
        assert_eq!(ids(cx), ["session_6", "session_2", "session_1"]);

        let here = RunningSession {
            id: "native".into(),
            agent: KIND.harness_id(),
            title: "At home".into(),
            cwd: "/app".into(),
            state: RunningState::Idle,
            process: SessionProcess::Foreground(77),
            started_at: 1,
            web_id: Some("session_6".into()),
        };
        store.update(cx, |store, cx| store.set_running(KIND, vec![here], cx));
        assert_eq!(ids(cx), ["session_2", "session_1"], "it is listed as running here");

        let filter = |status: ChatStatusFilter, cx: &mut TestAppContext| {
            store.update(cx, |store, cx| {
                store.update_list_prefs(|prefs| prefs.status_filter = status, cx)
            })
        };
        filter(ChatStatusFilter::Working, cx);
        assert_eq!(ids(cx), ["session_2"]);
        filter(ChatStatusFilter::NeedsInput, cx);
        assert!(ids(cx).is_empty());
        filter(ChatStatusFilter::Archived, cx);
        assert_eq!(ids(cx), ["session_3"]);
        filter(ChatStatusFilter::All, cx);
        store.update(cx, |store, cx| {
            store.update_list_prefs(|prefs| prefs.all_projects = true, cx)
        });
        assert_eq!(ids(cx), ["session_5", "session_4", "session_2", "session_1"]);
    }
}
