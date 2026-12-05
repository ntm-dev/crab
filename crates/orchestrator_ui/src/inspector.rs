//! The inspector on the right of a diagram: the selected node's name, agent and prompt, the
//! buttons that open a chat about it (see [`crate::node_chat`]), and a button that deletes it.
//! Each edit goes through [`DiagramView::edit`], so it is saved like any other change.

use crate::{
    appearance::{PickerTarget, inline_choice, node_icon},
    style::{
        CONTROL_SEPARATOR_WIDTH, INSPECTOR_FIELD_CORNER_RADIUS, INSPECTOR_FIELD_PADDING,
        INSPECTOR_PADDING, INSPECTOR_PROMPT_MAX_LINES, INSPECTOR_PROMPT_MIN_LINES, INSPECTOR_WIDTH,
        Palette,
    },
    geometry::{Point, REVEAL_GAP, REVEAL_MARGIN, Rect, Size, reveal_beside},
    view::DiagramView,
};
use editor::{Editor, EditorEvent};
use gpui::{Bounds, Context, Entity, Pixels, Subscription, Window, canvas};
use i18n::t;
use orchestrator::{Node, Viewport};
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
        // The icon grid is the selected node's: it goes with the inspector or its node.
        if self.editing.icon_grid.is_some()
            && self
                .editing
                .inspector
                .as_ref()
                .map(|inspector| &inspector.node)
                != node.as_ref().map(|node| &node.id)
        {
            self.editing.icon_grid = None;
        }
        match node {
            None => {
                self.editing.inspector = None;
                self.editing.reveal = None;
            }
            Some(node)
                if self
                    .editing
                    .inspector
                    .as_ref()
                    .is_some_and(|inspector| inspector.node == node.id) => {}
            Some(node) => {
                // A new inspector may cover its node: scroll once its panel is laid out.
                self.editing.reveal = Some(node.id.clone());
                self.editing.inspector = Some(Inspector::new(&node, window, cx));
            }
        }
    }

    /// Scrolls the view, once, so the node that `reveal` names is not under the inspector: see
    /// [`reveal_beside`]. `panel` is the inspector as laid out, in window coordinates. Only the
    /// viewport changes. Waits (keeps `reveal`) while a gesture is under way, and for a panel
    /// that has not been measured.
    pub(crate) fn reveal_beside_inspector(
        &mut self,
        node: &str,
        panel: Bounds<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let this_one = self.editing.reveal.as_deref() == Some(node)
            && self
                .editing
                .inspector
                .as_ref()
                .is_some_and(|inspector| inspector.node == node);
        if !this_one
            || self.editing.gesture.is_some()
            || panel.size.width <= px(0.)
            || panel.size.height <= px(0.)
        {
            return;
        }
        self.editing.reveal = None;
        let Some(card) = self.node_cards().into_iter().find(|card| card.id == node) else {
            return;
        };
        let origin = self.bounds.get().origin;
        let panel = Rect {
            origin: Point {
                x: f32::from(panel.origin.x - origin.x),
                y: f32::from(panel.origin.y - origin.y),
            },
            size: Size {
                width: f32::from(panel.size.width),
                height: f32::from(panel.size.height),
            },
        };
        if let Some((dx, dy)) = reveal_beside(card.bounds, panel, REVEAL_GAP, REVEAL_MARGIN) {
            let view = self.diagram.viewport;
            self.set_viewport(
                Viewport {
                    x: view.x + dx,
                    y: view.y + dy,
                    zoom: view.zoom,
                },
                cx,
            );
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
        let reset_color = self.reset_color_button(
            "diagram-inspector-color-reset",
            PickerTarget::NodeColor(id.clone()),
            cx,
        );
        let reset_background = self.reset_color_button(
            "diagram-inspector-background-reset",
            PickerTarget::NodeBackground(id.clone()),
            cx,
        );
        let icon_button = self.icon_button(
            &id,
            node.icon.as_deref().and_then(node_icon),
            palette,
            cx,
        );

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

        // The panel's real place is known only after layout: measure it, and hand it to the view
        // once the frame is done (the view must not change while it is being painted).
        let this = cx.entity().downgrade();
        let revealed = node.id.clone();
        let measure = canvas(
            move |bounds, window, cx| {
                if this
                    .read_with(cx, |view, _| view.editing.reveal.as_deref() == Some(&revealed))
                    .unwrap_or(false)
                {
                    let (this, revealed) = (this.clone(), revealed.clone());
                    window.defer(cx, move |_, cx| {
                        this.update(cx, |view, cx| {
                            view.reveal_beside_inspector(&revealed, bounds, cx)
                        })
                        .ok();
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();

        let panel =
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
                .child(
                    h_flex()
                        .gap(px(INSPECTOR_PADDING))
                        .child(inline_choice(t!("Color"), color_button, reset_color))
                        .child(inline_choice(
                            t!("Background"),
                            background_button,
                            reset_background,
                        ))
                        .child(inline_choice(t!("Icon"), icon_button, div())),
                )
                .child(field(t!("Prompt"), &inspector.prompt, palette))
                .child(chat_buttons)
                .child(
                    div()
                        .debug_selector(|| "diagram-inspector-delete".into())
                        .child(delete),
                );
        // The wrapper has no padding or border, so the measured box is the panel's.
        Some(div().relative().child(panel).child(measure))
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
    use crate::geometry::REVEAL_GAP;
    use gpui::{
        Bounds, Entity, Focusable as _, Modifiers, MouseButton, Pixels, TestAppContext,
        VisualTestContext, px, size,
    };
    use orchestrator::{Diagram, DiagramStore, Viewport};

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
        // The icon button opens the grid; the first cell is none, the second the first icon.
        let button = cx.debug_bounds("diagram-inspector-icon").expect("icon button");
        cx.simulate_click(button.center(), Modifiers::none());
        cx.run_until_parked();
        let first = crate::appearance::icon_key(crate::appearance::grid_icons()[0]);
        let cell = cx.debug_bounds("diagram-icon-grid-1").expect("the first icon");
        cx.simulate_click(cell.center(), Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("diagram-icon-grid").is_none(), "choosing closes the grid");
        assert_eq!(node(cx), (Some("#ff0072".into()), Some(first.into())));
        cx.executor().advance_clock(SAVE_DELAY);
        cx.run_until_parked();
        let on_disk = disk.load(&id).unwrap();
        assert_eq!(on_disk.nodes[0].color.as_deref(), Some("#ff0072"));
        assert_eq!(on_disk.nodes[0].icon.as_deref(), Some(first));
        assert_eq!(on_disk.nodes[1].color, None, "only the selected node");

        // The picker's Default button and the first icon clear them again.
        let swatch = cx.debug_bounds("diagram-inspector-color").unwrap();
        cx.simulate_click(swatch.center(), Modifiers::none());
        cx.run_until_parked();
        let default = cx.debug_bounds("color-picker-default").unwrap();
        cx.simulate_click(default.center(), Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("color-picker").is_none());
        let button = cx.debug_bounds("diagram-inspector-icon").unwrap();
        cx.simulate_click(button.center(), Modifiers::none());
        cx.run_until_parked();
        let none = cx.debug_bounds("diagram-icon-grid-0").unwrap();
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
        // A background can be see-through: the opacity slider and field are there.
        assert!(cx.debug_bounds("color-picker-alpha").is_some());
        assert!(cx.debug_bounds("color-picker-a").is_some());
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
    async fn the_inspector_rows_and_the_settings_put_background_after_color(
        cx: &mut TestAppContext,
    ) {
        let diagram = two_nodes();
        let (_directory, store) = saved(&diagram);
        init(cx);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        cx.run_until_parked();
        cx.simulate_click(at(120., 30.), Modifiers::none());
        cx.run_until_parked();
        let top = |selector: &'static str, cx: &mut gpui::VisualTestContext| {
            cx.debug_bounds(selector)
                .unwrap_or_else(|| panic!("{selector} is drawn"))
                .top()
        };
        let left = |selector: &'static str, cx: &mut gpui::VisualTestContext| {
            cx.debug_bounds(selector)
                .unwrap_or_else(|| panic!("{selector} is drawn"))
                .left()
        };
        // One row, from left to right: Color, Background, Icon.
        let (color, background, icon) = (
            left("diagram-inspector-color", cx),
            left("diagram-inspector-background", cx),
            left("diagram-inspector-icon", cx),
        );
        assert!(color < background && background < icon, "Color, Background, Icon");
        let row = top("diagram-inspector-color", cx);
        assert_eq!(row, top("diagram-inspector-background", cx));
        assert_eq!(row, top("diagram-inspector-icon", cx));

        view.update(cx, |view, cx| view.toggle_settings(cx));
        cx.run_until_parked();
        let (color, background) = (
            top("diagram-setting-node-color", cx),
            top("diagram-setting-node-background", cx),
        );
        assert!(color < background, "Default node color, then Default node background");
    }

    #[gpui::test]
    async fn the_reset_buttons_put_the_color_and_the_background_back_to_the_default(
        cx: &mut TestAppContext,
    ) {
        let mut diagram = two_nodes();
        let first = diagram.nodes[0].id.clone();
        diagram.nodes[0].color = Some("#ff0072".into());
        diagram.nodes[0].background = Some("#222222".into());
        let (_directory, store) = saved(&diagram);
        init(cx);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        cx.run_until_parked();
        cx.simulate_click(at(120., 30.), Modifiers::none());
        cx.run_until_parked();
        let node = |view: &gpui::Entity<DiagramView>, cx: &mut gpui::VisualTestContext| {
            view.read_with(cx, |view, _| {
                let node = view.diagram.nodes.iter().find(|n| n.id == first).unwrap();
                (node.color.clone(), node.background.clone())
            })
        };

        let reset = cx
            .debug_bounds("diagram-inspector-color-reset")
            .expect("the color reset button");
        cx.simulate_click(reset.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(node(&view, cx), (None, Some("#222222".into())));

        let reset = cx
            .debug_bounds("diagram-inspector-background-reset")
            .expect("the background reset button");
        cx.simulate_click(reset.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(node(&view, cx), (None, None));
    }

    #[gpui::test]
    async fn the_icon_button_opens_a_scrolling_grid_of_every_icon(cx: &mut TestAppContext) {
        use crate::appearance::{ICON_GRID_CELL, grid_icons, icon_key};

        let diagram = two_nodes();
        let id = diagram.id.clone();
        let (directory, store) = saved(&diagram);
        let disk = DiagramStore::new(directory.path().to_path_buf());
        init(cx);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        cx.run_until_parked();
        cx.simulate_click(at(120., 30.), Modifiers::none());
        cx.run_until_parked();
        let icon = |cx: &mut gpui::VisualTestContext| {
            view.read_with(cx, |view, _| view.diagram.nodes[0].icon.clone())
        };

        // Closed: only the button, which is a single cell wide.
        assert!(cx.debug_bounds("diagram-icon-grid").is_none());
        assert!(cx.debug_bounds("diagram-inspector-icon-1").is_none(), "no icon row any more");
        let button = cx.debug_bounds("diagram-inspector-icon").expect("the button");
        cx.simulate_click(button.center(), Modifiers::none());
        cx.run_until_parked();

        // Open: about 8 columns by 6 rows are visible, and every icon has a cell.
        let scroll = cx.debug_bounds("diagram-icon-grid-scroll").expect("the grid");
        assert_eq!(scroll.size.width, px(8. * ICON_GRID_CELL + 7. * 2.));
        assert_eq!(scroll.size.height, px(6. * ICON_GRID_CELL + 5. * 2.));
        let icons = grid_icons();
        assert!(icons.len() > 100, "all of them, not a dozen");
        let cell_id = |index: usize| -> &'static str {
            Box::leak(format!("diagram-icon-grid-{index}").into_boxed_str())
        };
        assert!(cx.debug_bounds(cell_id(icons.len())).is_some());
        assert!(cx.debug_bounds(cell_id(icons.len() + 1)).is_none());
        let (first, second) = (
            cx.debug_bounds("diagram-icon-grid-0").unwrap(),
            cx.debug_bounds("diagram-icon-grid-1").unwrap(),
        );
        assert_eq!(first.size, gpui::size(px(ICON_GRID_CELL), px(ICON_GRID_CELL)), "square cells");
        assert!(second.left() > first.left() && second.top() == first.top());
        let ninth = cx.debug_bounds("diagram-icon-grid-8").unwrap();
        assert!(ninth.top() > first.top() && ninth.left() == first.left(), "8 columns");

        // The wheel scrolls it: the first row moves up.
        cx.simulate_event(gpui::ScrollWheelEvent {
            position: scroll.center(),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-100.))),
            ..Default::default()
        });
        cx.run_until_parked();
        let scrolled = cx.debug_bounds("diagram-icon-grid-0").unwrap();
        assert!(scrolled.top() < first.top(), "scrolled up by the wheel");

        // Escape closes it and keeps the inspector.
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.debug_bounds("diagram-icon-grid").is_none());
        assert!(cx.debug_bounds("diagram-inspector").is_some());

        // A press outside closes it as well, and the button toggles it.
        let button = cx.debug_bounds("diagram-inspector-icon").unwrap();
        cx.simulate_click(button.center(), Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("diagram-icon-grid").is_some());
        cx.simulate_click(button.center(), Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("diagram-icon-grid").is_none(), "the button closes it");
        cx.simulate_click(button.center(), Modifiers::none());
        cx.run_until_parked();
        let inspector = cx.debug_bounds("diagram-inspector").unwrap();
        cx.simulate_click(inspector.origin + gpui::point(px(3.), px(3.)), Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("diagram-icon-grid").is_none(), "outside closes it");

        // A color picker and the grid never show together.
        let color = cx.debug_bounds("diagram-inspector-color").unwrap();
        cx.simulate_click(color.center(), Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("color-picker").is_some());
        // (The picker covers the button, so the grid is opened the way the button does.)
        view.update_in(cx, |view, window, cx| view.toggle_icon_grid(window, cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("diagram-icon-grid").is_some());
        assert!(cx.debug_bounds("color-picker").is_none(), "the grid replaced the picker");
        let color = cx.debug_bounds("diagram-inspector-color").unwrap();
        cx.simulate_click(color.center(), Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("color-picker").is_some());
        assert!(cx.debug_bounds("diagram-icon-grid").is_none(), "the picker replaced the grid");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();

        // Choosing an icon saves its key and closes the grid; "No icon" clears it.
        let button = cx.debug_bounds("diagram-inspector-icon").unwrap();
        cx.simulate_click(button.center(), Modifiers::none());
        cx.run_until_parked();
        let cell = cx.debug_bounds("diagram-icon-grid-2").unwrap();
        cx.simulate_click(cell.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(icon(cx).as_deref(), Some(icon_key(icons[1])));
        assert!(cx.debug_bounds("diagram-icon-grid").is_none());
        cx.executor().advance_clock(SAVE_DELAY);
        cx.run_until_parked();
        assert_eq!(disk.load(&id).unwrap().nodes[0].icon.as_deref(), Some(icon_key(icons[1])));
        let card = view.read_with(cx, |view, _| view.node_cards()[0].clone());
        assert_eq!(card.icon, Some(icons[1]));
        let button = cx.debug_bounds("diagram-inspector-icon").unwrap();
        cx.simulate_click(button.center(), Modifiers::none());
        cx.run_until_parked();
        let none = cx.debug_bounds("diagram-icon-grid-0").unwrap();
        cx.simulate_click(none.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(icon(cx), None, "the first cell is No icon");

        // Selecting another node closes a grid left open.
        let button = cx.debug_bounds("diagram-inspector-icon").unwrap();
        cx.simulate_click(button.center(), Modifiers::none());
        cx.run_until_parked();
        view.update(cx, |view, cx| {
            view.select(Some(crate::Selection::Node("build".into())), cx)
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("diagram-icon-grid").is_none());
        assert!(cx.debug_bounds("diagram-inspector").is_some());
    }

    #[gpui::test]
    async fn an_old_icon_key_shows_its_icon_and_an_unknown_one_shows_none(
        cx: &mut TestAppContext,
    ) {
        let mut diagram = two_nodes();
        diagram.nodes[0].icon = Some("chat".into());
        diagram.nodes[1].icon = Some("no-such-icon".into());
        let (_directory, store) = saved(&diagram);
        init(cx);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        cx.run_until_parked();
        let icons: Vec<_> =
            view.read_with(cx, |view, _| view.node_cards().iter().map(|card| card.icon).collect());
        assert_eq!(icons, [Some(ui::IconName::Chat), None]);
        assert!(cx.debug_bounds("diagram-node-icon-plan").is_some());
        assert!(cx.debug_bounds("diagram-node-icon-build").is_none());
        // The unknown key does not break the inspector, which shows the "no icon" button.
        cx.simulate_click(at(120., 30.), Modifiers::none());
        view.update(cx, |view, cx| {
            view.select(Some(crate::Selection::Node("build".into())), cx)
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("diagram-inspector-icon").is_some());
    }

    #[test]
    fn the_no_icon_glyph_is_a_crossed_circle_not_a_dash() {
        // A dash read as an icon named "-".
        assert_eq!(crate::appearance::NO_ICON_GLYPH, ui::IconName::XCircle);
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

    /// Opens a diagram with "far" at the left and "near" with its left edge `x_from_right`
    /// pixels left of the view's right side, both at world y 300, drawn at `zoom`. Everything is
    /// saved before it returns; the last value is the diagram as it stands.
    fn near_the_panel(
        x_from_right: f32,
        zoom: f32,
        cx: &mut TestAppContext,
    ) -> (
        Entity<DiagramView>,
        &mut VisualTestContext,
        tempfile::TempDir,
        Diagram,
    ) {
        let mut diagram = Diagram::new("Reveal");
        diagram.viewport = Viewport { x: 0., y: 0., zoom };
        diagram.add_node("Far", 20., 300.);
        diagram.add_node("Near", 0., 300.);
        let (directory, store) = saved(&diagram);
        init(cx);
        let (view, cx) = cx.add_window_view(move |_, cx| DiagramView::new(diagram, store, cx));
        cx.run_until_parked();
        let width = view.read_with(cx, |view, _| f32::from(view.bounds.get().size.width));
        assert!(width > 400., "the view was drawn");
        view.update(cx, |view, cx| {
            view.edit(
                |diagram| {
                    let near = diagram.nodes.iter_mut().find(|n| n.id == "near").unwrap();
                    near.x = (width - x_from_right) / zoom;
                    near.y = 250. / zoom;
                },
                cx,
            )
        });
        cx.executor().advance_clock(SAVE_DELAY);
        cx.run_until_parked();
        let diagram = view.read_with(cx, |view, _| view.diagram.clone());
        (view, cx, directory, diagram)
    }

    /// Where a node is drawn, in window coordinates.
    fn screen_rect(
        view: &Entity<DiagramView>,
        id: &str,
        cx: &mut VisualTestContext,
    ) -> Bounds<Pixels> {
        let (card, origin) = view.read_with(cx, |view, _| {
            let card = view.node_cards().into_iter().find(|c| c.id == id).unwrap();
            (card, view.bounds.get().origin)
        });
        Bounds {
            origin: origin + at(card.bounds.origin.x, card.bounds.origin.y),
            size: size(px(card.bounds.size.width), px(card.bounds.size.height)),
        }
    }

    #[gpui::test]
    async fn a_node_under_the_inspector_is_scrolled_beside_it_when_selected(
        cx: &mut TestAppContext,
    ) {
        for zoom in [1., 0.5, 2.] {
            let (view, cx, directory, before) = near_the_panel(150. * zoom, zoom, cx);
            let click = screen_rect(&view, "near", cx).center();
            cx.simulate_click(click, Modifiers::none());
            cx.run_until_parked();

            let panel = cx.debug_bounds("diagram-inspector").expect("the panel");
            let node = screen_rect(&view, "near", cx);
            assert!(
                !node.intersects(&panel),
                "zoom {zoom}: {node:?} under {panel:?}"
            );
            assert!(
                f32::from(node.right() + px(REVEAL_GAP) - panel.left()).abs() < 1.,
                "zoom {zoom}: right edge {:?}, panel left {:?}",
                node.right(),
                panel.left()
            );
            assert!(
                f32::from(node.center().y - panel.center().y).abs() < 1.,
                "zoom {zoom}: {node:?} vs {panel:?}"
            );
            let after = view.read_with(cx, |view, _| view.diagram.clone());
            assert_ne!(after.viewport, before.viewport);
            assert_eq!(after.viewport.zoom, zoom);
            assert_eq!(after.nodes, before.nodes, "no node moved");

            // Saved like a pan: the viewport only, the nodes as they were.
            cx.executor().advance_clock(SAVE_DELAY);
            cx.run_until_parked();
            let on_disk = DiagramStore::new(directory.path().to_path_buf())
                .load(&after.id)
                .unwrap();
            assert_eq!(on_disk.viewport, after.viewport);
            assert_eq!(on_disk.nodes, before.nodes);
        }
    }

    #[gpui::test]
    async fn a_node_far_from_the_inspector_leaves_the_viewport_alone(cx: &mut TestAppContext) {
        let (view, cx, _directory, before) = near_the_panel(150., 1., cx);
        let click = screen_rect(&view, "far", cx).center();
        cx.simulate_click(click, Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("diagram-inspector").is_some());
        let after = view.read_with(cx, |view, _| view.diagram.clone());
        assert_eq!(after.viewport, before.viewport);

        // Deselecting does nothing either.
        cx.simulate_click(at(300., 150.), Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("diagram-inspector").is_none());
        let after = view.read_with(cx, |view, _| view.diagram.clone());
        assert_eq!(after.viewport, before.viewport);
    }

    #[gpui::test]
    async fn dragging_a_node_under_the_inspector_does_not_scroll(cx: &mut TestAppContext) {
        let (view, cx, _directory, before) = near_the_panel(150., 1., cx);
        let start = screen_rect(&view, "near", cx).center();
        let none = Modifiers::none();
        cx.simulate_mouse_down(start, MouseButton::Left, none);
        cx.simulate_mouse_move(start + at(0., 5.), MouseButton::Left, none);
        cx.simulate_mouse_move(start + at(0., 10.), MouseButton::Left, none);
        cx.simulate_mouse_up(start + at(0., 10.), MouseButton::Left, none);
        cx.run_until_parked();
        let after = view.read_with(cx, |view, _| view.diagram.clone());
        assert_eq!(after.viewport, before.viewport, "a drag is no selection change");
    }
}
