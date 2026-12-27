//! The look of a diagram, after xyflow's default theme (`@xyflow/system` `styles/style.css`,
//! `styles/xy-theme.css` and the `Background` and `Controls` components). Every size is here;
//! every color comes from the active theme.
//!
//! Sizes inside the diagram (cards, handles, edges, dots) are world units: they are multiplied
//! by the viewport zoom, as xyflow scales its whole node layer. Sizes of the controls are
//! screen pixels.

use gpui::{App, Hsla};
use ui::ActiveTheme as _;

/// Corner radius of a node card (`--xy-node-border-radius-default` in xy-theme.css).
pub const NODE_CORNER_RADIUS: f32 = 8.0;
/// Border of a node card (`--xy-node-border-default`).
pub const NODE_BORDER_WIDTH: f32 = 1.0;
/// Border of a selected node card. xyflow adds a 0.5 px ring to the 1 px border.
pub const NODE_SELECTED_BORDER_WIDTH: f32 = 2.0;
/// Inner space of a node card (`.xy-flow__node { padding: 10px }`).
pub const NODE_PADDING: f32 = 10.0;
/// How much smaller than a node's title the rest of its text is: the prompt and the badges.
pub const NODE_SMALL_TEXT_DIFFERENCE: f32 = 4.0;
/// The least that smaller text gets down to, whatever font size is set.
pub const NODE_SMALL_TEXT_MIN: f32 = 7.0;
/// The dashed border of a running node: dash and gap lengths and the speed the dashes travel
/// around the card, in world units (per second for the speed).
pub const NODE_RUNNING_DASH: f32 = 6.0;
pub const NODE_RUNNING_GAP: f32 = 4.0;
pub const NODE_RUNNING_DASH_SPEED: f32 = 40.0;

/// Diameter of a connection handle including its border (`.xy-flow__handle`: 6 px plus a
/// 1 px border on each side). The area that reacts to the pointer is
/// [`crate::HANDLE_RADIUS`] screen pixels around the handle center.
pub const HANDLE_DIAMETER: f32 = 8.0;
/// Border of a connection handle.
pub const HANDLE_BORDER_WIDTH: f32 = 1.0;

/// Stroke of an edge (`--xy-edge-stroke-width-default`).
pub const EDGE_STROKE_WIDTH: f32 = 1.0;
/// Dash and gap of an arrow that is not the default kind (one that runs after a failure too), in
/// world units.
pub const EDGE_DASH: f32 = 6.0;
pub const EDGE_DASH_GAP: f32 = 4.0;
/// Dash and gap of a loop arrow, dotted to tell it from the dashes above.
pub const EDGE_LOOP_DASH: f32 = 2.0;
pub const EDGE_LOOP_GAP: f32 = 3.0;
/// Dash and gap of the light arrow from the coordinator into a task it added, which only shows
/// where the task came from: sparse dots, unlike any arrow the run follows.
pub const EDGE_ORIGIN_DASH: f32 = 1.5;
pub const EDGE_ORIGIN_GAP: f32 = 5.0;
/// How much of the edge color that light arrow keeps.
pub const EDGE_ORIGIN_OPACITY: f32 = 0.45;

/// Distance between two background dots (`<Background gap={20} />`).
pub const DOT_GAP: f32 = 20.0;
/// Diameter of a background dot (`<Background size={1} />` for dots).
pub const DOT_DIAMETER: f32 = 1.0;
/// Below this distance between dots, in screen pixels, the grid is not drawn: the dots would
/// blur into a gray area, and each dot is a quad painted every frame. With [`DOT_GAP`] 20 the
/// grid shows down to a zoom of 0.6: two zoom-out steps from 1 (0.69) still show it, the third
/// (0.58) does not. A view of 2560 by 1440 pixels then paints at most about 26,000 dots (3840 by
/// 2160: about 58,000), against 58,000 (130,000) with a spacing of 8. 16 would halve that again
/// but hide the grid from the second step on.
pub const MIN_DOT_SPACING: f32 = 12.0;

/// Distance of the controls from the corner of the view (`.xy-flow__panel { margin: 15px }`).
pub const CONTROLS_MARGIN: f32 = 15.0;
/// Side of a control button (`.xy-flow__controls-button`).
pub const CONTROL_BUTTON_SIZE: f32 = 26.0;
/// Border between two control buttons.
pub const CONTROL_SEPARATOR_WIDTH: f32 = 1.0;
/// Space around and between the buttons of the toolbar in the top right corner.
pub const TOOLBAR_PADDING: f32 = 4.0;
/// Stroke of the selected edge and of the line that follows the pointer while a connection is
/// dragged, in world units like [`EDGE_STROKE_WIDTH`].
pub const EDGE_SELECTED_STROKE_WIDTH: f32 = 2.0;

/// Width of the sidebar on the right of the diagram until it is dragged, in screen pixels.
pub const SIDEBAR_WIDTH: f32 = 300.0;
/// Space around and between the fields of the inspector.
pub const INSPECTOR_PADDING: f32 = 8.0;
/// Inner space of a text field in the inspector.
pub const INSPECTOR_FIELD_PADDING: f32 = 6.0;
/// Corner radius of a text field in the inspector.
pub const INSPECTOR_FIELD_CORNER_RADIUS: f32 = 4.0;
/// Lines the prompt field shows when empty, and at most before it scrolls.
pub const INSPECTOR_PROMPT_MIN_LINES: usize = 4;
pub const INSPECTOR_PROMPT_MAX_LINES: usize = 12;

/// The colors a node can be given, as `#rrggbb`: the first is the one xyflow's showcase uses.
pub const COLOR_PRESETS: [&str; 8] = [
    "#ff0072", "#ff5a1f", "#2fb176", "#3b82f6", "#8b5cf6", "#eab308", "#14b8a6", "#6b7280",
];
/// The canvas backgrounds on offer besides the theme's: two light tints, three dark ones.
pub const BACKGROUND_PRESETS: [&str; 5] = ["#f8fafc", "#fef9ef", "#0f172a", "#18181b", "#1a1626"];

/// Side of the colored tile that holds a node's icon, and of the icon in it, in world units.
pub const NODE_ICON_TILE: f32 = 40.0;
pub const NODE_ICON_SIZE: f32 = 20.0;
/// Width of the tile's border, in world units.
pub const NODE_ICON_TILE_BORDER_WIDTH: f32 = 1.0;
/// The tile's background is the node's color with its alpha times this.
pub const NODE_ICON_TILE_BACKGROUND_FACTOR: f32 = 0.5;
/// Line heights of a node's title and of its smaller text, as multiples of their sizes: fixed,
/// so that how many prompt lines fit in a card can be worked out before layout.
pub const NODE_TITLE_LINE_HEIGHT: f32 = 22.0 / 14.0;
pub const NODE_SMALL_LINE_HEIGHT: f32 = 1.4;
/// Space between a node's title and its prompt, in world units.
pub const NODE_TEXT_GAP: f32 = 2.0;
/// Side of a color or icon choice in the settings and the inspector, in screen pixels.
pub const SWATCH_SIZE: f32 = 22.0;

/// The text sizes of a node card, in world units: the title has the size of the interface font in
/// the settings, and the rest is [`NODE_SMALL_TEXT_DIFFERENCE`] smaller.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NodeText {
    pub title: f32,
    pub title_line: f32,
    pub small: f32,
    pub small_line: f32,
}

impl NodeText {
    pub fn of(cx: &App) -> Self {
        let title = f32::from(theme::theme_settings(cx).ui_font_size(cx));
        let small = (title - NODE_SMALL_TEXT_DIFFERENCE).max(NODE_SMALL_TEXT_MIN);
        Self {
            title,
            title_line: title * NODE_TITLE_LINE_HEIGHT,
            small,
            small_line: small * NODE_SMALL_LINE_HEIGHT,
        }
    }
}

/// The colors of a diagram, taken from the active theme.
#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub background: Hsla,
    pub dot: Hsla,
    pub edge: Hsla,
    /// The selected edge and the line of a connection being dragged.
    pub edge_selected: Hsla,
    /// An edge leaving a task that failed: the run won't go along it.
    pub edge_failed: Hsla,
    /// The dots flowing into a running task and the glow around its card: the color of the
    /// "Running" status.
    pub flow_dot: Hsla,
    pub field_background: Hsla,
    pub field_border: Hsla,
    pub node_background: Hsla,
    pub node_text: Hsla,
    /// The line under a node's title.
    pub node_muted: Hsla,
    pub handle_fill: Hsla,
    pub handle_border: Hsla,
    pub controls_background: Hsla,
    pub controls_separator: Hsla,
    pub controls_hover: Hsla,
}

impl Palette {
    pub fn from_theme(cx: &App) -> Self {
        let colors = cx.theme().colors();
        Self {
            background: colors.editor_background,
            dot: colors.border,
            edge: colors.text_muted,
            edge_selected: colors.border_focused,
            edge_failed: cx.theme().status().error,
            flow_dot: cx.theme().status().info,
            field_background: colors.editor_background,
            field_border: colors.border,
            node_background: colors.elevated_surface_background,
            node_text: colors.text,
            node_muted: colors.text_muted,
            handle_fill: colors.editor_background,
            handle_border: colors.text_muted,
            controls_background: colors.elevated_surface_background,
            controls_separator: colors.border_variant,
            controls_hover: colors.element_hover,
        }
    }
}

/// Border color and width of a node card: an accent, thicker border when it is selected.
pub fn node_border(selected: bool, cx: &App) -> (Hsla, f32) {
    let colors = cx.theme().colors();
    if selected {
        (colors.border_focused, NODE_SELECTED_BORDER_WIDTH)
    } else {
        (colors.border, NODE_BORDER_WIDTH)
    }
}
