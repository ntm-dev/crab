//! Orchestration mode in the diagram view: the "Orchestration" switch of the settings popover (see
//! [`crate::appearance`]) is on exactly when a node is the coordinator. Turning it on without
//! one asks first, in a dialog drawn over the canvas (a native prompt cannot hold the checkbox),
//! and "Add" puts a coordinator node in the diagram.

use crate::{
    edit::{NEW_NODE_ID, Selection, new_node_origin},
    geometry::{NODE_SIZE, Size},
    style::{CONTROL_SEPARATOR_WIDTH, INSPECTOR_PADDING, Palette},
    view::DiagramView,
};
use gpui::{Context, Window, px};
use i18n::t;
use ui::{Checkbox, ToggleState, prelude::*};

/// Space between a new coordinator and the nodes it is put beside, in world units.
const COORDINATOR_GAP: f32 = 80.;
/// How wide the dialog is.
const DIALOG_WIDTH: f32 = 360.;

/// The open "Add a coordinator?" dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AskCoordinator {
    /// Whether the nodes the diagram has stay (the default) or make way for the coordinator.
    pub(crate) keep_nodes: bool,
}

impl DiagramView {
    /// The "Orchestration" switch: off clears the coordinator mark; on asks to add a coordinator
    /// when no node is one.
    pub(crate) fn set_orchestration(
        &mut self,
        on: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.viewing() {
            return;
        }
        match (on, self.coordinator_id().map(str::to_string)) {
            (false, Some(id)) => self.set_coordinator(&id, false, cx),
            (true, None) => {
                self.editing.ask_coordinator = Some(AskCoordinator { keep_nodes: true });
                // Keys go to the view while the dialog is open, wherever they were.
                window.focus(&self.focus_handle, cx);
                cx.notify();
            }
            _ => {}
        }
    }

    /// Closes the dialog and changes nothing.
    pub(crate) fn dont_add_coordinator(&mut self, cx: &mut Context<Self>) {
        if self.editing.ask_coordinator.take().is_some() {
            cx.notify();
        }
    }

    /// Adds the coordinator, in one undoable edit: with `keep_nodes` false the other nodes and
    /// their arrows go. It is put in the middle of the view (left of the nodes that stay), selected,
    /// and its inspector opens on the prompt.
    pub(crate) fn add_coordinator(&mut self, keep_nodes: bool, cx: &mut Context<Self>) {
        self.editing.ask_coordinator = None;
        if self.viewing() {
            return;
        }
        let area = self.bounds.get().size;
        let mut origin = new_node_origin(
            &self.diagram.viewport,
            Size {
                width: f32::from(area.width),
                height: f32::from(area.height),
            },
        );
        if keep_nodes {
            let left = self
                .diagram
                .nodes
                .iter()
                .map(|node| node.x)
                .fold(f32::INFINITY, f32::min);
            if left.is_finite() {
                origin.x = origin.x.min(left - NODE_SIZE.width - COORDINATOR_GAP);
            }
        }
        let title = t!("Coordinator").to_string();
        let id = self.edit(
            |diagram| {
                if !keep_nodes {
                    diagram.nodes.clear();
                    diagram.edges.clear();
                }
                let id = diagram.add_node(NEW_NODE_ID, origin.x, origin.y);
                if let Some(node) = diagram.nodes.iter_mut().find(|node| node.id == id) {
                    node.title = title;
                    node.coordinator = true;
                }
                id
            },
            cx,
        );
        self.editing.focus_prompt = Some(id.clone());
        self.select(Some(Selection::Node(id)), cx);
        cx.notify();
    }

    /// The dialog over the canvas, while it is open.
    pub(crate) fn render_ask_coordinator(
        &self,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let ask = self.editing.ask_coordinator?;
        let this = cx.entity().downgrade();
        let keep = Checkbox::new(
            "diagram-ask-keep-nodes-box",
            if ask.keep_nodes {
                ToggleState::Selected
            } else {
                ToggleState::Unselected
            },
        )
        .label(t!("Keep the existing nodes"))
        .on_click({
            let this = this.clone();
            move |state, _, cx| {
                let keep_nodes = *state == ToggleState::Selected;
                this.update(cx, |view, cx| {
                    view.editing.ask_coordinator = Some(AskCoordinator { keep_nodes });
                    cx.notify();
                })
                .ok();
            }
        });
        let buttons = h_flex()
            .gap_2()
            .justify_end()
            .child(
                div().debug_selector(|| "diagram-ask-cancel".into()).child(
                    Button::new("diagram-ask-cancel", t!("Don't add"))
                        .on_click(cx.listener(|view, _, _, cx| view.dont_add_coordinator(cx))),
                ),
            )
            .child(
                div().debug_selector(|| "diagram-ask-add".into()).child(
                    Button::new("diagram-ask-add", t!("Add"))
                        .style(ButtonStyle::Filled)
                        .on_click(cx.listener(move |view, _, _, cx| {
                            let keep_nodes = view
                                .editing
                                .ask_coordinator
                                .map_or(true, |ask| ask.keep_nodes);
                            view.add_coordinator(keep_nodes, cx)
                        })),
                ),
            );
        let dialog = v_flex()
            .debug_selector(|| "diagram-ask-coordinator".into())
            .occlude()
            .w(px(DIALOG_WIDTH))
            .p(px(INSPECTOR_PADDING))
            .gap(px(INSPECTOR_PADDING))
            .bg(palette.controls_background)
            .border(px(CONTROL_SEPARATOR_WIDTH))
            .border_color(palette.controls_separator)
            .child(Label::new(t!("Add a coordinator?")))
            .child(
                Label::new(t!(
                    "Orchestration needs a coordinator: an agent that splits the goal into tasks and checks their results."
                ))
                .size(LabelSize::Small)
                .color(Color::Muted),
            )
            .child(
                div()
                    .debug_selector(|| "diagram-ask-keep-nodes".into())
                    .child(keep),
            )
            .child(buttons);
        // Over everything, and it takes every press: the canvas under it waits.
        Some(
            div()
                .absolute()
                // Pinned: without an offset it sits where it would in the flow, which is below
                // the empty-state column.
                .top_0()
                .left_0()
                .size_full()
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .child(dialog),
        )
    }
}

#[cfg(test)]
mod tests {
    use crate::view::tests::{init, saved, two_nodes};
    use crate::view::DiagramView;
    use gpui::{Focusable as _, Modifiers, TestAppContext, VisualTestContext, Entity, px};

    fn open(cx: &mut TestAppContext) -> (Entity<DiagramView>, &mut VisualTestContext) {
        let diagram = two_nodes();
        let (directory, store) = saved(&diagram);
        std::mem::forget(directory);
        init(cx);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        cx.run_until_parked();
        (view, cx)
    }

    /// Clicks the left part of `selector` (where a switch or a checkbox is).
    fn click_box(cx: &mut VisualTestContext, selector: &'static str) {
        let bounds = cx.debug_bounds(selector).expect(selector);
        cx.simulate_click(
            bounds.origin + gpui::point(px(12.), bounds.size.height / 2.),
            Modifiers::none(),
        );
        cx.run_until_parked();
    }

    fn click(cx: &mut VisualTestContext, selector: &'static str) {
        let bounds = cx.debug_bounds(selector).expect(selector);
        cx.simulate_click(bounds.center(), Modifiers::none());
        cx.run_until_parked();
    }

    fn turn_on(cx: &mut VisualTestContext) {
        if cx.debug_bounds("diagram-settings").is_none() {
            click(cx, "diagram-settings-button");
        }
        click_box(cx, "diagram-settings-orchestration");
    }

    #[gpui::test]
    async fn turning_orchestration_on_without_a_coordinator_asks_first(cx: &mut TestAppContext) {
        let (view, cx) = open(cx);
        let before = view.read_with(cx, |view, _| view.diagram.nodes.clone());

        turn_on(cx);

        assert!(cx.debug_bounds("diagram-ask-coordinator").is_some(), "the dialog shows");
        assert!(cx.debug_bounds("diagram-ask-keep-nodes").is_some());
        assert!(cx.debug_bounds("diagram-ask-add").is_some());
        assert!(cx.debug_bounds("diagram-ask-cancel").is_some());
        view.read_with(cx, |view, _| {
            assert_eq!(view.diagram.nodes, before, "nothing changed yet");
            assert_eq!(view.coordinator_id(), None);
        });
    }

    #[gpui::test]
    async fn turning_orchestration_on_in_an_empty_diagram_asks_first(cx: &mut TestAppContext) {
        let diagram = orchestrator::Diagram::new("Empty");
        let (directory, store) = saved(&diagram);
        std::mem::forget(directory);
        init(cx);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        cx.run_until_parked();

        turn_on(cx);
        assert!(cx.debug_bounds("diagram-ask-coordinator").is_some(), "the dialog shows");

        click(cx, "diagram-ask-add");
        view.read_with(cx, |view, _| {
            assert_eq!(view.diagram.nodes.len(), 1);
            let id = view.coordinator_id().expect("a coordinator").to_string();
            assert_eq!(view.selected(), Some(id.as_str()));
        });
    }

    #[gpui::test]
    async fn dont_add_leaves_orchestration_off(cx: &mut TestAppContext) {
        let (view, cx) = open(cx);
        let before = view.read_with(cx, |view, _| view.diagram.nodes.clone());

        turn_on(cx);
        click(cx, "diagram-ask-cancel");
        assert!(cx.debug_bounds("diagram-ask-coordinator").is_none(), "the dialog closes");

        // Escape is the same as "Don't add".
        turn_on(cx);
        assert!(cx.debug_bounds("diagram-ask-coordinator").is_some());
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.debug_bounds("diagram-ask-coordinator").is_none(), "escape closes it");

        view.read_with(cx, |view, _| {
            assert_eq!(view.diagram.nodes, before);
            assert_eq!(view.coordinator_id(), None);
        });
    }

    #[gpui::test]
    async fn keys_other_than_escape_do_nothing_while_the_dialog_is_open(cx: &mut TestAppContext) {
        let (view, cx) = open(cx);
        cx.simulate_click(crate::view::tests::at(120., 30.), Modifiers::none());
        cx.run_until_parked();
        view.update(cx, |view, cx| {
            view.edit(|diagram| diagram.nodes[1].title = "Changed".into(), cx)
        });
        let before = view.read_with(cx, |view, _| view.diagram.nodes.clone());
        assert_eq!(view.read_with(cx, |view, _| view.selected().map(str::to_string)), Some("plan".into()));

        turn_on(cx);
        cx.simulate_keystrokes("backspace");
        cx.simulate_keystrokes("secondary-z");
        cx.run_until_parked();

        assert!(cx.debug_bounds("diagram-ask-coordinator").is_some(), "the dialog stays");
        assert_eq!(view.read_with(cx, |view, _| view.diagram.nodes.clone()), before);
    }

    #[gpui::test]
    async fn escape_answers_the_dialog_even_when_an_editor_had_the_focus(cx: &mut TestAppContext) {
        let (view, cx) = open(cx);
        cx.simulate_click(crate::view::tests::at(120., 30.), Modifiers::none());
        cx.run_until_parked();
        let prompt = view.read_with(cx, |view, _| {
            view.editing.inspector.as_ref().expect("an inspector").prompt.clone()
        });
        cx.update(|window, cx| window.focus(&prompt.focus_handle(cx), cx));

        turn_on(cx);
        assert!(cx.debug_bounds("diagram-ask-coordinator").is_some());
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();

        assert!(cx.debug_bounds("diagram-ask-coordinator").is_none(), "escape closes it");
    }

    #[gpui::test]
    async fn add_keeps_the_nodes_by_default_and_selects_the_coordinator(cx: &mut TestAppContext) {
        let (view, cx) = open(cx);

        turn_on(cx);
        click(cx, "diagram-ask-add");

        assert!(cx.debug_bounds("diagram-ask-coordinator").is_none());
        let prompt = view.read_with(cx, |view, _| {
            assert_eq!(view.diagram.nodes.len(), 3, "the two nodes stay");
            assert_eq!(view.diagram.edges.len(), 1);
            let id = view.coordinator_id().expect("a coordinator").to_string();
            let node = view.diagram.nodes.iter().find(|node| node.id == id).unwrap();
            assert_eq!(node.title, "Coordinator");
            assert_eq!(view.selected(), Some(id.as_str()));
            let inspector = view.editing.inspector.as_ref().expect("the inspector is open");
            assert_eq!(inspector.node, id);
            inspector.prompt.clone()
        });
        assert!(
            cx.update(|window, cx| prompt.focus_handle(cx).is_focused(window)),
            "the prompt has focus"
        );
        // The settings are still open: the switch is on.
        assert!(cx.debug_bounds("diagram-settings-orchestration").is_some());
    }

    #[gpui::test]
    async fn add_without_keeping_leaves_only_the_coordinator_and_undo_brings_them_back(
        cx: &mut TestAppContext,
    ) {
        let (view, cx) = open(cx);

        turn_on(cx);
        click_box(cx, "diagram-ask-keep-nodes");
        click(cx, "diagram-ask-add");

        view.read_with(cx, |view, _| {
            assert_eq!(view.diagram.nodes.len(), 1);
            assert!(view.diagram.edges.is_empty());
            assert!(view.diagram.nodes[0].coordinator);
        });

        view.update(cx, |view, cx| view.undo(cx));
        view.read_with(cx, |view, _| {
            assert_eq!(view.diagram.nodes.len(), 2, "one undo brings the nodes back");
            assert_eq!(view.diagram.edges.len(), 1);
            assert_eq!(view.coordinator_id(), None);
        });
    }

    #[gpui::test]
    async fn turning_orchestration_off_unmarks_the_coordinator(cx: &mut TestAppContext) {
        let (view, cx) = open(cx);
        view.update(cx, |view, cx| view.set_coordinator("plan", true, cx));
        cx.run_until_parked();

        // An unknown node changes nothing.
        view.update(cx, |view, cx| view.set_coordinator("nope", true, cx));
        assert_eq!(
            view.read_with(cx, |view, _| view.coordinator_id().map(str::to_string)),
            Some("plan".to_string())
        );

        click(cx, "diagram-settings-button");
        click_box(cx, "diagram-settings-orchestration");

        view.read_with(cx, |view, _| {
            assert_eq!(view.coordinator_id(), None);
            assert_eq!(view.diagram.nodes.len(), 2, "the node stays, as an ordinary one");
        });
        assert!(cx.debug_bounds("diagram-ask-coordinator").is_none(), "no dialog");
    }
}
