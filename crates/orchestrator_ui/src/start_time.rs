//! When a node's task starts once the tasks before it let it: right away, after some minutes or
//! at a time of day. Set in the inspector, and shown on the node's card.

use crate::{
    run::NodeRun,
    style::{INSPECTOR_FIELD_CORNER_RADIUS, INSPECTOR_FIELD_PADDING, INSPECTOR_PADDING, Palette},
    task_chips::{Chip, Item, render_chip},
    view::{DiagramView, NodeBadge, NodeStatus},
};
use editor::{Editor, EditorEvent};
use gpui::{AppContext as _, Context, Entity, Subscription, Window};
use i18n::t;
use orchestrator::{Node, TaskStart, TimeOfDay, schedule::MAX_WAIT_MINUTES};
use std::rc::Rc;
use ui::prelude::*;

/// What "After a wait" starts from.
const DEFAULT_WAIT_MINUTES: u32 = 10;
/// Width of the field for the minutes or the time.
const START_FIELD_WIDTH: f32 = 72.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StartKind {
    RightAway,
    AfterWait,
    AtTime,
}

impl StartKind {
    fn of(start: Option<TaskStart>) -> Self {
        match start {
            None => Self::RightAway,
            Some(TaskStart::AfterMinutes(_)) => Self::AfterWait,
            Some(TaskStart::At(_)) => Self::AtTime,
        }
    }

    fn label(self) -> SharedString {
        match self {
            Self::RightAway => t!("Right away"),
            Self::AfterWait => t!("After a wait"),
            Self::AtTime => t!("At a set time"),
        }
    }

    /// The value a node gets when this is picked. The time is the current one, to start from.
    fn first(self) -> Option<TaskStart> {
        match self {
            Self::RightAway => None,
            Self::AfterWait => Some(TaskStart::AfterMinutes(DEFAULT_WAIT_MINUTES)),
            Self::AtTime => Some(TaskStart::At(TimeOfDay::now())),
        }
    }

    /// What `text`, typed in the field, says; `None` when it says nothing that can be used.
    fn read(self, text: &str) -> Option<TaskStart> {
        match self {
            Self::RightAway => None,
            Self::AfterWait => text
                .trim()
                .parse()
                .ok()
                .filter(|minutes| (1..=MAX_WAIT_MINUTES).contains(minutes))
                .map(TaskStart::AfterMinutes),
            Self::AtTime => TimeOfDay::parse(text).map(TaskStart::At),
        }
    }
}

/// The inspector's field for the minutes or the time of the selected node.
pub(crate) struct StartField {
    kind: StartKind,
    pub(crate) editor: Entity<Editor>,
    _subscription: Subscription,
}

impl StartField {
    /// The field for `node`; `None` for one that starts right away.
    pub(crate) fn new(
        node: &Node,
        window: &mut Window,
        cx: &mut Context<DiagramView>,
    ) -> Option<Self> {
        let text = match node.start? {
            TaskStart::AfterMinutes(minutes) => minutes.to_string(),
            TaskStart::At(time) => time.to_string(),
        };
        let kind = StartKind::of(node.start);
        let editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_text(text, window, cx);
            editor
        });
        let id = node.id.clone();
        let subscription = cx.subscribe(&editor, move |view, editor, event: &EditorEvent, cx| {
            if matches!(event, EditorEvent::BufferEdited) {
                if let Some(start) = kind.read(&editor.read(cx).text(cx)) {
                    view.merging(format!("start:{id}"), |view| {
                        view.set_node_start(&id, Some(start), cx)
                    });
                }
                // What can't be read is said under the field.
                cx.notify();
            }
        });
        Some(Self {
            kind,
            editor,
            _subscription: subscription,
        })
    }

    /// Whether this field, or having none, still suits `node`.
    pub(crate) fn suits(field: Option<&Self>, node: &Node) -> bool {
        field.map_or(StartKind::RightAway, |field| field.kind) == StartKind::of(node.start)
    }
}

/// How long a wait is, in short: "45 min", "1 h" or "1 h 30 min".
pub(crate) fn wait_label(minutes: u32) -> SharedString {
    let (hours, minutes) = (minutes / 60, minutes % 60);
    match (hours, minutes) {
        (0, _) => t!("{minutes} min", minutes = minutes),
        (_, 0) => t!("{hours} h", hours = hours),
        _ => t!("{hours} h {minutes} min", hours = hours, minutes = minutes),
    }
}

/// The badge that says when a node will start, for a card that shows no run.
fn planned_label(start: TaskStart) -> SharedString {
    match start {
        TaskStart::AfterMinutes(minutes) => t!("After {wait}", wait = wait_label(minutes)),
        TaskStart::At(time) => t!("At {time}", time = time),
    }
}

/// A field as wide as a number of minutes or a time needs.
pub(crate) fn short_field(
    selector: &'static str,
    editor: &Entity<Editor>,
    palette: &Palette,
) -> Div {
    div()
        .debug_selector(move || selector.into())
        .w(px(START_FIELD_WIDTH))
        .px(px(INSPECTOR_FIELD_PADDING))
        .rounded(px(INSPECTOR_FIELD_CORNER_RADIUS))
        .border_1()
        .border_color(palette.field_border)
        .bg(palette.field_background)
        .cursor_text()
        .child(editor.clone())
}

pub(crate) fn wrong_minutes() -> SharedString {
    t!(
        "Type a number of minutes from 1 to {most}.",
        most = MAX_WAIT_MINUTES
    )
}

impl DiagramView {
    /// Sets when node `id`'s task starts; `None` is right away.
    pub(crate) fn set_node_start(
        &mut self,
        id: &str,
        start: Option<TaskStart>,
        cx: &mut Context<Self>,
    ) {
        self.change_node(
            id,
            |node| node.start == start,
            |node| node.start = start,
            cx,
        );
    }

    /// What the card of node `id` shows while no run does: when it is set to start.
    pub(crate) fn planned_start(&self, id: &str) -> Option<NodeRun> {
        let start = self.canvas_nodes().find(|node| node.id == id)?.start?;
        Some(NodeRun {
            status: NodeStatus::Idle,
            badges: vec![NodeBadge {
                label: planned_label(start),
                color: Color::Muted,
            }],
        })
    }

    /// The inspector's "Start": the choice, and the field for the minutes or the time.
    pub(crate) fn render_start(
        &self,
        node: &Node,
        field: Option<&StartField>,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let chosen = StartKind::of(node.start);
        let items = [StartKind::RightAway, StartKind::AfterWait, StartKind::AtTime]
            .into_iter()
            .map(|kind| {
                let id = node.id.clone();
                Item {
                    label: kind.label(),
                    icon: None,
                    chosen: kind == chosen,
                    pick: Rc::new(move |view, cx| {
                        if kind != chosen {
                            view.set_node_start(&id, kind.first(), cx)
                        }
                    }),
                }
            })
            .collect();
        let chip = Chip {
            name: "start",
            mark: Some((IconName::Clock, Color::Muted)),
            label: chosen.label(),
            tooltip: t!("When it starts, once the nodes before it are done"),
            items,
        };
        let wrong = field.and_then(|field| {
            let readable = field.kind.read(&field.editor.read(cx).text(cx)).is_some();
            (!readable).then(|| match field.kind {
                StartKind::AtTime => t!("Type a time like 09:30."),
                _ => wrong_minutes(),
            })
        });
        let unit = field.and_then(|field| {
            (field.kind == StartKind::AfterWait)
                .then(|| Label::new(t!("minutes")).size(LabelSize::Small))
        });
        let field = field
            .map(|field| short_field("diagram-inspector-start-field", &field.editor, palette));
        v_flex()
            .gap(px(INSPECTOR_PADDING / 2.))
            .child(
                h_flex()
                    .gap(px(INSPECTOR_PADDING))
                    .child(
                        Label::new(t!("Start"))
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .child(render_chip(chip, &node.id, cx.entity().downgrade()))
                    .children(field)
                    .children(unit),
            )
            .children(wrong.map(|wrong| {
                Label::new(wrong)
                    .size(LabelSize::Small)
                    .color(Color::Error)
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::tests::{init, saved, two_nodes};
    use gpui::TestAppContext;

    #[test]
    fn the_field_reads_minutes_or_a_time() {
        let minutes = |text: &str| StartKind::AfterWait.read(text);
        assert_eq!(minutes(" 45 "), Some(TaskStart::AfterMinutes(45)));
        for wrong in ["", "0", "-5", "1.5", "10081", "ten"] {
            assert_eq!(minutes(wrong), None, "{wrong}");
        }
        assert_eq!(
            StartKind::AtTime.read("9:30"),
            TimeOfDay::parse("09:30").map(TaskStart::At)
        );
        assert_eq!(StartKind::AtTime.read("9:3"), None);
    }

    #[test]
    fn a_wait_reads_short() {
        let read = [45, 60, 90, 1440].map(|minutes| wait_label(minutes).to_string());
        assert_eq!(read, ["45 min", "1 h", "1 h 30 min", "24 h"]);
    }

    #[gpui::test]
    fn a_start_is_picked_typed_saved_and_undone(cx: &mut TestAppContext) {
        init(cx);
        let diagram = two_nodes();
        let (directory, store) = saved(&diagram);
        let id = diagram.nodes[0].id.clone();
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        let start = |cx: &gpui::VisualTestContext| {
            view.read_with(cx, |view, _| view.diagram.nodes[0].start)
        };
        view.update(cx, |view, cx| {
            view.select(Some(crate::Selection::Node(id.clone())), cx)
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("diagram-inspector-start").is_some());
        assert!(cx.debug_bounds("diagram-inspector-start-field").is_none());

        view.update(cx, |view, cx| {
            view.set_node_start(&id, StartKind::AfterWait.first(), cx)
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("diagram-inspector-start-field").is_some());
        // The card says it is timed, next to what it is to the run.
        let clock = cx.debug_bounds("diagram-timed-badge-plan").unwrap();
        assert!(cx.debug_bounds("diagram-timed-badge-build").is_none());
        view.update(cx, |view, cx| {
            view.edit(|diagram| diagram.nodes[0].coordinator = true, cx)
        });
        cx.run_until_parked();
        let coordinator = cx.debug_bounds("diagram-coordinator-badge-plan").unwrap();
        assert_eq!(coordinator.origin, clock.origin);
        let beside = cx.debug_bounds("diagram-timed-badge-plan").unwrap();
        assert!(beside.left() >= coordinator.right());
        view.update(cx, |view, cx| view.undo(cx));
        cx.run_until_parked();
        let editor = view.read_with(cx, |view, _| {
            let inspector = view.editing.inspector.as_ref().unwrap();
            inspector.start.as_ref().unwrap().editor.clone()
        });
        editor.update_in(cx, |editor, window, cx| editor.set_text("25", window, cx));
        cx.run_until_parked();
        assert_eq!(start(cx), Some(TaskStart::AfterMinutes(25)));
        // Something that can't be read changes nothing.
        editor.update_in(cx, |editor, window, cx| editor.set_text("soon", window, cx));
        cx.run_until_parked();
        assert_eq!(start(cx), Some(TaskStart::AfterMinutes(25)));

        cx.executor().advance_clock(crate::interaction::SAVE_DELAY);
        cx.run_until_parked();
        let on_disk = orchestrator::DiagramStore::new(directory.path().to_path_buf())
            .load(&view.read_with(cx, |view, _| view.diagram_id().to_string()))
            .unwrap();
        assert_eq!(on_disk.nodes[0].start, Some(TaskStart::AfterMinutes(25)));

        view.update(cx, |view, cx| {
            view.undo(cx);
            view.undo(cx);
        });
        cx.run_until_parked();
        assert_eq!(start(cx), None);
        assert!(cx.debug_bounds("diagram-inspector-start-field").is_none());
    }
}
