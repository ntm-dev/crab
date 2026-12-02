use editor::Editor;
use git::repository::{LogOrder, LogSource, RepoPath};
use gpui::{Anchor, AnyElement, Empty, Entity, EventEmitter, Subscription, WeakEntity};
use i18n::t;
use project::git_store::{GitGraphEvent, Repository, RepositoryEvent};
use ui::{ContextMenu, ContextMenuEntry, PopoverMenu, Tooltip, prelude::*};
use workspace::{
    ItemHandle, MAX_INLINE_EDITOR_ACTIONS, ToolbarItemEvent, ToolbarItemLocation, ToolbarItemView,
    Workspace, notifications::NotifyTaskExt,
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

#[derive(Clone)]
enum RevisionStep {
    Latest,
    Older(String),
    Newer(String),
}

struct PendingRevision {
    repository: Entity<Repository>,
    repo_path: RepoPath,
    step: RevisionStep,
}

pub struct EditorGitToolbar {
    workspace: WeakEntity<Workspace>,
    editor: Option<WeakEntity<Editor>>,
    commit_view: Option<WeakEntity<CommitView>>,
    pending: Option<PendingRevision>,
    inline_action_budget: usize,
    _item_subscription: Option<Subscription>,
    _repository_subscription: Option<Subscription>,
}

#[derive(Clone, Copy, PartialEq)]
enum GitEditorAction {
    OpenChanges,
    PreviousRevision,
    RevisionCommit,
    NextRevision,
    FileAnnotations,
}

impl EditorGitToolbar {
    pub fn new(workspace: &Workspace, _: &mut Context<Self>) -> Self {
        Self {
            workspace: workspace.weak_handle(),
            editor: None,
            commit_view: None,
            pending: None,
            inline_action_budget: MAX_INLINE_EDITOR_ACTIONS,
            _item_subscription: None,
            _repository_subscription: None,
        }
    }

    fn revision(&self, cx: &App) -> Option<(Entity<Repository>, RepoPath, String)> {
        self.commit_view
            .as_ref()?
            .upgrade()?
            .read(cx)
            .file_revision()
    }

    fn file_target(&self, cx: &App) -> Option<(Entity<Repository>, RepoPath)> {
        if let Some((repository, repo_path, _)) = self.revision(cx) {
            return Some((repository, repo_path));
        }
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
        window.defer(cx, move |window, cx| {
            SoloDiffView::open_or_focus(
                entry,
                SoloDiffMode::Auto,
                repository,
                workspace.clone(),
                window,
                cx,
            )
            .detach_and_notify_err(workspace, window, cx);
        });
    }

    fn open_previous_revision(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, _, sha)) = self.revision(cx) {
            self.navigate_revision(RevisionStep::Older(sha), window, cx);
            return;
        }
        let Some((repository, repo_path)) = self.file_target(cx) else {
            return;
        };
        if Self::status_entry(&repository, &repo_path, cx).is_some() {
            self.open_changes(window, cx);
            return;
        }
        self.navigate_revision(RevisionStep::Latest, window, cx);
    }

    fn open_next_revision(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, _, sha)) = self.revision(cx) {
            self.navigate_revision(RevisionStep::Newer(sha), window, cx);
        }
    }

    fn show_revision_commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((repository, _, sha)) = self.revision(cx) else {
            return;
        };
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            CommitView::open(
                sha,
                repository.downgrade(),
                workspace,
                None,
                None,
                window,
                cx,
            );
        });
    }

    fn navigate_revision(
        &mut self,
        step: RevisionStep,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((repository, repo_path)) = self.file_target(cx) else {
            return;
        };
        self.pending = Some(PendingRevision {
            repository: repository.clone(),
            repo_path,
            step,
        });
        self._repository_subscription = Some(cx.subscribe_in(
            &repository,
            window,
            |this, _, event: &RepositoryEvent, window, cx| {
                let RepositoryEvent::GraphEvent((LogSource::Path(path), _), graph_event) = event
                else {
                    return;
                };
                let Some(pending) = this.pending.as_ref() else {
                    return;
                };
                if *path != pending.repo_path {
                    return;
                }
                match graph_event {
                    GitGraphEvent::LoadingError => this.pending = None,
                    GitGraphEvent::CountUpdated(_) | GitGraphEvent::FullyLoaded => {
                        this.resolve_pending(window, cx)
                    }
                }
            },
        ));
        self.resolve_pending(window, cx);
    }

    fn resolve_pending(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(PendingRevision {
            repository,
            repo_path,
            step,
        }) = self.pending.as_ref().map(|pending| PendingRevision {
            repository: pending.repository.clone(),
            repo_path: pending.repo_path.clone(),
            step: pending.step.clone(),
        })
        else {
            return;
        };
        let (sha, is_loading) = repository.update(cx, |repository, cx| {
            let response = repository.graph_data(
                LogSource::Path(repo_path.clone()),
                LogOrder::DateOrder,
                0..usize::MAX,
                cx,
            );
            let commits = response.commits;
            let sha = match &step {
                RevisionStep::Latest => commits.first(),
                RevisionStep::Older(current) | RevisionStep::Newer(current) => commits
                    .iter()
                    .position(|commit| commit.sha.to_string() == *current)
                    .and_then(|index| match &step {
                        RevisionStep::Older(_) => commits.get(index + 1),
                        _ => index.checked_sub(1).and_then(|index| commits.get(index)),
                    }),
            }
            .map(|commit| commit.sha);
            (sha, response.is_loading)
        });
        let Some(sha) = sha else {
            if !is_loading {
                self.pending = None;
            }
            return;
        };
        self.pending = None;
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            CommitView::open(
                sha.to_string(),
                repository.downgrade(),
                workspace,
                None,
                Some(repo_path),
                window,
                cx,
            );
        });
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
        let commit_view = active_pane_item
            .and_then(|item| item.downcast::<CommitView>())
            .filter(|view| view.read(cx).file_revision().is_some());
        self._item_subscription = if let Some(editor) = editor.as_ref() {
            Some(cx.observe(editor, |_, _, cx| cx.notify()))
        } else {
            commit_view
                .as_ref()
                .map(|view| cx.observe(view, |_, _, cx| cx.notify()))
        };
        self.editor = editor.map(|editor| editor.downgrade());
        self.commit_view = commit_view.map(|view| view.downgrade());
        self.pending = None;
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

        let mut actions = Vec::new();
        if has_changes {
            actions.push(GitEditorAction::OpenChanges);
        }
        if is_tracked {
            actions.extend([
                GitEditorAction::PreviousRevision,
                GitEditorAction::RevisionCommit,
                GitEditorAction::NextRevision,
                GitEditorAction::FileAnnotations,
            ]);
        }
        let inline_count = self.inline_action_budget.min(actions.len());
        let overflow = actions.split_off(inline_count);

        h_flex()
            .gap_0p5()
            .children(
                actions
                    .into_iter()
                    .map(|action| self.render_inline_action(action, blame_shown, cx)),
            )
            .when(!overflow.is_empty(), |this| {
                this.child(self.render_overflow_menu(overflow, blame_shown, cx))
            })
            .into_any_element()
    }
}

impl EditorGitToolbar {
    pub fn set_inline_action_budget(&mut self, budget: usize, cx: &mut Context<Self>) {
        if self.inline_action_budget != budget {
            self.inline_action_budget = budget;
            cx.notify();
        }
    }

    fn render_inline_action(
        &self,
        action: GitEditorAction,
        blame_shown: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let in_revision = self.commit_view.is_some();
        let has_editor = self.editor.is_some();
        match action {
            GitEditorAction::OpenChanges => {
                IconButton::new("editor-git-open-changes", IconName::GitCompare)
                    .map(tab_bar_icon)
                    .tooltip(Tooltip::text(t!("Open Changes")))
                    .on_click(cx.listener(|this, _, window, cx| this.open_changes(window, cx)))
                    .into_any_element()
            }
            GitEditorAction::PreviousRevision => {
                IconButton::new("editor-git-previous-revision", IconName::GitPrevCommit)
                    .map(tab_bar_icon)
                    .tooltip(Tooltip::text(t!("Open Changes with Previous Revision")))
                    .on_click(
                        cx.listener(|this, _, window, cx| this.open_previous_revision(window, cx)),
                    )
                    .into_any_element()
            }
            GitEditorAction::RevisionCommit => {
                IconButton::new("editor-git-revision-commit", IconName::GitCommitHorizontal)
                    .map(tab_bar_icon)
                    .disabled(!in_revision)
                    .tooltip(Tooltip::text(t!("Show Revision Commit")))
                    .on_click(
                        cx.listener(|this, _, window, cx| this.show_revision_commit(window, cx)),
                    )
                    .into_any_element()
            }
            GitEditorAction::NextRevision => {
                IconButton::new("editor-git-next-revision", IconName::GitNextCommit)
                    .map(tab_bar_icon)
                    .disabled(!in_revision)
                    .tooltip(Tooltip::text(t!("Open Changes with Next Revision")))
                    .on_click(
                        cx.listener(|this, _, window, cx| this.open_next_revision(window, cx)),
                    )
                    .into_any_element()
            }
            GitEditorAction::FileAnnotations => {
                if blame_shown {
                    IconButton::new(
                        "editor-git-clear-annotations",
                        IconName::GitAnnotationsFilled,
                    )
                    .map(tab_bar_icon)
                    .tooltip(Tooltip::text(t!("Clear File Annotations")))
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_file_blame(window, cx)))
                    .into_any_element()
                } else {
                    let toolbar = cx.weak_entity();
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
                                Self::file_annotation_entries(
                                    menu,
                                    toolbar.clone(),
                                    false,
                                    has_editor,
                                )
                            }))
                        })
                        .into_any_element()
                }
            }
        }
    }

    fn file_annotation_entries(
        mut menu: ContextMenu,
        toolbar: WeakEntity<Self>,
        blame_shown: bool,
        enabled: bool,
    ) -> ContextMenu {
        if blame_shown {
            menu = menu.entry(t!("Clear File Annotations"), None, {
                let toolbar = toolbar.clone();
                move |window, cx| {
                    toolbar
                        .update(cx, |toolbar, cx| toolbar.toggle_file_blame(window, cx))
                        .ok();
                }
            });
        }
        menu.item(
            ContextMenuEntry::new(t!("Toggle File Blame"))
                .disabled(!enabled)
                .handler(move |window, cx| {
                    toolbar
                        .update(cx, |toolbar, cx| toolbar.toggle_file_blame(window, cx))
                        .ok();
                }),
        )
    }

    fn render_overflow_menu(
        &self,
        overflow: Vec<GitEditorAction>,
        blame_shown: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let toolbar = cx.weak_entity();
        let in_revision = self.commit_view.is_some();
        let has_editor = self.editor.is_some();
        PopoverMenu::new("editor-git-more-actions")
            .trigger_with_tooltip(
                IconButton::new("editor-git-more-actions-trigger", IconName::Ellipsis)
                    .map(tab_bar_icon),
                Tooltip::text(t!("More Actions…")),
            )
            .anchor(Anchor::TopRight)
            .menu(move |window, cx| {
                let toolbar = toolbar.clone();
                let overflow = overflow.clone();
                Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                    for action in overflow.iter().copied() {
                        let toolbar = toolbar.clone();
                        menu = match action {
                            GitEditorAction::OpenChanges => {
                                menu.item(ContextMenuEntry::new(t!("Open Changes")).handler(
                                    move |window, cx| {
                                        toolbar
                                            .update(cx, |toolbar, cx| {
                                                toolbar.open_changes(window, cx)
                                            })
                                            .ok();
                                    },
                                ))
                            }
                            GitEditorAction::PreviousRevision => menu.item(
                                ContextMenuEntry::new(t!("Open Changes with Previous Revision"))
                                    .handler(move |window, cx| {
                                        toolbar
                                            .update(cx, |toolbar, cx| {
                                                toolbar.open_previous_revision(window, cx)
                                            })
                                            .ok();
                                    }),
                            ),
                            GitEditorAction::RevisionCommit => menu.item(
                                ContextMenuEntry::new(t!("Show Revision Commit"))
                                    .disabled(!in_revision)
                                    .handler(move |window, cx| {
                                        toolbar
                                            .update(cx, |toolbar, cx| {
                                                toolbar.show_revision_commit(window, cx)
                                            })
                                            .ok();
                                    }),
                            ),
                            GitEditorAction::NextRevision => menu.item(
                                ContextMenuEntry::new(t!("Open Changes with Next Revision"))
                                    .disabled(!in_revision)
                                    .handler(move |window, cx| {
                                        toolbar
                                            .update(cx, |toolbar, cx| {
                                                toolbar.open_next_revision(window, cx)
                                            })
                                            .ok();
                                    }),
                            ),
                            GitEditorAction::FileAnnotations => {
                                menu.submenu(t!("File Annotations"), move |submenu, _, _| {
                                    Self::file_annotation_entries(
                                        submenu,
                                        toolbar.clone(),
                                        blame_shown,
                                        has_editor,
                                    )
                                })
                            }
                        };
                    }
                    menu
                }))
            })
            .into_any_element()
    }
}
