use std::{collections::BTreeMap, path::Path, sync::Arc};

use anyhow::Result;
use gpui::{
    Action, AnyElement, App, AsyncWindowContext, Context, Entity, EventEmitter, FocusHandle,
    Focusable, IntoElement, ParentElement, Pixels, Render, SharedString, Styled, Subscription,
    UniformListScrollHandle, WeakEntity, Window, actions, px, uniform_list,
};
use i18n::{n, t};
use language::Buffer;
use project::bookmark_store::{BookmarkStore, BookmarkStoreEvent, SerializedBookmark};
use rope::Point;
use theme::ActiveTheme as _;
use ui::{
    ContextMenu, Icon, IconName, IconPosition, IconSize, Label, LabelSize, ListItem, prelude::*,
    right_click_menu,
};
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
    pub color: String,
}

/// The colors a bookmark's icon can be given: the stored name, the label in the menu and the
/// theme color it is drawn in. The first one is the default.
fn bookmark_colors() -> [(&'static str, SharedString, Color); 6] {
    [
        ("", t!("Default"), Color::Default),
        ("red", t!("Red"), Color::Error),
        ("orange", t!("Orange"), Color::Warning),
        ("yellow", t!("Yellow"), Color::Modified),
        ("green", t!("Green"), Color::Success),
        ("blue", t!("Blue"), Color::Info),
    ]
}

fn icon_color(name: &str) -> Color {
    bookmark_colors()
        .into_iter()
        .find_map(|(color_name, _, color)| (color_name == name).then_some(color))
        .unwrap_or_default()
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
                color: bookmark.color,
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

    pub(crate) fn refresh(&mut self, cx: &mut Context<Self>) {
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
        let Some(item) = self.items.get(index).cloned() else {
            return;
        };
        let label = editor.read(cx).text(cx).trim().to_string();
        if label == item.label {
            return;
        }
        self.update_stored_bookmark(&item, cx, move |store, buffer, anchor, cx| {
            store.edit_bookmark(buffer, anchor, label, cx)
        });
    }

    pub(crate) fn set_item_color(&mut self, index: usize, color: &str, cx: &mut Context<Self>) {
        let Some(item) = self.items.get(index).cloned() else {
            return;
        };
        let color = color.to_string();
        self.update_stored_bookmark(&item, cx, move |store, buffer, anchor, cx| {
            store.set_bookmark_color(buffer, anchor, color, cx)
        });
    }

    /// The store tracks bookmarks by buffer, so a bookmark in a file that is not open yet needs
    /// the buffer opened (without a tab) before it can be changed.
    fn update_stored_bookmark(
        &mut self,
        item: &BookmarkItem,
        cx: &mut Context<Self>,
        update: impl FnOnce(
            &mut BookmarkStore,
            &Entity<Buffer>,
            text::Anchor,
            &mut Context<BookmarkStore>,
        ) + 'static,
    ) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let project = workspace.read(cx).project().clone();
        let bookmark_store = self.bookmark_store.clone();
        let row = item.row;
        let open_buffer =
            project.update(cx, |project, cx| project.open_local_buffer(&item.path, cx));
        cx.spawn(async move |_, cx| {
            let buffer = open_buffer.await?;
            bookmark_store.update(cx, |store, cx| {
                let anchor = buffer
                    .read(cx)
                    .text_snapshot()
                    .anchor_before(Point::new(row, 0));
                update(store, &buffer, anchor, cx);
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
                    .start_slot(
                        Icon::new(IconName::Bookmark)
                            .size(IconSize::Small)
                            .color(icon_color(&item.color)),
                    )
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
        let row = ListItem::new(("bookmark", index))
            .inset(true)
            .start_slot(
                Icon::new(IconName::Bookmark)
                    .size(IconSize::Small)
                    .color(icon_color(&item.color)),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_item(index, window, cx);
            }))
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
            );
        let panel = cx.entity().downgrade();
        let current_color = item.color.clone();
        Some(
            right_click_menu(("bookmark-menu", index))
                .menu(move |window, cx| {
                    let panel = panel.clone();
                    let current_color = current_color.clone();
                    ContextMenu::build(window, cx, move |mut menu, _, _| {
                        menu = menu.entry(t!("Rename"), None, {
                            let panel = panel.clone();
                            move |window, cx| {
                                panel
                                    .update(cx, |panel, cx| {
                                        panel.edit_item_label(index, window, cx)
                                    })
                                    .ok();
                            }
                        });
                        menu = menu.separator().header(t!("Set Color"));
                        for (name, label, _) in bookmark_colors() {
                            let panel = panel.clone();
                            menu = menu.toggleable_entry(
                                label,
                                name == current_color,
                                IconPosition::Start,
                                None,
                                move |_, cx| {
                                    panel
                                        .update(cx, |panel, cx| {
                                            panel.set_item_color(index, name, cx)
                                        })
                                        .ok();
                                },
                            );
                        }
                        menu
                    })
                })
                .trigger(move |_, _, _| row)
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
                    color: String::new(),
                }],
            ),
            (
                first.clone(),
                vec![
                    SerializedBookmark {
                        row: 1,
                        label: "start".into(),
                        color: String::new(),
                    },
                    SerializedBookmark {
                        row: 9,
                        label: String::new(),
                        color: String::new(),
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
                    label: "start".into(),
                    color: String::new()
                },
                BookmarkItem {
                    path: first,
                    row: 9,
                    label: String::new(),
                    color: String::new()
                },
                BookmarkItem {
                    path: second,
                    row: 3,
                    label: String::new(),
                    color: String::new()
                },
            ]
        );
    }
}
