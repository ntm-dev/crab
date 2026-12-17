use super::*;

impl GitPanel {
    pub(super) fn render_empty_state(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match (self.git_access, &self.active_repository) {
            (Some(GitAccess::No), Some(repository)) => self.render_unsafe_repo_ui(repository, cx),
            (_, None) => self.render_uninitialized_ui(cx),
            (_, Some(_)) => self.render_no_changes_ui(cx),
        };

        v_flex()
            .gap_1p5()
            .flex_1()
            .items_center()
            .justify_center()
            .child(content)
    }

    pub(super) fn render_no_changes_ui(&self, cx: &Context<Self>) -> AnyElement {
        let show_branch_diff = self.changes_count == 0 && !self.is_on_main_branch(cx);

        v_flex()
            .gap_1()
            .items_center()
            .child(Label::new(t!("No changes to commit")).color(Color::Muted))
            .when(show_branch_diff, |this| {
                this.child(
                    Button::new("view_branch_diff", t!("View Branch Diff"))
                        .label_size(LabelSize::Small)
                        .style(ButtonStyle::Outlined)
                        .on_click(move |_, _, cx| {
                            cx.defer(move |cx| {
                                cx.dispatch_action(&DeployBranchDiff);
                            })
                        }),
                )
            })
            .into_any_element()
    }

    pub(super) fn render_unsafe_repo_ui(
        &self,
        active_repository: &Entity<Repository>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let directory = active_repository.update(cx, |repository, _cx| {
            repository.snapshot().work_directory_abs_path
        });

        let message = t!(
            "Detected dubious ownership in repository at {path}. This happens when the .git/ directory is not owned by the current user. If you want to learn more about safe directories, visit git's documentation.",
            path = directory.display()
        );

        v_flex()
                .px_4()
                .gap_1()
                .child(Label::new(message).color(Color::Muted))
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_1()
                        .child(
                            Button::new("trust_directory", t!("Trust Directory"))
                            .label_size(LabelSize::Small)
                            .layer(ElevationIndex::ModalSurface)
                            .style(ButtonStyle::Filled)
                            .tooltip(Tooltip::text(
                                format!("git config --global --add safe.directory {}", directory.display())
                            ))
                            .on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.add_safe_directory(window, cx);
                                })
                            )
                    )
                    .child(
                        Button::new("learn_more", t!("Learn More"))
                            .label_size(LabelSize::Small)
                            .style(ButtonStyle::Outlined)
                            .end_icon(Icon::new(IconName::ArrowUpRight).size(IconSize::Small).color(Color::Muted))
                            .on_click(move |_, _, cx| cx.open_url("https://git-scm.com/docs/git-config#Documentation/git-config.txt-safedirectory"))
                    )
                )
                .into_any_element()
    }

    pub(super) fn render_uninitialized_ui(&self, cx: &mut Context<Self>) -> AnyElement {
        let worktree_count = self.project.read(cx).visible_worktrees(cx).count();
        if worktree_count > 0 && self.active_repository.is_none() {
            v_flex()
                .gap_1()
                .items_center()
                .child(Label::new(t!("No Git Repositories")).color(Color::Muted))
                .child(
                    Button::new("initialize_repository", t!("Initialize Repository"))
                        .label_size(LabelSize::Small)
                        .style(ButtonStyle::Outlined)
                        .tooltip(Tooltip::for_action_title_in(
                            "git init",
                            &git::Init,
                            &self.focus_handle,
                        ))
                        .on_click(move |_, _, cx| {
                            cx.defer(move |cx| {
                                cx.dispatch_action(&git::Init);
                            })
                        }),
                )
                .into_any_element()
        } else if worktree_count == 0 {
            let focus_handle = self.focus_handle.clone();
            ProjectEmptyState::new(
                t!("Git Panel"),
                focus_handle.clone(),
                KeyBinding::for_action_in(&workspace::Open::default(), &focus_handle, cx),
            )
            .on_open_project(|_, window, cx| {
                window.dispatch_action(workspace::Open::default().boxed_clone(), cx);
            })
            .on_clone_repo(|_, window, cx| {
                window.dispatch_action(git::Clone.boxed_clone(), cx);
            })
            .into_any_element()
        } else {
            Empty.into_any_element()
        }
    }

    pub(super) fn is_on_main_branch(&self, cx: &Context<Self>) -> bool {
        let Some(repo) = self.active_repository.as_ref() else {
            return false;
        };

        let Some(branch) = repo.read(cx).branch.as_ref() else {
            return false;
        };

        let branch_name = branch.name();
        matches!(branch_name, "main" | "master")
    }

    pub(super) fn render_buffer_header_controls(
        &self,
        entity: &Entity<Self>,
        file: &Arc<dyn File>,
        _: &Window,
        cx: &App,
    ) -> Option<AnyElement> {
        let repo = self.active_repository.as_ref()?.read(cx);
        let project_path = (file.worktree_id(cx), file.path().clone()).into();
        let repo_path = repo.project_path_to_repo_path(&project_path, cx)?;
        let ix = self.entry_by_path(&repo_path)?;
        let entry = self.entries.get(ix)?;

        let is_staging_or_staged = repo
            .pending_ops_for_path(&repo_path)
            .map(|ops| !ops.last_op_errored() && (ops.staging() || ops.staged()))
            .or_else(|| {
                repo.status_for_path(&repo_path)
                    .and_then(|status| status.status.staging().as_bool())
            })
            .or_else(|| {
                entry
                    .status_entry()
                    .and_then(|entry| entry.staging.as_bool())
            });

        let checkbox = Checkbox::new("stage-file", is_staging_or_staged.into())
            .disabled(!self.has_write_access(cx))
            .fill()
            .elevation(ElevationIndex::Surface)
            .on_click({
                let entry = entry.clone();
                let git_panel = entity.downgrade();
                move |_, window, cx| {
                    git_panel
                        .update(cx, |this, cx| {
                            this.toggle_staged_for_entry(&entry, StageIntent::Toggle, window, cx);
                            cx.stop_propagation();
                        })
                        .ok();
                }
            });
        Some(
            h_flex()
                .id("start-slot")
                .text_lg()
                .child(checkbox)
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    // prevent the list item active state triggering when toggling checkbox
                    cx.stop_propagation();
                })
                .into_any_element(),
        )
    }

    pub(super) fn render_entries(
        &self,
        has_write_access: bool,
        repo: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (is_tree_view, entry_count) = match &self.view_mode {
            GitPanelViewMode::Tree(state) => (true, state.logical_indices.len()),
            GitPanelViewMode::Flat => (false, self.visible_flat_entry_indices().len()),
        };
        let repo = repo.downgrade();

        v_flex()
            .flex_1()
            .size_full()
            .overflow_hidden()
            .relative()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, _| {
                    this.active_tab = GitPanelTab::Changes;
                }),
            )
            .child(
                h_flex()
                    .flex_1()
                    .size_full()
                    .relative()
                    .overflow_hidden()
                    .child(
                        uniform_list(
                            "entries",
                            entry_count,
                            cx.processor(move |this, range: Range<usize>, window, cx| {
                                let Some(repo) = repo.upgrade() else {
                                    return Vec::new();
                                };
                                let repo = repo.read(cx);

                                let mut items = Vec::with_capacity(range.end - range.start);

                                let visible_flat_entry_indices =
                                    matches!(this.view_mode, GitPanelViewMode::Flat)
                                        .then(|| this.visible_flat_entry_indices());
                                for ix in range.into_iter().filter_map(|ix| match &this.view_mode {
                                    GitPanelViewMode::Tree(state) => {
                                        state.logical_indices.get(ix).copied()
                                    }
                                    GitPanelViewMode::Flat => visible_flat_entry_indices
                                        .as_ref()
                                        .and_then(|indices| indices.get(ix))
                                        .copied(),
                                }) {
                                    match &this.entries.get(ix) {
                                        Some(GitListEntry::Status(entry)) => {
                                            items.push(this.render_status_entry(
                                                ix,
                                                entry,
                                                0,
                                                has_write_access,
                                                repo,
                                                window,
                                                cx,
                                            ));
                                        }
                                        Some(GitListEntry::TreeStatus(entry)) => {
                                            items.push(this.render_status_entry(
                                                ix,
                                                &entry.entry,
                                                entry.depth,
                                                has_write_access,
                                                repo,
                                                window,
                                                cx,
                                            ));
                                        }
                                        Some(GitListEntry::Directory(entry)) => {
                                            items.push(this.render_directory_entry(
                                                ix,
                                                entry,
                                                has_write_access,
                                                window,
                                                cx,
                                            ));
                                        }
                                        Some(GitListEntry::Header(header)) => {
                                            items.push(this.render_list_header(
                                                ix,
                                                header,
                                                has_write_access,
                                                window,
                                                cx,
                                            ));
                                        }
                                        Some(GitListEntry::EmptySection(section)) => {
                                            items.push(this.render_empty_section(*section));
                                        }
                                        None => {}
                                    }
                                }

                                items
                            }),
                        )
                        .when(is_tree_view, |list| {
                            list.with_decoration(
                                ui::indent_guides(px(TREE_INDENT), IndentGuideColors::panel(cx))
                                    .with_left_offset(INDENT_GUIDE_LEFT_OFFSET)
                                    .with_compute_indents_fn(
                                        cx.entity(),
                                        |this, range, _window, _cx| {
                                            this.compute_visible_depths(range)
                                        },
                                    ),
                            )
                        })
                        .group("entries")
                        .size_full()
                        .flex_grow_1()
                        .with_width_from_item(self.max_width_item_index)
                        .track_scroll(&self.scroll_handle),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                            this.deploy_panel_context_menu(event.position, None, false, window, cx)
                        }),
                    )
                    .custom_scrollbars(
                        Scrollbars::for_settings::<GitPanelScrollbarAccessor>()
                            .tracked_scroll_handle(&self.scroll_handle)
                            .with_track_along(
                                ScrollAxes::Horizontal,
                                cx.theme().colors().panel_background,
                            ),
                        window,
                        cx,
                    ),
            )
    }

    pub(super) fn entry_label(&self, label: impl Into<SharedString>, color: Color) -> Label {
        Label::new(label.into()).single_line().color(color)
    }

    pub(super) fn list_item_height(&self) -> Rems {
        rems(1.75)
    }

    pub(super) fn render_list_header(
        &self,
        ix: usize,
        header: &GitHeaderEntry,
        has_write_access: bool,
        _window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let id: ElementId = ElementId::Name(format!("header_{}", ix).into());
        let checkbox_id: ElementId = ElementId::Name(format!("header_{}_checkbox", ix).into());
        let group_name: SharedString = format!("header_{}", ix).into();
        let section = header.header;
        let weak = cx.weak_entity();
        let checkbox_weak = weak.clone();
        let stage_intent = StageIntent::for_section(section);
        let is_collapsed = self.collapsed_sections.contains(&section);

        let all_conflicts_resolved = section == Section::Conflict
            && self.conflicted_count > 0
            && self.conflicted_staged_count == self.conflicted_count;

        let section_is_empty = !self
            .entries
            .get(ix + 1)
            .is_some_and(GitListEntry::is_selectable);

        h_flex()
            .id(id)
            .group(group_name)
            .h(self.list_item_height())
            .w_full()
            .pl_2p5()
            .pr_1()
            .gap_2()
            .justify_between()
            .cursor_pointer()
            .hover(|style| style.bg(cx.theme().colors().ghost_element_hover))
            .border_1()
            .border_r_2()
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        Icon::new(if is_collapsed {
                            IconName::ChevronRight
                        } else {
                            IconName::ChevronDown
                        })
                        .size(IconSize::XSmall)
                        .color(Color::Muted),
                    )
                    .child(Label::new(header.title()).color(Color::Default)),
            )
            .child(if section_is_empty {
                gpui::Empty.into_any_element()
            } else {
                let group_hover: SharedString = format!("header_{}", ix).into();
                let section_count = self.entries[ix + 1..]
                    .iter()
                    .take_while(|entry| !matches!(entry, GitListEntry::Header(_)))
                    .filter(|entry| entry.status_entry().is_some())
                    .count();
                let stage_icon = match stage_intent {
                    StageIntent::Unstage => IconName::Dash,
                    _ => IconName::Plus,
                };
                let action_button = IconButton::new(checkbox_id, stage_icon)
                    .icon_size(IconSize::Small)
                    .hover_background(row_action_hover(cx))
                    .disabled(!has_write_access || all_conflicts_resolved)
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        if !has_write_access || all_conflicts_resolved {
                            return;
                        }

                        checkbox_weak
                            .update(cx, |this, cx| {
                                this.toggle_staged_for_entry(
                                    &GitListEntry::Header(GitHeaderEntry { header: section }),
                                    stage_intent,
                                    window,
                                    cx,
                                );
                            })
                            .ok();
                    });
                let tooltip_label = if all_conflicts_resolved {
                    Some(t!("All conflicts marked as resolved"))
                } else {
                    match stage_intent {
                        StageIntent::Stage => Some(t!("Stage All")),
                        StageIntent::Unstage => Some(t!("Unstash All Changes")),
                        StageIntent::Toggle => None,
                    }
                };
                let action_button = if let Some(label) = tooltip_label {
                    action_button.tooltip(move |_window, cx| Tooltip::simple(label.clone(), cx))
                } else {
                    action_button
                };
                let discard_entries: Vec<GitStatusEntry> = if section == Section::Unstaged {
                    self.entries[ix + 1..]
                        .iter()
                        .take_while(|entry| !matches!(entry, GitListEntry::Header(_)))
                        .filter_map(|entry| entry.status_entry().cloned())
                        .collect()
                } else {
                    Vec::new()
                };
                let discard_weak = weak.clone();
                let discard_button = (!discard_entries.is_empty() && has_write_access).then(|| {
                    IconButton::new(
                        ElementId::Name(format!("header_{}_discard", ix).into()),
                        IconName::Undo,
                    )
                    .icon_size(IconSize::Small)
                    .hover_background(row_action_hover(cx))
                    .tooltip(Tooltip::text(t!("Discard All Changes")))
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        let entries = discard_entries.clone();
                        discard_weak
                            .update(cx, |this, cx| {
                                this.revert_entries(entries, false, window, cx);
                            })
                            .ok();
                    })
                });
                let section_entries: Vec<GitStatusEntry> = self.entries[ix + 1..]
                    .iter()
                    .take_while(|entry| !matches!(entry, GitListEntry::Header(_)))
                    .filter_map(|entry| entry.status_entry().cloned())
                    .collect();
                let stash_button =
                    matches!(section, Section::Staged | Section::Unstaged).then(|| {
                        let stash_weak = weak.clone();
                        IconButton::new(
                            ElementId::Name(format!("header_{}_stash", ix).into()),
                            IconName::StashSave,
                        )
                        .icon_size(IconSize::Small)
                        .hover_background(row_action_hover(cx))
                        .tooltip(Tooltip::text(if section == Section::Staged {
                            t!("Stash Staged Changes...")
                        } else {
                            t!("Stash Unstaged Changes...")
                        }))
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            stash_weak
                                .update(cx, |this, cx| {
                                    if section == Section::Staged {
                                        this.stash_staged(&StashStaged, window, cx);
                                    } else {
                                        this.stash_tracked(&StashTracked, window, cx);
                                    }
                                })
                                .ok();
                        })
                    });
                let open_button = {
                    let open_weak = weak.clone();
                    let open_entries = section_entries.clone();
                    IconButton::new(
                        ElementId::Name(format!("header_{}_open", ix).into()),
                        if section == Section::Conflict {
                            IconName::GoToFile
                        } else {
                            IconName::DiffMultiple
                        },
                    )
                    .icon_size(IconSize::Small)
                    .hover_background(row_action_hover(cx))
                    .tooltip(Tooltip::text(match section {
                        Section::Conflict => t!("Open File"),
                        Section::Staged => t!("Open Staged Changes"),
                        _ => t!("Open Changes"),
                    }))
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        let open_entries = open_entries.clone();
                        open_weak
                            .update(cx, |this, cx| match section {
                                Section::Conflict => {
                                    this.open_files_for_entries(&open_entries, window, cx)
                                }
                                Section::Staged => {
                                    if let Some(workspace) = this.workspace.upgrade() {
                                        workspace.update(cx, |workspace, cx| {
                                            StagedDiff::deploy_at(workspace, None, window, cx);
                                        });
                                    }
                                }
                                _ => {
                                    if let Some(workspace) = this.workspace.upgrade() {
                                        workspace.update(cx, |workspace, cx| {
                                            UnstagedDiff::deploy_at(workspace, None, window, cx);
                                        });
                                    }
                                }
                            })
                            .ok();
                    })
                };
                h_flex()
                    .gap_1()
                    .child(
                        h_flex()
                            // An id is what lets the hover change the layout.
                            .id(("header-actions", ix))
                            .w_0()
                            .overflow_hidden()
                            .group_hover(group_hover, |style| style.w_auto())
                            .children(stash_button)
                            .child(open_button)
                            .children(discard_button)
                            .when(section != Section::Conflict, |this| {
                                this.child(action_button)
                            }),
                    )
                    .child(
                        div()
                            .min_w_4()
                            .h_4()
                            .px_1()
                            .rounded_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .bg(cx.theme().status().info)
                            .child(
                                Label::new(section_count.to_string())
                                    .size(LabelSize::XSmall)
                                    .color(Color::Custom(cx.theme().colors().editor_background)),
                            ),
                    )
                    .into_any_element()
            })
            .on_click(move |_, window, cx| {
                weak.update(cx, |this, cx| {
                    this.toggle_section_collapsed(section, window, cx);
                })
                .ok();
            })
            .into_any_element()
    }

    pub(super) fn growing_sections(&self, cx: &App) -> [bool; 4] {
        let stash_count = self
            .active_repository
            .as_ref()
            .map_or(0, |repo| repo.read(cx).cached_stash().entries.len());
        [
            !self.changes_collapsed,
            !self.commits_collapsed && !self.commit_editor_expanded,
            !self.stashes_collapsed && stash_count > 0,
            !self.worktrees_collapsed && !self.worktrees.is_empty(),
        ]
    }

    pub(super) fn section_container(&self, index: usize, cx: &mut Context<Self>) -> Div {
        let growing = self.growing_sections(cx);
        let bounds = self.section_bounds.clone();
        let container = v_flex()
            .relative()
            .w_full()
            .min_h_0()
            .overflow_hidden()
            .child(
                canvas(
                    move |section_bounds, _, _| {
                        let mut all = bounds.get();
                        all[index] = section_bounds;
                        bounds.set(all);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            );
        if !growing[index] {
            return container.flex_none();
        }
        let mut container = container.flex_1();
        container.style().flex_grow = Some(self.section_weights[index]);
        let position = self
            .section_order
            .iter()
            .position(|section| *section == index)
            .unwrap_or(index);
        match self.section_order[..position]
            .iter()
            .rev()
            .copied()
            .find(|upper| growing[*upper])
        {
            Some(upper) => container.child(self.render_section_sash(upper, index, cx)),
            None => container,
        }
    }

    pub(super) fn section_drag_handle(
        &self,
        header: gpui::Stateful<Div>,
        section: usize,
        label: SharedString,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let position = |order: &[usize; 4], target: usize| {
            order
                .iter()
                .position(|candidate| *candidate == target)
                .unwrap_or(target)
        };
        let order = self.section_order;
        let own_position = position(&order, section);
        header
            .on_drag(DraggedGitSection { section, label }, |dragged, _, _, cx| {
                cx.stop_propagation();
                cx.new(|_| dragged.clone())
            })
            .drag_over::<DraggedGitSection>(move |style, dragged, _, cx| {
                let colors = cx.theme().colors();
                let style = style
                    .bg(colors.drop_target_background)
                    .border_color(colors.drop_target_border);
                if own_position < position(&order, dragged.section) {
                    style.border_t_2()
                } else {
                    style.border_b_2()
                }
            })
            .on_drop(
                cx.listener(move |this, dragged: &DraggedGitSection, _, cx| {
                    this.move_section(dragged.section, section, cx);
                }),
            )
    }

    fn move_section(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        if from == to {
            return;
        }
        let (Some(from_position), Some(to_position)) = (
            self.section_order
                .iter()
                .position(|section| *section == from),
            self.section_order.iter().position(|section| *section == to),
        ) else {
            return;
        };
        let mut order = Vec::from(self.section_order);
        let moved = order.remove(from_position);
        order.insert(to_position, moved);
        self.section_order.copy_from_slice(&order);
        self.serialize(cx);
        cx.notify();
    }

    pub(super) fn render_section_sash(
        &self,
        upper: usize,
        lower: usize,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let sash_color = cx.theme().colors().border_focused;
        let dragging = self.sash_drag.is_some_and(|drag| drag.lower == lower)
            && cx.active_drag_value::<DraggedSash>().is_some();
        let sash = div()
            .id(("section-sash", lower))
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .h(px(4.))
            .occlude()
            .cursor_row_resize()
            .hover(move |style| style.bg(sash_color))
            .when(dragging, move |style| style.bg(sash_color))
            .on_drag(DraggedSash, |dragged, _, _, cx| {
                cx.stop_propagation();
                cx.new(|_| *dragged)
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    let growing = this.growing_sections(cx);
                    let bounds = this.section_bounds.get();
                    for (index, grows) in growing.iter().enumerate() {
                        if *grows {
                            this.section_weights[index] =
                                f32::from(bounds[index].size.height).max(1.);
                        }
                    }
                    this.sash_drag = Some(SashDrag {
                        upper,
                        lower,
                        start_y: event.position.y,
                        upper_height: bounds[upper].size.height,
                        lower_height: bounds[lower].size.height,
                    });
                }),
            );
        gpui::deferred(sash).with_priority(1)
    }

    pub(super) fn resize_sections(&mut self, y: Pixels, cx: &mut Context<Self>) {
        let Some(drag) = self.sash_drag else {
            return;
        };
        let min = px(SECTION_MIN_HEIGHT);
        let total = drag.upper_height + drag.lower_height;
        if total < min * 2. {
            return;
        }
        let upper = (drag.upper_height + (y - drag.start_y)).clamp(min, total - min);
        self.section_weights[drag.upper] = f32::from(upper);
        self.section_weights[drag.lower] = f32::from(total - upper);
        self.serialize(cx);
        cx.notify();
    }

    pub(super) fn render_empty_section(&self, section: Section) -> AnyElement {
        let message = match section {
            Section::Staged => t!("No staged changes yet"),
            Section::Unstaged => t!("No unstaged changes"),
            _ => t!("No changes"),
        };
        h_flex()
            .h(self.list_item_height())
            .w_full()
            .pl_2p5()
            .pr_1()
            .opacity(0.8)
            .child(
                Label::new(message)
                    .color(Color::Placeholder)
                    .size(LabelSize::Small),
            )
            .into_any_element()
    }

    pub fn load_commit_details(
        &self,
        sha: String,
        cx: &mut Context<Self>,
    ) -> Task<anyhow::Result<CommitDetails>> {
        let Some(repo) = self.active_repository.clone() else {
            return Task::ready(Err(anyhow::anyhow!("no active repo")));
        };
        repo.update(cx, |repo, cx| {
            let show = repo.show(sha);
            cx.spawn(async move |_, _| show.await?)
        })
    }

    pub(super) fn render_status_entry(
        &self,
        ix: usize,
        entry: &GitStatusEntry,
        depth: usize,
        has_write_access: bool,
        repo: &Repository,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let settings = GitPanelSettings::get_global(cx);
        let tree_view = settings.tree_view;
        let path_style = self.project.read(cx).path_style(cx);
        let git_path_style = ProjectSettings::get_global(cx).git.path_style;
        let display_name = entry.display_name(path_style);

        let selected = self.selected_entry == Some(ix);
        let marked = self.marked_entries.contains(&entry.repo_path);
        let status_style = settings.status_style;
        let status = entry.status;
        let file_icon = if settings.file_icons {
            FileIcons::get_icon(entry.repo_path.as_std_path(), cx)
        } else {
            None
        };

        let has_conflict = status.is_conflicted();
        let is_modified = status.is_modified();
        let is_deleted = status.is_deleted();
        let is_created = status.is_created();

        let label_color = if status_style == StatusStyle::LabelColor {
            if has_conflict {
                Color::VersionControlConflict
            } else if is_created {
                Color::VersionControlAdded
            } else if is_modified {
                Color::VersionControlModified
            } else if is_deleted {
                // We don't want a bunch of red labels in the list
                Color::Disabled
            } else {
                Color::VersionControlAdded
            }
        } else {
            Color::Default
        };

        let path_color = if status.is_deleted() {
            Color::Disabled
        } else {
            Color::Muted
        };

        let id: ElementId = ElementId::Name(format!("entry_{}_{}", display_name, ix).into());
        let checkbox_wrapper_id: ElementId =
            ElementId::Name(format!("entry_{}_{}_checkbox_wrapper", display_name, ix).into());
        let checkbox_id: ElementId =
            ElementId::Name(format!("entry_{}_{}_checkbox", display_name, ix).into());
        let open_file_id: ElementId =
            ElementId::Name(format!("entry_{}_{}_open_file", display_name, ix).into());
        let discard_id: ElementId =
            ElementId::Name(format!("entry_{}_{}_discard", display_name, ix).into());
        let row_group: SharedString = format!("entry_row_{}", ix).into();
        let (status_letter, status_letter_color) = if has_conflict {
            ("!", Color::Error)
        } else if status.is_untracked() {
            ("U", Color::VersionControlAdded)
        } else if is_created {
            ("A", Color::VersionControlAdded)
        } else if is_deleted {
            ("D", Color::VersionControlDeleted)
        } else {
            ("M", Color::VersionControlModified)
        };

        let stage_status = GitPanel::stage_status_for_entry(entry, &repo);
        let stage_intent = self.stage_intent_for_entry_index(ix);
        let resolved_conflict = self.is_resolved_conflict(ix, cx);
        let entry_section = self.section_for_entry_index(ix);
        let show_discard = entry_section == Some(Section::Unstaged);
        let active_item = self
            .workspace
            .upgrade()
            .and_then(|workspace| workspace.read(cx).active_item(cx));
        let is_active_file = active_item
            .as_ref()
            .and_then(|item| item.act_as::<SoloDiffView>(cx))
            .is_some_and(|view| *view.read(cx).repo_path() == entry.repo_path)
            || active_item
                .and_then(|item| item.project_path(cx))
                .and_then(|project_path| repo.project_path_to_repo_path(&project_path, cx))
                .is_some_and(|active| active == entry.repo_path);

        let handle = cx.weak_entity();

        let selected_bg_alpha = 0.08;
        let marked_bg_alpha = 0.12;
        let state_opacity_step = 0.04;

        let info_color = cx.theme().status().info;

        let base_bg = match (selected, marked) {
            (true, true) => info_color.alpha(selected_bg_alpha + marked_bg_alpha),
            (true, false) => info_color.alpha(selected_bg_alpha),
            (false, true) => info_color.alpha(marked_bg_alpha),
            _ if is_active_file => cx.theme().colors().ghost_element_selected,
            _ => cx.theme().colors().ghost_element_background,
        };

        let (hover_bg, active_bg) = if selected {
            (
                info_color.alpha(selected_bg_alpha + state_opacity_step),
                info_color.alpha(selected_bg_alpha + state_opacity_step * 2.0),
            )
        } else {
            (
                cx.theme().colors().ghost_element_hover,
                cx.theme().colors().ghost_element_active,
            )
        };

        let folder_indicator = settings.folder_indicator;
        let name_row = h_flex()
            .min_w_0()
            .flex_1()
            .gap_1()
            .when(settings.file_icons, |this| {
                let icon = file_icon
                    .map(Icon::from_path)
                    .unwrap_or_else(|| Icon::new(IconName::File))
                    .size(IconSize::Small)
                    .color(Color::Muted);
                let reserves_chevron_slot =
                    tree_view && folder_indicator.shows_chevron() && folder_indicator.shows_icon();
                if reserves_chevron_slot {
                    this.child(
                        h_flex()
                            .flex_none()
                            .gap_0p5()
                            .child(
                                h_flex()
                                    .size(IconSize::Small.rems())
                                    .invisible()
                                    .flex_none(),
                            )
                            .child(icon),
                    )
                } else {
                    this.child(icon)
                }
            })
            .when(status_style != StatusStyle::LabelColor, |el| {
                el.child(git_status_icon(status))
            })
            .map(|this| {
                if tree_view {
                    this.pl(px(depth as f32 * TREE_INDENT)).child(
                        self.entry_label(display_name, label_color)
                            .when(status.is_deleted(), Label::strikethrough)
                            .truncate(),
                    )
                } else {
                    this.child(self.path_formatted(
                        entry.parent_dir(path_style),
                        path_color,
                        display_name,
                        label_color,
                        path_style,
                        git_path_style,
                        status.is_deleted(),
                    ))
                }
            });

        let id_for_diff_stat = id.clone();

        h_flex()
            .id(id)
            .group(row_group.clone())
            .h(self.list_item_height())
            .w_full()
            .pl_2p5()
            .pr_1()
            .gap_1p5()
            .border_1()
            .border_r_2()
            .cursor_pointer()
            .when(selected && self.focus_handle.is_focused(window), |el| {
                el.border_color(cx.theme().colors().panel_focused_border)
            })
            .bg(base_bg)
            .hover(|s| s.bg(hover_bg))
            .active(|s| s.bg(active_bg))
            .child(name_row)
            .child(
                h_flex()
                    .id(checkbox_wrapper_id)
                    .flex_none()
                    .gap_1()
                    .child(
                        h_flex()
                            .id(("status-open-file-actions", ix))
                            .gap_0p5()
                            .when(!is_active_file, |this| {
                                this.w_0()
                                    .overflow_hidden()
                                    .group_hover(row_group.clone(), |style| style.w_auto())
                            })
                            .child(
                                IconButton::new(open_file_id, IconName::GoToFile)
                                    .icon_size(IconSize::Small)
                                    .hover_background(row_action_hover(cx))
                                    .tooltip(Tooltip::text(t!("Open File")))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.selected_entry = Some(ix);
                                        this.view_file(&Default::default(), window, cx);
                                        cx.stop_propagation();
                                    })),
                            )
                            .when(has_write_access && show_discard, |this| {
                                this.child(
                                    IconButton::new(discard_id, IconName::Undo)
                                        .icon_size(IconSize::Small)
                                        .hover_background(row_action_hover(cx))
                                        .tooltip(Tooltip::text(if is_created {
                                            t!("Delete File")
                                        } else {
                                            t!("Discard Change")
                                        }))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.clear_marks_and_select(ix, cx);
                                            this.revert_selected(
                                                &git::RestoreFile::default(),
                                                window,
                                                cx,
                                            );
                                            cx.stop_propagation();
                                        })),
                                )
                            })
                            .child(
                                IconButton::new(
                                    checkbox_id,
                                    if stage_intent == StageIntent::Unstage {
                                        IconName::Dash
                                    } else {
                                        IconName::Plus
                                    },
                                )
                                .icon_size(IconSize::Small)
                                .hover_background(row_action_hover(cx))
                                .disabled(!has_write_access || resolved_conflict)
                                .on_click({
                                    let entry = entry.clone();
                                    let this = cx.weak_entity();
                                    move |click, window, cx| {
                                        this.update(cx, |this, cx| {
                                            if !has_write_access || resolved_conflict {
                                                return;
                                            }
                                            if click.modifiers().shift {
                                                this.stage_bulk(
                                                    ix,
                                                    stage_intent != StageIntent::Unstage,
                                                    cx,
                                                );
                                            } else {
                                                let list_entry = if GitPanelSettings::get_global(cx)
                                                    .tree_view
                                                {
                                                    GitListEntry::TreeStatus(GitTreeStatusEntry {
                                                        entry: entry.clone(),
                                                        depth,
                                                    })
                                                } else {
                                                    GitListEntry::Status(entry.clone())
                                                };
                                                this.toggle_staged_for_entry(
                                                    &list_entry,
                                                    stage_intent,
                                                    window,
                                                    cx,
                                                );
                                            }
                                            cx.stop_propagation();
                                        })
                                        .ok();
                                    }
                                })
                                .tooltip(move |_window, cx| {
                                    if resolved_conflict {
                                        Tooltip::simple(t!("Conflict marked as resolved"), cx)
                                    } else if stage_intent == StageIntent::Unstage {
                                        Tooltip::simple(t!("Unstash Change"), cx)
                                    } else if stage_intent == StageIntent::Stage {
                                        Tooltip::simple(t!("Stage Changes"), cx)
                                    } else {
                                        let action = stage_intent.label(|| stage_status);
                                        Tooltip::for_action(action, &ToggleStaged, cx)
                                    }
                                }),
                            ),
                    )
                    .when(GitPanelSettings::get_global(cx).diff_stats, |el| {
                        el.when_some(entry.diff_stat, move |this, stat| {
                            let id = format!("diff-stat-{}", id_for_diff_stat);
                            this.child(ui::DiffStat::new(
                                id,
                                stat.added as usize,
                                stat.deleted as usize,
                            ))
                        })
                    })
                    .child(
                        div().w_4().flex_none().flex().justify_center().child(
                            Label::new(status_letter)
                                .size(LabelSize::Small)
                                .color(status_letter_color),
                        ),
                    ),
            )
            .on_click({
                cx.listener(move |this, event: &ClickEvent, window, cx| {
                    if event.modifiers().shift {
                        let anchor_ix = this.selected_entry.unwrap_or(ix);
                        this.apply_range_gesture(anchor_ix, ix);
                        this.selected_entry = Some(ix);
                        cx.notify();
                    } else if event.modifiers().secondary() {
                        this.toggle_mark(ix, cx);
                    } else {
                        this.clear_marks_and_select(ix, cx);
                        this.open_selected_entry_on_click(event.click_count() > 1, window, cx);
                    }
                })
            })
            .on_mouse_down(
                MouseButton::Right,
                move |event: &MouseDownEvent, window, cx| {
                    // why isn't this happening automatically? we are passing MouseButton::Right to `on_mouse_down`?
                    if event.button != MouseButton::Right {
                        return;
                    }

                    let Some(this) = handle.upgrade() else {
                        return;
                    };
                    this.update(cx, |this, cx| {
                        this.deploy_entry_context_menu(event.position, ix, window, cx);
                    });
                    cx.stop_propagation();
                },
            )
            .into_any_element()
    }

    pub(super) fn render_directory_entry(
        &self,
        ix: usize,
        entry: &GitTreeDirEntry,
        has_write_access: bool,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let selected = self.selected_entry == Some(ix);
        let marked = self.marked_directories.contains(&entry.key);
        let label_color = Color::Muted;

        let id: ElementId = ElementId::Name(format!("dir_{}_{}", entry.name, ix).into());
        let checkbox_id: ElementId =
            ElementId::Name(format!("dir_checkbox_{}_{}", entry.name, ix).into());
        let checkbox_wrapper_id: ElementId =
            ElementId::Name(format!("dir_checkbox_wrapper_{}_{}", entry.name, ix).into());
        let discard_id: ElementId =
            ElementId::Name(format!("dir_discard_{}_{}", entry.name, ix).into());
        let row_group: SharedString = format!("dir_row_{}", ix).into();

        let selected_bg_alpha = 0.08;
        let marked_bg_alpha = 0.12;
        let state_opacity_step = 0.04;

        let info_color = cx.theme().status().info;
        let colors = cx.theme().colors();

        let base_bg = match (selected, marked) {
            (true, true) => info_color.alpha(selected_bg_alpha + marked_bg_alpha),
            (true, false) => info_color.alpha(selected_bg_alpha),
            (false, true) => info_color.alpha(marked_bg_alpha),
            _ => colors.ghost_element_background,
        };

        let (hover_bg, active_bg) = if selected {
            (
                info_color.alpha(selected_bg_alpha + state_opacity_step),
                info_color.alpha(selected_bg_alpha + state_opacity_step * 2.0),
            )
        } else {
            (colors.ghost_element_hover, colors.ghost_element_active)
        };

        let settings = GitPanelSettings::get_global(cx);
        let folder_indicator = settings.folder_indicator;
        let folder_indicators = FileIcons::get_folder_indicators(
            folder_indicator,
            entry.expanded,
            entry.key.path.as_std_path(),
            cx,
        );
        let fallback_chevron = if entry.expanded {
            IconName::ChevronDown
        } else {
            IconName::ChevronRight
        };
        let fallback_folder_icon = if entry.expanded {
            IconName::FolderOpen
        } else {
            IconName::Folder
        };

        let stage_status = if let Some(repo) = &self.active_repository {
            self.stage_status_for_directory(entry, repo.read(cx))
        } else {
            util::debug_panic!(
                "Won't have entries to render without an active repository in Git Panel"
            );
            StageStatus::PartiallyStaged
        };

        let stage_intent = StageIntent::for_section(entry.key.section);
        let resolved_conflict = self.is_resolved_conflict(ix, cx);
        let name_row = h_flex()
            .min_w_0()
            .gap_1()
            .pl(px(entry.depth as f32 * TREE_INDENT))
            .child(h_flex().flex_none().gap_0p5().children({
                let render_indicator = |themed: Option<SharedString>, fallback: IconName| {
                    themed
                        .map(Icon::from_path)
                        .unwrap_or_else(|| Icon::new(fallback))
                        .size(IconSize::Small)
                        .color(Color::Muted)
                };

                let mut indicators = Vec::new();
                if folder_indicator.shows_chevron() {
                    indicators.push(render_indicator(
                        folder_indicators.chevron,
                        fallback_chevron,
                    ));
                }
                if folder_indicator.shows_icon() {
                    indicators.push(render_indicator(
                        folder_indicators.icon,
                        fallback_folder_icon,
                    ));
                }
                indicators
            }))
            .child(self.entry_label(entry.name.clone(), label_color).truncate());

        h_flex()
            .id(id)
            .group(row_group.clone())
            .h(self.list_item_height())
            .min_w_0()
            .w_full()
            .pl_2p5()
            .pr_1()
            .gap_1p5()
            .justify_between()
            .border_1()
            .border_r_2()
            .cursor_pointer()
            .when(selected && self.focus_handle.is_focused(window), |el| {
                el.border_color(cx.theme().colors().panel_focused_border)
            })
            .bg(base_bg)
            .hover(|s| s.bg(hover_bg))
            .active(|s| s.bg(active_bg))
            .child(name_row)
            .child(
                h_flex()
                    .id(checkbox_wrapper_id)
                    .flex_none()
                    .gap_0p5()
                    .w_0()
                    .overflow_hidden()
                    .group_hover(row_group.clone(), |style| style.w_auto())
                    .when(
                        has_write_access && stage_intent == StageIntent::Stage,
                        |this| {
                            this.child(
                                IconButton::new(discard_id, IconName::Undo)
                                    .icon_size(IconSize::Small)
                                    .hover_background(row_action_hover(cx))
                                    .tooltip(Tooltip::text(t!("Discard Changes")))
                                    .on_click({
                                        let key = entry.key.clone();
                                        cx.listener(move |this, _, window, cx| {
                                            let entries = this.directory_status_entries(&key);
                                            this.revert_entries(entries, false, window, cx);
                                            cx.stop_propagation();
                                        })
                                    }),
                            )
                        },
                    )
                    .child(
                        IconButton::new(
                            checkbox_id,
                            if stage_intent == StageIntent::Unstage {
                                IconName::Dash
                            } else {
                                IconName::Plus
                            },
                        )
                        .icon_size(IconSize::Small)
                        .hover_background(row_action_hover(cx))
                        .disabled(!has_write_access || resolved_conflict)
                        .on_click({
                            let entry = entry.clone();
                            let this = cx.weak_entity();
                            move |_, window, cx| {
                                this.update(cx, |this, cx| {
                                    if !has_write_access || resolved_conflict {
                                        return;
                                    }
                                    this.toggle_staged_for_entry(
                                        &GitListEntry::Directory(entry.clone()),
                                        stage_intent,
                                        window,
                                        cx,
                                    );
                                    cx.stop_propagation();
                                })
                                .ok();
                            }
                        })
                        .tooltip(move |_window, cx| {
                            if resolved_conflict {
                                Tooltip::simple(t!("Conflicts marked as resolved"), cx)
                            } else if stage_intent.resolve_with(|| stage_status) {
                                Tooltip::simple(t!("Stage Folder"), cx)
                            } else {
                                Tooltip::simple(t!("Unstage Folder"), cx)
                            }
                        }),
                    ),
            )
            .on_click({
                let key = entry.key.clone();
                cx.listener(move |this, event: &ClickEvent, window, cx| {
                    if event.modifiers().shift {
                        let anchor_ix = this.selected_entry.unwrap_or(ix);
                        this.apply_range_gesture(anchor_ix, ix);
                        this.selected_entry = Some(ix);
                        cx.notify();
                    } else if event.modifiers().secondary() {
                        this.toggle_mark(ix, cx);
                    } else {
                        this.clear_marks();
                        this.selected_entry = Some(ix);
                        this.toggle_directory(&key, window, cx);
                    }
                })
            })
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.deploy_entry_context_menu(event.position, ix, window, cx);
                }),
            )
            .into_any_element()
    }

    pub(super) fn path_formatted(
        &self,
        directory: Option<String>,
        path_color: Color,
        file_name: String,
        label_color: Color,
        path_style: PathStyle,
        git_path_style: GitPathStyle,
        strikethrough: bool,
    ) -> Div {
        let file_name_first = git_path_style == GitPathStyle::FileNameFirst;
        let file_path_first = git_path_style == GitPathStyle::FilePathFirst;

        let file_name = format!("{} ", file_name);

        h_flex()
            .min_w_0()
            .overflow_hidden()
            .when(file_path_first, |this| this.flex_row_reverse())
            .child(
                div().flex_none().child(
                    self.entry_label(file_name, label_color)
                        .when(strikethrough, Label::strikethrough),
                ),
            )
            .when_some(directory, |this, dir| {
                let path_name = if file_name_first {
                    dir
                } else {
                    format!("{dir}{}", path_style.primary_separator())
                };

                this.child(
                    self.entry_label(path_name, path_color)
                        .truncate_start()
                        .when(strikethrough, Label::strikethrough),
                )
            })
    }
}
