pub mod geometry;
mod panel;
pub mod style;
mod view;

use gpui::{App, actions};
use workspace::Workspace;

pub use geometry::{
    BezierPath, HANDLE_RADIUS, MAX_ZOOM, MIN_ZOOM, NODE_SIZE, Point, Position, Rect, Size,
    arrow_head, bezier_path, bounds_of_rects, edge_curve, fit, input_handle_at, node_at, node_rect,
    output_handle_at, to_screen, to_world, viewport_for_bounds, zoom_at,
};
pub use panel::DiagramPanel;
pub use view::{BadgeColor, DiagramView, NodeBadge, NodeStatus, node_status_color};

actions!(
    orchestrator_ui,
    [
        /// Toggles focus on the diagrams panel.
        ToggleFocus,
        /// Creates an empty diagram and selects it in the diagrams panel.
        NewDiagram,
    ]
);

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace
            .register_action(|workspace, _: &ToggleFocus, window, cx| {
                workspace.toggle_panel_focus::<DiagramPanel>(window, cx);
            })
            .register_action(|workspace, _: &NewDiagram, window, cx| {
                if let Some(panel) = workspace.focus_panel::<DiagramPanel>(window, cx) {
                    panel.update(cx, |panel, cx| panel.new_diagram(cx));
                }
            });
    })
    .detach();
}
