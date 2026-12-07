//! Quick-pick style modal for "Open With..." / "Reopen Editor With...",
//! shown at the same spot as the "Reopen with encoding..." picker.

use std::{path::PathBuf, sync::Arc};

use crab_actions::{OpenWith, OpenWithEditor};
use gpui::{
    App, AppContext, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, InteractiveElement,
    ParentElement, Render, Task, WeakEntity, Window,
};
use i18n::t;
use picker::{Picker, PickerDelegate};
use ui::{ListItem, ListItemSpacing, Toggleable, v_flex};
use workspace::{ModalView, Workspace};

pub struct OpenWithPicker {
    picker: Entity<Picker<OpenWithPickerDelegate>>,
}

impl OpenWithPicker {
    pub fn toggle(
        workspace: &mut Workspace,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        let editors = OpenWithEditor::available_for_path(&path);
        if editors.len() < 2 {
            return;
        }
        workspace.toggle_modal(window, cx, move |window, cx| {
            let delegate = OpenWithPickerDelegate {
                picker_modal: cx.entity().downgrade(),
                path,
                all_editors: editors.clone(),
                editors,
                selected_index: 0,
            };
            let picker = cx.new(|cx| Picker::uniform_list(delegate, window, cx));
            Self { picker }
        });
    }
}

impl Render for OpenWithPicker {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl gpui::IntoElement {
        v_flex()
            .key_context("OpenWithPicker")
            .child(self.picker.clone())
    }
}

impl Focusable for OpenWithPicker {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.picker.focus_handle(cx)
    }
}

impl EventEmitter<DismissEvent> for OpenWithPicker {}
impl ModalView for OpenWithPicker {}

struct OpenWithPickerDelegate {
    picker_modal: WeakEntity<OpenWithPicker>,
    path: PathBuf,
    all_editors: Vec<OpenWithEditor>,
    editors: Vec<OpenWithEditor>,
    selected_index: usize,
}

impl PickerDelegate for OpenWithPickerDelegate {
    type ListItem = ListItem;

    fn name() -> &'static str {
        "open with picker"
    }

    fn placeholder_text(&self, _window: &mut Window, _cx: &mut App) -> Arc<str> {
        let file_name = self
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        t!("Select editor for {file}", file = file_name)
            .as_ref()
            .into()
    }

    fn match_count(&self) -> usize {
        self.editors.len()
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
        self.editors = self
            .all_editors
            .iter()
            .copied()
            .filter(|editor| {
                workspace::open_with_editor_label(*editor)
                    .to_lowercase()
                    .contains(&query)
            })
            .collect();
        self.selected_index = self
            .selected_index
            .min(self.editors.len().saturating_sub(1));
        Task::ready(())
    }

    fn confirm(&mut self, _: bool, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        if let Some(editor) = self.editors.get(self.selected_index).copied() {
            let action = OpenWith {
                path: self.path.clone(),
                editor,
            };
            self.dismissed(window, cx);
            window.defer(cx, move |window, cx| {
                window.dispatch_action(Box::new(action), cx);
            });
        }
    }

    fn dismissed(&mut self, _: &mut Window, cx: &mut Context<Picker<Self>>) {
        self.picker_modal
            .update(cx, |_, cx| cx.emit(DismissEvent))
            .ok();
    }

    fn render_match(
        &self,
        ix: usize,
        selected: bool,
        _: &mut Window,
        _: &mut Context<Picker<Self>>,
    ) -> Option<Self::ListItem> {
        let editor = *self.editors.get(ix)?;
        Some(
            ListItem::new(ix)
                .inset(true)
                .spacing(ListItemSpacing::Sparse)
                .toggle_state(selected)
                .child(ui::Label::new(workspace::open_with_editor_label(editor))),
        )
    }
}
