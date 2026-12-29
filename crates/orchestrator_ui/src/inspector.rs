//! The inspector on the right of a diagram: the selected node's name, its prompt with how its
//! task runs under it (see [`crate::task_chips`]), the buttons that open a chat about it (see
//! [`crate::node_chat`]), and a button that deletes it.
//! Each edit goes through [`DiagramView::edit`], so it is saved like any other change.

use crate::history::SCROLLBAR_ROOM;
use crate::{
    appearance::{PickerTarget, node_icon},
    geometry::{Point, REVEAL_GAP, REVEAL_MARGIN, Rect, Size, reveal_beside},
    start_time::StartField,
    style::{
        CONTROL_SEPARATOR_WIDTH, INSPECTOR_FIELD_CORNER_RADIUS, INSPECTOR_FIELD_PADDING,
        INSPECTOR_PADDING, INSPECTOR_PROMPT_MAX_LINES, INSPECTOR_PROMPT_MIN_LINES, Palette,
    },
    view::DiagramView,
};
use editor::{Editor, EditorEvent};
use gpui::{
    App, Bounds, Context, Entity, EntityId, Focusable as _, Pixels, Subscription, Window, canvas,
};
use i18n::t;
use orchestrator::{Node, Viewport};
use std::{cell::Cell, rc::Rc};
use ui::{
    ScrollableHandle, Switch, SwitchLabelPosition, ToggleState, WithScrollbar, prelude::*,
};

/// The editors of the node the inspector shows.
pub(crate) struct Inspector {
    pub(crate) node: String,
    pub(crate) name: Entity<Editor>,
    pub(crate) prompt: Entity<Editor>,
    /// The prompt's scroll, for a scrollbar like the inspector's others.
    pub(crate) prompt_scroll: PromptScroll,
    /// The minutes or the time its task starts, unless that is right away.
    pub(crate) start: Option<StartField>,
    _subscriptions: [Subscription; 2],
}

/// What the prompt editor showed when last drawn, in rows.
#[derive(Clone, Copy, Debug, Default)]
struct Shown {
    line_height: Pixels,
    rows: f64,
    visible: f64,
    top: f64,
}

/// The prompt editor's scroll, for a scrollbar like the inspector's others: the editor's own is
/// wider, square, and on a track. It reads what the editor showed when last drawn (see
/// [`PromptScroll::update`]), and a drag of the scrollbar asks for a row to scroll to, which the
/// next frame gives the editor.
#[derive(Clone, Default)]
pub(crate) struct PromptScroll {
    shown: Rc<Cell<Shown>>,
    asked: Rc<Cell<Option<f64>>>,
}

impl PromptScroll {
    /// Scrolls `editor` where the scrollbar asked, and reads where it is.
    pub(crate) fn update(&self, editor: &Entity<Editor>, window: &mut Window, cx: &mut App) {
        let asked = self.asked.take();
        let shown = editor.update(cx, |editor, cx| {
            if let Some(top) = asked {
                editor.set_scroll_position(gpui::point(0., top), window, cx);
            }
            let line_height = editor
                .style(cx)
                .text
                .line_height_in_pixels(window.rem_size());
            let rows = f64::from(editor.snapshot(window, cx).max_point().row().0) + 1.;
            Shown {
                line_height,
                rows,
                visible: editor.visible_line_count().unwrap_or(rows),
                top: editor.scroll_position(cx).y,
            }
        });
        self.shown.set(shown);
    }

    fn hidden_rows(&self) -> f64 {
        let shown = self.shown.get();
        (shown.rows - shown.visible).max(0.)
    }
}

impl ScrollableHandle for PromptScroll {
    fn max_offset(&self) -> gpui::Point<Pixels> {
        let line_height = self.shown.get().line_height;
        gpui::point(Pixels::ZERO, line_height * self.hidden_rows() as f32)
    }

    fn set_offset(&self, offset: gpui::Point<Pixels>) {
        let line_height = self.shown.get().line_height;
        if line_height > Pixels::ZERO {
            let top = f64::from(-offset.y / line_height);
            self.asked.set(Some(top.clamp(0., self.hidden_rows())));
        }
    }

    fn offset(&self) -> gpui::Point<Pixels> {
        let shown = self.shown.get();
        gpui::point(Pixels::ZERO, -(shown.line_height * shown.top as f32))
    }

    fn viewport(&self) -> Bounds<Pixels> {
        let shown = self.shown.get();
        Bounds::new(
            gpui::Point::default(),
            gpui::size(Pixels::ZERO, shown.line_height * shown.visible as f32),
        )
    }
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
            let placeholder = if node.coordinator {
                t!("The goal: what the agents should achieve")
            } else {
                t!("Describe what you want to automate")
            };
            editor.set_placeholder_text(&placeholder, window, cx);
            // A long line wraps at the field's width. Past its tallest the prompt scrolls, with
            // the inspector's own scrollbar (see `PromptScroll`).
            editor.set_soft_wrap();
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
            match event {
                EditorEvent::BufferEdited => {
                    let prompt = editor.read(cx).text(cx);
                    view.set_node_prompt(&id, prompt, cx);
                }
                // The scrollbar follows the prompt, drawn with the view.
                EditorEvent::ScrollPositionChanged { .. } => cx.notify(),
                _ => {}
            }
        });
        Self {
            node: node.id.clone(),
            name,
            prompt,
            prompt_scroll: PromptScroll::default(),
            start: StartField::new(node, window, cx),
            _subscriptions: [renamed, prompted],
        }
    }
}

/// A field of the inspector: a label above its editor.
pub(crate) fn field(label: SharedString, editor: &Entity<Editor>, palette: &Palette) -> Div {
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

/// The prompt field: the label with `actions` beside it, then the editor and under it, in the
/// same frame, the chips that say how the task runs (see [`crate::task_chips`]).
fn prompt_field(
    view: EntityId,
    (editor, scroll): (&Entity<Editor>, &PromptScroll),
    actions: Div,
    chips: Div,
    palette: &Palette,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    v_flex()
        .gap(px(INSPECTOR_PADDING / 2.))
        .child(
            h_flex()
                .justify_between()
                .gap(px(INSPECTOR_PADDING))
                .child(
                    Label::new(t!("Prompt"))
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .child(actions),
        )
        .child(
            v_flex()
                .debug_selector(|| "diagram-inspector-prompt".into())
                .rounded(px(INSPECTOR_FIELD_CORNER_RADIUS))
                .border(px(CONTROL_SEPARATOR_WIDTH))
                .border_color(palette.field_border)
                .bg(palette.field_background)
                .child(
                    div()
                        .relative()
                        .child(
                            div()
                                .p(px(INSPECTOR_FIELD_PADDING))
                                // The text stops short of the scrollbar, drawn over the right
                                // edge.
                                .pr(px(SCROLLBAR_ROOM))
                                .cursor_text()
                                .child(editor.clone()),
                        )
                        .custom_scrollbars(
                            crate::chrome::scrollbar(
                                // One per editor: a scrollbar keeps the handle it began with.
                                ("diagram-inspector-prompt-scrollbar", editor.entity_id()),
                                scroll,
                                cx,
                            )
                            // A drag draws the view again, which scrolls the editor.
                            .tracked_entity(view),
                            window,
                            cx,
                        ),
                )
                .child(
                    div()
                        .px(px(INSPECTOR_FIELD_PADDING / 2.))
                        .pb(px(INSPECTOR_FIELD_PADDING / 2.))
                        .child(chips),
                ),
        )
}

impl DiagramView {
    /// Keeps the inspector on the selected node: a new node gets new editors, and no selected
    /// node means no inspector.
    pub(crate) fn sync_inspector(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A past run looked at gets the inspector to read only (see `render_viewed_node`).
        if self.viewing() {
            self.editing.inspector = None;
            self.editing.picker = None;
            self.editing.icon_grid = None;
            return;
        }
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
                    .is_some_and(|inspector| inspector.node == node.id) =>
            {
                let shown = self.editing.inspector.as_ref();
                let field = shown.and_then(|inspector| inspector.start.as_ref());
                if !StartField::suits(field, &node) {
                    let field = StartField::new(&node, window, cx);
                    if let Some(inspector) = self.editing.inspector.as_mut() {
                        inspector.start = field;
                    }
                }
            }
            Some(node) => {
                // A new inspector may cover its node: scroll once its panel is laid out.
                self.editing.reveal = Some(node.id.clone());
                let inspector = Inspector::new(&node, window, cx);
                if self.editing.focus_prompt.as_ref() == Some(&node.id) {
                    self.editing.focus_prompt = None;
                    window.focus(&inspector.prompt.focus_handle(cx), cx);
                }
                self.editing.inspector = Some(inspector);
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
        let view = self.bounds.get();
        let origin = view.origin;
        let view = Size {
            width: f32::from(view.size.width),
            height: f32::from(view.size.height),
        };
        // A panel taller than the diagram scrolls in the sidebar: only the part beside the
        // diagram counts, so the node is not centered below it.
        let panel = Bounds {
            origin: panel.origin,
            size: gpui::size(panel.size.width, panel.size.height.min(px(view.height))),
        };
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
        if let Some((dx, dy)) = reveal_beside(card.bounds, panel, view, REVEAL_GAP, REVEAL_MARGIN) {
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
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        // A node the run's coordinator added is read only too.
        if self.viewing() || self.selected().is_some_and(|id| self.is_added(id, cx)) {
            return self.render_viewed_node(palette, window, cx);
        }
        let inspector = self.editing.inspector.as_ref()?;
        let node = self
            .diagram
            .nodes
            .iter()
            .find(|node| node.id == inspector.node)?;
        let id = node.id.clone();
        let task_chips = self.render_task_chips(node, cx);
        let start = self.render_start(node, inspector.start.as_ref(), palette, cx);
        inspector
            .prompt_scroll
            .update(&inspector.prompt, window, cx);

        let color_button = self.color_button(
            "diagram-inspector-color",
            PickerTarget::NodeColor(id.clone()),
            t!("Color"),
            palette,
            cx,
        );
        let background_button = self.color_button(
            "diagram-inspector-background",
            PickerTarget::NodeBackground(id.clone()),
            t!("Background"),
            palette,
            cx,
        );
        let icon_button = self.icon_button(
            &id,
            node.icon.as_deref().and_then(node_icon),
            t!("Icon"),
            palette,
            cx,
        );

        let this = cx.entity().downgrade();
        let switch_id = id.clone();
        let coordinator = Switch::new(
            "diagram-inspector-coordinator-switch",
            if node.coordinator {
                ToggleState::Selected
            } else {
                ToggleState::Unselected
            },
        )
        .label(t!("Coordinator"))
        .label_position(SwitchLabelPosition::End)
        .on_click(move |state, _, cx| {
            let on = *state == ToggleState::Selected;
            this.update(cx, |view, cx| view.set_coordinator(&switch_id, on, cx))
                .ok();
        });

        let this = cx.entity().downgrade();
        let switch_id = id.clone();
        let integrator = Switch::new(
            "diagram-inspector-integrator-switch",
            if node.integrator {
                ToggleState::Selected
            } else {
                ToggleState::Unselected
            },
        )
        .label(t!("Integrator"))
        .label_position(SwitchLabelPosition::End)
        .on_click(move |state, _, cx| {
            let on = *state == ToggleState::Selected;
            this.update(cx, |view, cx| view.set_integrator(&switch_id, on, cx))
                .ok();
        });

        let chat_buttons = self.render_node_chat_buttons(&id, cx);
        let result = self.render_node_result(&id, palette, window, cx);
        let delete = Button::new("diagram-inspector-delete", t!("Delete node"))
            .label_size(LabelSize::Small)
            .color(Color::Error)
            .start_icon(
                Icon::new(IconName::Trash)
                    .size(IconSize::Small)
                    .color(Color::Error),
            )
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
                    .read_with(cx, |view, _| {
                        view.editing.reveal.as_deref() == Some(&revealed)
                    })
                    .unwrap_or(false)
                {
                    let this = this.clone();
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

        let panel = v_flex()
            .debug_selector(|| "diagram-inspector".into())
            .w_full()
            .p(px(INSPECTOR_PADDING))
            .gap(px(INSPECTOR_PADDING))
            .child(field(t!("Name"), &inspector.name, palette))
            .child(
                h_flex()
                    .gap(px(INSPECTOR_PADDING))
                    .child(color_button)
                    .child(background_button)
                    .child(icon_button),
            )
            .child(prompt_field(
                cx.entity_id(),
                (&inspector.prompt, &inspector.prompt_scroll),
                chat_buttons,
                task_chips,
                palette,
                window,
                cx,
            ))
            .child(start)
            .child(
                div()
                    .id("diagram-inspector-coordinator")
                    .debug_selector(|| "diagram-inspector-coordinator".into())
                    .tooltip(ui::Tooltip::text(t!(
                        "Splits the goal into tasks while the workflow runs, hands them to other agents and checks their results"
                    )))
                    .child(coordinator),
            )
            .child(
                div()
                    .id("diagram-inspector-integrator")
                    .debug_selector(|| "diagram-inspector-integrator".into())
                    .tooltip(ui::Tooltip::text(t!(
                        "Runs last, after every other node, and gathers what they left"
                    )))
                    .child(integrator),
            )
            .children(result)
            .child(
                div()
                    .debug_selector(|| "diagram-inspector-delete".into())
                    .child(delete),
            );
        // The wrapper has no padding or border, so the measured box is the panel's.
        Some(div().w_full().relative().child(panel).child(measure))
    }
}

#[cfg(test)]
mod tests {
    use crate::{geometry::REVEAL_GAP, style::SIDEBAR_WIDTH, toolbar::SIDEBAR_SCROLL_ROOM};
    use crate::{
        interaction::SAVE_DELAY,
        view::{
            DiagramView,
            tests::{at, init, saved, two_nodes},
        },
    };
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

    /// Binds the app's own keymap, as on this platform.
    pub(crate) fn bind_app_keys(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let keymap = if cfg!(target_os = "macos") {
                "keymaps/default-macos.json"
            } else if cfg!(target_os = "windows") {
                "keymaps/default-windows.json"
            } else {
                "keymaps/default-linux.json"
            };
            let bindings =
                settings::KeymapFile::load_asset_allow_partial_failure(keymap, cx).unwrap();
            cx.bind_keys(bindings);
        });
    }

    #[gpui::test]
    async fn enter_starts_a_new_line_of_the_prompt(cx: &mut TestAppContext) {
        let diagram = two_nodes();
        let (_directory, store) = saved(&diagram);
        init(cx);
        // The app's own key bindings, where `enter` in the prompt is bound.
        bind_app_keys(cx);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        cx.run_until_parked();
        cx.simulate_click(at(120., 30.), Modifiers::none());
        cx.run_until_parked();
        let prompt = view.read_with(cx, |view, _| {
            view.editing
                .inspector
                .as_ref()
                .expect("an inspector")
                .prompt
                .clone()
        });

        cx.update(|window, cx| window.focus(&prompt.focus_handle(cx), cx));
        cx.simulate_input("Plan");
        cx.simulate_keystrokes("enter");
        cx.simulate_input("Build");
        cx.run_until_parked();
        assert_eq!(
            view.read_with(cx, |view, _| view.diagram.nodes[0].prompt.clone()),
            "Plan\nBuild"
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
        let button = cx
            .debug_bounds("diagram-inspector-icon")
            .expect("icon button");
        cx.simulate_click(button.center(), Modifiers::none());
        cx.run_until_parked();
        let first = crate::appearance::icon_key(crate::appearance::grid_icons()[0]);
        let cell = cx
            .debug_bounds("diagram-icon-grid-1")
            .expect("the first icon");
        cx.simulate_click(cell.center(), Modifiers::none());
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("diagram-icon-grid").is_none(),
            "choosing closes the grid"
        );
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
    async fn an_integrator_is_one_node_that_is_not_also_the_coordinator(cx: &mut TestAppContext) {
        let diagram = two_nodes();
        let (_directory, store) = saved(&diagram);
        init(cx);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        cx.run_until_parked();
        let flags = |cx: &mut gpui::VisualTestContext| {
            view.read_with(cx, |view, _| {
                view.diagram
                    .nodes
                    .iter()
                    .map(|node| (node.id.clone(), node.coordinator, node.integrator))
                    .collect::<Vec<_>>()
            })
        };
        assert!(cx.debug_bounds("diagram-integrator-badge-plan").is_none());

        view.update(cx, |view, cx| view.set_integrator("plan", true, cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("diagram-integrator-badge-plan").is_some());

        view.update(cx, |view, cx| view.set_integrator("build", true, cx));
        cx.run_until_parked();
        assert_eq!(
            flags(cx),
            [("plan".into(), false, false), ("build".into(), false, true)]
        );

        view.update(cx, |view, cx| view.set_coordinator("build", true, cx));
        cx.run_until_parked();
        assert_eq!(
            flags(cx),
            [("plan".into(), false, false), ("build".into(), true, false)],
            "the coordinator mark takes the integrator mark from the same node"
        );
        view.update(cx, |view, cx| view.set_integrator("build", true, cx));
        cx.run_until_parked();
        assert_eq!(
            flags(cx),
            [("plan".into(), false, false), ("build".into(), false, true)]
        );
    }

    #[gpui::test]
    async fn the_coordinator_switch_marks_one_node_at_a_time(cx: &mut TestAppContext) {
        let diagram = two_nodes();
        let (_directory, store) = saved(&diagram);
        init(cx);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        cx.run_until_parked();
        let coordinator = |cx: &mut gpui::VisualTestContext| {
            view.read_with(cx, |view, _| view.coordinator_id().map(str::to_string))
        };
        assert_eq!(coordinator(cx), None);
        assert!(cx.debug_bounds("diagram-coordinator-badge-plan").is_none());

        // Plan is selected: the switch makes it the coordinator, and its card says so.
        cx.simulate_click(at(120., 30.), Modifiers::none());
        cx.run_until_parked();
        let switch = cx
            .debug_bounds("diagram-inspector-coordinator")
            .expect("switch");
        cx.simulate_click(switch.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(coordinator(cx).as_deref(), Some("plan"));
        assert!(cx.debug_bounds("diagram-coordinator-badge-plan").is_some());
        assert!(cx.debug_bounds("diagram-coordinator-badge-build").is_none());

        // Build takes it over: only one node is the coordinator.
        view.update(cx, |view, cx| {
            view.select(Some(crate::Selection::Node("build".into())), cx)
        });
        cx.run_until_parked();
        let switch = cx
            .debug_bounds("diagram-inspector-coordinator")
            .expect("switch");
        cx.simulate_click(switch.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(coordinator(cx).as_deref(), Some("build"));
        let flags = view.read_with(cx, |view, _| {
            view.diagram.nodes.iter().filter(|n| n.coordinator).count()
        });
        assert_eq!(flags, 1);
        assert!(cx.debug_bounds("diagram-coordinator-badge-plan").is_none());

        // One undo gives it back to Plan.
        view.update(cx, |view, cx| view.undo(cx));
        cx.run_until_parked();
        assert_eq!(coordinator(cx).as_deref(), Some("plan"));
    }

    #[gpui::test]
    async fn a_click_on_a_label_opens_and_closes_its_popover(cx: &mut TestAppContext) {
        let diagram = two_nodes();
        let (_directory, store) = saved(&diagram);
        init(cx);
        let (_view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        cx.run_until_parked();
        cx.simulate_click(at(120., 30.), Modifiers::none());
        cx.run_until_parked();
        let click = |name: &'static str, cx: &mut gpui::VisualTestContext| {
            let bounds = cx.debug_bounds(name).expect(name);
            cx.simulate_click(bounds.center(), Modifiers::none());
            cx.run_until_parked();
        };

        for label in [
            "diagram-inspector-color-label",
            "diagram-inspector-background-label",
        ] {
            click(label, cx);
            assert!(cx.debug_bounds("color-picker").is_some(), "{label} opens");
            click(label, cx);
            assert!(cx.debug_bounds("color-picker").is_none(), "{label} closes");
        }
        click("diagram-inspector-icon-label", cx);
        assert!(cx.debug_bounds("diagram-icon-grid").is_some());
        click("diagram-inspector-icon-label", cx);
        assert!(cx.debug_bounds("diagram-icon-grid").is_none());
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
        assert!(
            color < background && background < icon,
            "Color, Background, Icon"
        );
        let row = top("diagram-inspector-color", cx);
        assert_eq!(row, top("diagram-inspector-background", cx));
        assert_eq!(row, top("diagram-inspector-icon", cx));

        view.update(cx, |view, cx| view.toggle_settings(cx));
        cx.run_until_parked();
        let (color, background) = (
            top("diagram-setting-node-color", cx),
            top("diagram-setting-node-background", cx),
        );
        assert!(
            color < background,
            "Default node color, then Default node background"
        );
    }

    #[gpui::test]
    async fn the_pickers_reset_button_puts_the_color_and_the_background_back_to_the_default(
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

        assert!(
            cx.debug_bounds("diagram-inspector-color-reset").is_none(),
            "no reset button beside the swatch: it is in the picker"
        );
        fn reset_through_picker(swatch: &'static str, cx: &mut gpui::VisualTestContext) {
            let swatch = cx.debug_bounds(swatch).expect("the swatch");
            cx.simulate_click(swatch.center(), Modifiers::none());
            cx.run_until_parked();
            let reset = cx
                .debug_bounds("color-picker-default")
                .expect("the picker's reset button");
            cx.simulate_click(reset.center(), Modifiers::none());
            cx.run_until_parked();
            assert!(
                cx.debug_bounds("color-picker").is_none(),
                "the picker closes"
            );
        }

        reset_through_picker("diagram-inspector-color", cx);
        assert_eq!(node(&view, cx), (None, Some("#222222".into())));

        reset_through_picker("diagram-inspector-background", cx);
        assert_eq!(node(&view, cx), (None, None));

        // At the default already, the reset button does nothing and the picker stays open.
        let swatch = cx.debug_bounds("diagram-inspector-color").unwrap();
        cx.simulate_click(swatch.center(), Modifiers::none());
        cx.run_until_parked();
        let reset = cx.debug_bounds("color-picker-default").unwrap();
        cx.simulate_click(reset.center(), Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("color-picker").is_some());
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
        assert!(
            cx.debug_bounds("diagram-inspector-icon-1").is_none(),
            "no icon row any more"
        );
        let button = cx
            .debug_bounds("diagram-inspector-icon")
            .expect("the button");
        cx.simulate_click(button.center(), Modifiers::none());
        cx.run_until_parked();

        // Open: about 8 columns by 6 rows are visible, and every icon has a cell.
        let scroll = cx
            .debug_bounds("diagram-icon-grid-scroll")
            .expect("the grid");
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
        assert_eq!(
            first.size,
            gpui::size(px(ICON_GRID_CELL), px(ICON_GRID_CELL)),
            "square cells"
        );
        assert!(second.left() > first.left() && second.top() == first.top());
        let ninth = cx.debug_bounds("diagram-icon-grid-8").unwrap();
        assert!(
            ninth.top() > first.top() && ninth.left() == first.left(),
            "8 columns"
        );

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
        assert!(
            cx.debug_bounds("diagram-icon-grid").is_none(),
            "the button closes it"
        );
        cx.simulate_click(button.center(), Modifiers::none());
        cx.run_until_parked();
        let inspector = cx.debug_bounds("diagram-inspector").unwrap();
        cx.simulate_click(
            inspector.origin + gpui::point(px(3.), px(3.)),
            Modifiers::none(),
        );
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("diagram-icon-grid").is_none(),
            "outside closes it"
        );

        // A color picker and the grid never show together.
        let color = cx.debug_bounds("diagram-inspector-color").unwrap();
        cx.simulate_click(color.center(), Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("color-picker").is_some());
        // (The picker covers the button, so the grid is opened the way the button does.)
        view.update_in(cx, |view, window, cx| view.toggle_icon_grid(window, cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("diagram-icon-grid").is_some());
        assert!(
            cx.debug_bounds("color-picker").is_none(),
            "the grid replaced the picker"
        );
        let color = cx.debug_bounds("diagram-inspector-color").unwrap();
        cx.simulate_click(color.center(), Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("color-picker").is_some());
        assert!(
            cx.debug_bounds("diagram-icon-grid").is_none(),
            "the picker replaced the grid"
        );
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
        assert_eq!(
            disk.load(&id).unwrap().nodes[0].icon.as_deref(),
            Some(icon_key(icons[1]))
        );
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
    async fn an_old_icon_key_shows_its_icon_and_an_unknown_one_shows_none(cx: &mut TestAppContext) {
        let mut diagram = two_nodes();
        diagram.nodes[0].icon = Some("chat".into());
        diagram.nodes[1].icon = Some("no-such-icon".into());
        let (_directory, store) = saved(&diagram);
        init(cx);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        cx.run_until_parked();
        let icons: Vec<_> = view.read_with(cx, |view, _| {
            view.node_cards().iter().map(|card| card.icon).collect()
        });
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

    /// What agent chat could offer: Claude Code with two models, OpenCode with its own agents.
    pub(crate) fn catalog() -> Vec<agent_chat::WorkflowAgent> {
        use agent_chat::{WorkflowAgent, WorkflowChoice, WorkflowModel, WorkflowOption};
        let choice = |id: &str, label: &str| WorkflowChoice {
            id: id.to_string().into(),
            label: label.to_string().into(),
        };
        let model = |id: &str, efforts: Vec<WorkflowChoice>, options| WorkflowModel {
            id: id.to_string().into(),
            label: id.to_uppercase().into(),
            default_effort: efforts
                .last()
                .map(|effort: &WorkflowChoice| effort.id.clone()),
            efforts,
            options,
        };
        vec![
            WorkflowAgent {
                id: "claude".into(),
                label: "Claude Code".into(),
                icon: ui::IconName::AgentClaude,
                tint: None,
                permissions: vec![
                    choice("ask", "Ask"),
                    choice("auto", "Auto"),
                    choice("full_access", "Bypass"),
                ],
                default_permission: "auto".into(),
                models: vec![
                    model(
                        "opus",
                        vec![choice("low", "Low"), choice("high", "High")],
                        vec![],
                    ),
                    model("haiku", Vec::new(), vec![]),
                ],
            },
            WorkflowAgent {
                id: "opencode".into(),
                label: "OpenCode".into(),
                icon: ui::IconName::AgentOpencode,
                tint: None,
                permissions: vec![choice("ask", "Ask"), choice("auto", "Auto")],
                default_permission: "auto".into(),
                models: vec![model(
                    "gpt",
                    Vec::new(),
                    vec![WorkflowOption {
                        id: "agent".into(),
                        label: "Agent".into(),
                        choices: vec![choice("", "Server default"), choice("build", "Build")],
                        default_choice: "".into(),
                    }],
                )],
            },
        ]
    }

    /// Picks line `line` (from 1) of the menu of chip `chip` of the first node, as the menu does.
    /// (A popover menu takes the focus only frames after it opens, which a test doesn't draw.)
    fn pick(view: &Entity<DiagramView>, chip: &str, line: usize, cx: &mut VisualTestContext) {
        view.update(cx, |view, cx| {
            let node = view.diagram.nodes[0].clone();
            let chips = view.task_chips(&node);
            let chip = chips
                .iter()
                .find(|shown| shown.name == chip)
                .unwrap_or_else(|| panic!("{chip} is offered"));
            let pick = chip.items[line - 1].pick.clone();
            pick(view, cx);
        });
        cx.run_until_parked();
    }

    /// The label of chip `chip` of the first node, and its menu's labels with the checked one.
    fn chip(
        view: &Entity<DiagramView>,
        chip: &str,
        cx: &mut VisualTestContext,
    ) -> Option<(String, Vec<String>, Option<usize>)> {
        view.read_with(cx, |view, _| {
            let node = view.diagram.nodes[0].clone();
            view.task_chips(&node)
                .into_iter()
                .find(|shown| shown.name == chip)
                .map(|chip| {
                    (
                        chip.label.to_string(),
                        chip.items
                            .iter()
                            .map(|item| item.label.to_string())
                            .collect(),
                        chip.items.iter().position(|item| item.chosen),
                    )
                })
        })
    }

    #[gpui::test]
    async fn the_chips_under_the_prompt_choose_how_the_task_runs(cx: &mut TestAppContext) {
        let diagram = two_nodes();
        let (_directory, store) = saved(&diagram);
        init(cx);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        view.update(cx, |view, cx| view.set_agent_catalog(catalog(), cx));
        cx.run_until_parked();
        cx.simulate_click(at(120., 30.), Modifiers::none());
        cx.run_until_parked();
        let node = |cx: &mut VisualTestContext| {
            view.read_with(cx, |view, _| view.diagram.nodes[0].clone())
        };
        let shown = |selector: &'static str, cx: &mut VisualTestContext| {
            cx.debug_bounds(selector).is_some()
        };

        // The first agent and its defaults, under the prompt, in its frame.
        let prompt = cx.debug_bounds("diagram-inspector-prompt").unwrap();
        for chip in [
            "diagram-inspector-harness",
            "diagram-inspector-permission",
            "diagram-inspector-model",
            "diagram-inspector-effort",
        ] {
            let bounds = cx
                .debug_bounds(chip)
                .unwrap_or_else(|| panic!("{chip} is drawn"));
            assert!(prompt.contains(&bounds.center()), "{chip} in {prompt:?}");
        }
        assert!(
            !shown("diagram-inspector-agent-option", cx),
            "Claude Code has none"
        );
        // Each shows what the task runs with: here, the defaults.
        let strings = |labels: &[&str]| labels.iter().map(ToString::to_string).collect::<Vec<_>>();
        assert_eq!(
            chip(&view, "harness", cx),
            Some((
                "Claude Code".into(),
                strings(&["Claude Code", "OpenCode"]),
                Some(0)
            ))
        );
        assert_eq!(
            chip(&view, "permission", cx),
            Some(("Auto".into(), strings(&["Ask", "Auto", "Bypass"]), Some(1)))
        );
        assert_eq!(
            chip(&view, "model", cx),
            Some(("OPUS".into(), strings(&["OPUS", "HAIKU"]), Some(0)))
        );
        assert_eq!(
            chip(&view, "effort", cx),
            Some(("High".into(), strings(&["Low", "High"]), Some(1)))
        );
        // A chip opens its menu without closing the inspector.
        let effort = cx.debug_bounds("diagram-inspector-effort").unwrap();
        cx.simulate_click(effort.center(), Modifiers::none());
        cx.run_until_parked();
        assert!(shown("diagram-inspector", cx));

        pick(&view, "effort", 1, cx);
        assert_eq!(node(cx).settings.effort.as_deref(), Some("low"));
        assert_eq!(chip(&view, "effort", cx).unwrap().0, "Low");
        pick(&view, "permission", 3, cx);
        assert_eq!(node(cx).settings.permission.as_deref(), Some("full_access"));
        // A model without efforts drops the effort.
        pick(&view, "model", 2, cx);
        assert_eq!(node(cx).settings.model.as_deref(), Some("haiku"));
        assert_eq!(node(cx).settings.effort, None);
        assert!(!shown("diagram-inspector-effort", cx));

        // Another agent starts from its defaults; a permission it lacks goes too.
        pick(&view, "harness", 2, cx);
        let picked = node(cx);
        assert_eq!(picked.agent.as_deref(), Some("opencode"));
        assert_eq!(picked.settings, orchestrator::TaskSettings::default());
        assert_eq!(chip(&view, "agent-option", cx).unwrap().0, "Server default");
        pick(&view, "agent-option", 2, cx);
        assert_eq!(
            node(cx).settings.options.get("agent").map(String::as_str),
            Some("build")
        );
        assert!(shown("diagram-inspector", cx), "the inspector stays open");

        // Each choice undoes on its own.
        view.update(cx, |view, cx| view.undo(cx));
        cx.run_until_parked();
        assert!(node(cx).settings.options.is_empty());
        assert_eq!(node(cx).agent.as_deref(), Some("opencode"));
    }

    #[gpui::test]
    async fn the_scrollbar_of_a_long_prompt_follows_it_and_scrolls_it(cx: &mut TestAppContext) {
        use ui::ScrollableHandle as _;
        let mut diagram = two_nodes();
        diagram.nodes[0].prompt = "Write the plan of the release.\n".repeat(40);
        let (_directory, store) = saved(&diagram);
        init(cx);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        cx.run_until_parked();
        cx.simulate_click(at(120., 30.), Modifiers::none());
        cx.run_until_parked();
        let (prompt, scroll) = view.read_with(cx, |view, _| {
            let inspector = view.editing.inspector.as_ref().unwrap();
            (inspector.prompt.clone(), inspector.prompt_scroll.clone())
        });
        let top = |cx: &mut VisualTestContext| {
            prompt.update(cx, |editor, cx| editor.scroll_position(cx).y)
        };

        // Only part of the prompt shows: the scrollbar has somewhere to go.
        let max = scroll.max_offset().y;
        assert!(max > px(0.), "{max:?}");
        assert_eq!(scroll.offset().y, px(0.));

        // Dragged to the bottom, it scrolls the prompt to its end.
        scroll.set_offset(gpui::point(px(0.), -max));
        view.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        assert!(top(cx) > 0., "{}", top(cx));

        // Scrolled by the editor, the scrollbar follows.
        prompt.update_in(cx, |editor, window, cx| {
            editor.set_scroll_position(gpui::point(0., 1.), window, cx);
        });
        cx.run_until_parked();
        assert!(
            (scroll.offset().y + scroll.max_offset().y).abs() > px(1.),
            "no longer at the bottom"
        );
        assert!(scroll.offset().y < px(0.), "{:?}", scroll.offset());
    }

    #[gpui::test]
    async fn the_panels_sit_beside_the_diagram_at_a_fixed_width(cx: &mut TestAppContext) {
        let mut diagram = two_nodes();
        diagram.nodes[0].prompt = "Write the plan of the release. ".repeat(20);
        let edge = diagram.edges[0].clone();
        let (_directory, store) = saved(&diagram);
        init(cx);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        view.update(cx, |view, cx| view.set_agent_catalog(catalog(), cx));
        cx.run_until_parked();
        let beside = |panel: &'static str, cx: &mut VisualTestContext| {
            let bounds = cx
                .debug_bounds(panel)
                .unwrap_or_else(|| panic!("{panel} is drawn"));
            let canvas = cx.debug_bounds("diagram-canvas").expect("the canvas");
            // Less the sidebar's border.
            assert!(
                (f32::from(bounds.size.width) + SIDEBAR_SCROLL_ROOM - SIDEBAR_WIDTH).abs() <= 1.,
                "{panel} {bounds:?}"
            );
            assert!(
                bounds.left() >= canvas.right(),
                "{panel} {bounds:?} beside {canvas:?}"
            );
        };

        cx.simulate_click(at(120., 30.), Modifiers::none());
        cx.run_until_parked();
        beside("diagram-inspector", cx);
        // The long prompt wraps at the panel's width, into many rows.
        let prompt = view.read_with(cx, |view, _| {
            view.editing.inspector.as_ref().unwrap().prompt.clone()
        });
        let rows = cx.update(|window, cx| {
            prompt.update(cx, |editor, cx| {
                editor.snapshot(window, cx).max_point().row().0
            })
        });
        assert!(rows > 5, "{rows} rows");
        view.update(cx, |view, cx| {
            view.select(Some(crate::Selection::Edge(edge)), cx)
        });
        cx.run_until_parked();
        beside("diagram-edge-inspector", cx);
        view.update(cx, |view, cx| view.toggle_settings(cx));
        cx.run_until_parked();
        beside("diagram-settings", cx);
    }

    #[gpui::test]
    async fn the_inspector_deletes_the_node(cx: &mut TestAppContext) {
        let diagram = two_nodes();
        let (_directory, store) = saved(&diagram);
        init(cx);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        cx.run_until_parked();
        cx.simulate_click(at(120., 30.), Modifiers::none());
        cx.run_until_parked();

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
        assert_eq!(
            after.viewport, before.viewport,
            "a drag is no selection change"
        );
    }

    #[gpui::test]
    async fn in_a_narrow_view_a_node_under_the_inspector_is_scrolled_below_it(
        cx: &mut TestAppContext,
    ) {
        let (view, cx, _directory, _before) = near_the_panel(150., 1., cx);
        cx.simulate_resize(size(px(480.), px(900.)));
        cx.run_until_parked();
        let width = view.read_with(cx, |view, _| f32::from(view.bounds.get().size.width));
        view.update(cx, |view, cx| {
            view.edit(
                |diagram| {
                    let near = diagram.nodes.iter_mut().find(|n| n.id == "near").unwrap();
                    near.x = width - 150.;
                    near.y = 100.;
                },
                cx,
            )
        });
        cx.run_until_parked();
        let click = screen_rect(&view, "near", cx).center();
        cx.simulate_click(click, Modifiers::none());
        cx.run_until_parked();
        let panel = cx.debug_bounds("diagram-inspector").expect("the panel");
        let node = screen_rect(&view, "near", cx);
        assert!(!node.intersects(&panel), "{node:?} under {panel:?}");
        assert!(
            f32::from(node.top() - panel.bottom() - px(REVEAL_GAP)).abs() < 1.,
            "{node:?} below {panel:?}"
        );
    }
}
