//! A diagram open in a tab while a real run of it goes on that something else started, as its
//! schedule does. The first task waits for its time, so no agent is started. In a test binary of
//! its own, with one test: runs are saved in the data directory, which is set once per process.

use fs::FakeFs;
use gpui::TestAppContext;
use orchestrator::{Diagram, DiagramStore, Status, TaskStart};
use orchestrator_ui::{DiagramView, open_diagram};
use settings::SettingsStore;
use std::path::Path;
use workspace::{AppState, MultiWorkspace};

#[gpui::test]
async fn an_open_tab_shows_and_stops_a_run_started_elsewhere_that_waits(cx: &mut TestAppContext) {
    let data = tempfile::tempdir().unwrap();
    paths::set_custom_data_dir(&data.path().to_string_lossy()).unwrap();
    cx.update(|cx| {
        let settings = SettingsStore::test(cx);
        cx.set_global(settings);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        AppState::test(cx);
    });
    let mut diagram = Diagram::new("Nightly");
    let plan = diagram.add_node("Plan", 0., 0.);
    diagram.nodes[0].prompt = "plan it".into();
    diagram.nodes[0].start = Some(TaskStart::AfterMinutes(10));
    let directory = data.path().join("diagrams");
    DiagramStore::new(directory.clone()).save(&diagram).unwrap();

    let files = FakeFs::new(cx.executor());
    files.insert_tree("/project", serde_json::json!({})).await;
    let project = project::Project::test(files, [Path::new("/project")], cx).await;
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
    let view = workspace.update_in(cx, |workspace, window, cx| {
        open_diagram(workspace, &diagram.id, DiagramStore::new(directory), window, cx).unwrap();
        workspace.items_of_type::<DiagramView>(cx).next().unwrap()
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("diagram-run").is_some());
    let planned = format!("diagram-node-status-{plan}");
    assert!(
        cx.debug_bounds(Box::leak(planned.into_boxed_str())).is_some(),
        "the card says when the node will start"
    );

    let card = Box::leak(format!("diagram-node-{plan}").into_boxed_str());
    let card = cx.debug_bounds(card).unwrap().center();
    cx.simulate_click(card, gpui::Modifiers::none());
    cx.run_until_parked();
    let close = cx.debug_bounds("diagram-sidebar-close").unwrap().center();
    cx.simulate_mouse_move(close, None, gpui::Modifiers::none());
    cx.run_until_parked();
    cx.simulate_click(close, gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(cx.debug_bounds("diagram-sidebar").is_none(), "its button closes the sidebar");

    let run = workspace.update_in(cx, |workspace, window, cx| {
        let workflow = diagram.to_workflow().unwrap();
        agent_chat::run_diagram(workspace, &diagram, workflow, window, cx).unwrap()
    });
    cx.executor().advance_clock(std::time::Duration::from_secs(10));
    cx.run_until_parked();

    let shown = view.read_with(cx, |view, _| view.run_handle().cloned().unwrap());
    assert!(shown.is_live() && shown.path() == run.path());
    cx.read(|cx| {
        assert_eq!(run.run(cx).status(&plan), Some(Status::Ready));
        assert!(run.run(cx).states[&plan].tries.is_empty(), "it waits");
        assert!(agent_chat::diagram_is_running(&diagram.id, cx));
    });
    assert!(cx.debug_bounds("diagram-stop").is_some());
    assert!(cx.debug_bounds("diagram-run-status").is_some());

    cx.update(|_, cx| shown.stop(cx));
    cx.run_until_parked();
    cx.read(|cx| {
        assert!(run.run(cx).is_finished());
        assert_eq!(run.run(cx).status(&plan), Some(Status::Failed));
    });
    assert!(cx.debug_bounds("diagram-stop").is_none());
}
