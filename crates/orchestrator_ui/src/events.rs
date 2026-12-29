//! A hub the diagrams panel and the open diagram tabs tell about their changes to the store, so
//! each hears about the other's. The store is plain data without gpui: whoever changes it emits.

use gpui::{App, AppContext as _, Context, Entity, EntityId, EventEmitter, Global};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChangeKind {
    Created,
    Saved,
    Renamed,
    Deleted,
    /// When it runs by itself changed, or a time it was to run came.
    Scheduled,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DiagramsChanged {
    pub id: String,
    pub kind: ChangeKind,
    /// The diagram view that made the change, so it can tell its own saves from another view's.
    /// `None` for a change made from the panel.
    pub emitter: Option<EntityId>,
}

pub(crate) struct DiagramEvents;

impl EventEmitter<DiagramsChanged> for DiagramEvents {}

struct GlobalDiagramEvents(Entity<DiagramEvents>);

impl Global for GlobalDiagramEvents {}

impl DiagramEvents {
    /// The one hub of the app, made on first use.
    pub(crate) fn global(cx: &mut App) -> Entity<Self> {
        if let Some(hub) = cx.try_global::<GlobalDiagramEvents>() {
            return hub.0.clone();
        }
        let hub = cx.new(|_| DiagramEvents);
        cx.set_global(GlobalDiagramEvents(hub.clone()));
        hub
    }

    pub(crate) fn emit(id: &str, kind: ChangeKind, emitter: Option<EntityId>, cx: &mut App) {
        let event = DiagramsChanged {
            id: id.to_string(),
            kind,
            emitter,
        };
        Self::global(cx).update(cx, |_, cx| cx.emit(event));
    }
}

/// Calls `handle` for each change, for as long as the returned subscription lives.
pub(crate) fn subscribe<T: 'static>(
    cx: &mut Context<T>,
    mut handle: impl FnMut(&mut T, &DiagramsChanged, &mut Context<T>) + 'static,
) -> gpui::Subscription {
    let hub = DiagramEvents::global(cx);
    cx.subscribe(&hub, move |this, _, event, cx| handle(this, event, cx))
}
