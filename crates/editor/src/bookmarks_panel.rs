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

use crate::{EditBookmark, Editor};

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
    _subscription: Subscription,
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
        self.open_item_and(index, false, window, cx);
    }

    /// Opens the file at the bookmark and shows the editor's own label box under that line, so
    /// the label is edited in one place whether it comes from the gutter or from this panel.
    pub(crate) fn edit_item_label(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_item_and(index, true, window, cx);
    }

    fn open_item_and(
        &mut self,
        index: usize,
        edit_label: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
                        if edit_label {
                            editor.edit_bookmark(&EditBookmark, window, cx);
                        }
                    });
                }
            })
        })
        .detach_and_log_err(cx);
    }

    fn render_item(&self, index: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let item = self.items.get(index)?;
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
