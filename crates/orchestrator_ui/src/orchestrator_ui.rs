mod activity;
mod added_nodes;
mod appearance;
mod broadcast;
mod changed_files;
mod chat_live;
mod chrome;
mod color_picker;
mod context_menu;
mod edge_inspector;
mod edge_paths;
mod edit;
mod events;
mod follow;
pub mod geometry;
mod history;
mod inspector;
mod interaction;
pub mod layout;
mod minimap;
mod node_chat;
mod orchestration;
mod panel;
mod results;
mod run;
mod run_feed;
mod run_status;
mod schedule;
mod scheduler;
mod start_time;
pub mod style;
mod subagent_nodes;
mod task_chips;
mod toolbar;
mod view;

use gpui::{App, actions};
use workspace::Workspace;

pub use edit::Selection;
pub use geometry::{
    BezierPath, EDGE_HIT_TOLERANCE, HANDLE_RADIUS, MAX_ZOOM, MIN_ZOOM, NODE_SIZE, Point, Position,
    Rect, Size, arrow_head, bezier_path, bounds_of_rects, connection_curve, drop_target_at,
    edge_curve, fit, handle_at, handle_point, input_handle_at, node_at, node_rect,
    output_handle_at, sided_edge_curve, to_screen, to_world, viewport_for_bounds, zoom_at,
};
pub use panel::{DiagramPanel, open_diagram};
pub use scheduler::start_scheduler;
pub use view::{BadgeColor, DiagramView, NodeBadge, NodeStatus, node_status_color};

actions!(
    orchestrator_ui,
    [
        /// Toggles focus on the diagrams panel.
        ToggleFocus,
        /// Creates an empty diagram, selects it in the diagrams panel and opens it in a tab.
        NewDiagram,
    ]
);

pub fn init(cx: &mut App) {
    cx.set_global(agent_chat::ChatDetails(chat_live::chat_details));
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace
            .register_action(chat_live::open)
            .register_action(|workspace, _: &ToggleFocus, window, cx| {
                workspace.toggle_panel_focus::<DiagramPanel>(window, cx);
            })
            .register_action(|workspace, _: &NewDiagram, window, cx| {
                if let Some(panel) = workspace.focus_panel::<DiagramPanel>(window, cx) {
                    panel::new_diagram_in_workspace(workspace, &panel, window, cx);
                }
            });
    })
    .detach();
}
