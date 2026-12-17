use super::*;

impl GitPanel {
    pub(super) fn render_history_tab(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        v_flex().flex_1().size_full().overflow_hidden().map(|this| {
            let has_repo = self.active_repository.is_some();
            match &self.commit_history {
                _ if !has_repo => {
                    this.child(Self::render_history_placeholder(t!("No repository found")))
                }
                CommitHistory::Error(_) => this.child(Self::render_history_placeholder(t!(
                    "Failed to load commit history"
                ))),
                CommitHistory::Loading => this.child(Self::render_history_placeholder(t!(
                    "Loading Commit History…"
                ))),
                CommitHistory::Loaded(entries) if entries.is_empty() => {
                    this.child(Self::render_history_placeholder(t!("No commits yet")))
                }
                CommitHistory::Loaded(_) => match self.render_commit_history(window, cx) {
                    Some(history) => this.child(history),
                    None => this.child(Self::render_history_placeholder(t!(
                        "Failed to load commits"
                    ))),
                },
            }
        })
    }

    pub(super) fn render_history_placeholder(message: SharedString) -> impl IntoElement {
        h_flex()
            .flex_1()
            .justify_center()
            .child(Label::new(message).color(Color::Muted))
    }

    pub(super) fn commit_history_entries(&self) -> &[CommitHistoryEntry] {
        match &self.commit_history {
            CommitHistory::Loaded(entries) => entries,
            CommitHistory::Loading | CommitHistory::Error(_) => &[],
        }
    }

    pub(super) fn focused_history_row(&self) -> Option<HistoryRow> {
        self.history_rows.get(self.focused_history_entry?).copied()
    }

    pub(super) fn focus_history_row(&mut self, index: usize, cx: &mut Context<Self>) {
        self.focused_history_entry = Some(index);
        self.history_keyboard_nav = true;
        self.commit_history_list.scroll_to_reveal_item(index);
        cx.notify();
    }

    pub(super) fn select_next_history_entry(&mut self, cx: &mut Context<Self>) {
        let count = self.history_rows.len();
        if count == 0 {
            return;
        }
        let new_index = match self.focused_history_entry {
            None => 0,
            Some(i) => (i + 1).min(count - 1),
        };
        self.focus_history_row(new_index, cx);
    }

    pub(super) fn select_previous_history_entry(&mut self, cx: &mut Context<Self>) {
        if self.history_rows.is_empty() {
            return;
        }
        let new_index = match self.focused_history_entry {
            None => 0,
            Some(i) => i.saturating_sub(1),
        };
        self.focus_history_row(new_index, cx);
    }

    pub(super) fn confirm_history_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.focused_history_row() {
            Some(HistoryRow::Commit(commit)) => self.toggle_history_commit(commit, cx),
            Some(HistoryRow::File { commit, file, .. }) => {
                self.open_history_file(commit, file, false, window, cx)
            }
            Some(HistoryRow::Dir {
                commit,
                file,
                start,
                span,
                ..
            }) => self.toggle_history_dir(commit, file, start, span, cx),
            Some(HistoryRow::FilesStatus(_)) | None => {}
        }
    }

    pub(super) fn history_dir_info(
        &self,
        commit: usize,
        file: usize,
        start: usize,
        span: usize,
    ) -> Option<(SharedString, String)> {
        let file = self.history_commit_file(commit, file)?;
        let path = file.path.as_unix_str();
        let components: Vec<&str> = path.split('/').collect();
        let end = (start + span).min(components.len());
        Some((
            components[start..end].join("/").into(),
            components[..end].join("/"),
        ))
    }

    pub(super) fn is_history_dir_collapsed(&self, commit: usize, path: &str) -> bool {
        self.commit_history_entries()
            .get(commit)
            .is_some_and(|entry| {
                self.collapsed_history_dirs
                    .contains(&(entry.sha, path.to_string()))
            })
    }

    pub(super) fn toggle_history_dir(
        &mut self,
        commit: usize,
        file: usize,
        start: usize,
        span: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(sha) = self.commit_history_entries().get(commit).map(|e| e.sha) else {
            return;
        };
        let Some((_, path)) = self.history_dir_info(commit, file, start, span) else {
            return;
        };
        let key = (sha, path);
        if !self.collapsed_history_dirs.remove(&key) {
            self.collapsed_history_dirs.insert(key);
        }
        let anchor = self.history_anchor();
        self.rebuild_history_rows(anchor, cx);
        cx.notify();
    }

    pub(super) fn expand_history_row(&mut self, cx: &mut Context<Self>) {
        match self.focused_history_row() {
            Some(HistoryRow::Commit(commit)) if !self.is_history_commit_expanded(commit) => {
                self.toggle_history_commit(commit, cx)
            }
            Some(HistoryRow::Dir {
                commit,
                file,
                start,
                span,
                ..
            }) if self
                .history_dir_info(commit, file, start, span)
                .is_some_and(|(_, path)| self.is_history_dir_collapsed(commit, &path)) =>
            {
                self.toggle_history_dir(commit, file, start, span, cx)
            }
            _ => self.select_next_history_entry(cx),
        }
    }

    pub(super) fn collapse_history_row(&mut self, cx: &mut Context<Self>) {
        if let Some(HistoryRow::Dir {
            commit,
            file,
            start,
            span,
            ..
        }) = self.focused_history_row()
            && self
                .history_dir_info(commit, file, start, span)
                .is_some_and(|(_, path)| !self.is_history_dir_collapsed(commit, &path))
        {
            self.toggle_history_dir(commit, file, start, span, cx);
            return;
        }
        let commit = match self.focused_history_row() {
            Some(HistoryRow::Commit(commit)) if self.is_history_commit_expanded(commit) => commit,
            Some(
                HistoryRow::File { commit, .. }
                | HistoryRow::FilesStatus(commit)
                | HistoryRow::Dir { commit, .. },
            ) => commit,
            _ => {
                self.select_previous_history_entry(cx);
                return;
            }
        };
        self.toggle_history_commit(commit, cx);
        if let Some(index) = self
            .history_rows
            .iter()
            .position(|row| *row == HistoryRow::Commit(commit))
        {
            self.focus_history_row(index, cx);
        }
    }

    pub(super) fn is_history_commit_expanded(&self, commit: usize) -> bool {
        self.commit_history_entries()
            .get(commit)
            .is_some_and(|entry| self.expanded_history_commits.contains_key(&entry.sha))
    }

    pub(super) fn toggle_history_commit(&mut self, commit: usize, cx: &mut Context<Self>) {
        let Some(sha) = self
            .commit_history_entries()
            .get(commit)
            .map(|entry| entry.sha)
        else {
            return;
        };
        let anchor = self.history_anchor();
        if let Some(files) = self.expanded_history_commits.remove(&sha) {
            if let HistoryCommitFiles::Loaded(files) = files {
                self.collapsed_history_files.insert(sha, files);
            }
        } else if let Some(files) = self.collapsed_history_files.remove(&sha) {
            self.expanded_history_commits
                .insert(sha, HistoryCommitFiles::Loaded(files));
        } else {
            let Some(repository) = self.active_repository.clone() else {
                return;
            };
            let tree_diff = repository.update(cx, |repository, cx| {
                repository.diff_tree(
                    DiffTreeType::Since {
                        base: format!("{sha}^").into(),
                        head: sha.to_string().into(),
                    },
                    cx,
                )
            });
            let load_files = cx.spawn(async move |this, cx| {
                let files = match tree_diff.await {
                    Ok(Ok(tree_diff)) => Ok(history_files_from_tree_diff(tree_diff)),
                    _ => {
                        let commit_diff = repository.update(cx, |repository, _| {
                            repository.load_commit_diff(sha.to_string(), false)
                        });
                        match commit_diff.await {
                            Ok(Ok(commit_diff)) => Ok(history_files_from_commit_diff(commit_diff)),
                            Ok(Err(error)) => Err(error),
                            Err(canceled) => Err(canceled.into()),
                        }
                    }
                };
                this.update(cx, |this, cx| {
                    if !this.expanded_history_commits.contains_key(&sha) {
                        return;
                    }
                    let anchor = this.history_anchor();
                    let files = match files {
                        Ok(files) => HistoryCommitFiles::Loaded(files.into()),
                        Err(error) => {
                            log::error!("couldn't list the files changed in {sha}: {error:#}");
                            HistoryCommitFiles::Failed
                        }
                    };
                    this.expanded_history_commits.insert(sha, files);
                    this.rebuild_history_rows(anchor, cx);
                })
                .ok();
            });
            let reveal = cx.spawn(async move |this, cx| {
                cx.background_executor().timer(HISTORY_LOADING_DELAY).await;
                this.update(cx, |this, cx| {
                    let Some(HistoryCommitFiles::Loading { visible, .. }) =
                        this.expanded_history_commits.get_mut(&sha)
                    else {
                        return;
                    };
                    *visible = true;
                    let anchor = this.history_anchor();
                    this.rebuild_history_rows(anchor, cx);
                })
                .ok();
            });
            self.expanded_history_commits.insert(
                sha,
                HistoryCommitFiles::Loading {
                    visible: false,
                    _load: load_files,
                    _reveal: reveal,
                },
            );
        }
        self.rebuild_history_rows(anchor, cx);
    }

    pub(super) fn history_commit_index(&self, sha: Oid) -> Option<usize> {
        self.commit_history_entries()
            .iter()
            .position(|entry| entry.sha == sha)
    }

    pub(super) fn history_commit_file(&self, commit: usize, file: usize) -> Option<&HistoryFile> {
        let entry = self.commit_history_entries().get(commit)?;
        match self.expanded_history_commits.get(&entry.sha)? {
            HistoryCommitFiles::Loaded(files) => files.get(file),
            HistoryCommitFiles::Loading { .. } | HistoryCommitFiles::Failed => None,
        }
    }

    pub(super) fn open_history_file(
        &self,
        commit: usize,
        file: usize,
        secondary: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let behavior = Self::entry_click_action(secondary, cx);
        // A plain click opens a preview tab that the next click replaces; a
        // double click (secondary) keeps the tab.
        self.open_history_file_inner(commit, file, behavior, !secondary, window, cx);
    }

    pub(super) fn open_history_working_file(
        &self,
        commit: usize,
        file: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(file) = self.history_commit_file(commit, file) else {
            return;
        };
        let Some(repository) = self.active_repository.clone() else {
            return;
        };
        let Some(project_path) = repository
            .read(cx)
            .repo_path_to_project_path(&file.path, cx)
        else {
            return;
        };
        self.workspace
            .update(cx, |workspace, cx| {
                workspace
                    .open_path_preview(project_path, None, false, false, true, window, cx)
                    .detach_and_log_err(cx);
            })
            .ok();
    }

    pub(super) fn open_history_file_with(
        &self,
        commit: usize,
        file: usize,
        behavior: GitPanelClickBehavior,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_history_file_inner(commit, file, behavior, false, window, cx);
    }

    fn open_history_file_inner(
        &self,
        commit: usize,
        file: usize,
        behavior: GitPanelClickBehavior,
        preview: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(sha) = self
            .commit_history_entries()
            .get(commit)
            .map(|entry| entry.sha.to_string())
        else {
            return;
        };
        let Some(file) = self.history_commit_file(commit, file) else {
            return;
        };
        let Some(repository) = self.active_repository.clone() else {
            return;
        };
        let path = file.path.clone();
        let workspace = self.workspace.clone();
        match behavior {
            GitPanelClickBehavior::ProjectDiff => CommitView::open_file_in_commit(
                sha,
                repository.downgrade(),
                workspace,
                path,
                true,
                preview,
                window,
                cx,
            ),
            GitPanelClickBehavior::ViewFile if file.status != StatusCode::Deleted => {
                let commit_diff = repository.update(cx, |repository, _| {
                    repository.load_commit_diff(sha.clone(), false)
                });
                cx.spawn_in(window, async move |_, cx| {
                    let commit_diff = commit_diff.await??;
                    let text = commit_diff
                        .files
                        .into_iter()
                        .find(|file| file.path == path)
                        .filter(|file| !file.is_binary)
                        .and_then(|file| file.new_text);
                    cx.update(|window, cx| match text {
                        Some(text) => {
                            open_file_at_commit(&sha, path, text, repository, workspace, window, cx)
                        }
                        None => CommitView::open(
                            sha,
                            repository.downgrade(),
                            workspace,
                            None,
                            Some(path),
                            window,
                            cx,
                        ),
                    })?;
                    anyhow::Ok(())
                })
                .detach_and_log_err(cx);
            }
            GitPanelClickBehavior::FileDiff | GitPanelClickBehavior::ViewFile => {
                CommitView::open_file_in_commit(
                    sha,
                    repository.downgrade(),
                    workspace,
                    path,
                    false,
                    preview,
                    window,
                    cx,
                )
            }
        }
    }

    pub(super) fn history_row_key(&self, row: HistoryRow) -> Option<HistoryRowKey> {
        let entries = self.commit_history_entries();
        Some(match row {
            HistoryRow::Commit(commit) => HistoryRowKey::Commit(entries.get(commit)?.sha),
            HistoryRow::File { commit, file, .. } => {
                HistoryRowKey::File(entries.get(commit)?.sha, file)
            }
            HistoryRow::FilesStatus(commit) => HistoryRowKey::FilesStatus(entries.get(commit)?.sha),
            HistoryRow::Dir {
                commit,
                file,
                depth,
                ..
            } => HistoryRowKey::Dir(entries.get(commit)?.sha, file, depth),
        })
    }

    pub(super) fn history_anchor(&self) -> HistoryAnchor {
        let key_at = |index: usize| {
            self.history_rows
                .get(index)
                .and_then(|row| self.history_row_key(*row))
        };
        let scroll_top = self.commit_history_list.logical_scroll_top();
        HistoryAnchor {
            focused: self.focused_history_entry.and_then(key_at),
            scroll_top: key_at(scroll_top.item_ix).map(|key| (key, scroll_top.offset_in_item)),
        }
    }

    pub(super) fn history_row_index(&self, key: HistoryRowKey) -> Option<(usize, bool)> {
        let exact = self
            .history_rows
            .iter()
            .position(|row| self.history_row_key(*row) == Some(key));
        if let Some(index) = exact {
            return Some((index, true));
        }
        let commit = match key {
            HistoryRowKey::Commit(_) => return None,
            HistoryRowKey::File(sha, _)
            | HistoryRowKey::FilesStatus(sha)
            | HistoryRowKey::Dir(sha, _, _) => HistoryRowKey::Commit(sha),
        };
        self.history_rows
            .iter()
            .position(|row| self.history_row_key(*row) == Some(commit))
            .map(|index| (index, false))
    }

    pub(super) fn rebuild_history_rows(&mut self, anchor: HistoryAnchor, cx: &mut Context<Self>) {
        let tree_view = GitPanelSettings::get_global(cx).commits_tree_view;
        let entries = self.commit_history_entries();
        let mut rows = Vec::with_capacity(entries.len());
        for (commit, entry) in entries.iter().enumerate() {
            rows.push(HistoryRow::Commit(commit));
            match self.expanded_history_commits.get(&entry.sha) {
                None | Some(HistoryCommitFiles::Loading { visible: false, .. }) => {}
                Some(HistoryCommitFiles::Loaded(files)) if !files.is_empty() => {
                    if tree_view {
                        let mut root = HistoryTreeNode::default();
                        root.first_file = usize::MAX;
                        for (file, history_file) in files.iter().enumerate() {
                            let components: Vec<&str> =
                                history_file.path.as_unix_str().split('/').collect();
                            let mut node = &mut root;
                            for name in &components[..components.len().saturating_sub(1)] {
                                node = node.dirs.entry(name.to_string()).or_insert_with(|| {
                                    HistoryTreeNode {
                                        first_file: usize::MAX,
                                        ..Default::default()
                                    }
                                });
                                node.first_file = node.first_file.min(file);
                            }
                            node.files.push(file);
                        }
                        let sha = entry.sha;
                        let collapsed = |path: &str| {
                            self.collapsed_history_dirs
                                .contains(&(sha, path.to_string()))
                        };
                        push_history_tree_rows(&root, commit, 0, 0, "", &collapsed, &mut rows);
                    } else {
                        rows.extend((0..files.len()).map(|file| HistoryRow::File {
                            commit,
                            file,
                            depth: 0,
                        }));
                    }
                }
                Some(_) => rows.push(HistoryRow::FilesStatus(commit)),
            }
        }
        let old_rows = std::mem::replace(&mut self.history_rows, rows.into());
        let new_rows = &self.history_rows;
        let common_prefix = old_rows
            .iter()
            .zip(new_rows.iter())
            .take_while(|(old, new)| old == new)
            .count();
        let common_suffix = old_rows[common_prefix..]
            .iter()
            .rev()
            .zip(new_rows[common_prefix..].iter().rev())
            .take_while(|(old, new)| old == new)
            .count();
        if common_prefix != old_rows.len() || old_rows.len() != new_rows.len() {
            self.commit_history_list.splice_with_height_hints(
                common_prefix..old_rows.len() - common_suffix,
                new_rows[common_prefix..new_rows.len() - common_suffix]
                    .iter()
                    .map(|row| match row {
                        HistoryRow::Commit(_) => HISTORY_COMMIT_ROW_HEIGHT,
                        HistoryRow::File { .. }
                        | HistoryRow::FilesStatus(_)
                        | HistoryRow::Dir { .. } => HISTORY_FILE_ROW_HEIGHT,
                    }),
            );
        }

        if let Some((key, offset_in_item)) = anchor.scroll_top
            && let Some((item_ix, exact)) = self.history_row_index(key)
        {
            self.commit_history_list.scroll_to(ListOffset {
                item_ix,
                offset_in_item: if exact { offset_in_item } else { px(0.) },
            });
        }
        let count = self.history_rows.len();
        let focused = anchor
            .focused
            .and_then(|key| self.history_row_index(key))
            .map(|(index, _)| index)
            .or(self.focused_history_entry)
            .unwrap_or(0);
        self.focused_history_entry = (count > 0).then(|| focused.min(count - 1));
        self.apply_pending_history_reveal(cx);
        cx.notify();
    }

    pub fn reveal_commit(&mut self, sha: Oid, window: &mut Window, cx: &mut Context<Self>) {
        self.set_active_tab(GitPanelTab::History, window, cx);
        self.pending_history_reveal = Some(sha);
        self.apply_pending_history_reveal(cx);
        if self.pending_history_reveal.is_some() {
            // The commit may be many pages down.
            self.commit_history_limit = usize::MAX;
            self.load_commit_history(cx);
        }
    }

    fn apply_pending_history_reveal(&mut self, cx: &mut Context<Self>) {
        let Some(sha) = self.pending_history_reveal else {
            return;
        };
        if let Some((index, _)) = self.history_row_index(HistoryRowKey::Commit(sha)) {
            self.pending_history_reveal = None;
            self.focus_history_row(index, cx);
        }
    }

    pub(super) fn copy_history_path(&self, relative_path: &str, absolute: bool, cx: &mut App) {
        let text = if absolute {
            let Some(repository) = self.active_repository.as_ref() else {
                return;
            };
            let path = RepoPath::new(relative_path).ok();
            let Some(path) = path else {
                return;
            };
            repository
                .read(cx)
                .repo_path_to_abs_path(&path)
                .to_string_lossy()
                .into_owned()
        } else {
            relative_path.to_string()
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    pub(super) fn deploy_history_file_context_menu(
        &mut self,
        position: Point<Pixels>,
        row_index: usize,
        commit: usize,
        file: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(history_file) = self.history_commit_file(commit, file) else {
            return;
        };
        let relative_path = history_file.path.as_unix_str().to_string();
        let is_deleted = history_file.status == StatusCode::Deleted;
        let panel = cx.entity();
        let context_menu = ContextMenu::build(window, cx, |menu, _, _| {
            menu.context(self.focus_handle.clone())
                .entry(t!("Open Changes"), None, {
                    let panel = panel.clone();
                    move |window, cx| {
                        panel.update(cx, |this, cx| {
                            this.open_history_file_with(
                                commit,
                                file,
                                GitPanelClickBehavior::FileDiff,
                                window,
                                cx,
                            )
                        })
                    }
                })
                .item(ContextMenuEntry::new(t!("View File")).handler({
                    let panel = panel.clone();
                    move |window, cx| {
                        panel.update(cx, |this, cx| {
                            this.open_history_working_file(commit, file, window, cx)
                        })
                    }
                }))
                .item(
                    ContextMenuEntry::new(t!("View File at Revision"))
                        .disabled(is_deleted)
                        .handler({
                            let panel = panel.clone();
                            move |window, cx| {
                                panel.update(cx, |this, cx| {
                                    this.open_history_file_with(
                                        commit,
                                        file,
                                        GitPanelClickBehavior::ViewFile,
                                        window,
                                        cx,
                                    )
                                })
                            }
                        }),
                )
                .separator()
                .entry(t!("Copy Path"), None, {
                    let panel = panel.clone();
                    let relative_path = relative_path.clone();
                    move |_, cx| {
                        panel.update(cx, |this, cx| {
                            this.copy_history_path(&relative_path, true, cx)
                        })
                    }
                })
                .entry(t!("Copy Relative Path"), None, {
                    let panel = panel.clone();
                    let relative_path = relative_path.clone();
                    move |_, cx| {
                        panel.update(cx, |this, cx| {
                            this.copy_history_path(&relative_path, false, cx)
                        })
                    }
                })
        });
        self.focused_history_entry = Some(row_index);
        self.history_keyboard_nav = false;
        self.set_context_menu(context_menu, position, None, window, cx);
    }

    pub(super) fn deploy_history_dir_context_menu(
        &mut self,
        position: Point<Pixels>,
        row_index: usize,
        commit: usize,
        file: usize,
        start: usize,
        span: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((_, relative_path)) = self.history_dir_info(commit, file, start, span) else {
            return;
        };
        let panel = cx.entity();
        let context_menu = ContextMenu::build(window, cx, |menu, _, _| {
            menu.context(self.focus_handle.clone())
                .entry(t!("Copy Path"), None, {
                    let panel = panel.clone();
                    let relative_path = relative_path.clone();
                    move |_, cx| {
                        panel.update(cx, |this, cx| {
                            this.copy_history_path(&relative_path, true, cx)
                        })
                    }
                })
                .entry(t!("Copy Relative Path"), None, {
                    let panel = panel.clone();
                    let relative_path = relative_path.clone();
                    move |_, cx| {
                        panel.update(cx, |this, cx| {
                            this.copy_history_path(&relative_path, false, cx)
                        })
                    }
                })
        });
        self.focused_history_entry = Some(row_index);
        self.history_keyboard_nav = false;
        self.set_context_menu(context_menu, position, None, window, cx);
    }

    pub(super) fn deploy_history_context_menu(
        &mut self,
        position: Point<Pixels>,
        row_index: usize,
        commit: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(commit) = self.commit_history_entries().get(commit).cloned() else {
            return;
        };
        let Some(repository) = self.active_repository.as_ref() else {
            return;
        };
        let context_menu = commit_context_menu(
            CommitContextMenuData {
                sha: commit.sha,
                tag_names: commit.tag_names,
            },
            CommitContextMenuSource::GitPanel,
            None,
            self.focus_handle.clone(),
            Some(repository.downgrade()),
            self.workspace.clone(),
            window,
            cx,
        );
        self.focused_history_entry = Some(row_index);
        self.history_keyboard_nav = false;
        self.history_context_menu_commit = Some(commit.sha);
        self.set_context_menu(context_menu, position, None, window, cx);
    }

    pub(super) fn activate_changes_tab(
        &mut self,
        _: &ActivateChangesTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_active_tab(GitPanelTab::Changes, window, cx);
    }

    pub(super) fn activate_history_tab(
        &mut self,
        _: &ActivateHistoryTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_active_tab(GitPanelTab::History, window, cx);
    }

    pub(super) fn set_active_tab(
        &mut self,
        tab: GitPanelTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_tab == tab {
            return;
        }
        self.active_tab = tab;
        self.activation_focus_handle(cx).focus(window, cx);
        match tab {
            GitPanelTab::History => {
                self.load_commit_history(cx);
                self.reset_commit_history_scroll(cx);
            }
            GitPanelTab::Changes => {}
        }
        cx.notify();
    }

    pub(super) fn preload_commit_history(&mut self, cx: &mut Context<Self>) {
        let Some(active_repository) = self.active_repository.as_ref() else {
            return;
        };

        let Some(log_source) = Self::commit_history_log_source(active_repository, cx) else {
            return;
        };
        let log_order = LogOrder::DateOrder;

        // Kick off the git log fetch so data is ready when the user switches to History.
        // graph_data() is idempotent — if already loading/loaded, this is a no-op.
        active_repository.update(cx, |repository, cx| {
            repository.graph_data(log_source, log_order, 0..0, cx);
        });
    }

    pub(super) fn load_commit_history(&mut self, cx: &mut Context<Self>) {
        let Some(active_repository) = self.active_repository.clone() else {
            return;
        };

        if self._repo_subscriptions.is_empty() {
            self._repo_subscriptions.push(cx.subscribe(
                &active_repository,
                |this, _repo, event, cx| {
                    if let RepositoryEvent::GraphEvent(_, _) = event {
                        this.fetch_commit_history_entries(cx);
                    }
                },
            ));
            self._repo_subscriptions
                .push(cx.observe(&active_repository, |this, _repo, cx| {
                    this.refresh_merge_commits(cx);
                    this.refresh_base_compare(cx);
                    cx.notify();
                }));
        }

        self.refresh_merge_commits(cx);
        self.refresh_base_compare(cx);
        self.fetch_commit_history_entries(cx);
    }

    pub(super) fn fetch_commit_history_entries(&mut self, cx: &mut Context<Self>) {
        let Some(active_repository) = self.active_repository.clone() else {
            return;
        };

        let Some(log_source) = Self::commit_history_log_source(&active_repository, cx) else {
            // No HEAD commit at all (unborn/empty repository).
            self.set_commit_history(CommitHistory::Loaded(Rc::from([])), cx);
            return;
        };
        let log_order = LogOrder::DateOrder;

        let limit = self.commit_history_limit;
        let (mut entries, is_loading, error) = active_repository.update(cx, |repository, cx| {
            // One extra commit tells whether another page exists.
            let response =
                repository.graph_data(log_source, log_order, 0..limit.saturating_add(1), cx);
            let entries: Vec<CommitHistoryEntry> = response
                .commits
                .iter()
                .map(CommitHistoryEntry::from)
                .collect();
            (entries, response.is_loading, response.error)
        });

        let newest = entries.first().map(|entry| entry.sha);
        // A reload reports no commits until the first ones arrive, which says
        // nothing about whether the history changed.
        let history_changed = newest.is_some()
            && newest != self.commit_history_entries().first().map(|entry| entry.sha);
        if history_changed {
            // New commits or another branch start again from the first page,
            // unless a commit further down is still being looked for.
            if self.pending_history_reveal.is_none() {
                self.commit_history_limit = HISTORY_PAGE_SIZE;
            }
        } else if is_loading
            && error.is_none()
            && entries.len().min(limit) < self.commit_history_entries().len()
        {
            return;
        }
        self.commit_history_has_more = entries.len() > self.commit_history_limit;
        entries.truncate(self.commit_history_limit);
        self.set_commit_history(
            commit_history_from_response(entries.into(), is_loading, error),
            cx,
        );
        if history_changed && self.pending_history_reveal.is_none() {
            self.scroll_history_to_top();
        }
        if !is_loading {
            self.pending_history_reveal = None;
        }
    }

    /// Raises the number of commits shown to `limit`, if there are more.
    pub(super) fn load_more_commit_history(&mut self, limit: usize, cx: &mut Context<Self>) {
        if !self.commit_history_has_more || limit <= self.commit_history_limit {
            return;
        }
        self.commit_history_limit = limit;
        self.fetch_commit_history_entries(cx);
    }

    /// Goes back to the newest commits, dropping the pages loaded while
    /// scrolling.
    pub(super) fn reset_commit_history_scroll(&mut self, cx: &mut Context<Self>) {
        self.commit_history_limit = HISTORY_PAGE_SIZE;
        self.fetch_commit_history_entries(cx);
        self.scroll_history_to_top();
    }

    fn scroll_history_to_top(&mut self) {
        self.commit_history_list.scroll_to(ListOffset::default());
        self.focused_history_entry = (!self.history_rows.is_empty()).then_some(0);
    }

    pub(super) fn set_commit_history(
        &mut self,
        commit_history: CommitHistory,
        cx: &mut Context<Self>,
    ) {
        if self.commit_history == commit_history {
            return;
        }
        let anchor = self.history_anchor();
        if !matches!(commit_history, CommitHistory::Loaded(_)) {
            self.expanded_history_commits.clear();
            self.collapsed_history_files.clear();
        }
        self.commit_history = commit_history;
        self.rebuild_history_rows(anchor, cx);
    }

    pub(super) fn commit_history_log_source(
        active_repository: &Entity<Repository>,
        cx: &App,
    ) -> Option<LogSource> {
        let repository = active_repository.read(cx);
        let head_commit = repository.head_commit.as_ref()?;
        if let Some(branch) = repository.branch.as_ref() {
            Some(LogSource::Branch(branch.name().to_string().into()))
        } else {
            Some(LogSource::Sha(head_commit.sha.as_ref().parse().ok()?))
        }
    }

    pub(super) fn git_remote(&self, cx: &mut App) -> Option<GitRemote> {
        let repo = self.active_repository.as_ref()?;
        let remote_url = repo.read(cx).default_remote_url()?;
        let provider_registry = GitHostingProviderRegistry::default_global(cx);
        let (provider, parsed) = parse_git_remote_url(provider_registry, &remote_url)?;
        Some(GitRemote {
            host: provider,
            owner: parsed.owner.into(),
            repo: parsed.repo.into(),
        })
    }

    pub(super) fn render_commit_history(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let CommitHistory::Loaded(_) = &self.commit_history else {
            return None;
        };
        self.active_repository.as_ref()?;

        Some(
            v_flex()
                .flex_1()
                .size_full()
                .overflow_hidden()
                .child(
                    list(
                        self.commit_history_list.clone(),
                        cx.processor(|this, row_index, window, cx| {
                            this.render_history_row(row_index, window, cx)
                        }),
                    )
                    .size_full(),
                )
                .vertical_scrollbar_for(&self.commit_history_list, window, cx),
        )
    }

    pub(super) fn render_history_row(
        &self,
        row_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.commit_history_has_more
            && row_index + HISTORY_LOAD_AHEAD_ROWS >= self.history_rows.len()
        {
            let limit = self
                .commit_history_entries()
                .len()
                .saturating_add(HISTORY_PAGE_SIZE);
            // Deferred because this runs while the list is being laid out.
            cx.defer_in(window, move |this, _, cx| {
                this.load_more_commit_history(limit, cx)
            });
        }
        match self.history_rows.get(row_index).copied() {
            Some(HistoryRow::Commit(commit)) => {
                self.render_history_commit_row(row_index, commit, window, cx)
            }
            Some(HistoryRow::File {
                commit,
                file,
                depth,
            }) => self.render_history_file_row(row_index, commit, file, depth, window, cx),
            Some(HistoryRow::FilesStatus(commit)) => self.render_history_files_status(commit),
            Some(HistoryRow::Dir {
                commit,
                file,
                depth,
                start,
                span,
            }) => self.render_history_dir_row(row_index, commit, file, depth, start, span, cx),
            None => Empty.into_any_element(),
        }
    }

    pub(super) fn history_row_is_focused(&self, row_index: usize, window: &Window) -> bool {
        self.focused_history_entry == Some(row_index)
            && self.focus_handle.is_focused(window)
            && self.history_keyboard_nav
    }

    pub(super) fn render_history_commit_row(
        &self,
        row_index: usize,
        commit: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(entry) = self.commit_history_entries().get(commit).cloned() else {
            return Empty.into_any_element();
        };
        let Some(repository) = self.active_repository.clone() else {
            return Empty.into_any_element();
        };
        let data = repository.update(cx, |repository, cx| {
            match repository.fetch_commit_data(entry.sha, false, cx) {
                CommitDataState::Loaded(data) => Some(data.clone()),
                CommitDataState::Loading(_) => None,
            }
        });
        let ahead_count = repository
            .read(cx)
            .branch
            .as_ref()
            .and_then(|b| b.upstream.as_ref())
            .and_then(|u| u.tracking.status())
            .map(|s| s.ahead as usize)
            .unwrap_or(0);
        let remote = self.git_remote(cx);
        let has_context_menu = self.context_menu.is_some();
        let is_context_menu_target =
            self.context_menu.is_some() && self.history_context_menu_commit == Some(entry.sha);
        let is_expanded = self.expanded_history_commits.contains_key(&entry.sha);
        let sha = entry.sha;

        let sha_string = entry.sha.to_string();
        let sha_shared: SharedString = sha_string.clone().into();

        let (subject, author_name, author_email, timestamp): (
            SharedString,
            SharedString,
            Option<SharedString>,
            Option<i64>,
        ) = match &data {
            Some(data) => (
                data.subject.clone(),
                data.author_name.clone(),
                Some(data.author_email.clone()),
                Some(data.commit_timestamp),
            ),
            None => (t!("Loading…"), "".into(), None, None),
        };

        let local_offset = time::UtcOffset::current_local_offset().unwrap_or(time::UtcOffset::UTC);
        let now = time::OffsetDateTime::now_utc();
        let relative_time: SharedString = timestamp
            .and_then(|ts| time::OffsetDateTime::from_unix_timestamp(ts).ok())
            .map(|dt| {
                time_format::format_localized_timestamp(
                    dt,
                    now,
                    local_offset,
                    time_format::TimestampFormat::Relative,
                )
                .into()
            })
            .unwrap_or_else(|| "".into());

        let avatar = CommitAvatar::new(&sha_shared, author_email, remote.as_ref())
            .size(px(14.))
            .render(window, cx);

        let is_unpushed = commit < ahead_count;

        let remote_commit_link = remote.as_ref().map(|remote| {
            let parsed_remote = git::ParsedGitRemote {
                owner: remote.owner.as_ref().into(),
                repo: remote.repo.as_ref().into(),
            };
            let url = remote
                .host
                .build_commit_permalink(
                    &parsed_remote,
                    git::BuildCommitPermalinkParams { sha: &sha_string },
                )
                .to_string();
            (remote.host.name(), url)
        });

        let ref_names = entry.ref_names.clone();
        let tooltip_panel = cx.entity();
        let tooltip_repository = repository.clone();
        let tooltip_sha = sha_shared.clone();
        let row_group: SharedString = format!("commit_row_{}", row_index).into();
        let copy_sha = sha_string.clone();
        let colors = cx.theme().colors();
        let overlay_bg = colors.panel_background.blend(colors.element_hover);

        h_flex()
            .id(("commit-history-item", row_index))
            .group(row_group.clone())
            .relative()
            .cursor_pointer()
            .w_full()
            .h(self.list_item_height())
            .px_2()
            .gap_1p5()
            .border_1()
            .border_color(gpui::transparent_black())
            .when(self.history_row_is_focused(row_index, window), |this| {
                this.border_color(cx.theme().colors().panel_focused_border)
            })
            .hover(|s| s.bg(cx.theme().colors().element_hover))
            .when(is_context_menu_target, |this| {
                this.bg(cx.theme().colors().element_hover)
            })
            .child(
                Icon::new(if is_expanded {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .size(IconSize::XSmall)
                .color(Color::Muted),
            )
            .when(
                GitPanelSettings::get_global(cx).commits_show_avatars,
                |this| this.child(div().flex_none().child(avatar)),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .items_baseline()
                    .child(
                        div()
                            .flex_shrink_0()
                            .max_w_full()
                            .overflow_hidden()
                            .child(Label::new(subject).truncate()),
                    )
                    .child({
                        let mut meta = h_flex()
                            .min_w_0()
                            .overflow_hidden()
                            .gap_1p5()
                            .pl_1p5()
                            .items_baseline()
                            .when(is_unpushed, |this| {
                                this.child(
                                    div().self_center().flex_none().child(
                                        Icon::new(IconName::ArrowUp)
                                            .size(IconSize::XSmall)
                                            .color(Color::Muted),
                                    ),
                                )
                            })
                            .when(!relative_time.is_empty(), |this| {
                                this.child(
                                    div().flex_none().relative().top(px(0.75)).child(
                                        Label::new(relative_time)
                                            .size(LabelSize::Custom(gpui::rems(0.9)))
                                            .color(Color::Muted)
                                            .single_line(),
                                    ),
                                )
                            })
                            .when(!author_name.is_empty(), |this| {
                                this.child(
                                    div().flex_none().relative().top(px(0.75)).child(
                                        Label::new(author_name.clone())
                                            .size(LabelSize::Custom(gpui::rems(0.9)))
                                            .color(Color::Muted)
                                            .single_line(),
                                    ),
                                )
                            });
                        meta.style().flex_shrink = Some(1000.);
                        meta
                    }),
            )
            .child(
                h_flex()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right_0()
                    .pl_1()
                    .pr_1()
                    .bg(overlay_bg)
                    .invisible()
                    .group_hover(row_group, |style| style.visible())
                    .when(commit == 0, |this| {
                        this.child(
                            IconButton::new(("commit-history-undo", row_index), IconName::Undo)
                                .icon_size(IconSize::Medium)
                                .hover_background(row_action_hover(cx))
                                .tooltip(Tooltip::text(t!("Undo Commit")))
                                .on_click(move |_, window, cx| {
                                    window.dispatch_action(git::Uncommit.boxed_clone(), cx);
                                    cx.stop_propagation();
                                }),
                        )
                    })
                    .when(commit == 0 && is_unpushed, |this| {
                        this.child(
                            IconButton::new(("commit-history-push", row_index), IconName::ArrowUp)
                                .icon_size(IconSize::Medium)
                                .hover_background(row_action_hover(cx))
                                .tooltip(Tooltip::text(t!("Push")))
                                .on_click(move |_, window, cx| {
                                    window.dispatch_action(git::Push.boxed_clone(), cx);
                                    cx.stop_propagation();
                                }),
                        )
                    })
                    .child(
                        IconButton::new(
                            ("commit-history-open-changes", row_index),
                            IconName::DiffMultiple,
                        )
                        .icon_size(IconSize::Medium)
                        .hover_background(row_action_hover(cx))
                        .tooltip(Tooltip::text(t!("Open All Changes")))
                        .on_click({
                            let sha = sha_string.clone();
                            let repository = repository.downgrade();
                            let workspace = self.workspace.clone();
                            move |_, window, cx| {
                                CommitView::open(
                                    sha.clone(),
                                    repository.clone(),
                                    workspace.clone(),
                                    None,
                                    None,
                                    window,
                                    cx,
                                );
                                cx.stop_propagation();
                            }
                        }),
                    )
                    .child(
                        IconButton::new(("commit-history-copy", row_index), IconName::Copy)
                            .icon_size(IconSize::Medium)
                            .hover_background(row_action_hover(cx))
                            .tooltip(Tooltip::text(t!("Copy Commit SHA")))
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copy_sha.clone()));
                                cx.stop_propagation();
                            }),
                    )
                    .when_some(remote_commit_link, |this, (provider_name, url)| {
                        this.child(
                            IconButton::new(("commit-history-remote", row_index), IconName::Globe)
                                .icon_size(IconSize::Medium)
                                .hover_background(row_action_hover(cx))
                                .icon_color(Color::Accent)
                                .tooltip(Tooltip::text(t!(
                                    "Open Commit on {provider}",
                                    provider = provider_name
                                )))
                                .on_click(move |_, _, cx| {
                                    cx.open_url(url.as_str());
                                    cx.stop_propagation();
                                }),
                        )
                    }),
            )
            .when(!has_context_menu, |this| {
                this.hoverable_tooltip(move |window, cx| {
                    GitPanelMessageTooltip::new(
                        tooltip_panel.clone(),
                        tooltip_sha.clone(),
                        ref_names.clone(),
                        tooltip_repository.clone(),
                        window,
                        cx,
                    )
                    .into()
                })
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    this.active_tab = GitPanelTab::History;
                    this.focused_history_entry = Some(row_index);
                    this.history_keyboard_nav = false;
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.deploy_history_context_menu(event.position, row_index, commit, window, cx);
                    cx.stop_propagation();
                }),
            )
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                if event.click_count() > 1 {
                    return;
                }
                if let Some(commit) = this.history_commit_index(sha) {
                    this.toggle_history_commit(commit, cx);
                }
            }))
            .into_any_element()
    }

    pub(super) fn render_history_file_row(
        &self,
        row_index: usize,
        commit: usize,
        file_index: usize,
        depth: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(file) = self.history_commit_file(commit, file_index) else {
            return Empty.into_any_element();
        };
        let file_name: SharedString = file
            .path
            .file_name()
            .map(|name| name.to_string())
            .unwrap_or_default()
            .into();
        let directory: SharedString = file
            .path
            .parent()
            .map(|parent| parent.as_unix_str().to_string())
            .unwrap_or_default()
            .into();
        let Some(sha) = self
            .commit_history_entries()
            .get(commit)
            .map(|entry| entry.sha)
        else {
            return Empty.into_any_element();
        };
        let (status_letter, status_color) = history_status_style(file.status);
        let tree_view = GitPanelSettings::get_global(cx).commits_tree_view;
        let (indent, directory) = if tree_view {
            (px(depth as f32 * TREE_INDENT), SharedString::default())
        } else {
            (px(TREE_INDENT), directory)
        };
        let file_icon = self.history_file_icon(file.path.as_unix_str(), file.status, tree_view, cx);
        let row_group: SharedString = format!("history_file_row_{}", row_index).into();
        let can_open_file = file.status != StatusCode::Deleted;
        let open_path = file.path.clone();

        h_flex()
            .id(("commit-history-file", row_index))
            .group(row_group.clone())
            .relative()
            .children(history_indent_guides(if tree_view { depth } else { 0 }, cx))
            .cursor_pointer()
            .w_full()
            .min_w_0()
            .h(self.list_item_height())
            .pl(px(HISTORY_CHILD_INDENT) + indent)
            .pr_1()
            .gap_1()
            .children(file_icon)
            .border_1()
            .border_color(gpui::transparent_black())
            .when(self.history_row_is_focused(row_index, window), |this| {
                this.border_color(cx.theme().colors().panel_focused_border)
            })
            .hover(|s| s.bg(cx.theme().colors().element_hover))
            .child(
                h_flex()
                    .min_w_0()
                    .flex_1()
                    .gap_1()
                    .items_baseline()
                    .child(
                        div().min_w_0().child(
                            Label::new(file_name)
                                .color(status_color)
                                .when(file.status == StatusCode::Deleted, Label::strikethrough)
                                .truncate(),
                        ),
                    )
                    .when(!directory.is_empty(), |this| {
                        this.child(
                            div().min_w_0().flex_1().relative().top(px(0.75)).child(
                                Label::new(directory)
                                    .size(LabelSize::Custom(gpui::rems(0.9)))
                                    .color(Color::Muted)
                                    .truncate_start(),
                            ),
                        )
                    }),
            )
            .child(
                h_flex()
                    .id(("commit-history-file-actions", row_index))
                    .flex_none()
                    .w_0()
                    .overflow_hidden()
                    .group_hover(row_group, |style| style.w_auto())
                    .when(can_open_file, |this| {
                        this.child(
                            IconButton::new(
                                ("commit-history-file-open", row_index),
                                IconName::File,
                            )
                            .icon_size(IconSize::Small)
                            .hover_background(row_action_hover(cx))
                            .tooltip(Tooltip::text(t!("Open File")))
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    let Some(repository) = this.active_repository.clone() else {
                                        return;
                                    };
                                    let Some(project_path) = repository
                                        .read(cx)
                                        .repo_path_to_project_path(&open_path, cx)
                                    else {
                                        return;
                                    };
                                    this.workspace
                                        .update(cx, |workspace, cx| {
                                            workspace
                                                .open_path_preview(
                                                    project_path,
                                                    None,
                                                    false,
                                                    false,
                                                    true,
                                                    window,
                                                    cx,
                                                )
                                                .detach_and_log_err(cx);
                                        })
                                        .ok();
                                    cx.stop_propagation();
                                },
                            )),
                        )
                    })
                    .child(
                        IconButton::new(("commit-history-file-diff", row_index), IconName::Diff)
                            .icon_size(IconSize::Small)
                            .hover_background(row_action_hover(cx))
                            .tooltip(Tooltip::text(t!("Open Changes")))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if let Some(commit) = this.history_commit_index(sha) {
                                    this.open_history_file_with(
                                        commit,
                                        file_index,
                                        GitPanelClickBehavior::FileDiff,
                                        window,
                                        cx,
                                    );
                                }
                                cx.stop_propagation();
                            })),
                    ),
            )
            .child(
                div().w_4().flex_none().flex().justify_center().child(
                    Label::new(status_letter)
                        .size(LabelSize::Small)
                        .color(status_color),
                ),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    this.active_tab = GitPanelTab::History;
                    this.focused_history_entry = Some(row_index);
                    this.history_keyboard_nav = false;
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.deploy_history_file_context_menu(
                        event.position,
                        row_index,
                        commit,
                        file_index,
                        window,
                        cx,
                    );
                    cx.stop_propagation();
                }),
            )
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                if let Some(commit) = this.history_commit_index(sha) {
                    this.open_history_file(commit, file_index, event.click_count() > 1, window, cx);
                }
            }))
            .into_any_element()
    }

    pub(super) fn history_folder_indicators(
        &self,
        path: &str,
        collapsed: bool,
        cx: &App,
    ) -> AnyElement {
        let folder_indicator = GitPanelSettings::get_global(cx).folder_indicator;
        let expanded = !collapsed;
        let indicators = FileIcons::get_folder_indicators(
            folder_indicator,
            expanded,
            std::path::Path::new(path),
            cx,
        );
        let render = |themed: Option<SharedString>, fallback: IconName| {
            themed
                .map(Icon::from_path)
                .unwrap_or_else(|| Icon::new(fallback))
                .size(IconSize::Small)
                .color(Color::Muted)
        };
        let mut children = Vec::new();
        if folder_indicator.shows_chevron() {
            children.push(render(
                indicators.chevron,
                if expanded {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                },
            ));
        }
        if folder_indicator.shows_icon() {
            children.push(render(
                indicators.icon,
                if expanded {
                    IconName::FolderOpen
                } else {
                    IconName::Folder
                },
            ));
        }
        h_flex()
            .flex_none()
            .gap_0p5()
            .children(children)
            .into_any_element()
    }

    pub(super) fn history_file_icon(
        &self,
        path: &str,
        status: StatusCode,
        tree_view: bool,
        cx: &App,
    ) -> Option<AnyElement> {
        let settings = GitPanelSettings::get_global(cx);
        let status_icon = (settings.status_style != StatusStyle::LabelColor)
            .then(|| git_status_icon(status.worktree()));
        let file_icon = settings.file_icons.then(|| {
            FileIcons::get_icon(std::path::Path::new(path), cx)
                .map(Icon::from_path)
                .unwrap_or_else(|| Icon::new(IconName::File))
                .size(IconSize::Small)
                .color(Color::Muted)
        });
        if file_icon.is_none() && status_icon.is_none() {
            return None;
        }
        let folder_indicator = settings.folder_indicator;
        let reserves_chevron_slot = tree_view
            && file_icon.is_some()
            && folder_indicator.shows_chevron()
            && folder_indicator.shows_icon();
        Some(
            h_flex()
                .flex_none()
                .gap_1()
                .when(reserves_chevron_slot, |this| {
                    this.child(
                        h_flex()
                            .size(IconSize::Small.rems())
                            .invisible()
                            .flex_none(),
                    )
                })
                .children(file_icon)
                .children(status_icon)
                .into_any_element(),
        )
    }

    pub(super) fn render_history_dir_row(
        &self,
        row_index: usize,
        commit: usize,
        file: usize,
        depth: usize,
        start: usize,
        span: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some((name, path)) = self.history_dir_info(commit, file, start, span) else {
            return Empty.into_any_element();
        };
        let collapsed = self.is_history_dir_collapsed(commit, &path);
        h_flex()
            .id(("commit-history-dir", row_index))
            .relative()
            .children(history_indent_guides(depth, cx))
            .cursor_pointer()
            .w_full()
            .min_w_0()
            .h(self.list_item_height())
            .pl(px(HISTORY_CHILD_INDENT) + px(depth as f32 * TREE_INDENT))
            .pr_1()
            .gap_1()
            .border_1()
            .border_color(gpui::transparent_black())
            .hover(|s| s.bg(cx.theme().colors().element_hover))
            .child(self.history_folder_indicators(&path, collapsed, cx))
            .child(div().min_w_0().child(Label::new(name).truncate()))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    this.active_tab = GitPanelTab::History;
                    this.focused_history_entry = Some(row_index);
                    this.history_keyboard_nav = false;
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.deploy_history_dir_context_menu(
                        event.position,
                        row_index,
                        commit,
                        file,
                        start,
                        span,
                        window,
                        cx,
                    );
                    cx.stop_propagation();
                }),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.toggle_history_dir(commit, file, start, span, cx);
            }))
            .into_any_element()
    }

    pub(super) fn render_history_files_status(&self, commit: usize) -> AnyElement {
        let files = self
            .commit_history_entries()
            .get(commit)
            .and_then(|entry| self.expanded_history_commits.get(&entry.sha));
        let message = match files {
            Some(HistoryCommitFiles::Loading { .. }) => t!("Loading…"),
            Some(HistoryCommitFiles::Failed) => t!("Couldn't load the changed files"),
            Some(HistoryCommitFiles::Loaded(_)) | None => t!("No changed files"),
        };
        h_flex()
            .w_full()
            .py_0p5()
            .pl_6()
            .pr_2()
            .child(
                Label::new(message)
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .into_any_element()
    }
}
