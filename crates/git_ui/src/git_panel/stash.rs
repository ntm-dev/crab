use super::*;

impl GitPanel {
    pub fn stash_pop(&mut self, _: &StashPop, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(active_repository) = self.active_repository.clone() else {
            return;
        };

        cx.spawn({
            async move |this, cx| {
                let stash_task = active_repository
                    .update(cx, |repo, cx| repo.stash_pop(None, cx))
                    .await;
                this.update(cx, |this, cx| {
                    stash_task
                        .map_err(|e| {
                            this.show_error_toast("stash pop", e, cx);
                        })
                        .ok();
                    cx.notify();
                })
            }
        })
        .detach();
    }

    pub fn stash_apply(&mut self, _: &StashApply, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(active_repository) = self.active_repository.clone() else {
            return;
        };

        cx.spawn({
            async move |this, cx| {
                let stash_task = active_repository
                    .update(cx, |repo, cx| repo.stash_apply(None, cx))
                    .await;
                this.update(cx, |this, cx| {
                    stash_task
                        .map_err(|e| {
                            this.show_error_toast("stash apply", e, cx);
                        })
                        .ok();
                    cx.notify();
                })
            }
        })
        .detach();
    }

    pub fn stash_all(&mut self, _: &StashAll, window: &mut Window, cx: &mut Context<Self>) {
        self.prompt_for_stash_message(StashKind::All, window, cx);
    }

    pub fn stash_tracked(&mut self, _: &StashTracked, window: &mut Window, cx: &mut Context<Self>) {
        self.prompt_for_stash_message(StashKind::Tracked, window, cx);
    }

    pub fn stash_staged(&mut self, _: &StashStaged, window: &mut Window, cx: &mut Context<Self>) {
        self.prompt_for_stash_message(StashKind::Staged, window, cx);
    }

    pub(super) fn prompt_for_stash_message(
        &mut self,
        kind: StashKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_repository.is_none() {
            return;
        }
        // `git::StashAll` is also registered on the workspace, which dispatches it while
        // `Workspace` is leased, so opening the modal inline would re-enter that update.
        cx.defer_in(window, move |this, window, cx| {
            let panel = cx.entity().downgrade();
            this.workspace
                .update(cx, |workspace, cx| {
                    workspace.toggle_modal(window, cx, |window, cx| {
                        StashMessageModal::new(panel, kind, window, cx)
                    });
                })
                .ok();
        });
    }

    pub(super) fn perform_stash(
        &mut self,
        kind: StashKind,
        message: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(active_repository) = self.active_repository.clone() else {
            return;
        };

        cx.spawn({
            async move |this, cx| {
                let stash_task = active_repository
                    .update(cx, |repo, cx| match kind {
                        StashKind::All => repo.stash_all(message, cx),
                        StashKind::Tracked => repo.stash_tracked(message, cx),
                        StashKind::Staged => repo.stash_staged(message, cx),
                    })
                    .await;
                this.update(cx, |this, cx| {
                    stash_task
                        .map_err(|e| {
                            this.show_error_toast(kind.error_action(), e, cx);
                        })
                        .ok();
                    cx.notify();
                })
            }
        })
        .detach();
    }

    pub(super) fn render_stashes_section(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let repo = self.active_repository.clone()?;
        let stash = repo.read(cx).cached_stash();
        let collapsed = self.stashes_collapsed;
        let count = stash.entries.len();
        let colors = cx.theme().colors();
        let hover_bg = colors.ghost_element_hover;
        let border_variant = colors.border_variant;
        let panel_background = colors.panel_background;

        let header = self
            .section_drag_handle(
                h_flex().id("stashes-header"),
                SECTION_STASHES,
                t!("Stashes").into(),
                cx,
            )
            .h(self.list_item_height())
            .w_full()
            .pl_2p5()
            .pr_2()
            .gap_1()
            .cursor_pointer()
            .hover(|style| style.bg(hover_bg))
            .child(
                Icon::new(if collapsed {
                    IconName::ChevronRight
                } else {
                    IconName::ChevronDown
                })
                .size(IconSize::XSmall)
                .color(Color::Muted),
            )
            .child(Label::new(t!("Stashes")))
            .child(
                div().relative().top(px(0.75)).child(
                    Label::new(count.to_string())
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                ),
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.stashes_collapsed = !this.stashes_collapsed;
                cx.notify();
            }));

        let rows = (!collapsed).then(|| {
            v_flex()
                .id("stash-rows")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                // The scrollbar only sees the list through this handle.
                .track_scroll(&self.stashes_scroll_handle)
                .children(stash.entries.iter().map(|entry| {
                    let index = entry.index;
                    let group: SharedString = format!("stash_row_{}", index).into();
                    let message: SharedString = if entry.message.is_empty() {
                        format!("stash@{{{}}}", index).into()
                    } else {
                        entry.message.clone().into()
                    };
                    let branch = entry.branch.clone();
                    let expanded_files = self.expanded_stashes.get(&entry.oid);
                    let is_expanded = expanded_files.is_some();
                    let file_rows: Vec<AnyElement> = match expanded_files {
                        Some(Some(files)) => {
                            let stash_oid = entry.oid;
                            let mut stash_rows = Vec::new();
                            if GitPanelSettings::get_global(cx).tree_view {
                                let mut root = HistoryTreeNode {
                                    first_file: usize::MAX,
                                    ..Default::default()
                                };
                                for (file_index, file) in files.iter().enumerate() {
                                    let components: Vec<&str> =
                                        file.path.as_unix_str().split('/').collect();
                                    let mut node = &mut root;
                                    for name in &components[..components.len().saturating_sub(1)] {
                                        node = node.dirs.entry(name.to_string()).or_insert_with(
                                            || HistoryTreeNode {
                                                first_file: usize::MAX,
                                                ..Default::default()
                                            },
                                        );
                                        node.first_file = node.first_file.min(file_index);
                                    }
                                    node.files.push(file_index);
                                }
                                let collapsed = |path: &str| {
                                    self.collapsed_history_dirs
                                        .contains(&(stash_oid, path.to_string()))
                                };
                                push_history_tree_rows(
                                    &root,
                                    index,
                                    0,
                                    0,
                                    "",
                                    &collapsed,
                                    &mut stash_rows,
                                );
                            } else {
                                stash_rows.extend((0..files.len()).map(|file| HistoryRow::File {
                                    commit: index,
                                    file,
                                    depth: 0,
                                }));
                            }
                            stash_rows
                                .into_iter()
                                .filter_map(|row| match row {
                                    HistoryRow::File { file, depth, .. } => {
                                        let history_file = files.get(file)?;
                                        Some(self.render_stash_file_row(
                                            index,
                                            stash_oid,
                                            file,
                                            depth,
                                            history_file,
                                            cx,
                                        ))
                                    }
                                    HistoryRow::Dir {
                                        file,
                                        depth,
                                        start,
                                        span,
                                        ..
                                    } => {
                                        let history_file = files.get(file)?;
                                        Some(self.render_stash_dir_row(
                                            index,
                                            stash_oid,
                                            file,
                                            history_file,
                                            depth,
                                            start,
                                            span,
                                            cx,
                                        ))
                                    }
                                    _ => None,
                                })
                                .collect()
                        }
                        _ => Vec::new(),
                    };
                    let stash_oid = entry.oid;
                    let local_offset =
                        time::UtcOffset::current_local_offset().unwrap_or(time::UtcOffset::UTC);
                    let relative_time: SharedString =
                        time::OffsetDateTime::from_unix_timestamp(entry.timestamp)
                            .map(|dt| {
                                time_format::format_localized_timestamp(
                                    dt,
                                    time::OffsetDateTime::now_utc(),
                                    local_offset,
                                    time_format::TimestampFormat::Relative,
                                )
                            })
                            .unwrap_or_default()
                            .into();
                    let detail: SharedString = match &branch {
                        Some(branch) => format!("{branch}, {relative_time}").into(),
                        None => relative_time,
                    };
                    let action_button = |id: &'static str, icon: IconName, tip: SharedString| {
                        IconButton::new(ElementId::Name(format!("{id}_{index}").into()), icon)
                            .icon_size(IconSize::Small)
                            .hover_background(row_action_hover(cx))
                            .tooltip(Tooltip::text(tip))
                    };
                    let row = h_flex()
                        .id(ElementId::Name(format!("stash_{}", index).into()))
                        .group(group.clone())
                        .h(self.list_item_height())
                        .w_full()
                        .pl_2p5()
                        .pr_1()
                        .gap_1p5()
                        .justify_between()
                        .cursor_pointer()
                        .hover(|style| style.bg(hover_bg))
                        .child(
                            h_flex()
                                .min_w_0()
                                .flex_1()
                                .gap_1()
                                .items_baseline()
                                .child(
                                    div().self_center().child(
                                        Icon::new(if is_expanded {
                                            IconName::ChevronDown
                                        } else {
                                            IconName::ChevronRight
                                        })
                                        .size(IconSize::XSmall)
                                        .color(Color::Muted),
                                    ),
                                )
                                .child(
                                    Label::new(message)
                                        .size(LabelSize::Small)
                                        .single_line()
                                        .truncate(),
                                )
                                .child(
                                    div().min_w_0().flex_1().relative().top(px(0.75)).child(
                                        Label::new(detail)
                                            .size(LabelSize::XSmall)
                                            .color(Color::Muted)
                                            .single_line()
                                            .truncate(),
                                    ),
                                ),
                        )
                        .child(
                            h_flex()
                                .id(("stash-actions", index))
                                .flex_none()
                                .gap_0p5()
                                .w_0()
                                .overflow_hidden()
                                .group_hover(group, |style| style.w_auto())
                                .child(
                                    action_button(
                                        "stash_apply",
                                        IconName::Check,
                                        t!("Apply Stash"),
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            this.stash_entry_op(index, StashOp::Apply, window, cx);
                                            cx.stop_propagation();
                                        },
                                    )),
                                )
                                .child(
                                    action_button("stash_pop", IconName::ArrowUp, t!("Pop Stash"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.stash_entry_op(index, StashOp::Pop, window, cx);
                                            cx.stop_propagation();
                                        })),
                                )
                                .child(
                                    action_button("stash_drop", IconName::Trash, t!("Drop Stash"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            if let Some(repo) = this.active_repository.clone() {
                                                crate::commit_view::drop_stash(
                                                    repo,
                                                    index,
                                                    stash_oid.to_string(),
                                                    window,
                                                    cx,
                                                );
                                            }
                                            cx.stop_propagation();
                                        })),
                                ),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle_stash_expanded(stash_oid, cx);
                        }));
                    v_flex().w_full().child(row).children(file_rows)
                }))
                // A track, so the bar takes its own column instead of lying over the rows.
                .custom_scrollbars(
                    Scrollbars::for_settings::<GitPanelListScrollbarAccessor>()
                        .tracked_scroll_handle(&self.stashes_scroll_handle)
                        .with_track_along(ScrollAxes::Vertical, panel_background),
                    window,
                    cx,
                )
        });

        Some(
            self.section_container(SECTION_STASHES, cx)
                .border_t_1()
                .border_color(border_variant)
                .child(header)
                .children(rows)
                .into_any_element(),
        )
    }

    pub(super) fn toggle_stash_expanded(&mut self, oid: Oid, cx: &mut Context<Self>) {
        if self.expanded_stashes.remove(&oid).is_some() {
            cx.notify();
            return;
        }
        let Some(repository) = self.active_repository.clone() else {
            return;
        };
        self.expanded_stashes.insert(oid, None);
        let tree_diff = repository.update(cx, |repository, cx| {
            repository.diff_tree(
                DiffTreeType::Since {
                    base: format!("{oid}^").into(),
                    head: oid.to_string().into(),
                },
                cx,
            )
        });
        cx.spawn(async move |this, cx| {
            let files = match tree_diff.await {
                Ok(Ok(tree_diff)) => history_files_from_tree_diff(tree_diff),
                _ => Vec::new(),
            };
            this.update(cx, |this, cx| {
                if let Some(slot) = this.expanded_stashes.get_mut(&oid) {
                    *slot = Some(files.into());
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn render_stash_dir_row(
        &self,
        stash_index: usize,
        oid: Oid,
        file_index: usize,
        file: &HistoryFile,
        depth: usize,
        start: usize,
        span: usize,
        cx: &Context<Self>,
    ) -> AnyElement {
        let components: Vec<&str> = file.path.as_unix_str().split('/').collect();
        let end = (start + span).min(components.len());
        let name: SharedString = components[start..end].join("/").into();
        let path = components[..end].join("/");
        let collapsed = self.collapsed_history_dirs.contains(&(oid, path.clone()));
        let hover_bg = cx.theme().colors().ghost_element_hover;
        h_flex()
            .id(ElementId::Name(
                format!("stash_dir_{}_{}_{}", stash_index, file_index, depth).into(),
            ))
            .relative()
            .children(history_indent_guides(depth, cx))
            .cursor_pointer()
            .w_full()
            .min_w_0()
            .h(self.list_item_height())
            .pl(px(HISTORY_CHILD_INDENT) + px(depth as f32 * TREE_INDENT))
            .pr_1()
            .gap_1()
            .hover(|style| style.bg(hover_bg))
            .child(self.history_folder_indicators(&path, collapsed, cx))
            .child(
                div()
                    .min_w_0()
                    .child(Label::new(name).size(LabelSize::Small).truncate()),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                let key = (oid, path.clone());
                if !this.collapsed_history_dirs.remove(&key) {
                    this.collapsed_history_dirs.insert(key);
                }
                cx.notify();
            }))
            .into_any_element()
    }

    pub(super) fn render_stash_file_row(
        &self,
        stash_index: usize,
        oid: Oid,
        file_index: usize,
        tree_depth: usize,
        file: &HistoryFile,
        cx: &Context<Self>,
    ) -> AnyElement {
        let tree_view = GitPanelSettings::get_global(cx).tree_view;
        let file_name: SharedString = file
            .path
            .file_name()
            .map(|name| name.to_string())
            .unwrap_or_default()
            .into();
        let directory: SharedString = if tree_view {
            SharedString::default()
        } else {
            file.path
                .parent()
                .map(|parent| parent.as_unix_str().to_string())
                .unwrap_or_default()
                .into()
        };
        let indent = if tree_view {
            px(tree_depth as f32 * TREE_INDENT)
        } else {
            px(0.)
        };
        let (status_letter, status_color) = history_status_style(file.status);
        let file_icon = self.history_file_icon(file.path.as_unix_str(), file.status, tree_view, cx);
        let path = file.path.clone();
        let hover_bg = cx.theme().colors().ghost_element_hover;

        h_flex()
            .id(ElementId::Name(
                format!("stash_file_{}_{}", stash_index, file_index).into(),
            ))
            .relative()
            .children(history_indent_guides(tree_depth, cx))
            .h(self.list_item_height())
            .w_full()
            .min_w_0()
            .pl(px(HISTORY_CHILD_INDENT) + indent)
            .pr_1()
            .gap_1()
            .cursor_pointer()
            .hover(|style| style.bg(hover_bg))
            .children(file_icon)
            .child(
                div().min_w_0().child(
                    Label::new(file_name)
                        .size(LabelSize::Small)
                        .color(status_color)
                        .when(file.status == StatusCode::Deleted, Label::strikethrough)
                        .truncate(),
                ),
            )
            .when(!directory.is_empty(), |this| {
                this.child(
                    div().min_w_0().flex_1().child(
                        Label::new(directory)
                            .size(LabelSize::XSmall)
                            .color(Color::Muted)
                            .truncate_start(),
                    ),
                )
            })
            .child(div().flex_1())
            .child(
                div().w_4().flex_none().flex().justify_center().child(
                    Label::new(status_letter)
                        .size(LabelSize::Small)
                        .color(status_color),
                ),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                if let Some(repo) = this.active_repository.as_ref() {
                    CommitView::open(
                        oid.to_string(),
                        repo.downgrade(),
                        this.workspace.clone(),
                        Some(stash_index),
                        Some(path.clone()),
                        window,
                        cx,
                    );
                }
            }))
            .into_any_element()
    }

    pub(super) fn stash_entry_op(
        &mut self,
        index: usize,
        op: StashOp,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self.active_repository.clone() else {
            return;
        };
        let error_title = match op {
            StashOp::Apply => t!("Failed to apply stash"),
            StashOp::Pop => t!("Failed to pop stash"),
        };
        cx.spawn(async move |_, cx| {
            match op {
                StashOp::Apply => {
                    repo.update(cx, |repo, cx| repo.stash_apply(Some(index), cx))
                        .await?
                }
                StashOp::Pop => {
                    repo.update(cx, |repo, cx| repo.stash_pop(Some(index), cx))
                        .await?
                }
            }
            anyhow::Ok(())
        })
        .detach_and_prompt_err(&error_title, window, cx, |e, _, _| Some(e.to_string()));
    }
}
