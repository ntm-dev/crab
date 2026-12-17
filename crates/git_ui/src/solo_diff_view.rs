use crate::{git_panel::GitStatusEntry, git_panel_settings::GitPanelSettings, git_status_icon};
use anyhow::{Context as _, Result};
use buffer_diff::DiffHunkSecondaryStatus;
use editor::{
    DiffStyleControls, Direction, Editor, EditorEvent, EditorSettings, SplittableEditor,
    ToggleSplitDiff,
    actions::{GoToHunk, GoToPreviousHunk},
    file_status_label_color,
};
use git::{
    Commit, Restore, StageAndNext, StageFile, ToggleStaged, UnstageAndNext, UnstageFile,
    repository::RepoPath, status::StageStatus,
};
use gpui::{
    Action, App, AppContext as _, Context, Empty, Entity, EntityId, EventEmitter, FocusHandle,
    Focusable, HighlightStyle, IntoElement, Render, Subscription, Task, WeakEntity, Window,
};
use search::BufferSearchBar;
use i18n::t;
use language::{Anchor, Buffer, HighlightedText, OffsetRangeExt as _, Point};
use multi_buffer::{MultiBuffer, PathKey, excerpt_context_lines};
use project::{
    Project, ProjectPath,
    git_store::{Repository, RepositoryId},
};
use settings::{Settings, SettingsStore, StatusStyle};
use std::{
    any::{Any, TypeId},
    ops::Range,
    sync::Arc,
};
use ui::{DiffStat, Divider, Tooltip, prelude::*};
use util::paths::{PathExt as _, PathStyle};
use workspace::{
    Item, ItemHandle, ItemNavHistory, ToolbarItemEvent, ToolbarItemLocation, ToolbarItemView,
    Workspace,
    item::{ItemEvent, SaveOptions},
    notifications::NotifyTaskExt,
    searchable::SearchableItemHandle,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SoloDiffMode {
    Auto,
    Unstaged,
    Staged,
}

pub struct SoloDiffView {
    deleted: bool,
    mode: SoloDiffMode,
    repository: Entity<Repository>,
    repository_id: RepositoryId,
    repo_path: RepoPath,
    buffer: Entity<Buffer>,
    file_buffer: Entity<Buffer>,
    diff: Entity<buffer_diff::BufferDiff>,
    editor: Entity<SplittableEditor>,
    workspace: WeakEntity<Workspace>,
    showing_full_file: bool,
    /// One search bar per side, like VS Code: the old text and the new text are searched
    /// separately, each with its own query and its own matches.
    left_search: Entity<BufferSearchBar>,
    right_search: Entity<BufferSearchBar>,
    /// The old-side editor `left_search` is attached to; it is replaced when the view is
    /// split again.
    left_search_editor: Option<EntityId>,
    /// The old-side editor and base text buffer the old-side blame was started for.
    old_side_blame_key: Option<crate::old_side_blame::OldSideBlameKey>,
    _old_side_blame_task: Task<()>,
    _settings_subscription: Subscription,
    _search_subscriptions: Vec<Subscription>,
}

impl SoloDiffView {
    pub fn open_or_focus(
        entry: GitStatusEntry,
        mode: SoloDiffMode,
        repository: Entity<Repository>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Entity<Self>>> {
        let Some(workspace_entity) = workspace.upgrade() else {
            return Task::ready(Err(anyhow::anyhow!("workspace was dropped")));
        };

        let existing = workspace_entity
            .read(cx)
            .items_of_type::<SoloDiffView>(cx)
            .find(|item| item.read(cx).matches(&repository, &entry.repo_path, mode, cx));
        if let Some(existing) = existing {
            workspace_entity.update(cx, |workspace, cx| {
                workspace.activate_item(&existing, true, true, window, cx);
            });
            existing.focus_handle(cx).focus(window, cx);
            return Task::ready(Ok(existing));
        }

        let Some(project_path) = repository
            .read(cx)
            .repo_path_to_project_path(&entry.repo_path, cx)
        else {
            return Task::ready(Err(anyhow::anyhow!(
                "could not resolve repository path {:?}",
                entry.repo_path
            )));
        };

        let project = workspace_entity.read(cx).project().clone();
        let repo_path = entry.repo_path;
        let is_deleted = entry.status.is_deleted();
        let staged_only = match mode {
            SoloDiffMode::Staged => true,
            SoloDiffMode::Unstaged => false,
            SoloDiffMode::Auto => {
                entry.status.staging().has_staged()
                    && !entry.status.staging().has_unstaged()
                    && !is_deleted
            }
        };
        let unstaged_only = mode == SoloDiffMode::Unstaged && !is_deleted;
        window.spawn(cx, async move |cx| {
            let file_buffer = project
                .update(cx, |project, cx| {
                    project.open_buffer(project_path.clone(), cx)
                })
                .await?;
            let (buffer, diff) = if staged_only {
                let (diff, index_buffer) = project
                    .update(cx, |project, cx| {
                        project.open_staged_diff(file_buffer.clone(), cx)
                    })
                    .await?;
                (index_buffer, diff)
            } else if unstaged_only {
                let diff = project
                    .update(cx, |project, cx| {
                        project.open_unstaged_diff(file_buffer.clone(), cx)
                    })
                    .await?;
                (file_buffer.clone(), diff)
            } else {
                let diff = project
                    .update(cx, |project, cx| {
                        project.open_uncommitted_diff(file_buffer.clone(), cx)
                    })
                    .await?;
                (file_buffer.clone(), diff)
            };
            let buffer = if is_deleted {
                diff.read_with(cx, |diff, _| diff.base_text_buffer().clone())
            } else {
                buffer
            };
            let resolved_mode = if staged_only {
                SoloDiffMode::Staged
            } else if unstaged_only {
                SoloDiffMode::Unstaged
            } else {
                mode
            };

            workspace_entity.update_in(cx, |workspace, window, cx| {
                let workspace_handle = cx.entity();
                let view = cx.new(|cx| {
                    Self::new(
                        project,
                        resolved_mode,
                        is_deleted,
                        repository,
                        repo_path,
                        buffer,
                        file_buffer,
                        diff,
                        workspace_handle,
                        window,
                        cx,
                    )
                });

                let pane = workspace.active_pane().clone();
                let view_id = view.entity_id();
                let index = pane.update(cx, |pane, cx| {
                    pane.replace_preview_item_id(view_id, window, cx)
                });
                workspace.add_item_to_active_pane(Box::new(view.clone()), index, true, window, cx);
                view
            })
        })
    }

    fn new(
        project: Entity<Project>,
        mode: SoloDiffMode,
        deleted: bool,
        repository: Entity<Repository>,
        repo_path: RepoPath,
        buffer: Entity<Buffer>,
        file_buffer: Entity<Buffer>,
        diff: Entity<buffer_diff::BufferDiff>,
        workspace: Entity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let repository_id = repository.read(cx).id;
        let showing_full_file = EditorSettings::get_global(cx).file_diff.show_full_file;
        let multibuffer = cx.new(|cx| {
            if deleted {
                MultiBuffer::singleton(buffer.clone(), cx)
            } else {
                Self::build_multibuffer(buffer.clone(), diff.clone(), showing_full_file, cx)
            }
        });
        let editor = cx.new(|cx| {
            let editor = SplittableEditor::new(
                EditorSettings::get_global(cx).diff_view_style,
                multibuffer,
                project.clone(),
                workspace.clone(),
                window,
                cx,
            );
            editor.rhs_editor().update(cx, |editor, cx| {
                editor.set_should_serialize(false, cx);
                if deleted {
                    editor.set_read_only(true);
                    return;
                }
                if mode == SoloDiffMode::Staged {
                    editor.set_read_only(true);
                }
                editor.set_allow_git_diff_scrollbar_markers(showing_full_file, cx);
                let snapshot = editor.snapshot(window, cx);
                editor.go_to_hunk_before_or_after_position(
                    &snapshot,
                    language::Point::new(0, 0),
                    Direction::Next,
                    true,
                    window,
                    cx,
                );
            });
            editor
        });

        let mut previous_diff_view_style = EditorSettings::get_global(cx).diff_view_style;
        let settings_subscription =
            cx.observe_global_in::<SettingsStore>(window, move |this, window, cx| {
                let diff_view_style = EditorSettings::get_global(cx).diff_view_style;
                if diff_view_style != previous_diff_view_style {
                    this.editor.update(cx, |editor, cx| {
                        if editor.diff_view_style() != diff_view_style {
                            editor.toggle_split(&ToggleSplitDiff, window, cx);
                        }
                    });
                    previous_diff_view_style = diff_view_style;
                    cx.notify();
                }
            });

        let languages = project.read(cx).languages().clone();
        let left_search = cx.new(|cx| BufferSearchBar::new(Some(languages.clone()), window, cx));
        let right_search = cx.new(|cx| BufferSearchBar::new(Some(languages), window, cx));
        let rhs_editor = editor.read(cx).rhs_editor().clone();
        right_search.update(cx, |bar, cx| {
            bar.set_active_pane_item(Some(&rhs_editor), window, cx);
        });
        let search_subscriptions = vec![
            cx.observe(&left_search, |_, _, cx| cx.notify()),
            cx.observe(&right_search, |_, _, cx| cx.notify()),
        ];

        Self {
            deleted,
            mode,
            repository,
            repository_id,
            repo_path,
            buffer,
            file_buffer,
            diff,
            editor,
            workspace: workspace.downgrade(),
            showing_full_file,
            left_search,
            right_search,
            left_search_editor: None,
            old_side_blame_key: None,
            _old_side_blame_task: Task::ready(()),
            _settings_subscription: settings_subscription,
            _search_subscriptions: search_subscriptions,
        }
    }

    /// Points the old-side search bar at the current old-side editor, if there is one.
    fn attach_left_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let lhs = self.editor.read(cx).lhs_editor().cloned();
        let id = lhs.as_ref().map(|editor| editor.entity_id());
        if id == self.left_search_editor {
            return;
        }
        self.left_search_editor = id;
        // The bar keeps its query and stays open: it is only pointed at the new editor.
        self.left_search.update(cx, |bar, cx| {
            bar.set_active_pane_item(
                lhs.as_ref().map(|editor| editor as &dyn ItemHandle),
                window,
                cx,
            );
        });
    }

    /// Blames the old side, so that clicking a line there shows the commit that introduced it.
    /// The base is HEAD or the index, so the base text is blamed as it is. It is done again when
    /// the old-side editor is replaced or the base text changes.
    fn attach_old_side_blame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.deleted {
            return;
        }
        let Some(old_side) = self.editor.read(cx).lhs_editor().cloned() else {
            return;
        };
        let base_buffer = self.diff.read(cx).base_text_buffer().clone();
        let key = crate::old_side_blame::OldSideBlameKey::new(
            old_side.entity_id(),
            [&base_buffer],
            cx,
        );
        if self.old_side_blame_key.as_ref() == Some(&key) {
            return;
        }
        self.old_side_blame_key = Some(key);
        let Some(project) = self
            .workspace
            .upgrade()
            .map(|workspace| workspace.read(cx).project().clone())
        else {
            return;
        };
        self._old_side_blame_task = crate::old_side_blame::attach_old_side_blame(
            &self.editor,
            project,
            self.repository.clone(),
            vec![crate::old_side_blame::OldSideBlameRequest {
                base_buffer,
                path: self.repo_path.clone(),
                revision: crate::old_side_blame::OldSideRevision::Contents,
            }],
            window,
            cx,
        );
    }

    /// The search bar of the side the user is working on: the one whose query has the focus,
    /// otherwise the one of the editor that was focused last.
    fn active_search_bar(&self, window: &Window, cx: &App) -> &Entity<BufferSearchBar> {
        let editor = self.editor.read(cx);
        let is_split = editor.lhs_editor().is_some();
        if is_split && self.left_search.focus_handle(cx).contains_focused(window, cx) {
            return &self.left_search;
        }
        if self.right_search.focus_handle(cx).contains_focused(window, cx) {
            return &self.right_search;
        }
        let old_side_focused = editor
            .lhs_editor()
            .is_some_and(|lhs| lhs == editor.focused_editor());
        if old_side_focused {
            &self.left_search
        } else {
            &self.right_search
        }
    }

    /// Goes to the next or previous match of the open search bar of the active side.
    fn select_match(
        &mut self,
        direction: workspace::searchable::Direction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let bar = self.active_search_bar(window, cx).clone();
        if bar.read(cx).is_dismissed() {
            cx.propagate();
            return;
        }
        bar.update(cx, |bar, cx| bar.select_match(direction, 1, window, cx));
    }

    /// Opens the search bar of the side that has the cursor.
    fn deploy_search(
        &mut self,
        action: &crab_actions::buffer_search::Deploy,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.attach_left_search(window, cx);
        let bar = self.active_search_bar(window, cx).clone();
        bar.update(cx, |bar, cx| {
            if bar.is_dismissed() {
                bar.deploy(action, None, window, cx);
            } else {
                // Already open: Cmd+F again focuses the query, like in an editor.
                window.focus(&bar.focus_handle(cx), cx);
            }
        });
    }

    fn build_multibuffer(
        buffer: Entity<Buffer>,
        diff: Entity<buffer_diff::BufferDiff>,
        showing_full_file: bool,
        cx: &mut Context<MultiBuffer>,
    ) -> MultiBuffer {
        let (ranges, context_line_count) =
            Self::excerpt_ranges(&buffer, &diff, showing_full_file, cx);

        let mut multibuffer = MultiBuffer::without_headers(buffer.read(cx).capability());
        multibuffer.set_excerpts_for_buffer(buffer, ranges, context_line_count, cx);
        multibuffer.add_diff(diff, cx);
        multibuffer
    }

    fn excerpt_ranges(
        buffer: &Entity<Buffer>,
        diff: &Entity<buffer_diff::BufferDiff>,
        showing_full_file: bool,
        cx: &App,
    ) -> (Vec<Range<Point>>, u32) {
        if showing_full_file {
            (vec![Point::zero()..buffer.read(cx).max_point()], 0)
        } else {
            (
                Self::hunk_ranges(buffer, diff, cx),
                excerpt_context_lines(cx),
            )
        }
    }

    fn hunk_ranges(
        buffer: &Entity<Buffer>,
        diff: &Entity<buffer_diff::BufferDiff>,
        cx: &App,
    ) -> Vec<Range<Point>> {
        let buffer = buffer.read(cx);
        diff.read(cx)
            .snapshot(cx)
            .hunks_intersecting_range(
                Anchor::min_for_buffer(buffer.remote_id())
                    ..Anchor::max_for_buffer(buffer.remote_id()),
                buffer,
            )
            .map(|diff_hunk| diff_hunk.buffer_range.to_point(buffer))
            .collect()
    }

    fn set_showing_full_file(&mut self, showing_full_file: bool, cx: &mut Context<Self>) {
        if self.showing_full_file == showing_full_file {
            return;
        }

        let (ranges, context_line_count) =
            Self::excerpt_ranges(&self.buffer, &self.diff, showing_full_file, cx);

        self.editor.update(cx, |editor, cx| {
            let path = PathKey::for_buffer(&self.buffer, cx);
            editor.remove_excerpts_for_path(path.clone(), cx);
            editor.update_excerpts_for_path(
                path,
                self.buffer.clone(),
                ranges,
                context_line_count,
                self.diff.clone(),
                cx,
            );
            editor.rhs_editor().update(cx, |editor, cx| {
                editor.set_allow_git_diff_scrollbar_markers(showing_full_file, cx);
            });
        });

        self.showing_full_file = showing_full_file;
        cx.notify();
    }

    fn matches(
        &self,
        repository: &Entity<Repository>,
        repo_path: &RepoPath,
        mode: SoloDiffMode,
        cx: &App,
    ) -> bool {
        self.repository_id == repository.read(cx).id
            && &self.repo_path == repo_path
            && (mode == SoloDiffMode::Auto || self.mode == mode)
    }

    fn button_states(&self, cx: &App) -> SoloDiffButtonStates {
        let prev_next = self.editor.read(cx).has_diff_hunks(cx);
        let editor = self.editor.read(cx).rhs_editor().read(cx);
        let multibuffer = editor.buffer().read(cx);
        let snapshot = multibuffer.snapshot(cx);
        let mut selection = true;

        let mut ranges = editor
            .selections
            .disjoint_anchor_ranges()
            .collect::<Vec<_>>();
        if !ranges.iter().any(|range| range.start != range.end) {
            selection = false;
            let anchor = editor.selections.newest_anchor().head();
            if let Some((_, excerpt_range)) = snapshot.excerpt_containing(anchor..anchor)
                && let Some(range) = snapshot
                    .anchor_in_buffer(excerpt_range.context.start)
                    .zip(snapshot.anchor_in_buffer(excerpt_range.context.end))
                    .map(|(start, end)| start..end)
            {
                ranges = vec![range];
            } else {
                ranges = Vec::new();
            }
        }

        let mut stage = false;
        let mut unstage = false;
        for hunk in editor.diff_hunks_in_ranges(&ranges, &snapshot) {
            match hunk.status.secondary {
                DiffHunkSecondaryStatus::HasSecondaryHunk
                | DiffHunkSecondaryStatus::SecondaryHunkAdditionPending => {
                    stage = true;
                }
                DiffHunkSecondaryStatus::OverlapsWithSecondaryHunk => {
                    stage = true;
                    unstage = true;
                }
                DiffHunkSecondaryStatus::NoSecondaryHunk
                | DiffHunkSecondaryStatus::SecondaryHunkRemovalPending => {
                    unstage = true;
                }
            }
        }

        let stage_status = self
            .repository
            .read(cx)
            .status_for_path(&self.repo_path)
            .map(|entry| entry.status.staging())
            .unwrap_or(StageStatus::Unstaged);

        SoloDiffButtonStates {
            stage,
            unstage,
            restore: stage || unstage,
            prev_next,
            selection,
            stage_file: stage_status.has_unstaged(),
            unstage_file: stage_status.has_staged(),
        }
    }

    fn dispatch_action(&self, action: &dyn Action, window: &mut Window, cx: &mut App) {
        self.focus_handle(cx).focus(window, cx);
        let action = action.boxed_clone();
        cx.defer(move |cx| {
            cx.dispatch_action(action.as_ref());
        });
    }

    fn change_file_stage(&self, stage: bool, window: &mut Window, cx: &mut Context<Self>) {
        let repository = self.repository.clone();
        let repo_path = self.repo_path.clone();
        let workspace = self.workspace.clone();
        let task = cx.spawn(async move |_, cx| {
            repository
                .update(cx, |repository, cx| {
                    if stage {
                        repository.stage_entries(vec![repo_path], cx)
                    } else {
                        repository.unstage_entries(vec![repo_path], cx)
                    }
                })
                .await
                .with_context(|| {
                    if stage {
                        t!("failed to stage file")
                    } else {
                        t!("failed to unstage file")
                    }
                })
        });
        task.detach_and_notify_err(workspace, window, cx);
    }
}

impl SoloDiffView {
    pub fn repo_path(&self) -> &RepoPath {
        &self.repo_path
    }
}

impl EventEmitter<EditorEvent> for SoloDiffView {}

impl Focusable for SoloDiffView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl Item for SoloDiffView {
    type Event = EditorEvent;

    fn tab_icon(&self, _window: &Window, cx: &App) -> Option<Icon> {
        if self.deleted {
            let icon = file_icons::FileIcons::get_icon(self.repo_path.as_std_path(), cx)
                .map(Icon::from_path)
                .unwrap_or_else(|| Icon::new(IconName::File));
            return Some(icon.color(Color::Muted));
        }
        Some(Icon::new(IconName::Diff).color(Color::Muted))
    }

    fn tab_content(
        &self,
        params: workspace::item::TabContentParams,
        _window: &Window,
        cx: &App,
    ) -> gpui::AnyElement {
        let text = self.tab_content_text(params.detail.unwrap_or_default(), cx);
        let locked = self.deleted || self.mode == SoloDiffMode::Staged;
        h_flex()
            .gap_1()
            .child(
                Label::new(text).single_line().color(if self.deleted {
                    Color::Deleted
                } else {
                    params.text_color()
                }),
            )
            .when(locked, |this| {
                this.child(
                    Icon::new(IconName::Lock)
                        .size(IconSize::XSmall)
                        .color(Color::Muted),
                )
            })
            .into_any_element()
    }

    fn tab_content_text(&self, _detail: usize, cx: &App) -> SharedString {
        let name = self
            .file_buffer
            .read(cx)
            .file()
            .and_then(|file| {
                Some(
                    file.full_path(cx)
                        .file_name()?
                        .to_string_lossy()
                        .to_string(),
                )
            })
            .unwrap_or_else(|| {
                self.repo_path
                    .as_ref()
                    .display(PathStyle::local())
                    .into_owned()
            });
        let suffix = self
            .repository
            .read(cx)
            .status_for_path(&self.repo_path)
            .map(|entry| {
                if entry.status.is_deleted() {
                    t!("Deleted")
                } else if self.mode == SoloDiffMode::Staged {
                    t!("Index")
                } else if self.mode == SoloDiffMode::Unstaged
                    || entry.status.staging().has_unstaged()
                {
                    t!("Working Tree")
                } else {
                    t!("Index")
                }
            });
        match suffix {
            Some(suffix) => format!("{name} ({suffix})").into(),
            None => name.into(),
        }
    }

    fn tab_tooltip_text(&self, cx: &App) -> Option<SharedString> {
        Some(
            self.file_buffer
                .read(cx)
                .file()
                .map(|file| file.full_path(cx).compact().to_string_lossy().into_owned())
                .unwrap_or_else(|| {
                    self.repo_path
                        .as_ref()
                        .display(PathStyle::local())
                        .into_owned()
                })
                .into(),
        )
    }

    fn to_item_events(event: &EditorEvent, f: &mut dyn FnMut(ItemEvent)) {
        Editor::to_item_events(event, f)
    }

    fn deactivated(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.deactivated(window, cx);
    }

    fn text_compare_has_changes(&self, cx: &App) -> Option<bool> {
        Some(self.editor.read(cx).has_diff_hunks(cx))
    }

    fn act_as_type<'a>(
        &'a self,
        type_id: TypeId,
        self_handle: &'a Entity<Self>,
        cx: &'a App,
    ) -> Option<gpui::AnyEntity> {
        if type_id == TypeId::of::<Self>() {
            Some(self_handle.clone().into())
        } else if type_id == TypeId::of::<SplittableEditor>() {
            None
        } else {
            self.editor.act_as_type(type_id, cx)
        }
    }

    fn as_searchable(&self, _: &Entity<Self>, _: &App) -> Option<Box<dyn SearchableItemHandle>> {
        Some(Box::new(self.editor.clone()))
    }

    fn for_each_project_item(
        &self,
        cx: &App,
        f: &mut dyn FnMut(gpui::EntityId, &dyn project::ProjectItem),
    ) {
        self.editor.for_each_project_item(cx, f)
    }

    fn active_project_path(&self, cx: &App) -> Option<ProjectPath> {
        self.editor.read(cx).active_project_path(cx)
    }

    fn set_nav_history(
        &mut self,
        nav_history: ItemNavHistory,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editor.update(cx, |editor, cx| {
            editor.rhs_editor().update(cx, |editor, _| {
                editor.set_nav_history(Some(nav_history));
            })
        });
    }

    fn navigate(
        &mut self,
        data: Arc<dyn Any + Send>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.editor.update(cx, |editor, cx| {
            editor
                .rhs_editor()
                .update(cx, |editor, cx| editor.navigate(data, window, cx))
        })
    }

    fn breadcrumb_location(&self, _: &App) -> ToolbarItemLocation {
        ToolbarItemLocation::PrimaryLeft
    }

    fn breadcrumbs(&self, cx: &App) -> Option<(Vec<HighlightedText>, Option<gpui::Font>)> {
        let text: SharedString = self
            .repo_path
            .as_ref()
            .display(PathStyle::local())
            .into_owned()
            .into();

        // When the git panel is set to convey status via label color rather
        // than an icon, tint the whole path like multibuffer headers do.
        let mut highlights = Vec::new();
        if GitPanelSettings::get_global(cx).status_style == StatusStyle::LabelColor
            && let Some(status) = self
                .repository
                .read(cx)
                .status_for_path(&self.repo_path)
                .map(|entry| entry.status)
        {
            highlights.push((
                0..text.len(),
                HighlightStyle::color(file_status_label_color(Some(status)).color(cx)),
            ));
        }

        Some((
            vec![HighlightedText { text, highlights }],
            Some(
                theme_settings::ThemeSettings::get_global(cx)
                    .buffer_font
                    .clone(),
            ),
        ))
    }

    fn added_to_workspace(
        &mut self,
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editor.update(cx, |editor, cx| {
            editor.rhs_editor().update(cx, |editor, cx| {
                editor.added_to_workspace(workspace, window, cx)
            })
        });
    }

    fn can_save(&self, cx: &App) -> bool {
        self.editor.read(cx).rhs_editor().read(cx).can_save(cx)
    }

    fn save(
        &mut self,
        options: SaveOptions,
        project: Entity<Project>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        self.editor.save(options, project, window, cx)
    }
}

impl Render for SoloDiffView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.attach_left_search(window, cx);
        self.attach_old_side_blame(window, cx);
        let is_split = self.editor.read(cx).lhs_editor().is_some();
        let left_open = is_split && !self.left_search.read(cx).is_dismissed();
        let right_open = !self.right_search.read(cx).is_dismissed();
        let colors = cx.theme().colors();

        v_flex()
            .size_full()
            // The search bar of the pane toolbar is not used here: each side has its own.
            .on_action(cx.listener(|this, action: &crab_actions::buffer_search::Deploy, window, cx| {
                this.deploy_search(action, window, cx);
            }))
            .on_action(cx.listener(|this, _: &search::SelectNextMatch, window, cx| {
                this.select_match(workspace::searchable::Direction::Next, window, cx);
            }))
            .on_action(cx.listener(|this, _: &search::SelectPreviousMatch, window, cx| {
                this.select_match(workspace::searchable::Direction::Prev, window, cx);
            }))
            .when(left_open || right_open, |this| {
                this.child(
                    h_flex()
                        .w_full()
                        .flex_none()
                        .bg(colors.toolbar_background)
                        .border_b_1()
                        .border_color(colors.border_variant)
                        .child(
                            div()
                                .when(is_split, |this| this.w_1_2())
                                .when(!is_split, |this| this.w_full())
                                .min_w_0()
                                .px_2()
                                .py_1()
                                .when(is_split && left_open, |this| {
                                    this.child(self.left_search.clone())
                                })
                                .when(!is_split && right_open, |this| {
                                    this.child(self.right_search.clone())
                                }),
                        )
                        .when(is_split, |this| {
                            this.child(
                                div()
                                    .w_1_2()
                                    .min_w_0()
                                    .px_2()
                                    .py_1()
                                    .when(right_open, |this| this.child(self.right_search.clone())),
                            )
                        }),
                )
            })
            .child(div().flex_1().min_h_0().w_full().child(self.editor.clone()))
    }
}

pub struct SoloDiffStyleToolbar {
    solo_diff: Option<WeakEntity<SoloDiffView>>,
}

pub struct SoloDiffGitToolbar {
    solo_diff: Option<WeakEntity<SoloDiffView>>,
}

impl SoloDiffStyleToolbar {
    pub fn new(_: &mut Context<Self>) -> Self {
        Self { solo_diff: None }
    }

    fn solo_diff(&self) -> Option<Entity<SoloDiffView>> {
        self.solo_diff.as_ref()?.upgrade()
    }

    fn toggle_showing_full_file(&mut self, cx: &mut Context<Self>) {
        if let Some(solo_diff) = self.solo_diff() {
            solo_diff.update(cx, |solo_diff, cx| {
                solo_diff.set_showing_full_file(!solo_diff.showing_full_file, cx);
            });
        }
    }
}

impl EventEmitter<ToolbarItemEvent> for SoloDiffStyleToolbar {}

impl ToolbarItemView for SoloDiffStyleToolbar {
    fn set_active_pane_item(
        &mut self,
        active_pane_item: Option<&dyn ItemHandle>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> ToolbarItemLocation {
        self.solo_diff = active_pane_item
            .and_then(|item| item.act_as::<SoloDiffView>(cx))
            .map(|entity| entity.downgrade());
        if self.solo_diff.is_some() {
            ToolbarItemLocation::PrimaryLeft
        } else {
            ToolbarItemLocation::Hidden
        }
    }
}

impl Render for SoloDiffStyleToolbar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(solo_diff) = self.solo_diff() else {
            return Empty.into_any_element();
        };

        let (editor_entity, showing_full_file, status) = {
            let solo_diff = solo_diff.read(cx);
            (
                solo_diff.editor.clone(),
                solo_diff.showing_full_file,
                solo_diff
                    .repository
                    .read(cx)
                    .status_for_path(&solo_diff.repo_path)
                    .map(|entry| entry.status),
            )
        };

        let show_status_icon =
            GitPanelSettings::get_global(cx).status_style != StatusStyle::LabelColor;

        let (expand_icon, expand_tooltip) = if showing_full_file {
            (IconName::ChevronDownUp, t!("Show Changes Only"))
        } else {
            (IconName::ChevronUpDown, t!("Show Full File"))
        };

        h_flex()
            .pl_0p5()
            .gap_1()
            .child(
                IconButton::new("solo-diff-toggle-excerpts", expand_icon)
                    .icon_size(IconSize::Small)
                    .tooltip(Tooltip::text(expand_tooltip))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.toggle_showing_full_file(cx);
                    })),
            )
            .child(DiffStyleControls::new(editor_entity))
            .child(Divider::vertical().mr_1())
            .when_some(
                show_status_icon.then_some(status).flatten(),
                |this, status| this.child(git_status_icon(status)),
            )
            .into_any_element()
    }
}

impl SoloDiffGitToolbar {
    pub fn new(_: &mut Context<Self>) -> Self {
        Self { solo_diff: None }
    }

    fn solo_diff(&self) -> Option<Entity<SoloDiffView>> {
        self.solo_diff.as_ref()?.upgrade()
    }

    fn dispatch_action(&self, action: &dyn Action, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(solo_diff) = self.solo_diff() {
            solo_diff.update(cx, |solo_diff, cx| {
                solo_diff.dispatch_action(action, window, cx);
            });
        }
    }

    fn stage_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(solo_diff) = self.solo_diff() {
            solo_diff.update(cx, |solo_diff, cx| {
                solo_diff.change_file_stage(true, window, cx);
            });
        }
    }

    fn unstage_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(solo_diff) = self.solo_diff() {
            solo_diff.update(cx, |solo_diff, cx| {
                solo_diff.change_file_stage(false, window, cx);
            });
        }
    }
}

impl EventEmitter<ToolbarItemEvent> for SoloDiffGitToolbar {}

impl ToolbarItemView for SoloDiffGitToolbar {
    fn set_active_pane_item(
        &mut self,
        active_pane_item: Option<&dyn ItemHandle>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> ToolbarItemLocation {
        self.solo_diff = active_pane_item
            .and_then(|item| item.act_as::<SoloDiffView>(cx))
            .map(|entity| entity.downgrade());
        if self.solo_diff.is_some() {
            ToolbarItemLocation::PrimaryRight
        } else {
            ToolbarItemLocation::Hidden
        }
    }
}

struct SoloDiffButtonStates {
    stage: bool,
    unstage: bool,
    restore: bool,
    prev_next: bool,
    selection: bool,
    stage_file: bool,
    unstage_file: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use multi_buffer::MultiBufferRow;

    #[gpui::test]
    fn test_changes_only_multibuffer_has_one_buffer_and_expand_controls(cx: &mut TestAppContext) {
        let base_text = (0..20)
            .map(|line| format!("line {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        let current_text = base_text.replace("line 10", "changed line 10");
        let buffer = cx.new(|cx| Buffer::local(current_text, cx));
        let diff = cx.new(|cx| {
            buffer_diff::BufferDiff::new_with_base_text(
                &base_text,
                &buffer.read(cx).text_snapshot(),
                cx,
            )
        });
        let multibuffer = cx.new(|cx| SoloDiffView::build_multibuffer(buffer, diff, false, cx));

        let (is_singleton, buffer_count, has_expand_controls) =
            multibuffer.update(cx, |multibuffer, cx| {
                (
                    multibuffer.is_singleton(),
                    multibuffer.snapshot(cx).all_buffer_ids().count(),
                    multibuffer
                        .snapshot(cx)
                        .row_infos(MultiBufferRow(0))
                        .any(|row| row.expand_info.is_some()),
                )
            });

        assert!(!is_singleton);
        assert_eq!(buffer_count, 1);
        assert!(has_expand_controls);
    }

    struct SplitHost(Entity<SplittableEditor>);

    impl Render for SplitHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.0.clone())
        }
    }

    /// A modified file opens with the old text on the left and the new text on the right, and
    /// falls back to the unified view when the editor is too narrow, like VS Code does.
    #[gpui::test]
    async fn test_modified_file_is_split_when_wide_and_unified_when_narrow(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
        });
        let fs = fs::FakeFs::new(cx.executor());
        let project = Project::test(fs as Arc<dyn fs::Fs>, [], cx).await;
        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace = multi_workspace.read_with(cx, |mw, _| mw.workspace().clone());

        let base_text = "one\ntwo\nthree\n";
        let buffer = cx.new(|cx| Buffer::local("one\nTWO\nthree\n", cx));
        let diff = cx.new(|cx| {
            buffer_diff::BufferDiff::new_with_base_text(
                base_text,
                &buffer.read(cx).text_snapshot(),
                cx,
            )
        });
        let multibuffer = cx.new(|cx| SoloDiffView::build_multibuffer(buffer, diff, false, cx));
        let (host, cx) = cx.add_window_view(|window, cx| {
            let editor = cx.new(|cx| {
                SplittableEditor::new(
                    EditorSettings::get_global(cx).diff_view_style,
                    multibuffer,
                    project.clone(),
                    workspace,
                    window,
                    cx,
                )
            });
            SplitHost(editor)
        });
        let editor = host.read_with(cx, |host, _| host.0.clone());

        cx.simulate_resize(gpui::size(px(3000.), px(800.)));
        cx.run_until_parked();
        cx.simulate_resize(gpui::size(px(3000.), px(800.)));
        cx.run_until_parked();
        let (is_split, lhs_text, rhs_text) = editor.read_with(cx, |editor, cx| {
            let text = |editor: &Entity<Editor>| editor.read(cx).text(cx);
            (
                editor.is_split(),
                editor.lhs_editor().map(text),
                text(editor.rhs_editor()),
            )
        });
        assert!(is_split, "a wide editor shows the old and new text side by side");
        assert_eq!(lhs_text.as_deref(), Some("one\ntwo\nthree\n"));
        assert_eq!(rhs_text, "one\nTWO\nthree\n");

        cx.simulate_resize(gpui::size(px(300.), px(800.)));
        cx.run_until_parked();
        cx.simulate_resize(gpui::size(px(300.), px(800.)));
        cx.run_until_parked();
        let is_split = editor.read_with(cx, |editor, _| editor.is_split());
        assert!(!is_split, "a narrow editor shows the unified view");
    }

    /// Clicking an unchanged line of the new side in the diff view shows its blame, like in a
    /// plain editor.
    #[gpui::test]
    async fn test_diff_view_draws_blame_on_an_unchanged_line(cx: &mut TestAppContext) {
        let (plain, diff_view) = blame_drawn_on_row(cx, 0).await;
        assert!(plain, "the plain editor draws the blame");
        assert_eq!(diff_view, plain, "the diff view draws the blame too");
    }

    /// Whether the blame is drawn at the end of `row`, in a plain editor and in the new side of
    /// the diff view.
    async fn blame_drawn_on_row(cx: &mut TestAppContext, row: u32) -> (bool, bool) {
        cx.update(|cx| {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
        });
        let fs = fs::FakeFs::new(cx.executor());
        fs.insert_tree(
            "/repo",
            serde_json::json!({ ".git": {}, "file.txt": "one\nTWO\nthree\n" }),
        )
        .await;
        fs.set_head_and_index_for_repo(
            std::path::Path::new("/repo/.git"),
            &[("file.txt", "one\ntwo\nthree\n".to_string())],
        );
        fs.set_blame_for_repo(
            std::path::Path::new("/repo/.git"),
            vec![(
                git::repository::repo_path("file.txt"),
                git::blame::Blame {
                    entries: vec![git::blame::BlameEntry {
                        sha: "1b1b1b".parse().unwrap(),
                        range: 0..3,
                        original_line_number: 0,
                        author: None,
                        author_mail: None,
                        author_time: None,
                        author_tz: None,
                        committer_name: None,
                        committer_email: None,
                        committer_time: None,
                        committer_tz: None,
                        summary: None,
                        previous: None,
                        filename: String::new(),
                        boundary: false,
                    }],
                    ..Default::default()
                },
            )],
        );
        let project = Project::test(fs.clone() as Arc<dyn fs::Fs>, ["/repo".as_ref()], cx).await;
        project
            .update(cx, |project, cx| project.git_scans_complete(cx))
            .await;
        let buffer = project
            .update(cx, |project, cx| project.open_local_buffer("/repo/file.txt", cx))
            .await
            .unwrap();
        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace = multi_workspace.read_with(cx, |mw, _| mw.workspace().clone());

        let diff = cx.new(|cx| {
            buffer_diff::BufferDiff::new_with_base_text(
                "one\ntwo\nthree\n",
                &buffer.read(cx).text_snapshot(),
                cx,
            )
        });
        let multibuffer = cx.new(|cx| SoloDiffView::build_multibuffer(buffer.clone(), diff, false, cx));
        let (host, cx) = cx.add_window_view(|window, cx| {
            let editor = cx.new(|cx| {
                SplittableEditor::new(
                    EditorSettings::get_global(cx).diff_view_style,
                    multibuffer,
                    project.clone(),
                    workspace,
                    window,
                    cx,
                )
            });
            SplitHost(editor)
        });
        let editor = host.read_with(cx, |host, _| host.0.clone());
        cx.simulate_resize(gpui::size(px(3000.), px(800.)));
        cx.run_until_parked();

        let plain = cx.new_window_entity(|window, cx| {
            let multibuffer = cx.new(|cx| multi_buffer::MultiBuffer::singleton(buffer.clone(), cx));
            Editor::new(
                editor::EditorMode::full(),
                multibuffer,
                Some(project.clone()),
                window,
                cx,
            )
        });
        cx.run_until_parked();

        let state = |editor: &Entity<Editor>, cx: &mut gpui::VisualTestContext| {
            editor.read_with(cx, |editor, cx| {
                editor
                    .blame()
                    .map(|blame| blame.read(cx).has_generated_entries())
            })
        };
        let rhs = editor.read_with(cx, |editor, _| editor.rhs_editor().clone());
        cx.update(|window, _| window.activate_window());
        let focus = |editor: &Entity<Editor>, cx: &mut gpui::VisualTestContext| {
            let handle = editor.read_with(cx, |editor, cx| editor.focus_handle(cx));
            cx.update(|window, cx| window.focus(&handle, cx));
            cx.simulate_resize(gpui::size(px(3000.), px(800.)));
            cx.run_until_parked();
            editor.update(cx, |editor, cx| {
                if let Some(blame) = editor.blame().cloned() {
                    blame.update(cx, |blame, cx| blame.focus(cx));
                }
            });
            cx.run_until_parked();
        };
        focus(&rhs, cx);
        let in_diff_view = state(&rhs, cx);
        focus(&plain, cx);
        let in_plain_editor = state(&plain, cx);
        assert_eq!(in_plain_editor, Some(true), "the plain editor loads blame");
        assert_eq!(in_diff_view, in_plain_editor, "the diff view loads blame too");

        // The blame is also drawn at the end of the line the cursor is on.
        cx.update(|_, cx| editor::set_blame_renderer(crate::blame_ui::GitBlameRenderer, cx));
        let drawn = |editor: &Entity<Editor>, row: u32, cx: &mut gpui::VisualTestContext| {
            focus(editor, cx);
            editor.update_in(cx, |editor, window, cx| {
                editor.change_selections(
                    editor::SelectionEffects::no_scroll(),
                    window,
                    cx,
                    |s| s.select_ranges([Point::new(row, 1)..Point::new(row, 1)]),
                );
            });
            let style = cx.update(|_, cx| editor.update(cx, |editor, cx| editor.style(cx).clone()));
            let (_, state) = cx.draw(Default::default(), gpui::size(px(800.), px(400.)), |_, _| {
                editor::EditorElement::new(editor, style.clone())
            });
            state.has_inline_blame()
        };
        (drawn(&plain, row, cx), drawn(&rhs, row, cx))
    }

    /// Clicking a deleted line on the old side of the diff shows the commit that introduced it.
    #[gpui::test]
    async fn test_old_side_draws_blame_on_a_deleted_line(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
        });
        let head = "1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b";
        let fs = fs::FakeFs::new(cx.executor());
        fs.insert_tree(
            "/repo",
            serde_json::json!({ ".git": {}, "file.txt": "one\nthree\n" }),
        )
        .await;
        fs.set_head_for_repo(
            std::path::Path::new("/repo/.git"),
            &[("file.txt", "one\nold-only\nthree\n".to_string())],
            head,
        );
        fs.with_git_state(std::path::Path::new("/repo/.git"), false, |state| {
            state.blames.insert(
                git::repository::repo_path("file.txt"),
                git::blame::Blame {
                    entries: vec![git::blame::BlameEntry {
                        sha: head.parse().unwrap(),
                        range: 0..3,
                        original_line_number: 0,
                        author: None,
                        author_mail: None,
                        author_time: None,
                        author_tz: None,
                        committer_name: None,
                        committer_email: None,
                        committer_time: None,
                        committer_tz: None,
                        summary: None,
                        previous: None,
                        filename: String::new(),
                        boundary: false,
                    }],
                    ..Default::default()
                },
            );
        })
        .unwrap();
        let project = Project::test(fs.clone() as Arc<dyn fs::Fs>, ["/repo".as_ref()], cx).await;
        project
            .update(cx, |project, cx| project.git_scans_complete(cx))
            .await;
        let buffer = project
            .update(cx, |project, cx| project.open_local_buffer("/repo/file.txt", cx))
            .await
            .unwrap();
        let repository = project.read_with(cx, |project, cx| project.active_repository(cx).unwrap());
        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace = multi_workspace.read_with(cx, |mw, _| mw.workspace().clone());
        let diff = cx.new(|cx| {
            buffer_diff::BufferDiff::new_with_base_text(
                "one\nold-only\nthree\n",
                &buffer.read(cx).text_snapshot(),
                cx,
            )
        });
        let (view, cx) = cx.add_window_view(|window, cx| {
            SoloDiffView::new(
                project.clone(),
                SoloDiffMode::Auto,
                false,
                repository,
                git::repository::repo_path("file.txt"),
                buffer.clone(),
                buffer.clone(),
                diff,
                workspace,
                window,
                cx,
            )
        });
        cx.update(|_, cx| editor::set_blame_renderer(crate::blame_ui::GitBlameRenderer, cx));
        cx.simulate_resize(gpui::size(px(3000.), px(800.)));
        cx.run_until_parked();
        cx.simulate_resize(gpui::size(px(3000.), px(800.)));
        cx.run_until_parked();
        let editor = view.read_with(cx, |view, _| view.editor.clone());
        let old_side = editor.read_with(cx, |editor, _| editor.lhs_editor().unwrap().clone());

        cx.update(|window, _| window.activate_window());
        let handle = old_side.read_with(cx, |editor, cx| editor.focus_handle(cx));
        cx.update(|window, cx| window.focus(&handle, cx));
        cx.simulate_resize(gpui::size(px(3000.), px(800.)));
        cx.run_until_parked();
        // Click the deleted line: row 1 of the old text.
        old_side.update_in(cx, |editor, window, cx| {
            editor.change_selections(editor::SelectionEffects::no_scroll(), window, cx, |s| {
                s.select_ranges([Point::new(1, 1)..Point::new(1, 1)])
            });
        });
        cx.run_until_parked();

        let base_buffer = view.read_with(cx, |view, cx| view.diff.read(cx).base_text_buffer().clone());
        let base_buffer_id = base_buffer.read_with(cx, |buffer, _| buffer.remote_id());
        let (has_blame, entry, is_drawn) = old_side.update_in(cx, |editor, window, cx| {
            let blame = editor.blame().cloned();
            let has_blame = blame
                .as_ref()
                .is_some_and(|blame| blame.read(cx).has_generated_entries());
            let entry = blame.and_then(|blame| {
                blame.update(cx, |blame, cx| {
                    blame
                        .blame_for_rows(
                            &[multi_buffer::RowInfo {
                                buffer_id: Some(base_buffer_id),
                                buffer_row: Some(1),
                                ..Default::default()
                            }],
                            cx,
                        )
                        .next()
                        .flatten()
                })
            });
            (has_blame, entry, editor.is_inline_blame_drawn(window, cx))
        });
        assert!(has_blame, "the old side has a blame");
        assert_eq!(
            entry.map(|(_, entry)| entry.sha.to_string()),
            Some(head.to_string()),
            "the deleted line is blamed on the commit that introduced it"
        );
        assert!(is_drawn, "the blame is drawn at the end of the clicked line");
    }

    /// Cmd+F opens the search bar of the side that has the cursor, and the two bars search and
    /// match their own side only, like in VS Code.
    #[gpui::test]
    async fn test_each_side_has_its_own_search_bar(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
        });
        let fs = fs::FakeFs::new(cx.executor());
        fs.insert_tree(
            "/repo",
            serde_json::json!({ ".git": {}, "file.txt": "one\nnew-only\nthree\n" }),
        )
        .await;
        fs.set_head_and_index_for_repo(
            std::path::Path::new("/repo/.git"),
            &[("file.txt", "one\nold-only\nthree\n".to_string())],
        );
        let project = Project::test(fs.clone() as Arc<dyn fs::Fs>, ["/repo".as_ref()], cx).await;
        project
            .update(cx, |project, cx| project.git_scans_complete(cx))
            .await;
        let buffer = project
            .update(cx, |project, cx| project.open_local_buffer("/repo/file.txt", cx))
            .await
            .unwrap();
        let repository = project.read_with(cx, |project, cx| project.active_repository(cx).unwrap());
        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace = multi_workspace.read_with(cx, |mw, _| mw.workspace().clone());
        let diff = cx.new(|cx| {
            buffer_diff::BufferDiff::new_with_base_text(
                "one\nold-only\nthree\n",
                &buffer.read(cx).text_snapshot(),
                cx,
            )
        });
        let (view, cx) = cx.add_window_view(|window, cx| {
            SoloDiffView::new(
                project.clone(),
                SoloDiffMode::Auto,
                false,
                repository,
                git::repository::repo_path("file.txt"),
                buffer.clone(),
                buffer.clone(),
                diff,
                workspace,
                window,
                cx,
            )
        });
        cx.simulate_resize(gpui::size(px(3000.), px(800.)));
        cx.run_until_parked();
        cx.simulate_resize(gpui::size(px(3000.), px(800.)));
        cx.run_until_parked();
        let editor = view.read_with(cx, |view, _| view.editor.clone());
        assert!(editor.read_with(cx, |editor, _| editor.is_split()));
        cx.update(|window, _| window.activate_window());

        let focus = |handle: FocusHandle, cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| window.focus(&handle, cx));
            cx.simulate_resize(gpui::size(px(3000.), px(800.)));
            cx.run_until_parked();
        };
        let lhs_focus = editor.read_with(cx, |editor, cx| {
            editor.lhs_editor().unwrap().read(cx).focus_handle(cx)
        });
        let rhs_focus = editor.read_with(cx, |editor, cx| editor.rhs_editor().read(cx).focus_handle(cx));

        // Cmd+F with the old side focused opens only the old side's bar.
        focus(lhs_focus, cx);
        cx.dispatch_action(crab_actions::buffer_search::Deploy::find());
        cx.run_until_parked();
        let (left, right) = view.read_with(cx, |view, cx| {
            (
                !view.left_search.read(cx).is_dismissed(),
                !view.right_search.read(cx).is_dismissed(),
            )
        });
        assert!(left && !right, "only the old side's bar opens");

        // Then the new side gets its own, with its own query.
        focus(rhs_focus, cx);
        cx.dispatch_action(crab_actions::buffer_search::Deploy::find());
        cx.run_until_parked();
        let (left_bar, right_bar) =
            view.read_with(cx, |view, _| (view.left_search.clone(), view.right_search.clone()));
        assert!(!right_bar.read_with(cx, |bar, _| bar.is_dismissed()));
        let search = |bar: &Entity<BufferSearchBar>, text: &'static str, cx: &mut gpui::VisualTestContext| {
            let receiver = bar.update_in(cx, |bar, window, cx| bar.search(text, None, false, window, cx));
            cx.run_until_parked();
            drop(receiver);
        };
        search(&left_bar, "old-only", cx);
        search(&right_bar, "new-only", cx);
        assert!(left_bar.update_in(cx, |bar, window, cx| bar.match_exists(window, cx)));
        assert!(right_bar.update_in(cx, |bar, window, cx| bar.match_exists(window, cx)));

        // Each bar finds nothing of the other side's text.
        search(&left_bar, "new-only", cx);
        search(&right_bar, "old-only", cx);
        assert!(!left_bar.update_in(cx, |bar, window, cx| bar.match_exists(window, cx)));
        assert!(!right_bar.update_in(cx, |bar, window, cx| bar.match_exists(window, cx)));
    }

    /// With the old side focused the search runs on the old text, and the new side keeps its own.
    #[gpui::test]
    async fn test_search_follows_the_focused_side(cx: &mut TestAppContext) {
        use workspace::searchable::SearchableItem as _;

        cx.update(|cx| {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
        });
        let fs = fs::FakeFs::new(cx.executor());
        let project = Project::test(fs as Arc<dyn fs::Fs>, [], cx).await;
        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace = multi_workspace.read_with(cx, |mw, _| mw.workspace().clone());

        let buffer = cx.new(|cx| Buffer::local("one\nnew-only\nthree\n", cx));
        let diff = cx.new(|cx| {
            buffer_diff::BufferDiff::new_with_base_text(
                "one\nold-only\nthree\n",
                &buffer.read(cx).text_snapshot(),
                cx,
            )
        });
        let multibuffer = cx.new(|cx| SoloDiffView::build_multibuffer(buffer, diff, false, cx));
        let (host, cx) = cx.add_window_view(|window, cx| {
            let editor = cx.new(|cx| {
                SplittableEditor::new(
                    EditorSettings::get_global(cx).diff_view_style,
                    multibuffer,
                    project.clone(),
                    workspace,
                    window,
                    cx,
                )
            });
            SplitHost(editor)
        });
        let editor = host.read_with(cx, |host, _| host.0.clone());
        cx.simulate_resize(gpui::size(px(3000.), px(800.)));
        cx.run_until_parked();
        cx.simulate_resize(gpui::size(px(3000.), px(800.)));
        cx.run_until_parked();
        assert!(editor.read_with(cx, |editor, _| editor.is_split()));

        let query = |text: &str| {
            Arc::new(
                project::search::SearchQuery::text(
                    text,
                    false,
                    true,
                    false,
                    Default::default(),
                    Default::default(),
                    false,
                    None,
                )
                .unwrap(),
            )
        };

        // Focus the old side, then open the search bar like Cmd+F does.
        let lhs_focus = editor.read_with(cx, |editor, cx| {
            editor.lhs_editor().unwrap().read(cx).focus_handle(cx)
        });
        cx.update(|window, cx| {
            window.activate_window();
            window.focus(&lhs_focus, cx)
        });
        cx.simulate_resize(gpui::size(px(3000.), px(800.)));
        cx.run_until_parked();
        editor.update_in(cx, |editor, window, cx| {
            editor.search_bar_visibility_changed(true, window, cx)
        });

        let (old_matches, old_token) = editor
            .update_in(cx, |editor, window, cx| {
                editor.find_matches_with_token(query("old-only"), window, cx)
            })
            .await;
        let (new_matches, _) = editor
            .update_in(cx, |editor, window, cx| {
                editor.find_matches_with_token(query("new-only"), window, cx)
            })
            .await;
        assert_eq!(old_matches.len(), 1, "old text is searched on the old side");
        assert_eq!(old_token.value(), 0, "matches belong to the old side");
        assert!(new_matches.is_empty(), "new text is not found on the old side");
    }
}

impl Render for SoloDiffGitToolbar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(solo_diff) = self.solo_diff() else {
            return gpui::Empty.into_any_element();
        };

        let focus_handle = solo_diff.focus_handle(cx);
        let solo_diff = solo_diff.read(cx);
        let button_states = solo_diff.button_states(cx);
        let status_entry = solo_diff
            .repository
            .read(cx)
            .status_for_path(&solo_diff.repo_path);
        let diff_stat = status_entry.and_then(|entry| entry.diff_stat);

        h_flex()
            .my_neg_1()
            .py_1()
            .gap_1p5()
            .flex_wrap()
            .justify_between()
            .children(diff_stat.map(|stat| {
                DiffStat::new("solo-diff-stat", stat.added as usize, stat.deleted as usize)
            }))
            .child(Divider::vertical().ml_1())
            .child(
                h_group_sm()
                    .child(
                        IconButton::new("up", IconName::ArrowUp)
                            .icon_size(IconSize::Small)
                            .disabled(!button_states.prev_next)
                            .tooltip(Tooltip::for_action_title_in(
                                "Go to Previous Hunk",
                                &GoToPreviousHunk,
                                &focus_handle,
                            ))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.dispatch_action(&GoToPreviousHunk, window, cx)
                            })),
                    )
                    .child(
                        IconButton::new("down", IconName::ArrowDown)
                            .icon_size(IconSize::Small)
                            .disabled(!button_states.prev_next)
                            .tooltip(Tooltip::for_action_title_in(
                                "Go to Next Hunk",
                                &GoToHunk,
                                &focus_handle,
                            ))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.dispatch_action(&GoToHunk, window, cx)
                            })),
                    ),
            )
            .child(Divider::vertical())
            .child(
                h_group_sm()
                    .when(button_states.selection, |el| {
                        el.child(
                            IconButton::new("stage", IconName::Check)
                                .icon_size(IconSize::Small)
                                .disabled(!button_states.stage && !button_states.unstage)
                                .tooltip(Tooltip::for_action_title_in(
                                    "Toggle Staged",
                                    &ToggleStaged,
                                    &focus_handle,
                                ))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.dispatch_action(&ToggleStaged, window, cx)
                                })),
                        )
                    })
                    .when(!button_states.selection, |el| {
                        el.child(
                            IconButton::new("stage", IconName::Plus)
                                .icon_size(IconSize::Small)
                                .disabled(!button_states.stage)
                                .tooltip(Tooltip::for_action_title_in(
                                    "Stage and Go to Next Hunk",
                                    &StageAndNext,
                                    &focus_handle,
                                ))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.dispatch_action(&StageAndNext, window, cx)
                                })),
                        )
                        .child(
                            IconButton::new("unstage", IconName::Dash)
                                .icon_size(IconSize::Small)
                                .disabled(!button_states.unstage)
                                .tooltip(Tooltip::for_action_title_in(
                                    "Unstage and Go to Next Hunk",
                                    &UnstageAndNext,
                                    &focus_handle,
                                ))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.dispatch_action(&UnstageAndNext, window, cx)
                                })),
                        )
                    })
                    .child(
                        IconButton::new("restore", IconName::Undo)
                            .icon_size(IconSize::Small)
                            .tooltip(Tooltip::for_action_title_in(
                                "Restore selected hunk",
                                &Restore,
                                &focus_handle,
                            ))
                            .disabled(!button_states.restore)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.dispatch_action(&Restore, window, cx)
                            })),
                    ),
            )
            .child(Divider::vertical())
            .child(h_group_sm().child(if button_states.stage_file {
                IconButton::new("stage-file", IconName::SquarePlus)
                    .icon_size(IconSize::Small)
                    .disabled(!button_states.stage_file)
                    .tooltip(Tooltip::for_action_title_in(
                        "Stage All",
                        &StageFile,
                        &focus_handle,
                    ))
                    .on_click(cx.listener(|this, _, window, cx| this.stage_file(window, cx)))
            } else {
                IconButton::new("unstage-file", IconName::SquareMinus)
                    .icon_size(IconSize::Small)
                    .disabled(!button_states.unstage_file)
                    .tooltip(Tooltip::for_action_title_in(
                        "Unstage All",
                        &UnstageFile,
                        &focus_handle,
                    ))
                    .on_click(cx.listener(|this, _, window, cx| this.unstage_file(window, cx)))
            }))
            .child(Divider::vertical())
            .child(
                IconButton::new("commit", IconName::GitCommit)
                    .icon_size(IconSize::Small)
                    .tooltip(Tooltip::for_action_title_in(
                        "Commit",
                        &Commit,
                        &focus_handle,
                    ))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.dispatch_action(&Commit, window, cx);
                    })),
            )
            .into_any_element()
    }
}
