use std::{path::PathBuf, sync::Arc};

use gpui::{
    App, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, SharedString, Task, WeakEntity,
};
use i18n::t;
use picker::{Picker, PickerDelegate};
use ui::{Icon, IconName, IconSize, ListItem, ListItemSpacing, prelude::*};
use util::paths::PathExt as _;
use workspace::{ModalView, Workspace};

/// Asks which open folder a new terminal should start in.
pub struct TerminalFolderModal {
    picker: Entity<Picker<TerminalFolderDelegate>>,
}

type OnSelect = Box<dyn Fn(&mut Workspace, PathBuf, &mut Window, &mut Context<Workspace>)>;

impl TerminalFolderModal {
    pub(crate) fn toggle(
        workspace: &mut Workspace,
        folders: Vec<PathBuf>,
        default_folder: Option<PathBuf>,
        on_select: OnSelect,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        let workspace_handle = workspace.weak_handle();
        workspace.toggle_modal(window, cx, move |window, cx| {
            // The deepest folder wins, so that a nested folder is preferred
            // over the one containing it.
            let selected_index = default_folder
                .and_then(|default_folder| {
                    folders
                        .iter()
                        .enumerate()
                        .filter(|(_, folder)| default_folder.starts_with(folder))
                        .max_by_key(|(_, folder)| folder.components().count())
                        .map(|(index, _)| index)
                })
                .unwrap_or(0);
            let delegate = TerminalFolderDelegate {
                modal: cx.entity().downgrade(),
                workspace: workspace_handle,
                matches: (0..folders.len()).collect(),
                folders,
                selected_index,
                on_select,
            };
            // A picker is 46rem wide unless told otherwise, wider than this modal's frame, so
            // its rows (and their hover highlight) would stick out of it.
            let picker =
                cx.new(|cx| Picker::uniform_list(delegate, window, cx).initial_width(rems(34.)));
            Self { picker }
        });
    }
}

impl Render for TerminalFolderModal {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .debug_selector(|| "terminal-folder-modal".into())
            .w(rems(34.))
            .child(self.picker.clone())
    }
}

impl Focusable for TerminalFolderModal {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.picker.focus_handle(cx)
    }
}

impl EventEmitter<DismissEvent> for TerminalFolderModal {}
impl ModalView for TerminalFolderModal {}

pub struct TerminalFolderDelegate {
    modal: WeakEntity<TerminalFolderModal>,
    workspace: WeakEntity<Workspace>,
    folders: Vec<PathBuf>,
    matches: Vec<usize>,
    selected_index: usize,
    on_select: OnSelect,
}

impl PickerDelegate for TerminalFolderDelegate {
    type ListItem = ListItem;

    fn name() -> &'static str {
        "terminal folder picker"
    }

    fn placeholder_text(&self, _window: &mut Window, _cx: &mut App) -> Arc<str> {
        t!("Select a folder for the new terminal").as_ref().into()
    }

    fn match_count(&self) -> usize {
        self.matches.len()
    }

    fn selected_index(&self) -> usize {
        self.selected_index
    }

    fn set_selected_index(&mut self, ix: usize, _: &mut Window, _: &mut Context<Picker<Self>>) {
        self.selected_index = ix;
    }

    fn update_matches(
        &mut self,
        query: String,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        let query = query.to_lowercase();
        self.matches = self
            .folders
            .iter()
            .enumerate()
            .filter(|(_, folder)| folder.to_string_lossy().to_lowercase().contains(&query))
            .map(|(index, _)| index)
            .collect();
        self.selected_index = self
            .selected_index
            .min(self.matches.len().saturating_sub(1));
        Task::ready(())
    }

    fn confirm(&mut self, _: bool, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let folder = self
            .matches
            .get(self.selected_index)
            .and_then(|index| self.folders.get(*index))
            .cloned();
        self.dismissed(window, cx);
        if let Some(folder) = folder {
            self.workspace
                .update(cx, |workspace, cx| {
                    (self.on_select)(workspace, folder, window, cx)
                })
                .ok();
        }
    }

    fn dismissed(&mut self, _: &mut Window, cx: &mut Context<Picker<Self>>) {
        self.modal.update(cx, |_, cx| cx.emit(DismissEvent)).ok();
    }

    fn render_match(
        &self,
        ix: usize,
        selected: bool,
        _: &mut Window,
        _: &mut Context<Picker<Self>>,
    ) -> Option<Self::ListItem> {
        let folder = self.folders.get(*self.matches.get(ix)?)?;
        let name: SharedString = folder
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| folder.to_string_lossy().into_owned())
            .into();
        let path: SharedString = folder.compact().to_string_lossy().into_owned().into();
        Some(
            ListItem::new(ix)
                .inset(true)
                .spacing(ListItemSpacing::Sparse)
                .toggle_state(selected)
                .child(
                    h_flex()
                        .debug_selector(|| "terminal-folder-row".into())
                        .w_full()
                        .min_w_0()
                        .overflow_hidden()
                        .gap_2()
                        .child(
                            Icon::new(IconName::Folder)
                                .size(IconSize::Small)
                                .color(Color::Muted),
                        )
                        .child(div().flex_none().child(Label::new(name).single_line()))
                        // A long path is cut here, so the row does not grow past the modal.
                        .child(
                            div().w_0().flex_grow_1().overflow_hidden().child(
                                Label::new(path)
                                    .size(LabelSize::Small)
                                    .color(Color::Muted)
                                    .single_line()
                                    .truncate(),
                            ),
                        ),
                ),
        )
    }
}
