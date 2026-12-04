//! How a diagram and its nodes look beyond the theme: the colors and icons a node can be given,
//! the diagram's background, default node color and animation switch, and the settings popover
//! under the toolbar that changes them. Colors are `#rrggbb` strings picked from presets (see
//! [`crate::style`]); every change goes through [`DiagramView::edit`], so it is saved like any
//! other.

use crate::{
    style::{
        BACKGROUND_PRESETS, COLOR_PRESETS, CONTROL_SEPARATOR_WIDTH, INSPECTOR_PADDING,
        INSPECTOR_WIDTH, Palette, SWATCH_SIZE,
    },
    view::DiagramView,
};
use gpui::{Context, Hsla, Stateful};
use i18n::t;
use orchestrator::{DiagramSettings, Node, is_valid_color};
use ui::{Switch, SwitchLabelPosition, ToggleState, prelude::*};

/// The icons a node can have: the key saved in the diagram and the icon it shows.
pub(crate) const NODE_ICONS: [(&str, IconName); 12] = [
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

/// The icon for a saved key. An unknown key (a file from a newer version, or edited by hand)
/// shows no icon.
pub(crate) fn node_icon(key: &str) -> Option<IconName> {
    NODE_ICONS
        .iter()
        .find(|(name, _)| *name == key)
        .map(|(_, icon)| *icon)
}

/// A `#rrggbb` string as a color. `None` for anything else.
pub(crate) fn parse_color(text: &str) -> Option<Hsla> {
    if !is_valid_color(text) {
        return None;
    }
    let value = u32::from_str_radix(&text[1..], 16).ok()?;
    Some(gpui::rgb(value).into())
}

/// The color of a node: its own, else the diagram's default, else `None` (the theme's).
pub(crate) fn node_color(node: &Node, settings: &DiagramSettings) -> Option<Hsla> {
    node.color
        .as_deref()
        .and_then(parse_color)
        .or_else(|| settings.node_color.as_deref().and_then(parse_color))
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

/// What a [`swatch`] shows.
pub(crate) enum Face {
    Color(Hsla),
    /// A dash: the default, or no icon.
    Nothing,
    Icon(IconName),
}

impl Face {
    /// A color swatch for a saved color; a missing or invalid one is the dash.
    pub(crate) fn of_color(color: Option<&str>) -> Self {
        color
            .and_then(parse_color)
            .map_or(Face::Nothing, Face::Color)
    }
}

/// A small square to choose from, marked when chosen.
pub(crate) fn swatch(id: String, face: Face, chosen: bool, palette: &Palette) -> Stateful<Div> {
    let selector = id.clone();
    div()
        .id(SharedString::from(id))
        .debug_selector(move || selector.clone())
        .size(px(SWATCH_SIZE))
        .flex()
        .items_center()
        .justify_center()
        .rounded_sm()
        .cursor_pointer()
        .border(px(if chosen { 2. } else { CONTROL_SEPARATOR_WIDTH }))
        .border_color(if chosen {
            palette.edge_selected
        } else {
            palette.controls_separator
        })
        .map(|swatch| match face {
            Face::Color(color) => swatch.bg(color),
            Face::Nothing => swatch
                .bg(palette.field_background)
                .child(Icon::new(IconName::Dash).size(IconSize::XSmall)),
            Face::Icon(icon) => swatch
                .bg(palette.field_background)
                .child(Icon::new(icon).size(IconSize::XSmall)),
        })
}

/// A labeled row of choices.
pub(crate) fn choice_row(label: SharedString, choices: Vec<Stateful<Div>>) -> Div {
    v_flex()
        .gap(px(INSPECTOR_PADDING / 2.))
        .child(Label::new(label).size(LabelSize::Small).color(Color::Muted))
        .child(
            h_flex()
                .flex_wrap()
                .gap(px(INSPECTOR_PADDING / 2.))
                .children(choices),
        )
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

    pub(crate) fn toggle_settings(&mut self, cx: &mut Context<Self>) {
        self.editing.settings_open = !self.editing.settings_open;
        cx.notify();
    }

    pub(crate) fn close_settings(&mut self, cx: &mut Context<Self>) {
        if self.editing.settings_open {
            self.editing.settings_open = false;
            cx.notify();
        }
    }

    /// The popover under the toolbar, while it is open.
    pub(crate) fn render_settings(
        &self,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if !self.editing.settings_open {
            return None;
        }
        let settings = &self.diagram.settings;
        let chosen = |choice: &Option<String>, current: &Option<String>| choice == current;

        let background_choices = std::iter::once(None)
            .chain(BACKGROUND_PRESETS.iter().map(|hex| Some(hex.to_string())))
            .enumerate()
            .map(|(index, choice)| {
                swatch(
                    format!("diagram-setting-background-{index}"),
                    Face::of_color(choice.as_deref()),
                    chosen(&choice, &settings.background),
                    palette,
                )
                .on_click(cx.listener(move |view, _, _, cx| {
                    let choice = choice.clone();
                    view.change_settings(|settings| settings.background = choice, cx)
                }))
            })
            .collect();
        let node_color_choices = std::iter::once(None)
            .chain(COLOR_PRESETS.iter().map(|hex| Some(hex.to_string())))
            .enumerate()
            .map(|(index, choice)| {
                swatch(
                    format!("diagram-setting-node-color-{index}"),
                    Face::of_color(choice.as_deref()),
                    chosen(&choice, &settings.node_color),
                    palette,
                )
                .on_click(cx.listener(move |view, _, _, cx| {
                    let choice = choice.clone();
                    view.change_settings(|settings| settings.node_color = choice, cx)
                }))
            })
            .collect();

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

        Some(
            v_flex()
                .debug_selector(|| "diagram-settings".into())
                .occlude()
                .w(px(INSPECTOR_WIDTH))
                .p(px(INSPECTOR_PADDING))
                .gap(px(INSPECTOR_PADDING))
                .bg(palette.controls_background)
                .border(px(CONTROL_SEPARATOR_WIDTH))
                .border_color(palette.controls_separator)
                .child(choice_row(t!("Background"), background_choices))
                .child(
                    div()
                        .debug_selector(|| "diagram-setting-animation".into())
                        .child(animation),
                )
                .child(choice_row(t!("Default node color"), node_color_choices)),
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
        for bad in ["", "ff0072", "#ff007", "#ff00720", "#gg0072", "red"] {
            assert_eq!(parse_color(bad), None, "{bad}");
        }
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
            icon: None,
            width: None,
            height: None,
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

    #[test]
    fn every_preset_is_a_valid_color_and_every_icon_key_is_unique() {
        for hex in COLOR_PRESETS.iter().chain(BACKGROUND_PRESETS.iter()) {
            assert!(parse_color(hex).is_some(), "{hex}");
        }
        for (index, (key, _)) in NODE_ICONS.iter().enumerate() {
            assert!(node_icon(key).is_some());
            assert!(NODE_ICONS[..index].iter().all(|(other, _)| other != key));
        }
        assert_eq!(node_icon("no-such-icon"), None);
    }

    #[test]
    fn dots_stand_out_from_a_light_and_a_dark_background() {
        let light = parse_color("#f8fafc").unwrap();
        let dark = parse_color("#0f172a").unwrap();
        assert!(dot_color_on(light).l < light.l);
        assert!(dot_color_on(dark).l > dark.l);
    }
}
