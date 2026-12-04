//! The inspector on the right of a diagram: the selected node's name, agent and prompt, the
//! buttons that open a chat about it (see [`crate::node_chat`]), and a button that deletes it.
//! Each edit goes through [`DiagramView::edit`], so it is saved like any other change.

use crate::{
    appearance::{Face, NODE_ICONS, PickerTarget, choice_row, swatch},
    style::{
        CONTROL_SEPARATOR_WIDTH, INSPECTOR_FIELD_CORNER_RADIUS, INSPECTOR_FIELD_PADDING,
        INSPECTOR_PADDING, INSPECTOR_PROMPT_MAX_LINES, INSPECTOR_PROMPT_MIN_LINES, INSPECTOR_WIDTH,
        Palette,
    },
    view::DiagramView,
};
use editor::{Editor, EditorEvent};
use gpui::{Context, Entity, Subscription, Window};
use i18n::t;
use orchestrator::Node;
use ui::prelude::*;

/// The editors of the node the inspector shows.
pub(crate) struct Inspector {
    pub(crate) node: String,
    pub(crate) name: Entity<Editor>,
    pub(crate) prompt: Entity<Editor>,
    _subscriptions: [Subscription; 2],
}

impl Inspector {
    fn new(node: &Node, window: &mut Window, cx: &mut Context<DiagramView>) -> Self {
        let name = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text(&t!("Untitled"), window, cx);
            editor.set_text(node.title.clone(), window, cx);
            editor
        });
        let prompt = cx.new(|cx| {
            let mut editor = Editor::auto_height(
                INSPECTOR_PROMPT_MIN_LINES,
                INSPECTOR_PROMPT_MAX_LINES,
                window,
                cx,
            );
            editor.set_placeholder_text(&t!("What should this task do?"), window, cx);
            editor.set_text(node.prompt.clone(), window, cx);
            editor
        });
        let id = node.id.clone();
        let renamed = cx.subscribe(&name, {
            let id = id.clone();
            move |view, editor, event: &EditorEvent, cx| {
                if matches!(event, EditorEvent::BufferEdited) {
                    let title = editor.read(cx).text(cx);
                    view.set_node_title(&id, title, cx);
                }
            }
        });
        let prompted = cx.subscribe(&prompt, move |view, editor, event: &EditorEvent, cx| {
            if matches!(event, EditorEvent::BufferEdited) {
                let prompt = editor.read(cx).text(cx);
                view.set_node_prompt(&id, prompt, cx);
            }
        });
        Self {
            node: node.id.clone(),
            name,
            prompt,
            _subscriptions: [renamed, prompted],
        }
    }
}

/// A field of the inspector: a label above its editor.
fn field(label: SharedString, editor: &Entity<Editor>, palette: &Palette) -> Div {
    v_flex()
        .gap(px(INSPECTOR_PADDING / 2.))
        .child(Label::new(label).size(LabelSize::Small).color(Color::Muted))
        .child(
            div()
                .p(px(INSPECTOR_FIELD_PADDING))
                .rounded(px(INSPECTOR_FIELD_CORNER_RADIUS))
                .border(px(CONTROL_SEPARATOR_WIDTH))
                .border_color(palette.field_border)
                .bg(palette.field_background)
                .cursor_text()
                .child(editor.clone()),
        )
}

impl DiagramView {
    /// Keeps the inspector on the selected node: a new node gets new editors, and no selected
    /// node means no inspector.
    pub(crate) fn sync_inspector(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let node = self
            .selected()
            .and_then(|id| self.diagram.nodes.iter().find(|node| node.id == id))
            .cloned();
        // The picker of a node's color goes when another node (or none) is selected.
        let stale = matches!(
            self.editing.picker.as_ref().map(|open| &open.target),
            Some(PickerTarget::NodeColor(picked) | PickerTarget::NodeBackground(picked))
                if node.as_ref().map(|node| &node.id) != Some(picked)
        );
        if stale {
            self.editing.picker = None;
        }
        match node {
            None => self.editing.inspector = None,
            Some(node)
                if self
                    .editing
                    .inspector
                    .as_ref()
                    .is_some_and(|inspector| inspector.node == node.id) => {}
            Some(node) => self.editing.inspector = Some(Inspector::new(&node, window, cx)),
        }
    }

    /// The inspector of the selected node, if there is one.
    pub(crate) fn render_inspector(
        &self,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let inspector = self.editing.inspector.as_ref()?;
        let node = self
            .diagram
            .nodes
            .iter()
            .find(|node| node.id == inspector.node)?;
        let id = node.id.clone();

        // The default, the enabled agents, and the node's own agent if it is not among them.
        let mut agents: Vec<Option<SharedString>> = vec![None];
        agents.extend(self.editing.agents.iter().cloned().map(Some));
        if let Some(current) = &node.agent
            && !self
                .editing
                .agents
                .iter()
                .any(|agent| agent.as_ref() == current)
        {
            agents.push(Some(SharedString::from(current.clone())));
        }
        let agent_buttons: Vec<Div> = agents
            .into_iter()
            .enumerate()
            .map(|(index, agent)| {
                let chosen = node.agent.as_deref() == agent.as_deref();
                let label = agent.clone().unwrap_or_else(|| t!("Default"));
                let id = id.clone();
                let button = Button::new(("diagram-inspector-agent", index), label)
                    .label_size(LabelSize::Small)
                    .toggle_state(chosen)
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.set_node_agent(&id, agent.as_ref().map(ToString::to_string), cx)
                    }));
                div()
                    .debug_selector(move || format!("diagram-inspector-agent-{index}"))
                    .child(button)
            })
            .collect();

        let color_button = self.color_button(
            "diagram-inspector-color",
            PickerTarget::NodeColor(id.clone()),
            palette,
            cx,
        );
        let background_button = self.color_button(
            "diagram-inspector-background",
            PickerTarget::NodeBackground(id.clone()),
            palette,
            cx,
        );
        let icon_choices: Vec<_> = std::iter::once(None)
            .chain(NODE_ICONS.iter().map(|(key, icon)| Some((*key, *icon))))
            .enumerate()
            .map(|(index, choice)| {
                let node_id = id.clone();
                let key = choice.map(|(key, _)| key.to_string());
                let chosen = node.icon == key;
                let face = choice.map_or(Face::Nothing, |(_, icon)| Face::Icon(icon));
                swatch(
                    format!("diagram-inspector-icon-{index}"),
                    face,
                    chosen,
                    palette,
                )
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.set_node_icon(&node_id, key.clone(), cx)
                }))
            })
            .collect();

        let chat_buttons = self.render_node_chat_buttons(&id, cx);
        let delete = Button::new("diagram-inspector-delete", t!("Delete node"))
            .label_size(LabelSize::Small)
            .color(Color::Error)
            .on_click(cx.listener(move |view, _, window, cx| {
                view.delete_node(&id, cx);
                // The field that had focus goes with the inspector: give it back to the
                // diagram, so Backspace and undo keep working.
                window.focus(&view.focus_handle, cx);
            }));

        Some(
            v_flex()
                .debug_selector(|| "diagram-inspector".into())
                .occlude()
                .w(px(INSPECTOR_WIDTH))
                .p(px(INSPECTOR_PADDING))
                .gap(px(INSPECTOR_PADDING))
                .bg(palette.controls_background)
                .border(px(CONTROL_SEPARATOR_WIDTH))
                .border_color(palette.controls_separator)
                .child(field(t!("Name"), &inspector.name, palette))
                .child(
                    v_flex()
                        .gap(px(INSPECTOR_PADDING / 2.))
                        .child(
                            Label::new(t!("Agent"))
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        )
                        .child(
                            h_flex()
                                .flex_wrap()
                                .gap(px(INSPECTOR_PADDING / 2.))
                                .children(agent_buttons),
                        ),
                )
                .child(choice_row(t!("Color"), [color_button]))
                .child(choice_row(t!("Background"), [background_button]))
                .child(choice_row(t!("Icon"), icon_choices))
                .child(field(t!("Prompt"), &inspector.prompt, palette))
                .child(chat_buttons)
                .child(
                    div()
                        .debug_selector(|| "diagram-inspector-delete".into())
                        .child(delete),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        interaction::SAVE_DELAY,
        view::{
            DiagramView,
            tests::{at, init, saved, two_nodes},
        },
    };
    use gpui::{Focusable as _, Modifiers, TestAppContext};
    use orchestrator::DiagramStore;

    #[gpui::test]
    async fn editing_the_prompt_in_the_inspector_updates_and_saves_the_diagram(
        cx: &mut TestAppContext,
    ) {
        let diagram = two_nodes();
        let id = diagram.id.clone();
        let (directory, store) = saved(&diagram);
        let disk = DiagramStore::new(directory.path().to_path_buf());
        init(cx);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("diagram-inspector").is_none(),
            "nothing selected"
        );

        cx.simulate_click(at(120., 30.), Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("diagram-inspector").is_some(), "shown");
        let (name, prompt) = view.read_with(cx, |view, _| {
            let inspector = view.editing.inspector.as_ref().expect("an inspector");
            assert_eq!(inspector.node, "plan");
            (inspector.name.clone(), inspector.prompt.clone())
        });
        assert_eq!(name.read_with(cx, |name, cx| name.text(cx)), "Plan");
        cx.executor().advance_clock(SAVE_DELAY);
        cx.run_until_parked();
        assert_eq!(
            view.read_with(cx, |view, _| view.saves()),
            0,
            "loading the node into the editors saves nothing"
        );

        cx.update(|window, cx| window.focus(&prompt.focus_handle(cx), cx));
        cx.simulate_input("Write the plan");
        cx.run_until_parked();
        assert_eq!(
            view.read_with(cx, |view, _| view.diagram.nodes[0].prompt.clone()),
            "Write the plan"
        );
        name.update_in(cx, |name, window, cx| name.set_text("Plan it", window, cx));
        cx.run_until_parked();

        // A Backspace while a field has focus belongs to the field: the node stays.
        cx.update(|window, cx| window.focus(&name.focus_handle(cx), cx));
        cx.simulate_keystrokes("backspace");
        cx.run_until_parked();
        let nodes = view.read_with(cx, |view, _| view.diagram.nodes.clone());
        assert_eq!(nodes.len(), 2, "the node is still there");
        assert_eq!(nodes[0].title, "Plan it");

        cx.executor().advance_clock(SAVE_DELAY);
        cx.run_until_parked();
        assert_eq!(view.read_with(cx, |view, _| view.saves()), 1);
        let on_disk = disk.load(&id).unwrap();
        assert_eq!(on_disk.nodes[0].prompt, "Write the plan");
        assert_eq!(on_disk.nodes[0].title, "Plan it");
        assert_eq!(
            on_disk.title, "Interaction",
            "the diagram's own title is untouched"
        );
    }

    #[gpui::test]
    async fn the_inspector_sets_the_color_and_icon_and_saves(cx: &mut TestAppContext) {
        let diagram = two_nodes();
        let id = diagram.id.clone();
        let (directory, store) = saved(&diagram);
        let disk = DiagramStore::new(directory.path().to_path_buf());
        init(cx);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        cx.run_until_parked();
        cx.simulate_click(at(120., 30.), Modifiers::none());
        cx.run_until_parked();
        let node = |cx: &mut gpui::VisualTestContext| {
            view.read_with(cx, |view, _| {
                let node = &view.diagram.nodes[0];
                (node.color.clone(), node.icon.clone())
            })
        };
        assert_eq!(node(cx), (None, None));

        // The swatch opens the picker; its first preset is pink.
        let swatch = cx.debug_bounds("diagram-inspector-color").expect("swatch");
        cx.simulate_click(swatch.center(), Modifiers::none());
        cx.run_until_parked();
        let pink = cx.debug_bounds("color-picker-preset-0").expect("pink");
        cx.simulate_click(pink.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(node(cx).0.as_deref(), Some("#ff0072"));
        // There is no opacity to choose: no slider and no field, and the color is six digits.
        assert!(cx.debug_bounds("color-picker-alpha").is_none());
        assert!(cx.debug_bounds("color-picker-a").is_none());
        let pink = cx.debug_bounds("color-picker-preset-0").expect("pink");
        cx.simulate_click(pink.center(), Modifiers::none());
        cx.run_until_parked();
        // The swatch closes the picker again.
        assert!(cx.debug_bounds("color-picker").is_some());
        let swatch = cx.debug_bounds("diagram-inspector-color").expect("swatch");
        cx.simulate_click(swatch.center(), Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("color-picker").is_none());
        // The first icon is none; the second is "chat".
        let chat = cx.debug_bounds("diagram-inspector-icon-1").expect("chat");
        cx.simulate_click(chat.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(node(cx), (Some("#ff0072".into()), Some("chat".into())));
        cx.executor().advance_clock(SAVE_DELAY);
        cx.run_until_parked();
        let on_disk = disk.load(&id).unwrap();
        assert_eq!(on_disk.nodes[0].color.as_deref(), Some("#ff0072"));
        assert_eq!(on_disk.nodes[0].icon.as_deref(), Some("chat"));
        assert_eq!(on_disk.nodes[1].color, None, "only the selected node");

        // The picker's Default button and the first icon clear them again.
        let swatch = cx.debug_bounds("diagram-inspector-color").unwrap();
        cx.simulate_click(swatch.center(), Modifiers::none());
        cx.run_until_parked();
        let default = cx.debug_bounds("color-picker-default").unwrap();
        cx.simulate_click(default.center(), Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("color-picker").is_none());
        let none = cx.debug_bounds("diagram-inspector-icon-0").unwrap();
        cx.simulate_click(none.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(node(cx), (None, None));

        // Selecting another node closes a picker left open.
        let swatch = cx.debug_bounds("diagram-inspector-color").unwrap();
        cx.simulate_click(swatch.center(), Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("color-picker").is_some());
        view.update(cx, |view, cx| {
            view.select(Some(crate::Selection::Node("build".into())), cx)
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("color-picker").is_none());
        assert!(cx.debug_bounds("diagram-inspector").is_some());
    }

    #[gpui::test]
    async fn the_inspector_sets_the_background_and_saves(cx: &mut TestAppContext) {
        let diagram = two_nodes();
        let id = diagram.id.clone();
        let (directory, store) = saved(&diagram);
        let disk = DiagramStore::new(directory.path().to_path_buf());
        init(cx);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        cx.run_until_parked();
        cx.simulate_click(at(120., 30.), Modifiers::none());
        cx.run_until_parked();
        let background = |cx: &mut gpui::VisualTestContext| {
            view.read_with(cx, |view, _| view.diagram.nodes[0].background.clone())
        };
        assert_eq!(background(cx), None);

        let swatch = cx
            .debug_bounds("diagram-inspector-background")
            .expect("swatch");
        cx.simulate_click(swatch.center(), Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("color-picker-alpha").is_none());
        // The background presets: the first is a light tint.
        let first = cx.debug_bounds("color-picker-preset-0").expect("preset");
        cx.simulate_click(first.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(background(cx).as_deref(), Some("#f8fafc"));
        let card = view.read_with(cx, |view, _| view.node_cards()[0].clone());
        assert_eq!(card.background, crate::appearance::parse_color("#f8fafc"));
        cx.executor().advance_clock(SAVE_DELAY);
        cx.run_until_parked();
        let on_disk = disk.load(&id).unwrap();
        assert_eq!(on_disk.nodes[0].background.as_deref(), Some("#f8fafc"));
        assert_eq!(on_disk.nodes[0].color, None, "the color is its own setting");
        assert_eq!(on_disk.nodes[1].background, None, "only the selected node");

        // Default puts back the diagram's, and selecting another node closes the picker.
        let default = cx.debug_bounds("color-picker-default").unwrap();
        cx.simulate_click(default.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(background(cx), None);
        let swatch = cx.debug_bounds("diagram-inspector-background").unwrap();
        cx.simulate_click(swatch.center(), Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("color-picker").is_some());
        view.update(cx, |view, cx| {
            view.select(Some(crate::Selection::Node("build".into())), cx)
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("color-picker").is_none());
    }

    #[gpui::test]
    async fn the_inspector_sets_the_agent_and_deletes_the_node(cx: &mut TestAppContext) {
        let diagram = two_nodes();
        let (_directory, store) = saved(&diagram);
        init(cx);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        view.update(cx, |view, cx| {
            view.set_agents(vec!["claude".into(), "codex".into()], cx)
        });
        cx.run_until_parked();
        cx.simulate_click(at(120., 30.), Modifiers::none());
        cx.run_until_parked();

        // The default comes first, then the enabled agents.
        let agent = |cx: &mut gpui::VisualTestContext| {
            view.read_with(cx, |view, _| view.diagram.nodes[0].agent.clone())
        };
        let codex = cx
            .debug_bounds("diagram-inspector-agent-2")
            .expect("the codex button");
        cx.simulate_click(codex.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(agent(cx).as_deref(), Some("codex"));
        let default = cx
            .debug_bounds("diagram-inspector-agent-0")
            .expect("the default button");
        cx.simulate_click(default.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(agent(cx), None);
        assert!(cx.debug_bounds("diagram-inspector-agent-3").is_none());

        // The delete button is pressed while a field of the inspector has focus.
        let name = view.read_with(cx, |view, _| {
            view.editing
                .inspector
                .as_ref()
                .map(|inspector| inspector.name.clone())
                .expect("an inspector")
        });
        cx.update(|window, cx| window.focus(&name.focus_handle(cx), cx));
        let delete = cx
            .debug_bounds("diagram-inspector-delete")
            .expect("the delete button");
        cx.simulate_click(delete.center(), Modifiers::none());
        cx.run_until_parked();
        let ids: Vec<String> = view.read_with(cx, |view, _| {
            view.diagram.nodes.iter().map(|n| n.id.clone()).collect()
        });
        assert_eq!(ids, ["build"]);
        assert!(view.read_with(cx, |view, _| view.diagram.edges.is_empty()));
        assert!(
            cx.debug_bounds("diagram-inspector").is_none(),
            "gone with its node"
        );
        let focused = cx.update(|window, cx| view.read(cx).focus_handle.is_focused(window));
        assert!(
            focused,
            "the diagram has focus again, so Backspace and undo work"
        );
    }
}
