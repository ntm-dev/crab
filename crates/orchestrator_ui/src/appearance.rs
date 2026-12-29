//! How a diagram and its nodes look beyond the theme: the colors and icons a node can be given,
//! the diagram's background, default node color and animation switch, and the settings in the
//! sidebar that change them. Colors are `#rrggbb` (`#rrggbbaa` with an alpha) strings
//! chosen in a color picker (see [`crate::color_picker`]) that opens in a popover under a
//! swatch, one at a time; every change goes through [`DiagramView::edit`], so it is saved like
//! any other, after the usual short delay (a drag in the picker is one save).

use crate::{
    color_picker::{ColorPicker, ColorPickerEvent, NEUTRAL_PRESETS, color_face, hex_of},
    style::{
        BACKGROUND_PRESETS, COLOR_PRESETS, CONTROL_SEPARATOR_WIDTH, INSPECTOR_PADDING,
        NODE_ICON_TILE_BACKGROUND_FACTOR, Palette, SWATCH_SIZE,
    },
    view::{DiagramView, NodeCard},
};
use gpui::{
    Bounds, ClickEvent, Context, Entity, Hsla, MouseDownEvent, Pixels, Rgba, Stateful,
    Subscription, Window, anchored, canvas, deferred,
};
use i18n::{t, tc};
use orchestrator::{DiagramSettings, LayoutAlign, Node, is_valid_color};
use std::{cell::Cell, rc::Rc};
use ui::{Switch, SwitchLabelPosition, ToggleState, Tooltip, prelude::*};

/// The keys the first versions saved for the icons they offered, and the icon each one shows.
/// Files that hold them keep working.
pub(crate) const LEGACY_ICON_KEYS: [(&str, IconName); 12] = [
    ("chat", IconName::Chat),
    ("sparkle", IconName::Sparkle),
    ("search", IconName::MagnifyingGlass),
    ("send", IconName::Send),
    ("code", IconName::Code),
    ("file", IconName::File),
    ("terminal", IconName::Terminal),
    ("settings", IconName::Settings),
    ("globe", IconName::Globe),
    ("bolt", IconName::BoltFilled),
    ("star", IconName::Star),
    ("folder", IconName::Folder),
];

/// The icon for a saved key: one of the [`LEGACY_ICON_KEYS`], else the name of an [`IconName`]
/// (what [`icon_key`] saves). An unknown key (a file from a newer version, or edited by hand)
/// shows no icon.
pub(crate) fn node_icon(key: &str) -> Option<IconName> {
    LEGACY_ICON_KEYS
        .iter()
        .find(|(name, _)| *name == key)
        .map(|(_, icon)| *icon)
        .or_else(|| key.parse().ok())
}

/// The key a node saves for `icon`.
pub(crate) fn icon_key(icon: IconName) -> &'static str {
    icon.into()
}

/// The icons the grid offers: every one that [`icon_key`] and [`node_icon`] round trip.
pub(crate) fn grid_icons() -> Vec<IconName> {
    IconName::all()
        .filter(|icon| node_icon(icon_key(*icon)) == Some(*icon))
        .collect()
}

/// Columns of the icon grid and the rows it shows before it scrolls.
pub(crate) const ICON_GRID_COLUMNS: usize = 8;
pub(crate) const ICON_GRID_ROWS: usize = 6;
/// Side of a cell of the icon grid and the gap between two, in screen pixels.
pub(crate) const ICON_GRID_CELL: f32 = 28.;
pub(crate) const ICON_GRID_GAP: f32 = 2.;

/// A `#rrggbb` or `#rrggbbaa` string as a color. `None` for anything else.
pub(crate) fn parse_color(text: &str) -> Option<Hsla> {
    if !is_valid_color(text) {
        return None;
    }
    let value = u32::from_str_radix(&text[1..], 16).ok()?;
    Some(
        if text.len() == 7 {
            gpui::rgb(value)
        } else {
            gpui::rgba(value)
        }
        .into(),
    )
}

/// What a color picker changes.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PickerTarget {
    Background,
    DefaultNodeColor,
    DefaultNodeBackground,
    /// The color of the node with this id.
    NodeColor(String),
    /// The background of the node with this id.
    NodeBackground(String),
}

/// The one color picker that is open, under the swatch of what it changes.
pub(crate) struct OpenPicker {
    pub(crate) target: PickerTarget,
    pub(crate) picker: Entity<ColorPicker>,
    /// Where the swatch and its label are, as last drawn: a press on them is not "outside" the
    /// picker, they are the button that closes it.
    anchor: Rc<Cell<Bounds<Pixels>>>,
    _subscription: Subscription,
}

/// The color of a node: its own, else the diagram's default, else `None` (the theme's).
pub(crate) fn node_color(node: &Node, settings: &DiagramSettings) -> Option<Hsla> {
    node.color
        .as_deref()
        .and_then(parse_color)
        .or_else(|| settings.node_color.as_deref().and_then(parse_color))
}

/// The background of a node: its own, else the diagram's default, else `None` (the theme's).
pub(crate) fn node_background(node: &Node, settings: &DiagramSettings) -> Option<Hsla> {
    node.background
        .as_deref()
        .and_then(parse_color)
        .or_else(|| settings.node_background.as_deref().and_then(parse_color))
}

/// The background of an icon tile: the node's color at half of its own opacity.
pub(crate) fn tile_background(color: Hsla) -> Hsla {
    Hsla {
        a: color.a * NODE_ICON_TILE_BACKGROUND_FACTOR,
        ..color
    }
}

/// How much of the canvas shows through the background of a node the run's coordinator added.
const ADDED_NODE_FADE: f32 = 0.6;

/// The colors a card is drawn with.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CardColors {
    /// The border at rest (a selection or a run status wins over it); `None` is the theme's.
    pub border: Option<Hsla>,
    pub background: Hsla,
    /// The icon.
    pub icon: Hsla,
    pub tile_border: Hsla,
    pub tile_background: Hsla,
}

/// The node's color is the card's border, the icon and the icon tile's border, and the tile's
/// background at half of its opacity; the node's background is the card's. Without a color the
/// icon and its tile use the theme's.
pub(crate) fn card_colors(card: &NodeCard, palette: &Palette) -> CardColors {
    let (icon, tile_border, tile_background) = match card.color {
        Some(color) => (color, color, tile_background(color)),
        None => (
            palette.node_text,
            palette.controls_separator,
            palette.field_background,
        ),
    };
    let background = card.background.unwrap_or(palette.node_background);
    // A node the run's coordinator added, or a subagent, fades into the canvas: it belongs to the
    // run only.
    let background = if card.added || card.subagent {
        background.blend(palette.background.opacity(ADDED_NODE_FADE))
    } else {
        background
    };
    CardColors {
        border: card.color,
        background,
        icon,
        tile_border,
        tile_background,
    }
}

/// The dots that stay readable on `background`: darker than it when it is light, lighter when it
/// is dark.
pub(crate) fn dot_color_on(background: Hsla) -> Hsla {
    let lightness = if background.l > 0.5 {
        background.l - 0.2
    } else {
        background.l + 0.2
    };
    Hsla {
        l: lightness.clamp(0., 1.),
        a: 1.,
        ..background
    }
}

/// The theme's palette with the diagram's own background.
pub(crate) fn palette_with(settings: &DiagramSettings, mut palette: Palette) -> Palette {
    if let Some(background) = settings.background.as_deref().and_then(parse_color) {
        palette.background = background;
        palette.dot = dot_color_on(background);
    }
    palette
}

/// The glyph of the "no icon" choice: a crossed circle, muted, so it does not read as an icon.
pub(crate) const NO_ICON_GLYPH: IconName = IconName::XCircle;

pub(crate) fn no_icon_glyph() -> Icon {
    Icon::new(NO_ICON_GLYPH)
        .size(IconSize::XSmall)
        .color(Color::Muted)
}

/// A square cell of the icon grid or the button that opens it, marked when `chosen`.
fn icon_cell(
    id: String,
    icon: Option<IconName>,
    side: f32,
    chosen: bool,
    palette: &Palette,
) -> Stateful<Div> {
    let selector = id.clone();
    div()
        .id(SharedString::from(id))
        .debug_selector(move || selector)
        .flex_none()
        .size(px(side))
        .flex()
        .items_center()
        .justify_center()
        .rounded_sm()
        .cursor_pointer()
        .bg(palette.field_background)
        .border(px(if chosen { 2. } else { CONTROL_SEPARATOR_WIDTH }))
        .border_color(if chosen {
            palette.edge_selected
        } else {
            palette.controls_separator
        })
        .hover(|cell| cell.bg(palette.controls_hover))
        .child(match icon {
            Some(icon) => Icon::new(icon).size(IconSize::Small),
            None => no_icon_glyph(),
        })
}

/// A choice button with its label right after it, the bottom of the button level with the
/// bottom of the text. A click on the label does what a click on the button does
/// (`on_click`). While the button's popover is open, `anchor` gets the bounds of the whole row,
/// so a press on the label is not "outside" the popover: it closes it by its click alone.
pub(crate) fn inline_choice(
    label_id: String,
    label: SharedString,
    choice: impl IntoElement,
    anchor: Option<Rc<Cell<Bounds<Pixels>>>>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    let selector = label_id.clone();
    let row = h_flex()
        .relative()
        .items_end()
        .gap(px(INSPECTOR_PADDING / 2.))
        .child(choice)
        .child(
            div()
                .id(SharedString::from(label_id))
                .debug_selector(move || selector)
                .cursor_pointer()
                .on_click(on_click)
                .child(Label::new(label).size(LabelSize::Small).color(Color::Muted)),
        );
    match anchor {
        Some(measured) => row.child(
            canvas(move |bounds, _, _| measured.set(bounds), |_, _, _, _| {})
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
        ),
        None => row,
    }
}

impl DiagramView {
    /// Applies `change` to the diagram's settings, if it changes them.
    pub(crate) fn change_settings(
        &mut self,
        change: impl FnOnce(&mut DiagramSettings),
        cx: &mut Context<Self>,
    ) {
        let mut settings = self.diagram.settings.clone();
        change(&mut settings);
        if settings == self.diagram.settings {
            return;
        }
        self.edit(|diagram| diagram.settings = settings, cx);
    }

    /// Opens or closes the settings.
    pub(crate) fn toggle_settings(&mut self, cx: &mut Context<Self>) {
        self.editing.settings_open = !self.editing.settings_open;
        self.close_schedule();
        if !self.editing.settings_open {
            self.close_settings_picker();
        }
        cx.notify();
    }

    /// Closes the settings, or the schedule, which takes their place in the sidebar.
    pub(crate) fn close_settings(&mut self, cx: &mut Context<Self>) {
        if self.editing.schedule.open {
            self.close_schedule();
            cx.notify();
        }
        if self.editing.settings_open {
            self.editing.settings_open = false;
            self.close_settings_picker();
            cx.notify();
        }
    }

    /// Closes the picker of a setting: its swatch goes with the settings popover.
    fn close_settings_picker(&mut self) {
        if self.editing.picker.as_ref().is_some_and(|open| {
            matches!(
                open.target,
                PickerTarget::Background
                    | PickerTarget::DefaultNodeColor
                    | PickerTarget::DefaultNodeBackground
            )
        }) {
            self.editing.picker = None;
        }
    }

    pub(crate) fn close_picker(&mut self, cx: &mut Context<Self>) {
        if self.editing.picker.take().is_some() {
            cx.notify();
        }
    }

    /// The saved color of what `target` changes.
    fn color_of(&self, target: &PickerTarget) -> Option<&str> {
        match target {
            PickerTarget::Background => self.diagram.settings.background.as_deref(),
            PickerTarget::DefaultNodeColor => self.diagram.settings.node_color.as_deref(),
            PickerTarget::DefaultNodeBackground => self.diagram.settings.node_background.as_deref(),
            PickerTarget::NodeColor(id) => self
                .diagram
                .nodes
                .iter()
                .find(|node| &node.id == id)
                .and_then(|node| node.color.as_deref()),
            PickerTarget::NodeBackground(id) => self
                .diagram
                .nodes
                .iter()
                .find(|node| &node.id == id)
                .and_then(|node| node.background.as_deref()),
        }
    }

    /// Opens the picker for `target` under its swatch, or closes it if it is the one open.
    /// Any other picker closes: there is only one.
    pub(crate) fn toggle_picker(
        &mut self,
        target: PickerTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Focus the diagram, so `Escape` reaches it, and a field that had focus lets go.
        window.focus(&self.focus_handle, cx);
        if self
            .editing
            .picker
            .as_ref()
            .is_some_and(|open| open.target == target)
        {
            self.editing.picker = None;
            cx.notify();
            return;
        }
        self.editing.icon_grid = None;
        // The colors picked in this picker are a step of their own, apart from the last one's.
        self.editing.history.break_merge();
        let is_set = self.color_of(&target).is_some();
        let initial = self
            .color_of(&target)
            .and_then(parse_color)
            .map(Hsla::to_rgb);
        let presets: Vec<Rgba> = match target {
            PickerTarget::NodeColor(_) | PickerTarget::DefaultNodeColor => COLOR_PRESETS.iter(),
            _ => BACKGROUND_PRESETS.iter(),
        }
        .chain(NEUTRAL_PRESETS.iter())
        .filter_map(|hex| parse_color(hex).map(Hsla::to_rgb))
        .collect();
        // Backgrounds can be see-through; the colors of borders and icons stay opaque.
        let with_alpha = matches!(
            target,
            PickerTarget::Background
                | PickerTarget::NodeBackground(_)
                | PickerTarget::DefaultNodeBackground
        );
        let picker = cx.new(|cx| {
            ColorPicker::new(initial, presets, window, cx)
                .with_alpha(with_alpha, window, cx)
                .resettable(is_set)
        });
        let owner = target.clone();
        let subscription =
            cx.subscribe(
                &picker,
                move |view, _, event: &ColorPickerEvent, cx| match event {
                    ColorPickerEvent::Changed(color) => {
                        view.apply_color(&owner, Some(hex_of(*color)), cx)
                    }
                    ColorPickerEvent::Reset => {
                        view.apply_color(&owner, None, cx);
                        view.close_picker(cx);
                    }
                    ColorPickerEvent::Close => view.close_picker(cx),
                },
            );
        self.editing.picker = Some(OpenPicker {
            target,
            picker,
            anchor: Rc::default(),
            _subscription: subscription,
        });
        cx.notify();
    }

    /// Puts `color` where `target` says, through [`DiagramView::edit`]: drawn at once, saved
    /// once the picking has paused. Every color picked while the picker stays open undoes as
    /// one step.
    fn apply_color(
        &mut self,
        target: &PickerTarget,
        color: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.merging(format!("color:{target:?}"), |view| {
            view.apply_color_now(target, color, cx)
        });
    }

    fn apply_color_now(
        &mut self,
        target: &PickerTarget,
        color: Option<String>,
        cx: &mut Context<Self>,
    ) {
        match target {
            PickerTarget::Background => {
                self.change_settings(|settings| settings.background = color, cx)
            }
            PickerTarget::DefaultNodeColor => {
                self.change_settings(|settings| settings.node_color = color, cx)
            }
            PickerTarget::DefaultNodeBackground => {
                self.change_settings(|settings| settings.node_background = color, cx)
            }
            PickerTarget::NodeColor(id) => self.set_node_color(id, color, cx),
            PickerTarget::NodeBackground(id) => self.set_node_background(id, color, cx),
        }
    }

    /// A swatch showing the current color of `target` (a checkerboard for the default) that
    /// opens the color picker in a popover under it, with `label` after it. A click on the
    /// label opens the picker too.
    pub(crate) fn color_button(
        &self,
        id: &'static str,
        target: PickerTarget,
        label: SharedString,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let toggled = target.clone();
        let on_label =
            cx.listener(move |view, _, window, cx| view.toggle_picker(toggled.clone(), window, cx));
        let anchor = self
            .editing
            .picker
            .as_ref()
            .filter(|open| open.target == target)
            .map(|open| open.anchor.clone());
        let swatch = self.swatch(id, target, palette, cx);
        inline_choice(format!("{id}-label"), label, swatch, anchor, on_label)
    }

    /// The swatch of [`Self::color_button`], with the picker under it while it is open.
    fn swatch(
        &self,
        id: &'static str,
        target: PickerTarget,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let current = self
            .color_of(&target)
            .and_then(parse_color)
            .map(Hsla::to_rgb);
        let open = self
            .editing
            .picker
            .as_ref()
            .filter(|open| open.target == target);
        let toggled = target.clone();
        let button = div()
            .id(id)
            .debug_selector(move || id.to_string())
            .size(px(SWATCH_SIZE))
            .rounded_sm()
            .cursor_pointer()
            .border(px(if open.is_some() {
                2.
            } else {
                CONTROL_SEPARATOR_WIDTH
            }))
            .border_color(if open.is_some() {
                palette.edge_selected
            } else {
                palette.controls_separator
            })
            .child(color_face(current, 2.))
            .on_click(cx.listener(move |view, _, window, cx| {
                view.toggle_picker(toggled.clone(), window, cx)
            }));
        let wrapper = div().relative().size(px(SWATCH_SIZE)).child(button);
        let Some(open) = open else {
            return wrapper;
        };
        // The row around the swatch measures the anchor (see `inline_choice`).
        let anchor = open.anchor.clone();
        wrapper.child(
            // An absolute element with no offset would sit after the swatch, in the flow.
            div().absolute().top(px(SWATCH_SIZE + 4.)).left_0().child(
                deferred(
                    anchored().snap_to_window_with_margin(px(8.)).child(
                        div()
                            .occlude()
                            .on_mouse_down_out(cx.listener(
                                move |view, event: &MouseDownEvent, _, cx| {
                                    if !anchor.get().contains(&event.position) {
                                        view.close_picker(cx);
                                    }
                                },
                            ))
                            .child(open.picker.clone()),
                    ),
                )
                .with_priority(1),
            ),
        )
    }

    /// Opens the icon grid under its button, or closes it if it is open. Any color picker
    /// closes: there is one popover at a time.
    pub(crate) fn toggle_icon_grid(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle, cx);
        self.editing.picker = None;
        self.editing.icon_grid = match self.editing.icon_grid {
            Some(_) => None,
            None => Some(Rc::default()),
        };
        cx.notify();
    }

    pub(crate) fn close_icon_grid(&mut self, cx: &mut Context<Self>) {
        if self.editing.icon_grid.take().is_some() {
            cx.notify();
        }
    }

    /// A button showing the icon of node `id` (a crossed circle for none) that opens a grid of
    /// every icon in a popover under it, with `label` after it. The first cell is "No icon". A
    /// click on the label opens the grid too.
    pub(crate) fn icon_button(
        &self,
        id: &str,
        current: Option<IconName>,
        label: SharedString,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let on_label = cx.listener(|view, _, window, cx| view.toggle_icon_grid(window, cx));
        let anchor = self.editing.icon_grid.clone();
        let button = self.icon_grid_button(id, current, palette, cx);
        inline_choice(
            "diagram-inspector-icon-label".into(),
            label,
            button,
            anchor,
            on_label,
        )
    }

    /// The button of [`Self::icon_button`], with the grid under it while it is open.
    fn icon_grid_button(
        &self,
        id: &str,
        current: Option<IconName>,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let open = self.editing.icon_grid.clone();
        let button = icon_cell(
            "diagram-inspector-icon".into(),
            current,
            SWATCH_SIZE,
            open.is_some(),
            palette,
        )
        .on_click(cx.listener(|view, _, window, cx| view.toggle_icon_grid(window, cx)));
        let wrapper = div().relative().size(px(SWATCH_SIZE)).child(button);
        let Some(anchor) = open else {
            return wrapper;
        };

        let cell = |index: usize, icon: Option<IconName>, cx: &mut Context<Self>| {
            let node_id = id.to_string();
            let name: SharedString = match icon {
                Some(icon) => icon_key(icon).into(),
                None => t!("No icon"),
            };
            icon_cell(
                format!("diagram-icon-grid-{index}"),
                icon,
                ICON_GRID_CELL,
                icon == current,
                palette,
            )
            .tooltip(Tooltip::text(name))
            .on_click(cx.listener(move |view, _, _, cx| {
                view.set_node_icon(&node_id, icon.map(|icon| icon_key(icon).to_string()), cx);
                view.close_icon_grid(cx);
            }))
        };
        let choices: Vec<Option<IconName>> = std::iter::once(None)
            .chain(grid_icons().into_iter().map(Some))
            .collect();
        let rows: Vec<Div> = choices
            .chunks(ICON_GRID_COLUMNS)
            .enumerate()
            .map(|(row, icons)| {
                h_flex().flex_none().gap(px(ICON_GRID_GAP)).children(
                    icons
                        .iter()
                        .enumerate()
                        .map(|(column, icon)| cell(row * ICON_GRID_COLUMNS + column, *icon, cx)),
                )
            })
            .collect();
        let columns = ICON_GRID_COLUMNS as f32;
        let visible = ICON_GRID_ROWS as f32;
        let grid = v_flex()
            .id("diagram-icon-grid-scroll")
            .debug_selector(|| "diagram-icon-grid-scroll".into())
            .w(px(columns * ICON_GRID_CELL + (columns - 1.) * ICON_GRID_GAP))
            .h(px(visible * ICON_GRID_CELL + (visible - 1.) * ICON_GRID_GAP))
            .gap(px(ICON_GRID_GAP))
            .overflow_y_scroll()
            .children(rows);
        // The row around the button measures the anchor (see `inline_choice`).
        wrapper.child(
            div().absolute().top(px(SWATCH_SIZE + 4.)).left_0().child(
                deferred(
                    anchored().snap_to_window_with_margin(px(8.)).child(
                        div()
                            .debug_selector(|| "diagram-icon-grid".into())
                            .occlude()
                            .p(px(INSPECTOR_PADDING / 2.))
                            .bg(palette.controls_background)
                            .border(px(CONTROL_SEPARATOR_WIDTH))
                            .border_color(palette.controls_separator)
                            .rounded_sm()
                            .on_mouse_down_out(cx.listener(
                                move |view, event: &MouseDownEvent, _, cx| {
                                    if !anchor.get().contains(&event.position) {
                                        view.close_icon_grid(cx);
                                    }
                                },
                            ))
                            .child(grid),
                    ),
                )
                .with_priority(1),
            ),
        )
    }

    /// The settings in the sidebar, while they are open.
    pub(crate) fn render_settings(&self, palette: &Palette, cx: &mut Context<Self>) -> Option<Div> {
        if !self.editing.settings_open {
            return None;
        }
        let settings = &self.diagram.settings;
        // Each color's name right after its swatch, as in a node's inspector.
        let background = self.color_button(
            "diagram-setting-background",
            PickerTarget::Background,
            t!("Background"),
            palette,
            cx,
        );
        let node_color = self.color_button(
            "diagram-setting-node-color",
            PickerTarget::DefaultNodeColor,
            t!("Default node color"),
            palette,
            cx,
        );
        let node_background = self.color_button(
            "diagram-setting-node-background",
            PickerTarget::DefaultNodeBackground,
            t!("Default node background"),
            palette,
            cx,
        );

        // Three icon buttons in one group, the label after it. A click lines the nodes up
        // that way right away.
        let chosen_align = settings.layout_align;
        let align_buttons: Vec<Div> = [
            (
                LayoutAlign::Top,
                "top",
                IconName::AlignNodesTop,
                tc!("align", "Top"),
            ),
            (
                LayoutAlign::Center,
                "center",
                IconName::AlignNodesCenter,
                tc!("align", "Center"),
            ),
            (
                LayoutAlign::Bottom,
                "bottom",
                IconName::AlignNodesBottom,
                tc!("align", "Bottom"),
            ),
        ]
        .into_iter()
        .enumerate()
        .map(|(index, (align, name, icon, label))| {
            let button = IconButton::new(("diagram-setting-layout-align", index), icon)
                .icon_size(IconSize::Small)
                .toggle_state(align == chosen_align)
                .tooltip(Tooltip::text(label))
                .on_click(cx.listener(move |view, _, _, cx| view.line_up(align, cx)));
            div()
                .debug_selector(move || format!("diagram-setting-layout-align-{name}"))
                .child(button)
        })
        .collect();
        let line_up = h_flex()
            .debug_selector(|| "diagram-setting-layout-align".into())
            .items_center()
            .gap(px(INSPECTOR_PADDING / 2.))
            .child(
                h_flex()
                    .p(px(1.))
                    .gap(px(1.))
                    .rounded_sm()
                    .border(px(CONTROL_SEPARATOR_WIDTH))
                    .border_color(palette.controls_separator)
                    .children(align_buttons),
            )
            .child(
                Label::new(t!("Line up on auto layout"))
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            );

        let this = cx.entity().downgrade();
        let animation = Switch::new(
            "diagram-setting-animation-switch",
            if settings.animation {
                ToggleState::Selected
            } else {
                ToggleState::Unselected
            },
        )
        .label(t!("Animation"))
        .label_position(SwitchLabelPosition::End)
        .on_click(move |state, _, cx| {
            let on = *state == ToggleState::Selected;
            this.update(cx, |view, cx| {
                view.change_settings(|settings| settings.animation = on, cx)
            })
            .ok();
        });

        let this = cx.entity().downgrade();
        let orchestration = Switch::new(
            "diagram-setting-orchestration-switch",
            if self.coordinator_id().is_some() {
                ToggleState::Selected
            } else {
                ToggleState::Unselected
            },
        )
        .label(t!("Orchestration"))
        .label_position(SwitchLabelPosition::End)
        .on_click(move |state, window, cx| {
            let on = *state == ToggleState::Selected;
            this.update(cx, |view, cx| view.set_orchestration(on, window, cx))
                .ok();
        });

        Some(
            v_flex()
                .debug_selector(|| "diagram-settings".into())
                .w_full()
                .p(px(INSPECTOR_PADDING))
                .gap(px(INSPECTOR_PADDING))
                .child(
                    div()
                        .debug_selector(|| "diagram-setting-animation".into())
                        .child(animation),
                )
                .child(
                    div()
                        .debug_selector(|| "diagram-settings-orchestration".into())
                        .child(orchestration),
                )
                .child(background)
                .child(node_color)
                .child(node_background)
                .child(line_up),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors_parse_only_as_six_hex_digits() {
        let pink = parse_color("#ff0072").unwrap();
        assert_eq!(pink, Hsla::from(gpui::rgb(0xff0072)));
        for bad in [
            "",
            "ff0072",
            "#ff007",
            "#ff00720",
            "#gg0072",
            "red",
            "#ff0072801",
        ] {
            assert_eq!(parse_color(bad), None, "{bad}");
        }
        assert_eq!(
            parse_color("#ff007280"),
            Some(Hsla::from(gpui::rgba(0xff007280)))
        );
    }

    #[test]
    fn a_node_takes_its_own_color_then_the_diagrams_then_the_themes() {
        let mut node = Node {
            id: "a".into(),
            title: String::new(),
            agent: None,
            prompt: String::new(),
            x: 0.,
            y: 0.,
            color: None,
            background: None,
            icon: None,
            width: None,
            height: None,
            settings: Default::default(),
            coordinator: false,
            integrator: false,
            start: None,
        };
        let mut settings = DiagramSettings::default();
        assert_eq!(node_color(&node, &settings), None);
        settings.node_color = Some("#3b82f6".into());
        assert_eq!(node_color(&node, &settings), parse_color("#3b82f6"));
        node.color = Some("#ff0072".into());
        assert_eq!(node_color(&node, &settings), parse_color("#ff0072"));
        node.color = Some("bogus".into());
        assert_eq!(node_color(&node, &settings), parse_color("#3b82f6"));
    }

    fn plain_node() -> Node {
        Node {
            id: "a".into(),
            title: String::new(),
            agent: None,
            prompt: String::new(),
            x: 0.,
            y: 0.,
            color: None,
            background: None,
            icon: None,
            width: None,
            height: None,
            settings: Default::default(),
            coordinator: false,
            integrator: false,
            start: None,
        }
    }

    #[test]
    fn a_node_background_is_its_own_then_the_diagrams_then_the_themes() {
        let mut node = plain_node();
        let mut settings = DiagramSettings::default();
        assert_eq!(node_background(&node, &settings), None);
        settings.node_background = Some("#101820".into());
        assert_eq!(node_background(&node, &settings), parse_color("#101820"));
        node.background = Some("#ff0072".into());
        assert_eq!(node_background(&node, &settings), parse_color("#ff0072"));
        node.background = Some("bogus".into());
        assert_eq!(node_background(&node, &settings), parse_color("#101820"));
    }

    #[test]
    fn the_tile_background_is_half_of_the_colors_own_opacity() {
        let opaque = parse_color("#ff0072").unwrap();
        let tile = tile_background(opaque);
        assert_eq!(tile.a, 0.5);
        assert_eq!((tile.h, tile.s, tile.l), (opaque.h, opaque.s, opaque.l));
        let faint = parse_color("#ff007240").unwrap();
        assert_eq!(tile_background(faint).a, faint.a * 0.5);
    }

    fn test_palette() -> Palette {
        let gray = |l: f32| Hsla {
            h: 0.,
            s: 0.,
            l,
            a: 1.,
        };
        Palette {
            background: gray(0.1),
            dot: gray(0.2),
            edge: gray(0.3),
            edge_selected: gray(0.4),
            edge_failed: gray(0.45),
            flow_dot: gray(0.5),
            field_background: gray(0.15),
            field_border: gray(0.6),
            node_background: gray(0.12),
            node_text: gray(0.9),
            node_muted: gray(0.7),
            handle_fill: gray(0.8),
            handle_border: gray(0.85),
            controls_background: gray(0.11),
            controls_separator: gray(0.25),
            controls_hover: gray(0.35),
        }
    }

    fn card(color: Option<Hsla>, background: Option<Hsla>) -> NodeCard {
        NodeCard {
            id: "a".into(),
            title: "A".into(),
            subtitle: "".into(),
            icon: Some(IconName::Chat),
            color,
            background,
            coordinator: false,
            integrator: false,
            added: false,
            subagent: false,
            timed: false,
            bounds: crate::geometry::Rect::default(),
        }
    }

    #[test]
    fn the_node_color_is_the_border_the_icon_and_the_tile_border_and_half_of_it_the_tile() {
        let palette = test_palette();
        let pink = parse_color("#ff0072").unwrap();
        let colors = card_colors(&card(Some(pink), None), &palette);
        assert_eq!(colors.border, Some(pink), "the full color, not the tile's");
        assert_eq!(colors.icon, pink);
        assert_eq!(colors.tile_border, pink);
        assert_eq!(colors.tile_background.a, 0.5);
        assert_eq!(colors.background, palette.node_background);

        let plain = card_colors(&card(None, None), &palette);
        assert_eq!(plain.border, None);
        assert_eq!(plain.icon, palette.node_text);
        assert_ne!(plain.tile_background, palette.node_text.opacity(0.5));

        let blue = parse_color("#101820").unwrap();
        let colored = card_colors(&card(Some(pink), Some(blue)), &palette);
        assert_eq!(colored.background, blue, "the node's own background");
        assert_eq!(colored.border, Some(pink), "the color stays the border's");
    }

    #[test]
    fn every_preset_is_a_valid_color() {
        for hex in COLOR_PRESETS.iter().chain(BACKGROUND_PRESETS.iter()) {
            assert!(parse_color(hex).is_some(), "{hex}");
        }
    }

    #[test]
    fn old_icon_keys_still_resolve_and_new_ones_round_trip() {
        let old = [
            ("chat", IconName::Chat),
            ("sparkle", IconName::Sparkle),
            ("search", IconName::MagnifyingGlass),
            ("send", IconName::Send),
            ("code", IconName::Code),
            ("file", IconName::File),
            ("terminal", IconName::Terminal),
            ("settings", IconName::Settings),
            ("globe", IconName::Globe),
            ("bolt", IconName::BoltFilled),
            ("star", IconName::Star),
            ("folder", IconName::Folder),
        ];
        for (key, icon) in old {
            assert_eq!(node_icon(key), Some(icon), "{key}");
        }
        let icons = grid_icons();
        assert!(icons.len() > 100, "{} icons", icons.len());
        for icon in &icons {
            assert_eq!(node_icon(icon_key(*icon)), Some(*icon), "{icon:?}");
        }
        assert_eq!(
            icons.len(),
            {
                let mut keys: Vec<_> = icons.iter().map(|icon| icon_key(*icon)).collect();
                keys.sort_unstable();
                keys.dedup();
                keys.len()
            },
            "one key per icon"
        );
        assert_eq!(node_icon("no-such-icon"), None);
        assert_eq!(node_icon(""), None);
    }

    #[test]
    fn dots_stand_out_from_a_light_and_a_dark_background() {
        let light = parse_color("#f8fafc").unwrap();
        let dark = parse_color("#0f172a").unwrap();
        assert!(dot_color_on(light).l < light.l);
        assert!(dot_color_on(dark).l > dark.l);
    }
}
