use super::*;

impl GitPanel {
    pub(super) fn deploy_entry_context_menu(
        &mut self,
        position: Point<Pixels>,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.entries.get(ix).and_then(|e| e.status_entry()).cloned() else {
            return;
        };
        if !self
            .marked_file_entries()
            .iter()
            .any(|marked| marked.repo_path == entry.repo_path)
        {
            self.clear_marks();
        }
        self.selected_entry = Some(ix);
        let bulk_entries = self.effective_status_entries();
        let (stage_title, restore_title) = if bulk_entries.len() > 1 {
            let count = bulk_entries.len();
            let stage_title = if bulk_entries
                .iter()
                .all(|entry| entry.status.staging().is_fully_staged())
            {
                t!("Unstage {count} Files", count = count)
            } else {
                t!("Stage {count} Files", count = count)
            };
            let restore_title = if bulk_entries.iter().all(|entry| entry.status.is_created()) {
                t!("Trash {count} Files", count = count)
            } else {
                t!("Discard Changes to {count} Files", count = count)
            };
            (stage_title, restore_title)
        } else {
            let stage_title = if entry.status.staging().is_fully_staged() {
                t!("Unstage File")
            } else {
                t!("Stage File")
            };
            let restore_title = if entry.status.is_created() {
                t!("Trash File")
            } else {
                t!("Discard Changes")
            };
            (stage_title, restore_title)
        };
        let is_bulk = bulk_entries.len() > 1;
        let context_menu = ContextMenu::build(window, cx, |context_menu, _, _| {
            let is_created = entry.status.is_created();
            context_menu
                .context(self.focus_handle.clone())
                .action(stage_title, ToggleStaged.boxed_clone())
                .action(restore_title, git::RestoreFile::default().boxed_clone())
                .separator()
                .action(t!("Unstaged Changes"), ViewUnstagedChanges.boxed_clone())
                .action(t!("Staged Changes"), ViewStagedChanges.boxed_clone())
                .separator()
                .action(t!("Copy Path"), CopyPath.boxed_clone())
                .action(t!("Copy Relative Path"), CopyRelativePath.boxed_clone())
                .separator()
                .action_disabled_when(
                    !is_created || is_bulk,
                    t!("Add to .gitignore"),
                    git::AddToGitignore.boxed_clone(),
                )
                .action_disabled_when(
                    !is_created || is_bulk,
                    t!("Add to .git/info/exclude"),
                    git::AddToGitInfoExclude.boxed_clone(),
                )
                .separator()
                .action(t!("Open Diff"), menu::Confirm.boxed_clone())
                .action(t!("Open File Diff"), menu::SecondaryConfirm.boxed_clone())
                .action(t!("View File"), ViewFile.boxed_clone())
                .when(!is_created, |context_menu| {
                    context_menu
                        .separator()
                        .action(t!("View File History"), Box::new(git::FileHistory))
                })
        });
        self.set_context_menu(context_menu, position, None, window, cx);
    }

    pub(super) fn deploy_panel_context_menu(
        &mut self,
        position: Point<Pixels>,
        target_entry_index: Option<usize>,
        include_copy_paths: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let has_stash_items = self.stash_entries.entries.len() > 0;
        let has_tracked_changes = self.has_tracked_changes();
        let has_staged_changes = self.has_staged_changes();
        let has_unstaged_changes = self.has_unstaged_changes();
        let has_new_changes = self.new_count > 0;
        let has_staged_tracked_changes = target_entry_index
            .and_then(|entry_index| self.directory_descendants(entry_index))
            .map_or_else(
                || self.has_staged_tracked_changes(),
                |entries| Self::contains_staged_tracked_entry(entries),
            );

        let context_menu = git_panel_context_menu(
            has_tracked_changes,
            has_staged_tracked_changes,
            has_staged_changes,
            has_unstaged_changes,
            has_new_changes,
            has_stash_items,
            GitPanelSettings::get_global(cx).group_by,
            include_copy_paths,
            self.publish_menu_label(cx),
            self.focus_handle.clone(),
            window,
            cx,
        );

        self.set_context_menu(context_menu, position, target_entry_index, window, cx);
    }

    pub(super) fn set_context_menu(
        &mut self,
        context_menu: Entity<ContextMenu>,
        position: Point<Pixels>,
        target_entry_index: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focus_handle = context_menu.focus_handle(cx);
        window.defer(cx, move |window, cx| {
            window.focus(&focus_handle, cx);
        });

        let subscription = cx.subscribe_in(
            &context_menu,
            window,
            |this, _, _: &DismissEvent, window, cx| {
                if this.context_menu.as_ref().is_some_and(|context_menu| {
                    context_menu
                        .menu
                        .focus_handle(cx)
                        .contains_focused(window, cx)
                }) {
                    this.activation_focus_handle(cx).focus(window, cx);
                }
                this.context_menu.take();
                cx.notify();
            },
        );
        self.context_menu = Some(GitPanelContextMenu {
            menu: context_menu,
            position,
            target_entry_index,
            _subscription: subscription,
        });
        cx.notify();
    }

}
