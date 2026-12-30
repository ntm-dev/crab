//! The tasks of a workflow drawn as boxes joined by the dependencies between them. Boxes can be
//! dragged around; a click on one opens its chat.

use crate::{
    agent_panel::{open_chat, store_for},
    session::AgentStore,
    workflow_run::{StatusSource, current_source},
};
use collections::HashMap;
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ParentElement, PathBuilder, Pixels, Point, Render, Styled, Subscription,
    TaskExt as _, WeakEntity, Window, canvas, div, point, px,
};
use i18n::t;
use orchestrator::Status;
use theme::ActiveTheme as _;
use ui::prelude::*;
use workspace::{ModalView, Toast, Workspace, notifications::NotificationId};

const NODE_WIDTH: f32 = 180.;
const NODE_HEIGHT: f32 = 44.;
const COLUMN_GAP: f32 = 80.;
const ROW_GAP: f32 = 24.;
const MARGIN: f32 = 20.;
/// A press that moves less than this is a click, not a drag.
const CLICK_SLOP: f32 = 4.;

/// Where each task's box starts: one column per layer, tasks of a layer stacked in a column.
fn initial_positions(layers: &[Vec<&str>]) -> HashMap<String, Point<Pixels>> {
    let mut positions = HashMap::default();
    for (column, layer) in layers.iter().enumerate() {
        for (row, id) in layer.iter().enumerate() {
            positions.insert(
                id.to_string(),
                point(
                    px(MARGIN + column as f32 * (NODE_WIDTH + COLUMN_GAP)),
                    px(MARGIN + row as f32 * (NODE_HEIGHT + ROW_GAP)),
                ),
            );
        }
    }
    positions
}

struct Drag {
    id: String,
    pressed_at: Point<Pixels>,
    started_from: Point<Pixels>,
    moved: bool,
}

pub(crate) fn show_workflow_canvas(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    struct CanvasToast;
    let Some(source) = current_source(cx) else {
        workspace.show_toast(
            Toast::new(
                NotificationId::unique::<CanvasToast>(),
                t!("No workflow has been run yet.").to_string(),
            )
            .autohide(),
            cx,
        );
        return;
    };
    let store = store_for(workspace, cx);
    let weak = cx.entity().downgrade();
    workspace.toggle_modal(window, cx, |_, cx| CanvasModal::new(source, store, weak, cx));
}

struct CanvasModal {
    source: StatusSource,
    store: Entity<AgentStore>,
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    positions: HashMap<String, Point<Pixels>>,
    drag: Option<Drag>,
    _observation: Option<Subscription>,
}

impl CanvasModal {
    fn new(
        source: StatusSource,
        store: Entity<AgentStore>,
        workspace: WeakEntity<Workspace>,
        cx: &mut Context<Self>,
    ) -> Self {
        let positions = initial_positions(&source.run(cx).workflow.layers());
        let observation = source.observe(cx);
        Self {
            source,
            store,
            workspace,
            focus_handle: cx.focus_handle(),
            positions,
            drag: None,
            _observation: observation,
        }
    }

    fn press(&mut self, id: &str, event: &MouseDownEvent) {
        let Some(position) = self.positions.get(id) else {
            return;
        };
        self.drag = Some(Drag {
            id: id.to_string(),
            pressed_at: event.position,
            started_from: *position,
            moved: false,
        });
    }

    fn move_to(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(drag) = self.drag.as_mut() else {
            return;
        };
        let delta = event.position - drag.pressed_at;
        if !drag.moved && (f32::from(delta.x).abs() + f32::from(delta.y).abs()) < CLICK_SLOP {
            return;
        }
        drag.moved = true;
        let target = drag.started_from + delta;
        let id = drag.id.clone();
        self.positions.insert(
            id,
            point(
                target.x.max(px(0.)),
                target.y.max(px(0.)),
            ),
        );
        cx.notify();
    }

    /// Ends a press: a drag stays where it was dropped, a click opens the task's chat.
    fn release(&mut self, _: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = self.drag.take() else {
            return;
        };
        if drag.moved {
            return;
        }
        let Some(chat) = self
            .source
            .run(cx)
            .states
            .get(&drag.id)
            .and_then(|state| state.chat.clone())
        else {
            return;
        };
        let opening = self
            .store
            .update(cx, |store, cx| store.open_session(&chat, cx));
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |this, cx| {
            let session = opening.await?;
            workspace.update_in(cx, |workspace, window, cx| {
                open_chat(workspace, session, window, cx)
            })?;
            this.update(cx, |_, cx| cx.emit(DismissEvent))?;
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }
}

impl EventEmitter<DismissEvent> for CanvasModal {}

impl Focusable for CanvasModal {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ModalView for CanvasModal {}

impl Render for CanvasModal {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let run = self.source.run(cx).clone();
        let colors = cx.theme().colors().clone();
        let status_colors = cx.theme().status().clone();
        let node_size = point(px(NODE_WIDTH), px(NODE_HEIGHT));

        // A line from the right edge of each task a task waits for to the task's left edge.
        let mut edges: Vec<(Point<Pixels>, Point<Pixels>)> = Vec::new();
        for task in &run.workflow.tasks {
            let Some(to) = self.positions.get(&task.id) else {
                continue;
            };
            for dependency in task.waits_for() {
                if let Some(from) = self.positions.get(dependency) {
                    edges.push((
                        point(from.x + node_size.x, from.y + node_size.y / 2.),
                        point(to.x, to.y + node_size.y / 2.),
                    ));
                }
            }
        }
        let line_color = colors.text_muted;
        let lines = canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                for (from, to) in edges {
                    let (from, to) = (bounds.origin + from, bounds.origin + to);
                    let mut builder = PathBuilder::stroke(px(1.5));
                    builder.move_to(from);
                    builder.line_to(to);
                    // A small arrowhead at the task that waits.
                    builder.move_to(to);
                    builder.line_to(point(to.x - px(7.), to.y - px(4.)));
                    builder.move_to(to);
                    builder.line_to(point(to.x - px(7.), to.y + px(4.)));
                    if let Ok(path) = builder.build() {
                        window.paint_path(path, line_color);
                    }
                }
            },
        )
        .absolute()
        .size_full();

        let nodes: Vec<_> = run
            .workflow
            .tasks
            .iter()
            .filter_map(|task| {
                let position = *self.positions.get(&task.id)?;
                let status = run
                    .states
                    .get(&task.id)
                    .map_or(Status::Blocked, |state| state.status);
                let background = match status {
                    Status::Blocked => colors.element_background,
                    Status::Ready | Status::Paused => status_colors.warning_background,
                    Status::Running => status_colors.info_background,
                    Status::Done => status_colors.success_background,
                    Status::Failed => status_colors.error_background,
                };
                let id = task.id.clone();
                Some(
                    div()
                        .id(SharedString::from(format!("workflow-node-{}", task.id)))
                        .absolute()
                        .left(position.x)
                        .top(position.y)
                        .w(px(NODE_WIDTH))
                        .h(px(NODE_HEIGHT))
                        .px_2()
                        .flex()
                        .flex_col()
                        .justify_center()
                        .rounded_md()
                        .border_1()
                        .border_color(colors.border)
                        .bg(background)
                        .cursor_pointer()
                        .child(div().text_color(colors.text).child(task.id.clone()))
                        .child(
                            div()
                                .text_xs()
                                .text_color(colors.text_muted)
                                .child(crate::workflow_run::status_label(status)),
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, event: &MouseDownEvent, _, _| {
                                this.press(&id, event)
                            }),
                        ),
                )
            })
            .collect();

        div()
            .key_context("AgentChatWorkflowCanvas")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::cancel))
            .elevation_3(cx)
            .w(px(960.))
            .h(px(560.))
            .overflow_hidden()
            .relative()
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                this.move_to(event, cx)
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::release))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _, _, _| this.drag = None))
            .child(lines)
            .children(nodes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boxes_start_in_one_column_per_layer() {
        let positions = initial_positions(&[vec!["a", "b"], vec!["c"]]);
        let a = positions["a"];
        let b = positions["b"];
        let c = positions["c"];
        assert_eq!(a.x, b.x, "same layer, same column");
        assert!(b.y > a.y, "tasks of a layer are stacked");
        assert!(c.x > a.x + px(NODE_WIDTH), "the next layer is to the right, clear of the boxes");
        assert_eq!(positions.len(), 3);
    }
}
