use std::{collections::BTreeMap, path::Path, sync::Arc};

use anyhow::Result;
use gpui::{
    Action, AnyElement, App, AsyncWindowContext, Context, Entity, EventEmitter, FocusHandle,
    Focusable, IntoElement, ParentElement, Pixels, Render, SharedString, Styled, Subscription,
    UniformListScrollHandle, WeakEntity, Window, actions, px, uniform_list,
};
use i18n::{n, t};
use project::bookmark_store::{BookmarkStore, BookmarkStoreEvent, SerializedBookmark};
use rope::Point;
use theme::ActiveTheme as _;
use ui::{Icon, IconButton, IconName, IconSize, Label, LabelSize, ListItem, Tooltip, prelude::*};
use workspace::{
    OpenOptions, Workspace,
    dock::{DockPosition, Panel, PanelEvent},
};

use crate::{Editor, SelectAll};

actions!(
    bookmarks_panel,
    [
        /// Toggles focus on the bookmarks panel.
        ToggleFocus,
    ]
);

const BOOKMARKS_PANEL_KEY: &str = "BookmarksPanel";
const DEFAULT_WIDTH: Pixels = px(300.);

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|workspace, _: &ToggleFocus, window, cx| {
            workspace.toggle_panel_focus::<BookmarksPanel>(window, cx);
        });
    })
    .detach();
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BookmarkItem {
    pub path: Arc<Path>,
    pub row: u32,
    pub label: String,
}

impl BookmarkItem {
    fn file_name(&self) -> SharedString {
        self.path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.path.to_string_lossy().into_owned())
            .into()
    }

    fn directory(&self) -> Option<SharedString> {
        self.path
            .parent()
            .map(|parent| parent.to_string_lossy().into_owned().into())
    }
}

pub(crate) fn bookmark_items(
    bookmarks: BTreeMap<Arc<Path>, Vec<SerializedBookmark>>,
) -> Vec<BookmarkItem> {
    bookmarks
        .into_iter()
        .flat_map(|(path, rows)| {
            rows.into_iter().map(move |bookmark| BookmarkItem {
                path: path.clone(),
                row: bookmark.row,
                label: bookmark.label,
            })
        })
        .collect()
}

pub struct BookmarksPanel {
    workspace: WeakEntity<Workspace>,
    bookmark_store: Entity<BookmarkStore>,
    focus_handle: FocusHandle,
    scroll_handle: UniformListScrollHandle,
    items: Vec<BookmarkItem>,
    editing: Option<LabelEdit>,
    _subscription: Subscription,
}

struct LabelEdit {
    index: usize,
    editor: Entity<Editor>,
}

impl BookmarksPanel {
    pub async fn load(
        workspace: WeakEntity<Workspace>,
        mut cx: AsyncWindowContext,
    ) -> Result<Entity<Self>> {
        workspace.update_in(&mut cx, |workspace, _, cx| Self::new(workspace, cx))
    }

    pub fn new(workspace: &mut Workspace, cx: &mut Context<Workspace>) -> Entity<Self> {
        let bookmark_store = workspace.project().read(cx).bookmark_store();
        let weak_workspace = cx.entity().downgrade();
        cx.new(|cx| {
            let subscription = cx.subscribe(
                &bookmark_store,
                |this: &mut Self, _, _: &BookmarkStoreEvent, cx| this.refresh(cx),
            );
            let mut panel = Self {
                workspace: weak_workspace,
                bookmark_store,
                focus_handle: cx.focus_handle(),
                scroll_handle: UniformListScrollHandle::new(),
                items: Vec::new(),
                editing: None,
                _subscription: subscription,
            };
            panel.refresh(cx);
            panel
        })
    }

    #[cfg(test)]
    pub(crate) fn items(&self) -> &[BookmarkItem] {
        &self.items
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.items = bookmark_items(self.bookmark_store.read(cx).all_serialized_bookmarks(cx));
        cx.notify();
    }

    pub(crate) fn open_item(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.items.get(index).cloned() else {
            return;
        };
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let open = workspace.update(cx, |workspace, cx| {
            workspace.open_abs_path(item.path.to_path_buf(), OpenOptions::default(), window, cx)
        });
        cx.spawn_in(window, async move |_, cx| {
            let opened = open.await?;
            cx.update(|window, cx| {
                if let Some(editor) = opened.downcast::<Editor>() {
                    editor.update(cx, |editor, cx| {
                        editor.go_to_singleton_buffer_point(Point::new(item.row, 0), window, cx);
                    });
                }
            })
        })
        .detach_and_log_err(cx);
    }

    /// Replaces the entry's title with a text field holding its label. Enter saves it, Escape
    /// leaves the label as it was.
    pub(crate) fn edit_item_label(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(item) = self.items.get(index) else {
            return;
        };
        let label = item.label.clone();
        let editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text(&t!("Label (optional)"), window, cx);
            editor.set_text(label, window, cx);
            editor
        });
        window.focus(&editor.focus_handle(cx), cx);
        editor.update(cx, |editor, cx| editor.select_all(&SelectAll, window, cx));
        self.editing = Some(LabelEdit { index, editor });
        cx.notify();
    }

    fn cancel_label_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing.take().is_some() {
            window.focus(&self.focus_handle, cx);
            cx.notify();
        }
    }

    #[cfg(test)]
    pub(crate) fn type_label(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(edit) = &self.editing {
            edit.editor
                .update(cx, |editor, cx| editor.set_text(text, window, cx));
        }
    }

    pub(crate) fn confirm_label_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(LabelEdit { index, editor }) = self.editing.take() else {
            return;
        };
        window.focus(&self.focus_handle, cx);
        cx.notify();
        let (Some(item), Some(workspace)) =
            (self.items.get(index).cloned(), self.workspace.upgrade())
        else {
            return;
        };
        let label = editor.read(cx).text(cx).trim().to_string();
        if label == item.label {
            return;
        }
        let project = workspace.read(cx).project().clone();
        let bookmark_store = self.bookmark_store.clone();
        let open_buffer =
            project.update(cx, |project, cx| project.open_local_buffer(&item.path, cx));
        cx.spawn(async move |_, cx| {
            let buffer = open_buffer.await?;
            bookmark_store.update(cx, |store, cx| {
                let anchor = buffer
                    .read(cx)
                    .text_snapshot()
                    .anchor_before(Point::new(item.row, 0));
                store.edit_bookmark(&buffer, anchor, label, cx);
            });
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    fn render_item(&self, index: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let item = self.items.get(index)?;
        if let Some(edit) = self.editing.as_ref().filter(|edit| edit.index == index) {
            return Some(
                ListItem::new(("bookmark", index))
                    .inset(true)
                    .start_slot(Icon::new(IconName::Bookmark).size(IconSize::Small))
                    .child(
                        div()
                            .w_full()
                            .px_1()
                            .border_1()
                            .border_color(cx.theme().colors().border_focused)
                            .rounded_sm()
                            .child(edit.editor.clone()),
                    )
                    .into_any_element(),
            );
        }
        let title = if item.label.is_empty() {
            item.file_name()
        } else {
            SharedString::from(item.label.clone())
        };
        let detail = match item.directory() {
            Some(directory) if !item.label.is_empty() => {
                format!("{}:{} — {directory}", item.file_name(), item.row + 1)
            }
            Some(directory) => format!("{}:{}", directory, item.row + 1),
            None => format!("{}:{}", item.file_name(), item.row + 1),
        };
        Some(
            ListItem::new(("bookmark", index))
                .inset(true)
                .start_slot(Icon::new(IconName::Bookmark).size(IconSize::Small))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_item(index, window, cx);
                }))
                .end_slot(
                    IconButton::new(("edit-bookmark-label", index), IconName::Pencil)
                        .icon_size(IconSize::Small)
                        .tooltip(Tooltip::text(t!("Edit Label")))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.edit_item_label(index, window, cx);
                        })),
                )
                .show_end_slot_on_hover()
                .child(
                    v_flex()
                        .min_w_0()
                        .child(Label::new(title).truncate())
                        .child(
                            Label::new(detail)
                                .size(LabelSize::XSmall)
                                .color(Color::Muted)
                                .truncate(),
                        ),
                )
                .into_any_element(),
        )
    }
}

impl EventEmitter<PanelEvent> for BookmarksPanel {}

impl Focusable for BookmarksPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for BookmarksPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = if self.items.is_empty() {
            v_flex()
                .flex_1()
                .p_4()
                .child(
                    Label::new(t!(
                        "There are no bookmarks yet. Add one with Toggle Bookmark."
                    ))
                    .color(Color::Muted),
                )
                .into_any_element()
        } else {
            uniform_list(
                "bookmarks-panel-list",
                self.items.len(),
                cx.processor(|this, range: std::ops::Range<usize>, _window, cx| {
                    range
                        .filter_map(|index| this.render_item(index, cx))
                        .collect()
                }),
            )
            .track_scroll(&self.scroll_handle)
            .size_full()
            .into_any_element()
        };
        v_flex()
            .id("bookmarks-panel")
            .track_focus(&self.focus_handle)
            .key_context("BookmarksPanel")
            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| {
                this.confirm_label_edit(window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &menu::Cancel, window, cx| {
                    this.cancel_label_edit(window, cx)
                }),
            )
            .size_full()
            .bg(cx.theme().colors().surface_background)
            .child(content)
    }
}

impl Panel for BookmarksPanel {
    fn persistent_name() -> &'static str {
        "Bookmarks Panel"
    }

    fn panel_key() -> &'static str {
        BOOKMARKS_PANEL_KEY
    }

    fn position(&self, _: &Window, _: &App) -> DockPosition {
        DockPosition::Left
    }

    fn position_is_valid(&self, position: DockPosition) -> bool {
        position == DockPosition::Left
    }

    fn set_position(&mut self, _: DockPosition, _: &mut Window, _: &mut Context<Self>) {}

    fn default_size(&self, _: &Window, _: &App) -> Pixels {
        DEFAULT_WIDTH
    }

    fn set_active(&mut self, active: bool, _: &mut Window, cx: &mut Context<Self>) {
        // Bookmarks in open buffers move with edits without the store telling anyone.
        if active {
            self.refresh(cx);
        }
    }

    fn icon(&self, _: &Window, _: &App) -> Option<IconName> {
        Some(IconName::Bookmark)
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some(n!("Bookmarks"))
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }

    fn activation_priority(&self) -> u32 {
        10
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn items_are_listed_by_file_then_row_with_their_labels() {
        let first: Arc<Path> = Arc::from(Path::new("/a/first.rs"));
        let second: Arc<Path> = Arc::from(Path::new("/a/second.rs"));
        let items = bookmark_items(BTreeMap::from([
            (
                second.clone(),
                vec![SerializedBookmark {
                    row: 3,
                    label: String::new(),
                }],
            ),
            (
                first.clone(),
                vec![
                    SerializedBookmark {
                        row: 1,
                        label: "start".into(),
                    },
                    SerializedBookmark {
                        row: 9,
                        label: String::new(),
                    },
                ],
            ),
        ]));
        assert_eq!(
            items,
            vec![
                BookmarkItem {
                    path: first.clone(),
                    row: 1,
                    label: "start".into()
                },
                BookmarkItem {
                    path: first,
                    row: 9,
                    label: String::new()
                },
                BookmarkItem {
                    path: second,
                    row: 3,
                    label: String::new()
                },
            ]
        );
    }
}
