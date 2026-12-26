//! Shows the notes of a file in its editor, as a line under the code they are about.

use crate::annotations;
use collections::{HashMap, HashSet};
use editor::{
    Editor, EditorEvent,
    display_map::{BlockContext, BlockPlacement, BlockProperties, BlockStyle, CustomBlockId},
};
use gpui::{
    App, AppContext as _, Entity, EntityId, Global, IntoElement, ParentElement, Styled, div,
};
use language::Point;
use std::{path::PathBuf, sync::Arc};
use theme::ActiveTheme as _;
use util::ResultExt as _;

/// The note lines currently shown in each editor, so a refresh can replace them.
#[derive(Default)]
struct ShownNotes(HashMap<EntityId, HashSet<CustomBlockId>>);

impl Global for ShownNotes {}

pub(crate) fn notes_directory() -> PathBuf {
    paths::data_dir().join("agent_sessions")
}

pub fn init(cx: &mut App) {
    cx.set_global(ShownNotes::default());
    cx.observe_new(|editor: &mut Editor, window, cx| {
        if window.is_none() || !editor.mode().is_full() {
            return;
        }
        let handle = cx.entity();
        let id = handle.entity_id();
        cx.on_release(move |_, cx| {
            cx.global_mut::<ShownNotes>().0.remove(&id);
        })
        .detach();
        cx.subscribe(&handle, |_, editor, event, cx| {
            if matches!(event, EditorEvent::Saved) {
                refresh(&editor, cx);
            }
        })
        .detach();
        let editor = handle.clone();
        cx.defer(move |cx| refresh(&editor, cx));
    })
    .detach();
}

/// Reloads the notes of the file in `editor` and shows the unresolved ones.
pub(crate) fn refresh(editor: &Entity<Editor>, cx: &mut App) {
    let located = editor.update(cx, |editor, cx| {
        let buffer = editor.buffer().read(cx).as_singleton()?;
        let buffer = buffer.read(cx);
        let path = buffer.file()?.as_local()?.abs_path(cx);
        Some((path, buffer.text()))
    });
    let Some((path, text)) = located else {
        return;
    };
    let editor = editor.downgrade();
    cx.spawn(async move |cx| {
        let notes = cx
            .background_spawn(async move {
                let all = annotations::load(&notes_directory())?;
                anyhow::Ok(annotations::in_file(&all, &path, &text).await)
            })
            .await
            .log_err()?;
        editor
            .update(cx, |editor, cx| show(editor, &cx.entity(), notes, cx))
            .ok()
    })
    .detach();
}

fn show(
    editor: &mut Editor,
    handle: &Entity<Editor>,
    notes: Vec<(annotations::Annotation, usize, usize)>,
    cx: &mut gpui::Context<Editor>,
) {
    let id = handle.entity_id();
    let previous = cx
        .global_mut::<ShownNotes>()
        .0
        .remove(&id)
        .unwrap_or_default();
    if !previous.is_empty() {
        editor.remove_blocks(previous, None, cx);
    }
    let snapshot = editor.buffer().read(cx).snapshot(cx);
    let blocks: Vec<_> = notes
        .into_iter()
        .filter(|(note, _, _)| !note.resolved)
        .map(|(note, _, end)| {
            let anchor = snapshot.anchor_after(Point::new(end.saturating_sub(1) as u32, 0));
            let text = format!("\u{270E} {}", note.text);
            BlockProperties {
                placement: BlockPlacement::Below(anchor),
                height: Some(1),
                style: BlockStyle::Flex,
                render: Arc::new(move |cx: &mut BlockContext| {
                    div()
                        .pl(cx.anchor_x)
                        .text_color(cx.theme().colors().text_muted)
                        .child(text.clone())
                        .into_any_element()
                }),
                priority: 0,
            }
        })
        .collect();
    if blocks.is_empty() {
        return;
    }
    let ids = editor.insert_blocks(blocks, None, cx);
    cx.global_mut::<ShownNotes>()
        .0
        .insert(id, ids.into_iter().collect());
}
