//! The column in the top right corner of a diagram: the toolbar ("Run", "Add node", "Fit view",
//! "Auto layout", and the gear that opens the settings), under it the message of a refused
//! connection or run, the settings popover (see [`crate::appearance`]), and under that the
//! inspector of the selected node. Each part occludes the diagram, so a press on it neither pans nor
//! changes the selection; the gaps between them do not.

use crate::{
    style::{CONTROL_SEPARATOR_WIDTH, CONTROLS_MARGIN, Palette, TOOLBAR_PADDING},
    view::DiagramView,
};
use gpui::Context;
use i18n::t;
use ui::{Tooltip, prelude::*};

fn render_toolbar(
    palette: &Palette,
    settings_open: bool,
    cx: &mut Context<DiagramView>,
) -> Div {
    let run = Button::new("diagram-run", t!("Run"))
        .label_size(LabelSize::Small)
        .start_icon(Icon::new(IconName::PlayFilled).size(IconSize::Small))
        .on_click(cx.listener(|view, _, window, cx| view.run_diagram(window, cx)));
    let add_node = Button::new("diagram-add-node", t!("Add node"))
        .label_size(LabelSize::Small)
        .on_click(cx.listener(|view, _, _, cx| view.add_node(cx)));
    let fit_view = Button::new("diagram-fit-view", t!("Fit view"))
        .label_size(LabelSize::Small)
        .on_click(cx.listener(|view, _, _, cx| view.fit_to_window(cx)));
    let auto_layout = Button::new("diagram-auto-layout", t!("Auto layout"))
        .label_size(LabelSize::Small)
        .on_click(cx.listener(|view, _, _, cx| view.auto_layout(cx)));
    let settings = IconButton::new("diagram-settings", IconName::Settings)
        .icon_size(IconSize::Small)
        .toggle_state(settings_open)
        .tooltip(Tooltip::text(t!("Agent workflow settings")))
        .on_click(cx.listener(|view, _, window, cx| {
            // Focus the diagram, so `Escape` reaches it and closes the popover.
            window.focus(&view.focus_handle, cx);
            view.toggle_settings(cx)
        }));
    h_flex()
        .occlude()
        .p(px(TOOLBAR_PADDING))
        .gap(px(TOOLBAR_PADDING))
        .bg(palette.controls_background)
        .border(px(CONTROL_SEPARATOR_WIDTH))
        .border_color(palette.controls_separator)
        .child(div().debug_selector(|| "diagram-run".into()).child(run))
        .child(
            div()
                .debug_selector(|| "diagram-add-node".into())
                .child(add_node),
        )
        .child(
            div()
                .debug_selector(|| "diagram-fit-view".into())
                .child(fit_view),
        )
        .child(
            div()
                .debug_selector(|| "diagram-auto-layout".into())
                .child(auto_layout),
        )
        .child(
            div()
                .debug_selector(|| "diagram-settings-button".into())
                .child(settings),
        )
}

impl DiagramView {
    pub(crate) fn render_side(&self, palette: &Palette, cx: &mut Context<Self>) -> Div {
        let message = self.message().cloned().map(|message| {
            div()
                .debug_selector(|| "diagram-connect-message".into())
                .occlude()
                .p(px(TOOLBAR_PADDING))
                .bg(palette.controls_background)
                .border(px(CONTROL_SEPARATOR_WIDTH))
                .border_color(palette.controls_separator)
                .child(
                    Label::new(message)
                        .size(LabelSize::Small)
                        .color(Color::Error),
                )
        });
        v_flex()
            .absolute()
            .top(px(CONTROLS_MARGIN))
            .right(px(CONTROLS_MARGIN))
            .items_end()
            .gap(px(TOOLBAR_PADDING))
            .child(render_toolbar(palette, self.editing.settings_open, cx))
            .children(message)
            .children(self.render_settings(palette, cx))
            .children(self.render_inspector(palette, cx))
    }
}
