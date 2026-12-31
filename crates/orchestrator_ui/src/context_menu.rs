//! The menu a right click opens: on a node, what can be done to that node; anywhere else on
//! the diagram, what can be done to the diagram. It does not change the selection, so the view
//! does not scroll away from the menu to reveal a node beside the inspector.

use crate::{
    edit::{NodeRole, Selection},
    geometry::{NODE_SIZE, Point, handle_at, node_at, to_world},
    minimap::MinimapView as _,
    node_chat::NodeChat,
    panel::export_diagram,
    view::DiagramView,
};
use gpui::{
    Anchor, Context, DismissEvent, Entity, Focusable as _, MouseDownEvent, Pixels, Subscription,
    WeakEntity, Window, anchored, deferred,
};
use i18n::t;
use orchestrator::Node;
use ui::{ContextMenu, ContextMenuEntry, prelude::*};
use util::ResultExt as _;

/// How far a duplicate sits from the node it copies, right and down, in world units.
const DUPLICATE_OFFSET: f32 = 32.;

/// What a right click was on.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum MenuTarget {
    Node(String),
    /// The background, at this point in world units: where "Add node" puts the new node.
    Background(Point),
}

pub(crate) struct OpenContextMenu {
    #[cfg(test)]
    pub(crate) target: MenuTarget,
    menu: Entity<ContextMenu>,
    /// Where the right click was, in window coordinates.
    position: gpui::Point<Pixels>,
    _dismissed: Subscription,
}

impl DiagramView {
    /// Opens the menu of whatever is under the pointer, closing any popover that was open. A
    /// past run looked at has no menu: everything in it edits the diagram. Nor has a node the run
    /// added, where no node of the diagram (drawn over it) is.
    pub(crate) fn open_context_menu(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.viewing() {
            return;
        }
        let local = self.local(event.position);
        let viewport = self.diagram.viewport;
        let target = match node_at(&self.diagram, &viewport, local) {
            Some(id) => MenuTarget::Node(id),
            None if handle_at(&self.diagram, &viewport, local).is_none()
                && (self.added_at(local).is_some() || self.subagent_at(local).is_some()) =>
            {
                return;
            }
            None => MenuTarget::Background(to_world(&viewport, local)),
        };
        self.editing.gesture = None;
        self.pan = None;
        self.editing.picker = None;
        self.editing.icon_grid = None;
        let view = cx.entity().downgrade();
        let menu = match &target {
            MenuTarget::Node(id) => self.node_menu(id, view, window, cx),
            MenuTarget::Background(at) => self.background_menu(*at, view, window, cx),
        };
        window.focus(&menu.focus_handle(cx), cx);
        let dismissed = cx.subscribe_in(&menu, window, |view, _, _: &DismissEvent, window, cx| {
            view.editing.context_menu = None;
            window.focus(&view.focus_handle, cx);
            cx.notify();
        });
        self.editing.context_menu = Some(OpenContextMenu {
            #[cfg(test)]
            target,
            menu,
            position: event.position,
            _dismissed: dismissed,
        });
        cx.notify();
    }

    fn node_menu(
        &self,
        id: &str,
        view: WeakEntity<Self>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ContextMenu> {
        let chats = self.can_open_node_chats();
        let started = self.node_has_chat(id, cx);
        let resized = self
            .diagram
            .nodes
            .iter()
            .find(|node| node.id == id)
            .is_some_and(|node| node.width.is_some() || node.height.is_some());
        let id = id.to_string();
        let on = move |change: fn(&mut DiagramView, &str, &mut Window, &mut Context<DiagramView>)| {
            let (view, id) = (view.clone(), id.clone());
            move |window: &mut Window, cx: &mut App| {
                view.update(cx, |view, cx| change(view, &id, window, cx)).ok();
            }
        };
        ContextMenu::build(window, cx, move |menu, _, _| {
            menu.item(
                ContextMenuEntry::new(t!("Assign to agent"))
                    .disabled(!chats)
                    .handler(on(|view, id, window, cx| {
                        view.open_chat_about_node(id, NodeChat::Assign, window, cx)
                    })),
            )
            .item(
                ContextMenuEntry::new(t!("Explain"))
                    .disabled(!chats)
                    .handler(on(|view, id, window, cx| {
                        view.open_chat_about_node(id, NodeChat::Explain, window, cx)
                    })),
            )
            .item(
                ContextMenuEntry::new(t!("Open terminal"))
                    .disabled(!started)
                    .handler(on(|view, id, window, cx| {
                        view.open_node_terminal(id, window, cx);
                    })),
            )
            .separator()
            .item(
                ContextMenuEntry::new(t!("Edit node")).handler(on(|view, id, _, cx| {
                    view.select(Some(Selection::Node(id.to_string())), cx)
                })),
            )
            .item(
                ContextMenuEntry::new(t!("Duplicate node"))
                    .handler(on(|view, id, _, cx| view.duplicate_node(id, cx))),
            )
            .item(
                ContextMenuEntry::new(t!("Reset size"))
                    .disabled(!resized)
                    .handler(on(|view, id, _, cx| view.reset_node_size(id, cx))),
            )
            .separator()
            .item(
                ContextMenuEntry::new(t!("Delete node"))
                    .handler(on(|view, id, _, cx| view.delete_node(id, cx))),
            )
        })
    }

    fn background_menu(
        &self,
        at: Point,
        view: WeakEntity<Self>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ContextMenu> {
        let has_nodes = !self.diagram.nodes.is_empty();
        let can_undo = self.can_undo();
        let can_redo = self.can_redo();
        // The new node is centered on the point of the right click.
        let origin = Point {
            x: at.x - NODE_SIZE.width / 2.,
            y: at.y - NODE_SIZE.height / 2.,
        };
        let has_coordinator = self.coordinator_id().is_some();
        let has_integrator = self.diagram.nodes.iter().any(|node| node.integrator);
        let animation = self.diagram.settings.animation;
        let minimap = !self.minimap().hidden;
        let add_view = view.clone();
        let add_here = move |role: NodeRole| {
            let view = add_view.clone();
            move |_: &mut Window, cx: &mut App| {
                view.update(cx, |view, cx| view.add_node_as(role, origin, cx))
                    .ok();
            }
        };
        let on = move |change: fn(&mut DiagramView, &mut Window, &mut Context<DiagramView>)| {
            let view = view.clone();
            move |window: &mut Window, cx: &mut App| {
                view.update(cx, |view, cx| change(view, window, cx)).ok();
            }
        };
        ContextMenu::build(window, cx, move |menu, _, _| {
            menu.item(ContextMenuEntry::new(t!("Add node")).handler(add_here(NodeRole::Task)))
            // A diagram has one of each at most.
            .item(
                ContextMenuEntry::new(t!("Add coordinator"))
                    .disabled(has_coordinator)
                    .handler(add_here(NodeRole::Coordinator)),
            )
            .item(
                ContextMenuEntry::new(t!("Add integrator"))
                    .disabled(has_integrator)
                    .handler(add_here(NodeRole::Integrator)),
            )
            .separator()
            .item(
                ContextMenuEntry::new(t!("Run"))
                    .disabled(!has_nodes)
                    .handler(on(|view, window, cx| view.run_diagram(window, cx))),
            )
            .item(
                ContextMenuEntry::new(t!("Undo"))
                    .disabled(!can_undo)
                    .handler(on(|view, _, cx| view.undo(cx))),
            )
            .item(
                ContextMenuEntry::new(t!("Redo"))
                    .disabled(!can_redo)
                    .handler(on(|view, _, cx| view.redo(cx))),
            )
            .separator()
            .item(
                ContextMenuEntry::new(t!("Auto layout"))
                    .disabled(!has_nodes)
                    .handler(on(|view, _, cx| view.auto_layout(cx))),
            )
            .item(
                ContextMenuEntry::new(t!("Fit view"))
                    .disabled(!has_nodes)
                    .handler(on(|view, _, cx| view.fit_to_window(cx))),
            )
            .separator()
            .item(
                ContextMenuEntry::new(t!("Export to TOML"))
                    .disabled(!has_nodes)
                    .handler(on(|view, _, cx| view.export(cx))),
            )
            .submenu(t!("Settings"), move |menu, _, _| {
                menu.toggleable_entry(
                    t!("Animation"),
                    animation,
                    IconPosition::Start,
                    None,
                    on(|view, _, cx| {
                        view.change_settings(
                            |settings| settings.animation = !settings.animation,
                            cx,
                        )
                    }),
                )
                .toggleable_entry(
                    t!("Mini map"),
                    minimap,
                    IconPosition::Start,
                    None,
                    on(|view, _, cx| view.set_minimap_hidden(!view.minimap().hidden, cx)),
                )
                .separator()
                .entry(
                    t!("Agent workflow settings"),
                    None,
                    on(|view, window, cx| {
                        window.focus(&view.focus_handle, cx);
                        if !view.editing.settings_open {
                            view.toggle_settings(cx)
                        }
                    }),
                )
            })
        })
    }

    /// Exports the diagram as drawn, changes not saved yet included.
    fn export(&self, cx: &mut Context<Self>) {
        if let Some(workspace) = &self.workspace {
            workspace
                .update(cx, |workspace, cx| {
                    export_diagram(&self.diagram, workspace, cx)
                })
                .log_err();
        }
    }

    /// The open menu, drawn over everything at the point of the right click.
    pub(crate) fn render_context_menu(&self) -> Option<impl IntoElement + use<>> {
        let open = self.editing.context_menu.as_ref()?;
        Some(
            deferred(
                anchored()
                    .position(open.position)
                    .anchor(Anchor::TopLeft)
                    .snap_to_window_with_margin(px(8.))
                    .child(open.menu.clone()),
            )
            .with_priority(3),
        )
    }

    /// A copy of node `id`, a little right of and below it, with everything but its id and the
    /// coordinator mark (a diagram has one coordinator at most); it is selected.
    pub(crate) fn duplicate_node(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(original) = self.diagram.nodes.iter().find(|node| node.id == id).cloned() else {
            return;
        };
        let copy = self.edit(
            |diagram| {
                let copy = diagram.add_node(
                    crate::edit::NEW_NODE_ID,
                    original.x + DUPLICATE_OFFSET,
                    original.y + DUPLICATE_OFFSET,
                );
                if let Some(node) = diagram.nodes.iter_mut().find(|node| node.id == copy) {
                    *node = Node {
                        id: copy.clone(),
                        x: node.x,
                        y: node.y,
                        coordinator: false,
                        ..original
                    };
                }
                copy
            },
            cx,
        );
        self.select(Some(Selection::Node(copy)), cx);
    }

    /// Gives node `id` the default size back.
    pub(crate) fn reset_node_size(&mut self, id: &str, cx: &mut Context<Self>) {
        self.edit(
            |diagram| {
                if let Some(node) = diagram.nodes.iter_mut().find(|node| node.id == id) {
                    node.width = None;
                    node.height = None;
                }
            },
            cx,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::tests::{at, init, saved, two_nodes};
    use gpui::{Modifiers, MouseButton, TestAppContext, VisualTestContext};

    fn open_view(
        cx: &mut TestAppContext,
    ) -> (gpui::Entity<DiagramView>, &mut VisualTestContext) {
        let diagram = two_nodes();
        let (_directory, store) = saved(&diagram);
        init(cx);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        cx.run_until_parked();
        (view, cx)
    }

    fn target(view: &gpui::Entity<DiagramView>, cx: &mut VisualTestContext) -> Option<MenuTarget> {
        view.read_with(cx, |view, _| {
            view.editing.context_menu.as_ref().map(|open| open.target.clone())
        })
    }

    #[gpui::test]
    async fn a_right_click_opens_the_menu_of_what_is_under_the_pointer(cx: &mut TestAppContext) {
        let (view, cx) = open_view(cx);
        let plan = view.read_with(cx, |view, _| view.diagram.nodes[0].id.clone());

        cx.simulate_mouse_down(at(120., 30.), MouseButton::Right, Modifiers::none());
        cx.run_until_parked();
        assert_eq!(target(&view, cx), Some(MenuTarget::Node(plan)));
        assert_eq!(
            view.read_with(cx, |view, _| view.selection().cloned()),
            None,
            "the selection stays as it was"
        );

        // What the menu emits on Escape or a click outside it (tests load no keymap).
        let menu = view.read_with(cx, |view, _| {
            view.editing.context_menu.as_ref().map(|open| open.menu.clone()).unwrap()
        });
        menu.update(cx, |_, cx| cx.emit(DismissEvent));
        cx.run_until_parked();
        assert_eq!(target(&view, cx), None, "dismissing closes the menu");

        cx.simulate_mouse_down(at(300., 400.), MouseButton::Right, Modifiers::none());
        cx.run_until_parked();
        let Some(MenuTarget::Background(point)) = target(&view, cx) else {
            panic!("the background menu is open");
        };
        let expected =
            view.read_with(cx, |view, _| to_world(&view.diagram.viewport, Point { x: 300., y: 400. }));
        assert_eq!(point, expected);
    }

    #[gpui::test]
    async fn the_menu_actions_duplicate_resize_and_add_nodes(cx: &mut TestAppContext) {
        let (view, cx) = open_view(cx);
        view.update(cx, |view, cx| {
            let original = view.diagram.nodes[0].clone();
            view.edit(
                |diagram| {
                    diagram.nodes[0].prompt = "Write the plan".into();
                    diagram.nodes[0].color = Some("#ff0072".into());
                    diagram.nodes[0].width = Some(320.);
                },
                cx,
            );

            view.duplicate_node(&original.id, cx);
            let source = view.diagram.nodes[0].clone();
            let copy = view.diagram.nodes.last().cloned().unwrap();
            assert_ne!(copy.id, source.id);
            assert_eq!(view.selected(), Some(copy.id.as_str()));
            assert_eq!(
                Node {
                    id: source.id.clone(),
                    x: source.x,
                    y: source.y,
                    ..copy.clone()
                },
                source,
                "everything but the id and the place is copied"
            );
            assert_eq!(
                (copy.x, copy.y),
                (source.x + DUPLICATE_OFFSET, source.y + DUPLICATE_OFFSET)
            );

            view.reset_node_size(&source.id, cx);
            let source = view.diagram.nodes[0].clone();
            assert_eq!((source.width, source.height), (None, None));

            let count = view.diagram.nodes.len();
            view.add_node_at(Point { x: 700., y: 50. }, cx);
            assert_eq!(view.diagram.nodes.len(), count + 1);
            let added = view.diagram.nodes.last().unwrap();
            assert_eq!((added.x, added.y), (700., 50.));
        });
    }

    #[gpui::test]
    async fn adding_a_coordinator_or_an_integrator_is_one_undo_step(cx: &mut TestAppContext) {
        let (view, cx) = open_view(cx);
        view.update(cx, |view, cx| {
            let before = view.diagram.nodes.clone();
            for role in [NodeRole::Coordinator, NodeRole::Integrator] {
                view.add_node_as(role, Point { x: 700., y: 50. }, cx);
                let added = view.diagram.nodes.last().cloned().unwrap();
                assert_eq!(added.coordinator, role == NodeRole::Coordinator);
                assert_eq!(added.integrator, role == NodeRole::Integrator);
                assert_eq!((added.x, added.y), (700., 50.));
                assert_eq!(view.selected(), Some(added.id.as_str()));
                view.undo(cx);
                assert_eq!(view.diagram.nodes, before);
            }
        });
    }

    #[gpui::test]
    async fn duplicating_the_coordinator_leaves_one_coordinator(cx: &mut TestAppContext) {
        let (view, cx) = open_view(cx);
        view.update(cx, |view, cx| {
            let lead = view.diagram.nodes[0].id.clone();
            view.edit(|diagram| diagram.nodes[0].coordinator = true, cx);

            view.duplicate_node(&lead, cx);
            let copy = view.diagram.nodes.last().cloned().unwrap();
            assert_ne!(copy.id, lead);
            assert!(!copy.coordinator, "the copy is a plain task");
            let coordinators: Vec<&str> = view
                .diagram
                .nodes
                .iter()
                .filter(|node| node.coordinator)
                .map(|node| node.id.as_str())
                .collect();
            assert_eq!(coordinators, vec![lead.as_str()]);
        });
    }
}
