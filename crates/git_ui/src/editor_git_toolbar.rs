use editor::Editor;
use git::repository::{LogOrder, LogSource, RepoPath};
use gpui::{Anchor, Empty, Entity, EventEmitter, Subscription, WeakEntity};
use i18n::t;
use project::git_store::{GitGraphEvent, Repository, RepositoryEvent};
use ui::{ContextMenu, PopoverMenu, Tooltip, prelude::*};
use workspace::{
    ItemHandle, ToolbarItemEvent, ToolbarItemLocation, ToolbarItemView, Workspace,
    notifications::NotifyTaskExt,
};

use crate::{
    commit_view::CommitView,
    git_panel::GitStatusEntry,
    solo_diff_view::{SoloDiffMode, SoloDiffView},
};

fn tab_bar_icon(button: IconButton) -> IconButton {
    button
        .icon_size(IconSize::Custom(rems(16. / 13.)))
        .width(ui::scaled_px(22.))
        .height(ui::scaled_px(22.).into())
}

pub struct EditorGitToolbar {
    workspace: WeakEntity<Workspace>,
    editor: Option<WeakEntity<Editor>>,
    pending_previous: Option<(Entity<Repository>, RepoPath)>,
    _editor_subscription: Option<Subscription>,
    _repository_subscription: Option<Subscription>,
}

impl EditorGitToolbar {
    pub fn new(workspace: &Workspace, _: &mut Context<Self>) -> Self {
        Self {
            workspace: workspace.weak_handle(),
            editor: None,
            pending_previous: None,
            _editor_subscription: None,
            _repository_subscription: None,
        }
    }

    fn file_target(&self, cx: &App) -> Option<(Entity<Repository>, RepoPath)> {
        let editor = self.editor.as_ref()?.upgrade()?;
        let project_path = editor.project_path(cx)?;
        let workspace = self.workspace.upgrade()?;
        let git_store = workspace.read(cx).project().read(cx).git_store().clone();
        git_store
            .read(cx)
            .repository_and_path_for_project_path(&project_path, cx)
    }

    fn status_entry(
        repository: &Entity<Repository>,
        repo_path: &RepoPath,
        cx: &App,
    ) -> Option<GitStatusEntry> {
        let status_entry = repository.read(cx).status_for_path(repo_path)?;
        if status_entry.status.is_ignored() {
            return None;
        }
        Some(GitStatusEntry {
            repo_path: repo_path.clone(),
            status: status_entry.status,
            staging: status_entry.status.staging(),
            diff_stat: status_entry.diff_stat,
        })
    }

    fn open_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((repository, repo_path)) = self.file_target(cx) else {
            return;
        };
        let Some(entry) = Self::status_entry(&repository, &repo_path, cx) else {
            return;
        };
        let workspace = self.workspace.clone();
        SoloDiffView::open_or_focus(
            entry,
            SoloDiffMode::Auto,
            repository,
            workspace.clone(),
            window,
            cx,
        )
        .detach_and_notify_err(workspace, window, cx);
    }

    fn open_previous_revision(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((repository, repo_path)) = self.file_target(cx) else {
            return;
        };
        if Self::status_entry(&repository, &repo_path, cx).is_some() {
            self.open_changes(window, cx);
            return;
        }
        self.pending_previous = Some((repository.clone(), repo_path.clone()));
        self._repository_subscription = Some(cx.subscribe_in(
            &repository,
            window,
            |this, _, event: &RepositoryEvent, window, cx| {
                let RepositoryEvent::GraphEvent((LogSource::Path(path), _), graph_event) = event
                else {
                    return;
                };
                let Some((_, pending_path)) = this.pending_previous.as_ref() else {
                    return;
                };
                if path != pending_path {
                    return;
                }
                match graph_event {
                    GitGraphEvent::LoadingError => this.pending_previous = None,
                    GitGraphEvent::CountUpdated(_) | GitGraphEvent::FullyLoaded => {
                        this.resolve_pending_previous(window, cx)
                    }
                }
            },
        ));
        self.resolve_pending_previous(window, cx);
    }

    fn resolve_pending_previous(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((repository, repo_path)) = self.pending_previous.clone() else {
            return;
        };
        let (sha, is_loading) = repository.update(cx, |repository, cx| {
            let response = repository.graph_data(
                LogSource::Path(repo_path.clone()),
                LogOrder::DateOrder,
                0..1,
                cx,
            );
            (
                response.commits.first().map(|commit| commit.sha),
                response.is_loading,
            )
        });
        let Some(sha) = sha else {
            if !is_loading {
                self.pending_previous = None;
            }
            return;
        };
        self.pending_previous = None;
        CommitView::open(
            sha.to_string(),
            repository.downgrade(),
            self.workspace.clone(),
            None,
            Some(repo_path),
            window,
            cx,
        );
    }

    fn toggle_file_blame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.as_ref().and_then(|editor| editor.upgrade()) else {
            return;
        };
        editor.update(cx, |editor, cx| {
            editor.toggle_git_blame(&git::Blame, window, cx)
        });
    }
}

impl EventEmitter<ToolbarItemEvent> for EditorGitToolbar {}

impl ToolbarItemView for EditorGitToolbar {
    fn set_active_pane_item(
        &mut self,
        active_pane_item: Option<&dyn ItemHandle>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> ToolbarItemLocation {
        let editor = active_pane_item
            .and_then(|item| item.downcast::<Editor>())
            .filter(|editor| editor.read(cx).buffer().read(cx).is_singleton());
        self._editor_subscription = editor
            .as_ref()
            .map(|editor| cx.observe(editor, |_, _, cx| cx.notify()));
        self.editor = editor.map(|editor| editor.downgrade());
        self.pending_previous = None;
        self._repository_subscription = None;
        ToolbarItemLocation::Hidden
    }
}

impl Render for EditorGitToolbar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some((repository, repo_path)) = self.file_target(cx) else {
            return Empty.into_any_element();
        };
        let status = Self::status_entry(&repository, &repo_path, cx).map(|entry| entry.status);
        let has_changes = status.is_some();
        let is_tracked = !status.is_some_and(|status| status.is_untracked());
        let blame_shown = self
            .editor
            .as_ref()
            .and_then(|editor| editor.upgrade())
            .is_some_and(|editor| editor.read(cx).show_git_blame_gutter());

        h_flex()
            .gap_0p5()
            .when(has_changes, |this| {
                this.child(
                    IconButton::new("editor-git-open-changes", IconName::GitCompare)
                        .map(tab_bar_icon)
                        .tooltip(Tooltip::text(t!("Open Changes")))
                        .on_click(cx.listener(|this, _, window, cx| this.open_changes(window, cx))),
                )
            })
            .when(is_tracked, |this| {
                this.child(
                    IconButton::new("editor-git-previous-revision", IconName::GitPrevCommit)
                        .map(tab_bar_icon)
                        .tooltip(Tooltip::text(t!("Open Changes with Previous Revision")))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_previous_revision(window, cx)
                        })),
                )
                .child(
                    IconButton::new("editor-git-revision-commit", IconName::GitCommitHorizontal)
                        .map(tab_bar_icon)
                        .disabled(true)
                        .tooltip(Tooltip::text(t!("Show Revision Commit"))),
                )
                .child(
                    IconButton::new("editor-git-next-revision", IconName::GitNextCommit)
                        .map(tab_bar_icon)
                        .disabled(true)
                        .tooltip(Tooltip::text(t!("Open Changes with Next Revision"))),
                )
                .map(|this| {
                    if blame_shown {
                        this.child(
                            IconButton::new(
                                "editor-git-clear-annotations",
                                IconName::GitAnnotationsFilled,
                            )
                            .map(tab_bar_icon)
                            .tooltip(Tooltip::text(t!("Clear File Annotations")))
                            .on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.toggle_file_blame(window, cx)
                                }),
                            ),
                        )
                    } else {
                        let toolbar = cx.weak_entity();
                        this.child(
                            PopoverMenu::new("editor-git-file-annotations")
                                .trigger_with_tooltip(
                                    IconButton::new(
                                        "editor-git-file-annotations-trigger",
                                        IconName::GitAnnotations,
                                    )
                                    .map(tab_bar_icon),
                                    Tooltip::text(t!("File Annotations")),
                                )
                                .anchor(Anchor::TopRight)
                                .menu(move |window, cx| {
                                    let toolbar = toolbar.clone();
                                    Some(ContextMenu::build(window, cx, move |menu, _, _| {
                                        menu.entry(
                                            t!("Toggle File Blame"),
                                            None,
                                            move |window, cx| {
                                                toolbar
                                                    .update(cx, |toolbar, cx| {
                                                        toolbar.toggle_file_blame(window, cx)
                                                    })
                                                    .ok();
                                            },
                                        )
                                    }))
                                }),
                        )
                    }
                })
            })
            .into_any_element()
    }
}
