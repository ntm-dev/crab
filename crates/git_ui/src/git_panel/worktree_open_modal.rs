use std::sync::Arc;

use gpui::{
    Action, App, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, SharedString, Task,
    WeakEntity,
};
use i18n::t;
use picker::{Picker, PickerDelegate};
use ui::{Icon, IconName, IconSize, ListItem, ListItemSpacing, prelude::*};
use workspace::{ModalView, Workspace};

/// Asks whether a worktree opens in this window or in a new one. It is a modal, shown where the
/// other pickers (indentation, language) are, so it does not sit on top of the Git panel's rows.
pub struct WorktreeOpenModal {
    picker: Entity<Picker<WorktreeOpenDelegate>>,
}

impl WorktreeOpenModal {
    pub(super) fn toggle(
        workspace: &mut Workspace,
        worktree_name: SharedString,
        open_in_current_window: Box<dyn Action>,
        open_in_new_window: Box<dyn Action>,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        workspace.toggle_modal(window, cx, move |window, cx| {
            let delegate = WorktreeOpenDelegate {
                modal: cx.entity().downgrade(),
                worktree_name,
                choices: vec![
                    (
                        t!("Open in Current Window"),
                        IconName::ExternalLinkIn,
                        open_in_current_window,
                    ),
                    (
                        t!("Open in New Window"),
                        IconName::ExternalLink,
                        open_in_new_window,
                    ),
                ],
                selected_index: 0,
            };
            // A picker is 46rem wide unless told otherwise, wider than this modal's frame, so
            // its rows (and their hover highlight) would stick out of it.
            let picker =
                cx.new(|cx| Picker::uniform_list(delegate, window, cx).initial_width(rems(34.)));
            Self { picker }
        });
    }
}

impl Render for WorktreeOpenModal {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        v_flex().w(rems(34.)).child(self.picker.clone())
    }
}

impl Focusable for WorktreeOpenModal {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.picker.focus_handle(cx)
    }
}

impl EventEmitter<DismissEvent> for WorktreeOpenModal {}
impl ModalView for WorktreeOpenModal {}

struct WorktreeOpenDelegate {
    modal: WeakEntity<WorktreeOpenModal>,
    worktree_name: SharedString,
    choices: Vec<(SharedString, IconName, Box<dyn Action>)>,
    selected_index: usize,
}

impl PickerDelegate for WorktreeOpenDelegate {
    type ListItem = ListItem;

    fn name() -> &'static str {
        "worktree open picker"
    }

    fn placeholder_text(&self, _window: &mut Window, _cx: &mut App) -> Arc<str> {
        t!("Open worktree \"{name}\" in…", name = self.worktree_name)
            .as_ref()
            .into()
    }

    fn match_count(&self) -> usize {
        self.choices.len()
    }

    fn selected_index(&self) -> usize {
        self.selected_index
    }

    fn set_selected_index(&mut self, ix: usize, _: &mut Window, _: &mut Context<Picker<Self>>) {
        self.selected_index = ix;
    }

    fn update_matches(
        &mut self,
        _query: String,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        Task::ready(())
    }

    fn confirm(&mut self, _: bool, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let action = self
            .choices
            .get(self.selected_index)
            .map(|(_, _, action)| action.boxed_clone());
        self.dismissed(window, cx);
        if let Some(action) = action {
            // After the modal is gone, so the action reaches the workspace and not the modal.
            cx.defer(move |cx| cx.dispatch_action(action.as_ref()));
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
        let (label, icon, _) = self.choices.get(ix)?;
        Some(
            ListItem::new(ix)
                .inset(true)
                .spacing(ListItemSpacing::Sparse)
                .toggle_state(selected)
                .child(
                    h_flex()
                        .gap_2()
                        .child(Icon::new(*icon).size(IconSize::Small).color(Color::Muted))
                        .child(Label::new(label.clone())),
                ),
        )
    }
}
