//! The column in the top right corner of a diagram: the toolbar (undo and redo, "Run" ("Stop"
//! while a run is going), "Follow live" (see [`crate::follow`]), the run history once the diagram
//! has run, "Results" while a run is shown (see [`crate::results`]), "Add node", "Fit view",
//! "Auto layout", and the gear that opens the settings; "Run",
//! "Follow live", "Add node", "Fit view" and "Auto layout" only once the diagram has a node; only the history and "Fit view" while a past run is looked at, with the strip
//! that leads back to editing under it), under it the message of a refused connection or run,
//! the
//! settings popover (see [`crate::appearance`]), the run history (see [`crate::history`]), and
//! under that the inspector of the selected node. Each part occludes the diagram, so a press on
//! it neither pans nor changes the selection; the gaps between them do not.

use crate::{
    style::{CONTROL_SEPARATOR_WIDTH, CONTROLS_MARGIN, INSPECTOR_WIDTH, Palette, TOOLBAR_PADDING},
    view::DiagramView,
};
use gpui::{Context, Pixels, Window, canvas};
use std::{cell::Cell, rc::Rc};
use i18n::t;
use ui::{Tooltip, prelude::*};

/// `viewing`: a past run is looked at, so the buttons that edit or run the diagram are left
/// out. `has_history`: the history button shows (see [`DiagramView::has_history`]).
/// `has_nodes`: there is something for "Fit view" to fit.
fn render_toolbar(
    palette: &Palette,
    (settings_open, history_open): (bool, bool),
    (can_undo, can_redo): (bool, bool),
    (viewing, has_history, has_nodes): (bool, bool, bool),
    (running, following): (bool, bool),
    results: Option<bool>,
    drawn_width: Rc<Cell<Pixels>>,
    cx: &mut Context<DiagramView>,
) -> Div {
    // While a run is shown; on while its drawer is open.
    let results = results.map(|open| {
        Button::new("diagram-results", t!("Results"))
            .label_size(LabelSize::Small)
            .start_icon(Icon::new(IconName::Table).size(IconSize::Small))
            .toggle_state(open)
            .tooltip(Tooltip::text(t!("When each task ran, and what failed")))
            .on_click(cx.listener(|view, _, _, cx| view.toggle_drawer(cx)))
    });
    // On while the view follows runs; it can be turned on before a run starts.
    let follow = Button::new("diagram-follow", t!("Follow live"))
        .label_size(LabelSize::Small)
        .start_icon(Icon::new(IconName::Crosshair).size(IconSize::Small))
        .toggle_state(following)
        .tooltip(Tooltip::text(t!("Keep the running tasks in view")))
        .on_click(cx.listener(|view, _, _, cx| view.toggle_follow(cx)));
    // The panels under the toolbar take its width (see `side_width`): measured as drawn, and
    // drawn again when it changed.
    let measure = canvas(
        move |bounds, window, cx| {
            // Inside the border: the toolbar is that much wider.
            let width = bounds.size.width + px(2. * CONTROL_SEPARATOR_WIDTH);
            if drawn_width.replace(width) != width {
                window.defer(cx, |window, _| window.refresh());
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full();
    let undo = Button::new("diagram-undo", t!("Undo"))
        .label_size(LabelSize::Small)
        .start_icon(Icon::new(IconName::Undo).size(IconSize::Small))
        .disabled(!can_undo)
        .on_click(cx.listener(|view, _, window, cx| {
            window.focus(&view.focus_handle, cx);
            view.undo(cx)
        }));
    let redo = Button::new("diagram-redo", t!("Redo"))
        .label_size(LabelSize::Small)
        .start_icon(Icon::new(IconName::Redo).size(IconSize::Small))
        .disabled(!can_redo)
        .on_click(cx.listener(|view, _, window, cx| {
            window.focus(&view.focus_handle, cx);
            view.redo(cx)
        }));
    // While a run goes, "Run" gives way to "Stop", which asks first.
    let (run, run_selector) = if running {
        (
            Button::new("diagram-stop", t!("Stop"))
                .label_size(LabelSize::Small)
                .start_icon(
                    Icon::new(IconName::Stop)
                        .size(IconSize::Small)
                        .color(Color::Error),
                )
                .on_click(cx.listener(|view, _, window, cx| view.confirm_stop(window, cx))),
            "diagram-stop",
        )
    } else {
        (
            Button::new("diagram-run", t!("Run"))
                .label_size(LabelSize::Small)
                .start_icon(Icon::new(IconName::PlayFilled).size(IconSize::Small))
                .on_click(cx.listener(|view, _, window, cx| view.run_diagram(window, cx))),
            "diagram-run",
        )
    };
    let history = Button::new("diagram-history", t!("Run history"))
        .label_size(LabelSize::Small)
        .start_icon(Icon::new(IconName::HistoryRerun).size(IconSize::Small))
        .toggle_state(history_open)
        .on_click(cx.listener(|view, _, window, cx| {
            // Focus the diagram, so `Escape` reaches it and closes the popover.
            window.focus(&view.focus_handle, cx);
            view.toggle_history(cx)
        }));
    let add_node = Button::new("diagram-add-node", t!("Add node"))
        .label_size(LabelSize::Small)
        .start_icon(Icon::new(IconName::Plus).size(IconSize::Small))
        .on_click(cx.listener(|view, _, _, cx| view.add_node(cx)));
    let fit_view = Button::new("diagram-fit-view", t!("Fit view"))
        .label_size(LabelSize::Small)
        .start_icon(Icon::new(IconName::Maximize).size(IconSize::Small))
        .on_click(cx.listener(|view, _, _, cx| view.fit_to_window(cx)));
    let auto_layout = Button::new("diagram-auto-layout", t!("Auto layout"))
        .label_size(LabelSize::Small)
        .start_icon(Icon::new(IconName::Layout).size(IconSize::Small))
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
    let editing = !viewing;
    h_flex()
        .debug_selector(|| "diagram-toolbar".into())
        .relative()
        .child(measure)
        .occlude()
        .p(px(TOOLBAR_PADDING))
        .gap(px(TOOLBAR_PADDING))
        .bg(palette.controls_background)
        .border(px(CONTROL_SEPARATOR_WIDTH))
        .border_color(palette.controls_separator)
        .when(editing, |toolbar| {
            toolbar
                .child(div().debug_selector(|| "diagram-undo".into()).child(undo))
                .child(div().debug_selector(|| "diagram-redo".into()).child(redo))
        })
        .when(editing && has_nodes, |toolbar| {
            toolbar.child(div().debug_selector(move || run_selector.into()).child(run))
        })
        .when(editing && has_nodes, |toolbar| {
            toolbar.child(div().debug_selector(|| "diagram-follow".into()).child(follow))
        })
        .when(has_history, |toolbar| {
            toolbar.child(
                div()
                    .debug_selector(|| "diagram-history-button".into())
                    .child(history),
            )
        })
        .when_some(results, |toolbar, results| {
            toolbar.child(div().debug_selector(|| "diagram-results".into()).child(results))
        })
        // An empty diagram offers "Add node" in its middle instead, over its hint.
        .when(editing && has_nodes, |toolbar| {
            toolbar.child(
                div()
                    .debug_selector(|| "diagram-add-node".into())
                    .child(add_node),
            )
        })
        .when(has_nodes, |toolbar| {
            toolbar.child(
                div()
                    .debug_selector(|| "diagram-fit-view".into())
                    .child(fit_view),
            )
        })
        .when(editing && has_nodes, |toolbar| {
            toolbar.child(
                div()
                    .debug_selector(|| "diagram-auto-layout".into())
                    .child(auto_layout),
            )
        })
        .when(editing, |toolbar| {
            toolbar.child(
                    div()
                        .debug_selector(|| "diagram-settings-button".into())
                        .child(settings),
                )
        })
}

impl DiagramView {
    /// The width of the panels under the toolbar: the toolbar's, as last drawn, and at least
    /// [`INSPECTOR_WIDTH`].
    pub(crate) fn side_width(&self) -> Pixels {
        self.editing.toolbar_width.get().max(px(INSPECTOR_WIDTH))
    }

    pub(crate) fn render_side(
        &self,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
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
            .child(render_toolbar(
                palette,
                (self.editing.settings_open, self.history_open()),
                (self.can_undo(), self.can_redo()),
                (
                    self.viewing(),
                    self.has_history(),
                    !self.drawn().nodes.is_empty(),
                ),
                (self.can_follow(cx), self.following()),
                self.run_handle().is_some().then(|| self.drawer_open()),
                self.editing.toolbar_width.clone(),
                cx,
            ))
            .children(self.render_viewing_banner(palette, cx))
            .children(message)
            .children(self.render_settings(palette, cx))
            .children(self.render_history(palette, window, cx))
            .children(self.render_inspector(palette, window, cx))
            .children(self.render_edge_inspector(palette, cx))
    }
}
