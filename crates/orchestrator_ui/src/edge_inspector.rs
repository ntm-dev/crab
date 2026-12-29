//! The panel on the right of a diagram while an arrow is selected, like a node's inspector: which
//! two tasks it joins, when it lets the second one start (for a loop arrow: how many rounds and
//! the words that stop it), and a button that deletes it. Each change goes through
//! [`DiagramView::edit`], so it is saved and undone like any other.

use crate::{
    edit::Selection,
    inspector::field,
    start_time::{short_field, wrong_minutes},
    style::{INSPECTOR_PADDING, Palette},
    view::DiagramView,
};
use editor::{Editor, EditorEvent};
use gpui::{Context, Entity, Subscription, Window};
use i18n::t;
use orchestrator::{Edge, EdgeKind, LOOP_ROUNDS, schedule::MAX_WAIT_MINUTES};
use ui::prelude::*;

/// A field of the selected arrow: the stop words of a loop, or the minutes another one waits.
pub(crate) struct EdgeField {
    from: String,
    to: String,
    editor: Entity<Editor>,
    _subscription: Subscription,
}

/// The minutes typed as the wait of an arrow, where nothing and 0 are no wait (`Some(None)`);
/// `None` when it can't be used.
fn read_wait(text: &str) -> Option<Option<u32>> {
    let text = text.trim();
    if text.is_empty() {
        return Some(None);
    }
    let minutes: u32 = text.parse().ok()?;
    (minutes <= MAX_WAIT_MINUTES).then_some((minutes > 0).then_some(minutes))
}

/// The choices of when an arrow lets its task start, with their button ids and names.
fn kind_choices() -> [(EdgeKind, &'static str, SharedString); 2] {
    [
        (
            EdgeKind::AfterSuccess,
            "diagram-edge-kind-success",
            t!("When the previous task succeeds"),
        ),
        (
            EdgeKind::AfterFinish,
            "diagram-edge-kind-finish",
            t!("When the previous task ends, even if it failed"),
        ),
    ]
}

impl DiagramView {
    /// Sets when the arrow from `from` to `to` lets `to` start.
    pub(crate) fn set_edge_kind(
        &mut self,
        from: &str,
        to: &str,
        kind: EdgeKind,
        cx: &mut Context<Self>,
    ) {
        let unchanged = self
            .diagram
            .edges
            .iter()
            .any(|edge| edge.joins(from, to) && edge.kind == kind);
        if !unchanged {
            self.edit(|diagram| diagram.set_edge_kind(from, to, kind), cx);
        }
    }

    /// Sets the rounds and stop words of the loop from `from` back to `to`, as one undo step.
    pub(crate) fn set_loop(
        &mut self,
        from: &str,
        to: &str,
        rounds: u32,
        stop_when: String,
        cx: &mut Context<Self>,
    ) {
        let kind = EdgeKind::Loop {
            rounds: rounds.clamp(*LOOP_ROUNDS.start(), *LOOP_ROUNDS.end()),
            stop_when,
        };
        self.set_edge_kind(from, to, kind, cx);
    }

    /// Keeps the stop words field on the selected loop arrow, made again for another arrow.
    pub(crate) fn sync_loop_field(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((edge, stop_when)) = self.selected_edge().and_then(|edge| match &edge.kind {
            EdgeKind::Loop { stop_when, .. } => Some((edge.clone(), stop_when.clone())),
            _ => None,
        }) else {
            self.editing.loop_field = None;
            return;
        };
        if self
            .editing
            .loop_field
            .as_ref()
            .is_some_and(|field| edge.joins(&field.from, &field.to))
        {
            return;
        }
        let editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text(&t!("For example: LGTM"), window, cx);
            editor.set_text(stop_when, window, cx);
            editor
        });
        let (from, to) = (edge.from.clone(), edge.to);
        let subscription = cx.subscribe(&editor, {
            let (from, to) = (from.clone(), to.clone());
            move |view, editor, event: &EditorEvent, cx| {
                if !matches!(event, EditorEvent::BufferEdited) {
                    return;
                }
                let words = editor.read(cx).text(cx);
                let rounds = view
                    .diagram
                    .edges
                    .iter()
                    .find(|edge| edge.joins(&from, &to))
                    .and_then(|edge| match edge.kind {
                        EdgeKind::Loop { rounds, .. } => Some(rounds),
                        _ => None,
                    });
                // Typing the words undoes as one step, apart from the rounds.
                if let Some(rounds) = rounds {
                    view.merging(format!("loop-words:{from}->{to}"), |view| {
                        view.set_loop(&from, &to, rounds, words, cx)
                    });
                }
            }
        });
        self.editing.loop_field = Some(EdgeField {
            from,
            to,
            editor,
            _subscription: subscription,
        });
    }

    /// Sets how many minutes the arrow from `from` to `to` waits; `None` is not at all.
    pub(crate) fn set_edge_wait(
        &mut self,
        from: &str,
        to: &str,
        minutes: Option<u32>,
        cx: &mut Context<Self>,
    ) {
        let unchanged = self
            .diagram
            .edges
            .iter()
            .any(|edge| edge.joins(from, to) && edge.wait_minutes == minutes);
        if !unchanged {
            self.edit(|diagram| diagram.set_edge_wait(from, to, minutes), cx);
        }
    }

    /// Keeps the minutes field on the selected arrow, made again for another one.
    pub(crate) fn sync_wait_field(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edge) = self
            .selected_edge()
            .filter(|edge| !edge.kind.is_loop())
            .cloned()
        else {
            self.editing.wait_field = None;
            return;
        };
        if self
            .editing
            .wait_field
            .as_ref()
            .is_some_and(|field| edge.joins(&field.from, &field.to))
        {
            return;
        }
        let editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("0", window, cx);
            if let Some(minutes) = edge.wait_minutes {
                editor.set_text(minutes.to_string(), window, cx);
            }
            editor
        });
        let Edge { from, to, .. } = edge;
        let subscription = cx.subscribe(&editor, {
            let (from, to) = (from.clone(), to.clone());
            move |view, editor, event: &EditorEvent, cx| {
                if !matches!(event, EditorEvent::BufferEdited) {
                    return;
                }
                if let Some(minutes) = read_wait(&editor.read(cx).text(cx)) {
                    view.merging(format!("arrow-wait:{from}->{to}"), |view| {
                        view.set_edge_wait(&from, &to, minutes, cx)
                    });
                }
                // What can't be read is said under the field.
                cx.notify();
            }
        });
        self.editing.wait_field = Some(EdgeField {
            from,
            to,
            editor,
            _subscription: subscription,
        });
    }

    /// How long the selected arrow waits once its first task has ended.
    fn render_wait(&self, palette: &Palette, cx: &App) -> Option<Div> {
        let editor = &self.editing.wait_field.as_ref()?.editor;
        let readable = read_wait(&editor.read(cx).text(cx)).is_some();
        Some(
            v_flex()
                .gap(px(INSPECTOR_PADDING / 2.))
                .child(
                    Label::new(t!("Then wait this long first"))
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .child(
                    h_flex()
                        .gap(px(INSPECTOR_PADDING))
                        .child(
                            Icon::new(IconName::Clock)
                                .size(IconSize::Small)
                                .color(Color::Muted),
                        )
                        .child(short_field("diagram-edge-wait", editor, palette))
                        .child(Label::new(t!("minutes")).size(LabelSize::Small)),
                )
                .children((!readable).then(|| {
                    Label::new(wrong_minutes())
                        .size(LabelSize::Small)
                        .color(Color::Error)
                })),
        )
    }

    /// The rounds and stop words of a loop arrow.
    fn render_loop_settings(
        &self,
        edge: &Edge,
        rounds: u32,
        stop_when: &str,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let step = |id: &'static str, icon: IconName, next: u32, enabled: bool| {
            let (from, to) = (edge.from.clone(), edge.to.clone());
            let stop_when = stop_when.to_string();
            div().debug_selector(move || id.to_string()).child(
                IconButton::new(id, icon)
                    .icon_size(IconSize::Small)
                    .disabled(!enabled)
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.editing.history.break_merge();
                        view.set_loop(&from, &to, next, stop_when.clone(), cx);
                    })),
            )
        };
        let rounds_row = h_flex()
            .gap(px(INSPECTOR_PADDING / 2.))
            .child(step(
                "diagram-loop-fewer",
                IconName::Dash,
                rounds.saturating_sub(1),
                rounds > *LOOP_ROUNDS.start(),
            ))
            .child(
                div()
                    .debug_selector(|| "diagram-loop-rounds".into())
                    .child(Label::new(rounds.to_string()).size(LabelSize::Small)),
            )
            .child(step(
                "diagram-loop-more",
                IconName::Plus,
                rounds + 1,
                rounds < *LOOP_ROUNDS.end(),
            ));
        let mut settings = v_flex()
            .gap(px(INSPECTOR_PADDING))
            .child(
                Label::new(t!(
                    "When the last task is done, the tasks from the first one run again."
                ))
                .size(LabelSize::Small)
                .color(Color::Muted),
            )
            .child(
                v_flex()
                    .gap(px(INSPECTOR_PADDING / 2.))
                    .child(
                        Label::new(t!("Rounds, the first one included"))
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .child(rounds_row),
            );
        if let Some(loop_field) = &self.editing.loop_field {
            settings = settings.child(div().debug_selector(|| "diagram-loop-stop".into()).child(
                field(
                    t!("Stop early when the last task says"),
                    &loop_field.editor,
                    palette,
                ),
            ));
        }
        settings
    }

    /// The selected arrow as the diagram has it now.
    fn selected_edge(&self) -> Option<&Edge> {
        let Some(Selection::Edge(selected)) = self.selection() else {
            return None;
        };
        self.diagram
            .edges
            .iter()
            .find(|edge| edge.joins(&selected.from, &selected.to))
    }

    /// The panel of the selected arrow, if an arrow is selected.
    pub(crate) fn render_edge_inspector(
        &self,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let edge = self.selected_edge()?.clone();
        let title_of = |id: &str| -> SharedString {
            self.diagram
                .nodes
                .iter()
                .find(|node| node.id == id)
                .map(|node| node.title.clone())
                .filter(|title| !title.trim().is_empty())
                .unwrap_or_else(|| id.to_string())
                .into()
        };
        // A long title is cut with an ellipsis: the two share the panel's width.
        let end = |id: &str, selector: &'static str| {
            div()
                .debug_selector(move || selector.into())
                .min_w_0()
                .flex_shrink(1.)
                .overflow_hidden()
                .child(
                    Label::new(title_of(id))
                        .size(LabelSize::Small)
                        .single_line()
                        .truncate(),
                )
        };
        let ends = h_flex()
            .debug_selector(|| "diagram-edge-inspector-ends".into())
            .w_full()
            .min_w_0()
            .gap(px(INSPECTOR_PADDING / 2.))
            .child(end(&edge.from, "diagram-edge-inspector-from"))
            .child(
                Icon::new(IconName::ArrowRight)
                    .size(IconSize::XSmall)
                    .color(Color::Muted),
            )
            .child(end(&edge.to, "diagram-edge-inspector-to"));

        let settings = match &edge.kind {
            EdgeKind::Loop { rounds, stop_when } => {
                self.render_loop_settings(&edge, *rounds, stop_when, palette, cx)
            }
            _ => {
                let kinds: Vec<Div> = kind_choices()
                    .into_iter()
                    .map(|(kind, id, label)| {
                        let (from, to) = (edge.from.clone(), edge.to.clone());
                        let button = Button::new(id, label)
                            .label_size(LabelSize::Small)
                            .toggle_state(edge.kind == kind)
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.set_edge_kind(&from, &to, kind.clone(), cx)
                            }));
                        div().debug_selector(move || id.to_string()).child(button)
                    })
                    .collect();
                v_flex()
                    .gap(px(INSPECTOR_PADDING / 2.))
                    .child(
                        Label::new(t!("Start the next task"))
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .children(kinds)
            }
        };

        let (from, to) = (edge.from.clone(), edge.to.clone());
        let delete = Button::new("diagram-edge-delete", t!("Delete arrow"))
            .label_size(LabelSize::Small)
            .color(Color::Error)
            .start_icon(
                Icon::new(IconName::Trash)
                    .size(IconSize::Small)
                    .color(Color::Error),
            )
            .on_click(cx.listener(move |view, _, window, cx| {
                view.edit(|diagram| diagram.disconnect(&from, &to), cx);
                view.select(None, cx);
                window.focus(&view.focus_handle, cx);
            }));

        Some(
            v_flex()
                .debug_selector(|| "diagram-edge-inspector".into())
                .w_full()
                .p(px(INSPECTOR_PADDING))
                .gap(px(INSPECTOR_PADDING))
                .child(ends)
                .child(settings)
                .children(self.render_wait(palette, cx))
                .child(
                    div()
                        .debug_selector(|| "diagram-edge-delete".into())
                        .child(delete),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        edit::Selection,
        view::{
            DiagramView,
            tests::{init, saved},
        },
    };
    use gpui::{Modifiers, TestAppContext, VisualTestContext};
    use orchestrator::{Diagram, EdgeKind, Viewport};

    fn connected() -> Diagram {
        let mut diagram = Diagram::new("Arrow");
        diagram.add_node("Plan", 0., 0.);
        diagram.add_node("Build", 400., 0.);
        diagram.connect("plan", "build").unwrap();
        diagram.viewport = Viewport {
            x: 50.,
            y: 50.,
            zoom: 1.,
        };
        diagram
    }

    #[gpui::test]
    async fn a_selected_arrow_shows_its_panel_where_its_kind_is_set(cx: &mut TestAppContext) {
        let diagram = connected();
        let edge = diagram.edges[0].clone();
        let (_directory, store) = saved(&diagram);
        init(cx);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("diagram-edge-inspector").is_none());

        view.update(cx, |view, cx| view.select(Some(Selection::Edge(edge)), cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("diagram-edge-inspector").is_some());

        let click = |name: &'static str, cx: &mut VisualTestContext| {
            let bounds = cx.debug_bounds(name).expect(name);
            cx.simulate_click(bounds.center(), Modifiers::none());
            cx.run_until_parked();
        };
        let kind = |cx: &mut VisualTestContext| {
            view.read_with(cx, |view, _| view.diagram.edges[0].kind.clone())
        };
        click("diagram-edge-kind-finish", cx);
        assert_eq!(kind(cx), EdgeKind::AfterFinish);
        assert!(
            cx.debug_bounds("diagram-edge-inspector").is_some(),
            "the arrow stays selected"
        );

        view.update(cx, |view, cx| view.undo(cx));
        cx.run_until_parked();
        assert_eq!(kind(cx), EdgeKind::AfterSuccess, "undo takes the kind back");
        assert!(cx.debug_bounds("diagram-edge-inspector").is_some());

        click("diagram-edge-delete", cx);
        assert!(view.read_with(cx, |view, _| view.diagram.edges.is_empty()));
        assert!(cx.debug_bounds("diagram-edge-inspector").is_none());
    }

    #[test]
    fn the_wait_field_reads_minutes_or_nothing() {
        for (text, read) in [
            ("", Some(None)),
            ("0", Some(None)),
            (" 60 ", Some(Some(60))),
            ("10080", Some(Some(10080))),
            ("10081", None),
            ("-1", None),
            ("an hour", None),
        ] {
            assert_eq!(super::read_wait(text), read, "{text:?}");
        }
    }

    #[gpui::test]
    async fn the_wait_of_an_arrow_is_typed_drawn_on_it_and_undone(cx: &mut TestAppContext) {
        let diagram = connected();
        let edge = diagram.edges[0].clone();
        let (_directory, store) = saved(&diagram);
        init(cx);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        view.update(cx, |view, cx| view.select(Some(Selection::Edge(edge)), cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("diagram-edge-wait").is_some());
        let badge = "diagram-arrow-wait-plan-build";
        assert!(cx.debug_bounds(badge).is_none());

        let wait = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            view.read_with(cx, |view, _| view.diagram.edges[0].wait_minutes)
        };
        let field = |cx: &mut VisualTestContext| {
            view.read_with(cx, |view, _| {
                view.editing.wait_field.as_ref().unwrap().editor.clone()
            })
        };
        let editor = field(cx);
        editor.update_in(cx, |editor, window, cx| editor.set_text("60", window, cx));
        assert_eq!(wait(cx), Some(60));
        editor.update_in(cx, |editor, window, cx| editor.set_text("soon", window, cx));
        assert_eq!(wait(cx), Some(60), "what can't be read changes nothing");

        // The badge sits on the arrow, between the two cards.
        let bounds = cx.debug_bounds(badge).unwrap();
        let (plan, build) = (
            cx.debug_bounds("diagram-node-plan").unwrap(),
            cx.debug_bounds("diagram-node-build").unwrap(),
        );
        assert!(bounds.left() > plan.right() && bounds.right() < build.left());
        assert!((bounds.center().y - plan.center().y).abs() < gpui::px(2.));

        view.update(cx, |view, cx| view.undo(cx));
        assert_eq!(wait(cx), None);
        assert!(cx.debug_bounds(badge).is_none());
        let editor = field(cx);
        assert_eq!(cx.read(|cx| editor.read(cx).text(cx)), "");
    }

    #[gpui::test]
    async fn long_task_names_stay_inside_the_arrow_panel(cx: &mut TestAppContext) {
        let mut diagram = connected();
        for node in &mut diagram.nodes {
            node.title = "A very long task name that keeps going ".repeat(4);
        }
        let edge = diagram.edges[0].clone();
        let (_directory, store) = saved(&diagram);
        init(cx);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        view.update(cx, |view, cx| view.select(Some(Selection::Edge(edge)), cx));
        cx.run_until_parked();

        let panel = cx.debug_bounds("diagram-edge-inspector").expect("panel");
        for end in ["diagram-edge-inspector-from", "diagram-edge-inspector-to"] {
            let bounds = cx.debug_bounds(end).expect(end);
            assert!(
                bounds.right() <= panel.right(),
                "{end}: {bounds:?} in {panel:?}"
            );
            assert!(
                bounds.left() >= panel.left(),
                "{end}: {bounds:?} in {panel:?}"
            );
            assert!(
                bounds.size.height < panel.size.height / 2.,
                "one line: {bounds:?}"
            );
        }
    }

    #[gpui::test]
    async fn a_loop_arrow_sets_its_rounds_and_stop_words(cx: &mut TestAppContext) {
        let mut diagram = connected();
        diagram.draw_arrow("build", None, "plan", None).unwrap();
        let back = diagram.edges[1].clone();
        let (_directory, store) = saved(&diagram);
        init(cx);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        view.update(cx, |view, cx| view.select(Some(Selection::Edge(back)), cx));
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("diagram-edge-kind-finish").is_none(),
            "no kinds for a loop"
        );
        assert!(cx.debug_bounds("diagram-loop-stop").is_some());

        let click = |name: &'static str, cx: &mut VisualTestContext| {
            let bounds = cx.debug_bounds(name).expect(name);
            cx.simulate_click(bounds.center(), Modifiers::none());
            cx.run_until_parked();
        };
        let kind = |cx: &mut VisualTestContext| {
            view.read_with(cx, |view, _| view.diagram.edges[1].kind.clone())
        };
        let looped = |rounds: u32, stop_when: &str| EdgeKind::Loop {
            rounds,
            stop_when: stop_when.into(),
        };
        click("diagram-loop-more", cx);
        assert_eq!(kind(cx), looped(4, ""));
        click("diagram-loop-fewer", cx);
        click("diagram-loop-fewer", cx);
        assert_eq!(kind(cx), looped(2, ""));
        click("diagram-loop-fewer", cx);
        assert_eq!(kind(cx), looped(2, ""), "two rounds is the fewest");

        let editor = view.read_with(cx, |view, _| {
            view.editing.loop_field.as_ref().unwrap().editor.clone()
        });
        cx.update(|window, cx| editor.update(cx, |editor, cx| editor.set_text("LGTM", window, cx)));
        cx.run_until_parked();
        assert_eq!(kind(cx), looped(2, "LGTM"));

        view.update(cx, |view, cx| view.undo(cx));
        cx.run_until_parked();
        assert_eq!(kind(cx), looped(2, ""), "undo takes the words back");
        let shown = view.read_with(cx, |view, cx| {
            view.editing
                .loop_field
                .as_ref()
                .unwrap()
                .editor
                .read(cx)
                .text(cx)
        });
        assert_eq!(shown, "", "the field shows them gone");
    }
}
