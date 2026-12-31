//! Runs the scheduled agent workflows when their time comes, for as long as Crab is open: each in
//! a window that has the folders open it was scheduled from. How it went is kept with the
//! schedule, for whoever looks later.

use crate::{
    events::{ChangeKind, DiagramEvents},
    run::{AgentChatRuns, RunStarter},
    view::display_title,
};
use anyhow::Result;
use gpui::{App, AppContext as _, AsyncApp, Context, Entity, Window, WindowHandle};
use i18n::t;
use orchestrator::{
    Diagram, DiagramStore, diagrams_directory, now_ms,
    schedule::{Schedule, Schedules},
};
use std::{path::PathBuf, rc::Rc, sync::Arc, time::Duration};
use util::ResultExt as _;
use workspace::{MultiWorkspace, Toast, Workspace, notifications::NotificationId};

/// How often the clock is looked at.
const CHECK_INTERVAL: Duration = Duration::from_secs(5);

/// Starts looking for workflows to run. Only the app itself calls this: tests must not run what
/// the user scheduled.
pub fn start_scheduler(cx: &mut App) {
    let store = Arc::new(DiagramStore::new(diagrams_directory(paths::data_dir())));
    let starter: Rc<dyn RunStarter> = Rc::new(AgentChatRuns);
    cx.spawn(async move |cx| {
        let mut known = Schedules::new();
        let mut failed = false;
        loop {
            cx.background_executor().timer(CHECK_INTERVAL).await;
            match check(&store, &starter, &mut known, now_ms(), cx).await {
                Ok(()) => failed = false,
                // A damaged file stays so: it is logged once, not at every look.
                Err(error) if !failed => {
                    failed = true;
                    Err::<(), _>(error).log_err();
                }
                Err(_) => {}
            }
        }
    })
    .detach();
}

/// Runs what is due at `now`, and tells the panel and the open tabs of each schedule that is not
/// as `known`: another Crab may have changed it.
async fn check(
    store: &Arc<DiagramStore>,
    starter: &Rc<dyn RunStarter>,
    known: &mut Schedules,
    now: u64,
    cx: &mut AsyncApp,
) -> Result<()> {
    let load = |miss_late: bool| {
        let schedules = store.schedules();
        async move {
            if miss_late {
                schedules.miss_late(now)?;
            }
            schedules.load()
        }
    };
    let mut schedules = cx.background_spawn(load(true)).await?;
    let mut ran = false;
    for (id, schedule) in &schedules {
        if let Some(due) = schedule.next.filter(|due| *due <= now) {
            ran |= run_due(store, starter, id, schedule, due, now, cx).await?;
        }
    }
    if ran {
        schedules = cx.background_spawn(load(false)).await?;
    }
    let ids = schedules.keys().chain(known.keys());
    let changed: std::collections::BTreeSet<String> = ids
        .filter(|id| schedules.get(*id) != known.get(*id))
        .cloned()
        .collect();
    *known = schedules;
    cx.update(|cx| {
        for id in &changed {
            DiagramEvents::emit(id, ChangeKind::Scheduled, None, cx);
        }
    });
    Ok(())
}

/// Runs diagram `id`, due at `due`, if a window has its project open. Returns whether its turn was
/// taken here; without such a window it is left for another Crab, or until it is too late.
async fn run_due(
    store: &Arc<DiagramStore>,
    starter: &Rc<dyn RunStarter>,
    id: &str,
    schedule: &Schedule,
    due: u64,
    now: u64,
    cx: &mut AsyncApp,
) -> Result<bool> {
    let Some((window, workspace)) = cx.update(|cx| workspace_with(&schedule.folders, cx)) else {
        return Ok(false);
    };
    let (taken, diagram) = cx
        .background_spawn({
            let (store, id) = (store.clone(), id.to_string());
            async move {
                let taken = store.schedules().claim(&id, due, now)?;
                anyhow::Ok((taken, store.load(&id)))
            }
        })
        .await?;
    if !taken {
        return Ok(false);
    }
    let starter = starter.clone();
    let started = window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                start(workspace, diagram, starter.as_ref(), window, cx)
            })
        })
        .unwrap_or_else(|error| Err(format!("{error:#}")));
    if let Err(why) = started {
        let (schedules, id) = (store.schedules(), id.to_string());
        cx.background_spawn(async move { schedules.refused(&id, due, why) })
            .await?;
    }
    Ok(true)
}

/// Starts `diagram` in `workspace` and says so there; otherwise says why not, and returns it.
fn start(
    workspace: &mut Workspace,
    diagram: Result<Diagram>,
    starter: &dyn RunStarter,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Result<(), String> {
    let diagram = diagram.map_err(|error| format!("{error:#}"))?;
    let name = display_title(&diagram.title);
    let started = (|| {
        let workflow = diagram
            .to_workflow()
            .map_err(|error| format!("{error:#}"))?;
        if agent_chat::diagram_is_running(&diagram.id, cx) {
            return Err(t!("its previous run was still going").to_string());
        }
        starter
            .start(workspace, &diagram, workflow.clone(), window, cx)
            .map(|run| run.set_scheduled(cx))
            .ok_or_else(|| {
                agent_chat::why_not_run(&workflow, cx)
                    .unwrap_or_else(|| t!("it was refused").to_string())
            })
    })();
    let message = match &started {
        Ok(()) => t!("'{name}' started, as scheduled", name = name),
        Err(why) => t!(
            "Couldn't run '{name}' as scheduled: {why}",
            name = name,
            why = why
        ),
    };
    struct Scheduled;
    workspace.show_toast(
        Toast::new(NotificationId::unique::<Scheduled>(), message.to_string()).autohide(),
        cx,
    );
    started
}

/// The folders of the project open in `workspace`, for a schedule. A project on another computer
/// has none: its paths mean something else here.
pub(crate) fn project_folders(workspace: &Workspace, cx: &App) -> Vec<PathBuf> {
    if !workspace.project().read(cx).is_local() {
        return Vec::new();
    }
    workspace
        .root_paths(cx)
        .iter()
        .map(|path| path.to_path_buf())
        .collect()
}

/// A window and the workspace in it that has just `folders` open, in the same order: agents work
/// in the first one.
fn workspace_with(
    folders: &[PathBuf],
    cx: &App,
) -> Option<(WindowHandle<MultiWorkspace>, Entity<Workspace>)> {
    cx.windows()
        .into_iter()
        .filter_map(|window| window.downcast::<MultiWorkspace>())
        .find_map(|window| {
            let workspace = window
                .read(cx)
                .ok()?
                .workspaces()
                .find(|workspace| project_folders(workspace.read(cx), cx) == folders)?
                .clone();
            Some((window, workspace))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run::tests::{FakeStarter, runnable};
    use gpui::TestAppContext;
    use orchestrator::{
        TimeOfDay,
        schedule::{Outcome, Repeat},
    };

    const MINUTE: u64 = 60_000;

    /// A window with `/project` open.
    async fn open_project(cx: &mut TestAppContext) {
        cx.update(|cx| {
            workspace::AppState::test(cx);
            crate::init(cx);
        });
        let files = fs::FakeFs::new(cx.executor());
        files.insert_tree("/project", serde_json::json!({})).await;
        let project =
            project::Project::test(files, [std::path::Path::new("/project")], cx).await;
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
        cx.run_until_parked();
    }

    /// A saved workflow, daily in `folder`, and when it is due.
    fn scheduled(store: &DiagramStore, folder: &str) -> (Diagram, u64) {
        let diagram = store.save_new(runnable()).unwrap();
        let daily = Repeat::Daily(TimeOfDay::parse("09:00").unwrap());
        let schedule = store
            .schedules()
            .set(&diagram.id, daily, vec![folder.into()], now_ms())
            .unwrap();
        (diagram, schedule.next.unwrap())
    }

    async fn look(
        store: &Arc<DiagramStore>,
        starter: &Rc<FakeStarter>,
        now: u64,
        cx: &mut TestAppContext,
    ) {
        let starter: Rc<dyn RunStarter> = starter.clone();
        check(store, &starter, &mut Schedules::new(), now, &mut cx.to_async())
            .await
            .unwrap();
        cx.run_until_parked();
    }

    #[gpui::test]
    async fn a_scheduled_workflow_runs_once_when_its_time_comes(cx: &mut TestAppContext) {
        open_project(cx).await;
        let directory = tempfile::tempdir().unwrap();
        let store = Arc::new(DiagramStore::new(directory.path().to_path_buf()));
        let (diagram, due) = scheduled(&store, "/project");
        let starter = Rc::new(FakeStarter::default());

        look(&store, &starter, due - 1, cx).await;
        assert!(starter.started_ids().is_empty(), "not yet");
        look(&store, &starter, due + 5_000, cx).await;
        look(&store, &starter, due + 10_000, cx).await;
        assert_eq!(starter.started_ids(), std::slice::from_ref(&diagram.id));

        let schedule = store.schedules().load().unwrap()[&diagram.id].clone();
        assert_eq!(schedule.last.unwrap().outcome, Outcome::Started);
        assert!(schedule.next.unwrap() > due + MINUTE);
    }

    #[gpui::test]
    async fn a_workflow_of_another_project_does_not_run_and_is_missed(cx: &mut TestAppContext) {
        open_project(cx).await;
        let directory = tempfile::tempdir().unwrap();
        let store = Arc::new(DiagramStore::new(directory.path().to_path_buf()));
        let (diagram, due) = scheduled(&store, "/elsewhere");
        let starter = Rc::new(FakeStarter::default());

        look(&store, &starter, due + MINUTE, cx).await;
        let schedule = store.schedules().load().unwrap()[&diagram.id].clone();
        assert_eq!(schedule.next, Some(due), "left for a Crab that has the project open");

        look(&store, &starter, due + 61 * MINUTE, cx).await;
        assert!(starter.started_ids().is_empty());
        let schedule = store.schedules().load().unwrap()[&diagram.id].clone();
        assert_eq!(schedule.last.unwrap().outcome, Outcome::Missed);
    }

    #[gpui::test]
    async fn a_workflow_that_cannot_run_says_why(cx: &mut TestAppContext) {
        open_project(cx).await;
        let directory = tempfile::tempdir().unwrap();
        let store = Arc::new(DiagramStore::new(directory.path().to_path_buf()));
        let (diagram, due) = scheduled(&store, "/project");
        store
            .update(&diagram.id, |diagram| diagram.nodes[0].prompt.clear())
            .unwrap();
        let starter = Rc::new(FakeStarter::default());

        look(&store, &starter, due, cx).await;
        assert!(starter.started_ids().is_empty());
        let schedule = store.schedules().load().unwrap()[&diagram.id].clone();
        let Outcome::Refused(why) = schedule.last.unwrap().outcome else {
            panic!("it was refused");
        };
        assert!(why.contains("empty prompt"), "{why}");
    }
}
