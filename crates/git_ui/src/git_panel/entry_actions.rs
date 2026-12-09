use super::*;

impl GitPanel {
    pub(super) fn open_diff(
        &mut self,
        _: &menu::Confirm,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_tab == GitPanelTab::History {
            self.confirm_history_row(window, cx);
            return;
        }
        if let Some(GitListEntry::Directory(dir_entry)) = self
            .selected_entry
            .and_then(|i| self.entries.get(i))
            .cloned()
        {
            self.toggle_directory(&dir_entry.key, window, cx);
            return;
        }
        maybe!({
            let selected_index = self.selected_entry?;
            let entry = self.entries.get(selected_index)?.status_entry()?;
            let workspace = self.workspace.upgrade()?;
            let git_repo = self.active_repository.as_ref()?;
            let target =
                Self::diff_target_for_section(self.section_for_entry_index(selected_index));

            if target == DiffTarget::Uncommitted
                && let Some(project_diff) = workspace.read(cx).active_item_as::<ProjectDiff>(cx)
                && let Some(project_path) = project_diff.read(cx).active_project_path(cx)
                && Some(&entry.repo_path)
                    == git_repo
                        .read(cx)
                        .project_path_to_repo_path(&project_path, cx)
                        .as_ref()
            {
                project_diff.focus_handle(cx).focus(window, cx);
                project_diff.update(cx, |project_diff, cx| project_diff.autoscroll(cx));
                return None;
            };

            self.workspace
                .update(cx, |workspace, cx| match target {
                    DiffTarget::Uncommitted => {
                        ProjectDiff::deploy_at(workspace, Some(entry.clone()), window, cx);
                    }
                    DiffTarget::Staged => {
                        StagedDiff::deploy_at(workspace, Some(entry.clone()), window, cx);
                    }
                    DiffTarget::Unstaged => {
                        UnstagedDiff::deploy_at(workspace, Some(entry.clone()), window, cx);
                    }
                })
                .ok();
            self.focus_handle.focus(window, cx);

            Some(())
        });
    }

    pub(super) fn open_solo_diff(
        &mut self,
        _: &menu::SecondaryConfirm,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        maybe!({
            let entry = self
                .entries
                .get(self.selected_entry?)?
                .status_entry()?
                .clone();
            let repository = self.active_repository.clone()?;

            if entry.status.is_conflicted() || entry.status.is_untracked() {
                self.view_file(&ViewFile, window, cx);
                return Some(());
            }

            let mode = match self.section_for_entry_index(self.selected_entry?) {
                Some(Section::Staged) => SoloDiffMode::Staged,
                Some(Section::Unstaged) => SoloDiffMode::Unstaged,
                _ => SoloDiffMode::Auto,
            };

            SoloDiffView::open_or_focus(
                entry,
                mode,
                repository,
                self.workspace.clone(),
                window,
                cx,
            )
            .detach_and_notify_err(self.workspace.clone(), window, cx);

            Some(())
        });
    }

    pub(super) fn open_files_for_entries(
        &mut self,
        entries: &[GitStatusEntry],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.active_repository.clone() else {
            return;
        };
        for entry in entries {
            let Some(project_path) = repository
                .read(cx)
                .repo_path_to_project_path(&entry.repo_path, cx)
            else {
                continue;
            };
            self.workspace
                .update(cx, |workspace, cx| {
                    workspace
                        .open_path_preview(project_path, None, false, false, true, window, cx)
                        .detach_and_log_err(cx);
                })
                .ok();
        }
    }

    pub(super) fn view_file(&mut self, _: &ViewFile, window: &mut Window, cx: &mut Context<Self>) {
        maybe!({
            let entry = self.entries.get(self.selected_entry?)?.status_entry()?;
            let project_path = self
                .active_repository
                .as_ref()?
                .read(cx)
                .repo_path_to_project_path(&entry.repo_path, cx)?;

            self.workspace
                .update(cx, |workspace, cx| {
                    workspace
                        .open_path_preview(project_path, None, false, false, true, window, cx)
                        .detach_and_log_err(cx);
                })
                .ok()?;

            Some(())
        });
    }

    pub(super) fn copy_path(&mut self, _: &CopyPath, _: &mut Window, cx: &mut Context<Self>) {
        if let Some((repo_path, repo)) = self
            .get_selected_entry()
            .and_then(GitListEntry::repo_path)
            .zip(self.active_repository.as_ref())
        {
            let path = repo.read(cx).repo_path_to_abs_path(repo_path);
            cx.write_to_clipboard(ClipboardItem::new_string(
                path.to_string_lossy().into_owned(),
            ));
        } else {
            cx.propagate();
        }
    }

    pub(super) fn copy_relative_path(
        &mut self,
        _: &CopyRelativePath,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(repo_path) = self.get_selected_entry().and_then(GitListEntry::repo_path) {
            let path_style = self.project.read(cx).path_style(cx);
            cx.write_to_clipboard(ClipboardItem::new_string(
                repo_path.display(path_style).into_owned(),
            ));
        } else {
            cx.propagate();
        }
    }

    pub(super) fn entry_click_action(secondary: bool, cx: &App) -> GitPanelClickBehavior {
        let entry_primary_click_action =
            GitPanelSettings::get_global(cx).entry_primary_click_action;
        match (entry_primary_click_action, secondary) {
            (GitPanelClickBehavior::ProjectDiff, false) => GitPanelClickBehavior::ProjectDiff,
            (GitPanelClickBehavior::ProjectDiff, true) => GitPanelClickBehavior::FileDiff,
            (GitPanelClickBehavior::FileDiff, false) => GitPanelClickBehavior::FileDiff,
            (GitPanelClickBehavior::FileDiff, true) => GitPanelClickBehavior::ProjectDiff,
            (GitPanelClickBehavior::ViewFile, false) => GitPanelClickBehavior::ViewFile,
            (GitPanelClickBehavior::ViewFile, true) => GitPanelClickBehavior::ProjectDiff,
        }
    }

    pub(super) fn open_selected_entry_on_click(
        &mut self,
        secondary: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match Self::entry_click_action(secondary, cx) {
            GitPanelClickBehavior::ProjectDiff => {
                self.open_diff(&Default::default(), window, cx);
                self.focus_handle.focus(window, cx);
            }
            GitPanelClickBehavior::FileDiff => {
                self.open_solo_diff(&Default::default(), window, cx);
            }
            GitPanelClickBehavior::ViewFile => {
                self.view_file(&Default::default(), window, cx);
            }
        }
    }

    pub(super) fn revert_selected(
        &mut self,
        action: &git::RestoreFile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let marked = self.effective_status_entries();
        if marked.len() > 1 {
            self.revert_entries(marked, action.skip_prompt, window, cx);
            return;
        }
        let path_style = self.project.read(cx).path_style(cx);
        maybe!({
            let list_entry = self.entries.get(self.selected_entry?)?.clone();
            let entry = list_entry.status_entry()?.to_owned();
            let skip_prompt = action.skip_prompt || entry.status.is_created();

            let prompt = if skip_prompt {
                Task::ready(Ok(true))
            } else {
                let display_path = entry.repo_path.display(path_style);
                let file_name = MarkdownInlineCode(
                    entry.repo_path.file_name().unwrap_or(display_path.as_ref()),
                );
                let (message, confirm_text) = if entry.status.is_deleted() {
                    (
                        t!("Are you sure you want to restore {file}?", file = file_name),
                        t!("Restore File"),
                    )
                } else {
                    (
                        t!(
                            "Are you sure you want to discard changes to {file}?",
                            file = file_name
                        ),
                        t!("Discard Changes"),
                    )
                };
                workspace::confirm_prompt(
                    PromptLevel::Warning,
                    &message,
                    None,
                    confirm_text,
                    window,
                    cx,
                )
            };

            let this = cx.weak_entity();
            window
                .spawn(cx, async move |cx| {
                    if !prompt.await? {
                        return anyhow::Ok(());
                    }

                    this.update_in(cx, |this, window, cx| {
                        this.revert_entry(&entry, window, cx);
                    })?;

                    Ok(())
                })
                .detach();
            Some(())
        });
    }

    pub(super) fn revert_entries(
        &mut self,
        entries: Vec<GitStatusEntry>,
        skip_prompt: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = self.workspace.clone();
        let Some(active_repo) = self.active_repository.clone() else {
            return;
        };

        let prompt = if skip_prompt {
            Task::ready(Ok(true))
        } else {
            let mut details = entries
                .iter()
                .filter_map(|entry| entry.repo_path.as_ref().file_name())
                .map(|filename| filename.to_string())
                .take(5)
                .join("\n");
            if entries.len() > 5 {
                details.push('\n');
                details.push_str(&t!("and {count} more…", count = entries.len() - 5));
            }
            let all_created = entries.iter().all(|entry| entry.status.is_created());
            let (message, confirm_label) = if all_created {
                (t!("Trash these files?"), t!("Trash"))
            } else {
                (t!("Discard changes to these files?"), t!("Discard Changes"))
            };
            workspace::confirm_prompt(
                PromptLevel::Warning,
                &message,
                Some(&details),
                confirm_label,
                window,
                cx,
            )
        };

        let this = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                if !prompt.await? {
                    return anyhow::Ok(());
                }

                let created = this.update_in(cx, |this, window, cx| {
                    let staged = entries
                        .iter()
                        .filter(|entry| entry.status.staging().has_staged())
                        .cloned()
                        .collect::<Vec<_>>();
                    if !staged.is_empty() {
                        this.change_file_stage(false, staged, cx);
                    }
                    let tracked = entries
                        .iter()
                        .filter(|entry| !entry.status.is_created())
                        .cloned()
                        .collect::<Vec<_>>();
                    if !tracked.is_empty() {
                        this.perform_checkout(tracked, window, cx);
                    }
                    entries
                        .into_iter()
                        .filter(|entry| entry.status.is_created())
                        .collect::<Vec<_>>()
                })?;

                if created.is_empty() {
                    return Ok(());
                }
                let tasks = workspace.update(cx, |workspace, cx| {
                    created
                        .iter()
                        .filter_map(|entry| {
                            workspace.project().update(cx, |project, cx| {
                                let project_path = active_repo
                                    .read(cx)
                                    .repo_path_to_project_path(&entry.repo_path, cx)?;
                                project.delete_file(project_path, cx)
                            })
                        })
                        .collect::<Vec<_>>()
                })?;
                for task in tasks {
                    task.await?;
                }
                Ok(())
            })
            .detach_and_prompt_err(&t!("Failed to discard changes"), window, cx, |e, _, _| {
                Some(format!("{e}"))
            });
    }

    pub(super) fn add_to_gitignore(
        &mut self,
        _: &git::AddToGitignore,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        maybe!({
            let list_entry = self.entries.get(self.selected_entry?)?.clone();
            let entry = list_entry.status_entry()?.to_owned();

            if !entry.status.is_created() {
                return Some(());
            }

            let active_repository = self.active_repository.clone()?;
            let workspace = self.workspace.clone();
            let repo_path = entry.repo_path;

            let receiver = active_repository
                .update(cx, |repo, _| repo.add_path_to_gitignore(&repo_path, false));

            cx.spawn(async move |_, cx| {
                if let Err(e) = receiver.await? {
                    if let Some(workspace) = workspace.upgrade() {
                        cx.update(|cx| {
                            show_error_toast(workspace, "add to .gitignore", e, cx);
                        });
                    }
                }
                anyhow::Ok(())
            })
            .detach_and_log_err(cx);

            Some(())
        });
    }

    pub(super) fn add_to_git_info_exclude(
        &mut self,
        _: &git::AddToGitInfoExclude,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        maybe!({
            let list_entry = self.entries.get(self.selected_entry?)?.clone();
            let entry = list_entry.status_entry()?.to_owned();

            if !entry.status.is_created() {
                return Some(());
            }

            let active_repository = self.active_repository.clone()?;
            let workspace = self.workspace.clone();
            let repo_path = entry.repo_path;

            let receiver = active_repository.update(cx, |repo, _| {
                repo.add_path_to_git_info_exclude(&repo_path, false)
            });

            cx.spawn(async move |_, cx| {
                if let Err(e) = receiver.await? {
                    if let Some(workspace) = workspace.upgrade() {
                        cx.update(|cx| {
                            show_error_toast(workspace, "add to .git/info/exclude", e, cx);
                        });
                    }
                }
                anyhow::Ok(())
            })
            .detach_and_log_err(cx);

            Some(())
        });
    }

    pub(super) fn revert_entry(
        &mut self,
        entry: &GitStatusEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        maybe!({
            let active_repo = self.active_repository.clone()?;
            let path = active_repo
                .read(cx)
                .repo_path_to_project_path(&entry.repo_path, cx)?;
            let workspace = self.workspace.clone();

            if entry.status.staging().has_staged() {
                self.change_file_stage(false, vec![entry.clone()], cx);
            }
            let filename = path.path.file_name()?.to_string();

            if !entry.status.is_created() {
                self.perform_checkout(vec![entry.clone()], window, cx);
            } else {
                let prompt = prompt(&t!("Trash {file}?", file = filename), None, window, cx);
                cx.spawn_in(window, async move |_, cx| {
                    match prompt.await? {
                        TrashCancel::Trash => {}
                        TrashCancel::Cancel => return Ok(()),
                    }
                    let task = workspace.update(cx, |workspace, cx| {
                        workspace
                            .project()
                            .update(cx, |project, cx| project.trash_file(path, cx))
                    })?;
                    if let Some(task) = task {
                        task.await?;
                    }
                    Ok(())
                })
                .detach_and_prompt_err(
                    &t!("Failed to trash file"),
                    window,
                    cx,
                    |e, _, _| Some(format!("{e}")),
                );
            }
            Some(())
        });
    }

    pub(super) fn perform_checkout(
        &mut self,
        entries: Vec<GitStatusEntry>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = self.workspace.clone();
        let Some(active_repository) = self.active_repository.clone() else {
            return;
        };

        let task = cx.spawn_in(window, async move |this, cx| {
            let tasks: Vec<_> = workspace.update(cx, |workspace, cx| {
                workspace.project().update(cx, |project, cx| {
                    entries
                        .iter()
                        .filter_map(|entry| {
                            let path = active_repository
                                .read(cx)
                                .repo_path_to_project_path(&entry.repo_path, cx)?;
                            Some(project.open_buffer(path, cx))
                        })
                        .collect()
                })
            })?;

            let buffers = futures::future::join_all(tasks).await;

            this.update_in(cx, |this, window, cx| {
                let task = active_repository.update(cx, |repo, cx| {
                    repo.checkout_files(
                        "HEAD",
                        entries
                            .into_iter()
                            .map(|entries| entries.repo_path)
                            .collect(),
                        cx,
                    )
                });
                this.update_visible_entries(window, cx);
                cx.notify();
                task
            })?
            .await?;

            let tasks: Vec<_> = cx.update(|_, cx| {
                buffers
                    .iter()
                    .filter_map(|buffer| {
                        buffer.as_ref().ok()?.update(cx, |buffer, cx| {
                            buffer.is_dirty().then(|| buffer.reload(cx))
                        })
                    })
                    .collect()
            })?;

            futures::future::join_all(tasks).await;

            Ok(())
        });

        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;

            this.update_in(cx, |this, window, cx| {
                if let Err(err) = result {
                    this.update_visible_entries(window, cx);
                    this.show_error_toast("checkout", err, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn restore_tracked_files(
        &mut self,
        _: &RestoreTrackedFiles,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let entries = self
            .directory_context_descendants()
            .map(Self::staged_tracked_entries)
            .unwrap_or_else(|| Self::staged_tracked_entries(self.change_entries_by_path()));

        match entries.len() {
            0 => return,
            1 => return self.revert_entry(&entries[0], window, cx),
            _ => {}
        }
        let mut details = entries
            .iter()
            .filter_map(|entry| entry.repo_path.as_ref().file_name())
            .map(|filename| filename.to_string())
            .take(5)
            .join("\n");
        if entries.len() > 5 {
            details.push('\n');
            details.push_str(&t!("and {count} more…", count = entries.len() - 5));
        }

        #[derive(strum::EnumIter)]
        enum RestoreCancel {
            RestoreTrackedFiles,
            Cancel,
        }
        impl PromptChoice for RestoreCancel {
            fn buttons() -> Vec<PromptButton> {
                vec![
                    PromptButton::new(t!("Restore Tracked Files")),
                    PromptButton::cancel(t!("Cancel")),
                ]
            }
        }
        let prompt = prompt(
            &t!("Discard changes to these files?"),
            Some(&details),
            window,
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(RestoreCancel::RestoreTrackedFiles) = prompt.await {
                this.update_in(cx, |this, window, cx| {
                    this.perform_checkout(entries, window, cx);
                })
                .ok();
            }
        })
        .detach();
    }

    pub(super) fn clean_all(
        &mut self,
        _: &TrashUntrackedFiles,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = self.workspace.clone();
        let Some(active_repo) = self.active_repository.clone() else {
            return;
        };
        let to_delete = self
            .change_entries_by_path()
            .filter(|status_entry| status_entry.status.is_created())
            .cloned()
            .collect::<Vec<_>>();

        match to_delete.len() {
            0 => return,
            1 => return self.revert_entry(&to_delete[0], window, cx),
            _ => {}
        };

        let mut details = to_delete
            .iter()
            .map(|entry| {
                entry
                    .repo_path
                    .as_ref()
                    .file_name()
                    .map(|f| f.to_string())
                    .unwrap_or_default()
            })
            .take(5)
            .join("\n");

        if to_delete.len() > 5 {
            details.push('\n');
            details.push_str(&t!("and {count} more…", count = to_delete.len() - 5));
        }

        let prompt = prompt(&t!("Trash these files?"), Some(&details), window, cx);
        cx.spawn_in(window, async move |this, cx| {
            match prompt.await? {
                TrashCancel::Trash => {}
                TrashCancel::Cancel => return Ok(()),
            }
            let tasks = workspace.update(cx, |workspace, cx| {
                to_delete
                    .iter()
                    .filter_map(|entry| {
                        workspace.project().update(cx, |project, cx| {
                            let project_path = active_repo
                                .read(cx)
                                .repo_path_to_project_path(&entry.repo_path, cx)?;
                            project.trash_file(project_path, cx)
                        })
                    })
                    .collect::<Vec<_>>()
            })?;
            let total_count = tasks.len();
            let to_unstage = to_delete
                .into_iter()
                .filter(|entry| !entry.status.staging().is_fully_unstaged())
                .collect();
            this.update(cx, |this, cx| this.change_file_stage(false, to_unstage, cx))?;

            let results = futures::future::join_all(tasks).await;
            let errors: Vec<anyhow::Error> = results.into_iter().filter_map(|r| r.err()).collect();
            let failed_count = errors.len();
            if let Some(first_error) = errors.into_iter().next() {
                return Err(anyhow::anyhow!(
                    "{}",
                    t!(
                        "Failed to trash {failed_count} of {total_count} files: {error}",
                        failed_count = failed_count,
                        total_count = total_count,
                        error = format!("{first_error:#}")
                    )
                ));
            }
            Ok(())
        })
        .detach_and_prompt_err(&t!("Failed to trash files"), window, cx, |e, _, _| {
            Some(format!("{e}"))
        });
    }

    pub(super) fn change_all_files_stage(&mut self, stage: bool, cx: &mut Context<Self>) {
        let Some(active_repository) = self.active_repository.clone() else {
            return;
        };
        cx.spawn({
            async move |this, cx| {
                let result = this
                    .update(cx, |_this, cx| {
                        active_repository.update(cx, |repo, cx| {
                            if stage {
                                repo.stage_all(cx)
                            } else {
                                repo.unstage_all(cx)
                            }
                        })
                    })?
                    .await;

                this.update(cx, |this, cx| {
                    if let Err(err) = result {
                        this.show_error_toast(if stage { "add" } else { "reset" }, err, cx);
                    }
                    this.update_counts(active_repository.read(cx));
                    cx.notify()
                })
            }
        })
        .detach();
    }

    pub(super) fn stage_status_for_entry(entry: &GitStatusEntry, repo: &Repository) -> StageStatus {
        // Checking for current staged/unstaged file status is a chained operation:
        // 1. first, we check for any pending operation recorded in repository
        // 2. if there are no pending ops either running or finished, we then ask the repository
        //    for the most up-to-date file status read from disk - we do this since `entry` arg to this function `render_entry`
        //    is likely to be staled, and may lead to weird artifacts in the form of subsecond auto-uncheck/check on
        //    the checkbox's state (or flickering) which is undesirable.
        // 3. finally, if there is no info about this `entry` in the repo, we fall back to whatever status is encoded
        //    in `entry` arg.
        repo.pending_ops_for_path(&entry.repo_path)
            .and_then(|ops| {
                // In case the last operation in the list of pending operations
                // failed, we can't assume the stage status for this entry and
                // need to fallback to the actual state in the repo.
                if ops.last_op_errored() {
                    return None;
                }

                if ops.staging() || ops.staged() {
                    Some(StageStatus::Staged)
                } else {
                    Some(StageStatus::Unstaged)
                }
            })
            .or_else(|| {
                repo.status_for_path(&entry.repo_path)
                    .map(|status| status.status.staging())
            })
            .unwrap_or(entry.staging)
    }

    pub(super) fn directory_status_entries(&self, key: &TreeKey) -> Vec<GitStatusEntry> {
        let GitPanelViewMode::Tree(tree_state) = &self.view_mode else {
            return Vec::new();
        };
        tree_state
            .directory_descendants
            .get(key)
            .map(|descendants| descendants.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub(super) fn stage_status_for_directory(
        &self,
        entry: &GitTreeDirEntry,
        repo: &Repository,
    ) -> StageStatus {
        let GitPanelViewMode::Tree(tree_state) = &self.view_mode else {
            util::debug_panic!("We should never render a directory entry while in flat view mode");
            return StageStatus::Unstaged;
        };

        let Some(descendants) = tree_state.directory_descendants.get(&entry.key) else {
            return StageStatus::Unstaged;
        };

        let show_placeholders = self.show_placeholders && !self.has_staged_changes();
        let mut fully_staged_count = 0usize;
        let mut any_staged_or_partially_staged = false;

        for descendant in descendants {
            if show_placeholders && !descendant.status.is_created() {
                fully_staged_count += 1;
                any_staged_or_partially_staged = true;
            } else {
                match GitPanel::stage_status_for_entry(descendant, repo) {
                    StageStatus::Staged => {
                        fully_staged_count += 1;
                        any_staged_or_partially_staged = true;
                    }
                    StageStatus::PartiallyStaged => {
                        any_staged_or_partially_staged = true;
                    }
                    StageStatus::Unstaged => {}
                }
            }
        }

        if descendants.is_empty() {
            StageStatus::Unstaged
        } else if fully_staged_count == descendants.len() {
            StageStatus::Staged
        } else if any_staged_or_partially_staged {
            StageStatus::PartiallyStaged
        } else {
            StageStatus::Unstaged
        }
    }

    pub fn stage_all(&mut self, _: &StageAll, _window: &mut Window, cx: &mut Context<Self>) {
        self.change_all_files_stage(true, cx);
    }

    pub fn unstage_all(&mut self, _: &UnstageAll, _window: &mut Window, cx: &mut Context<Self>) {
        self.change_all_files_stage(false, cx);
    }

    pub(super) fn toggle_staged_for_entry(
        &mut self,
        entry: &GitListEntry,
        intent: StageIntent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(active_repository) = self.active_repository.clone() else {
            return;
        };
        let mut set_anchor: Option<RepoPath> = None;
        let mut clear_anchor = None;

        let (stage, repo_paths) = {
            let repo = active_repository.read(cx);
            match entry {
                GitListEntry::Status(status_entry)
                | GitListEntry::TreeStatus(GitTreeStatusEntry {
                    entry: status_entry,
                    ..
                }) => {
                    let repo_paths = vec![status_entry.clone()];
                    let stage = intent
                        .resolve_with(|| GitPanel::stage_status_for_entry(status_entry, &repo));

                    if stage {
                        set_anchor = Some(status_entry.repo_path.clone());
                    } else if let Some(op) = self.bulk_staging.clone()
                        && op.anchor == status_entry.repo_path
                    {
                        clear_anchor = Some(op.anchor);
                    }
                    (stage, repo_paths)
                }
                GitListEntry::Header(section) => {
                    let goal_staged_state = match intent {
                        StageIntent::Stage => true,
                        StageIntent::Unstage => false,
                        StageIntent::Toggle => !self.header_state(section.header).selected(),
                    };
                    let entries = self
                        .change_entries_by_path()
                        .filter(|status_entry| {
                            section.contains(status_entry, &repo)
                                && GitPanel::stage_status_for_entry(status_entry, &repo).as_bool()
                                    != Some(goal_staged_state)
                        })
                        .cloned()
                        .collect::<Vec<_>>();

                    (goal_staged_state, entries)
                }
                GitListEntry::Directory(entry) => {
                    let goal_stage =
                        intent.resolve_with(|| self.stage_status_for_directory(entry, repo));
                    let goal_staged_state = if goal_stage {
                        StageStatus::Staged
                    } else {
                        StageStatus::Unstaged
                    };

                    let entries = self
                        .view_mode
                        .tree_state()
                        .and_then(|state| state.directory_descendants.get(&entry.key))
                        .cloned()
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|status_entry| {
                            GitPanel::stage_status_for_entry(status_entry, &repo)
                                != goal_staged_state
                        })
                        .collect::<Vec<_>>();
                    (goal_stage, entries)
                }
                GitListEntry::EmptySection(_) => return,
            }
        };
        if let Some(anchor) = clear_anchor {
            if let Some(op) = self.bulk_staging.clone()
                && op.anchor == anchor
            {
                self.bulk_staging = None;
            }
        }
        if let Some(anchor) = set_anchor {
            self.set_bulk_staging_anchor(anchor, cx);
        }

        let conflicted = if stage {
            repo_paths
                .iter()
                .find(|entry| entry.status.is_conflicted())
                .cloned()
        } else {
            None
        };
        let Some(conflicted) = conflicted else {
            self.change_file_stage(stage, repo_paths, cx);
            return;
        };

        let file_name = conflicted
            .repo_path
            .file_name()
            .unwrap_or_default()
            .to_string();
        let abs_path = active_repository
            .read(cx)
            .work_directory_abs_path
            .join(conflicted.repo_path.as_std_path());
        let fs = self.fs.clone();
        let prompt_window = window.window_handle();
        cx.spawn(async move |this, cx| {
            // Git still reports the file as unmerged until it is staged, even
            // when every conflict was edited out and saved. Only warn when the
            // saved file still contains conflict markers.
            let still_has_markers = match fs.load(&abs_path).await {
                Ok(text) => text.lines().any(|line| {
                    line.starts_with("<<<<<<< ")
                        || line.starts_with(">>>>>>> ")
                        || line == "<<<<<<<"
                        || line == ">>>>>>>"
                        || line == "======="
                }),
                Err(_) => true,
            };
            if still_has_markers {
                let Ok(answer) = cx.update_window(prompt_window, |_, window, cx| {
                    window.prompt(
                        PromptLevel::Warning,
                        &t!(
                            "Are you sure you want to stage {file} with merge conflicts?",
                            file = file_name
                        ),
                        None,
                        &[
                            PromptButton::new(t!("Yes")),
                            PromptButton::cancel(t!("Cancel")),
                        ],
                        cx,
                    )
                }) else {
                    return;
                };
                if answer.await != Ok(0) {
                    return;
                }
            }
            this.update(cx, |this, cx| {
                this.change_file_stage(stage, repo_paths, cx);
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn change_file_stage(
        &mut self,
        stage: bool,
        entries: Vec<GitStatusEntry>,
        cx: &mut Context<Self>,
    ) {
        let Some(active_repository) = self.active_repository.clone() else {
            return;
        };
        cx.spawn({
            async move |this, cx| {
                let result = this
                    .update(cx, |this, cx| {
                        let task = active_repository.update(cx, |repo, cx| {
                            let repo_paths = entries
                                .iter()
                                .map(|entry| entry.repo_path.clone())
                                .unique()
                                .collect();
                            if stage {
                                repo.stage_entries(repo_paths, cx)
                            } else {
                                repo.unstage_entries(repo_paths, cx)
                            }
                        });
                        this.update_counts(active_repository.read(cx));
                        cx.notify();
                        task
                    })?
                    .await;

                this.update(cx, |this, cx| {
                    if let Err(err) = result {
                        this.show_error_toast(if stage { "add" } else { "reset" }, err, cx);
                        this.update_counts(active_repository.read(cx));
                    }
                    cx.notify();
                })
            }
        })
        .detach();
    }

    pub fn total_staged_count(&self) -> usize {
        self.tracked_staged_count + self.new_staged_count + self.conflicted_staged_count
    }
}
