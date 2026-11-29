use super::*;

impl GitPanel {
    pub(super) fn render_view_options_menu(&self, id: impl Into<ElementId>) -> impl IntoElement {
        let focus_handle = self.focus_handle.clone();

        PopoverMenu::new(id.into())
            .trigger_with_tooltip(
                IconButton::new("view-options-menu-trigger", IconName::Filter)
                    .icon_size(IconSize::Medium),
                Tooltip::text(t!("View Options")),
            )
            .menu(move |window, cx| {
                Some(git_panel_view_options_menu(
                    focus_handle.clone(),
                    window,
                    cx,
                ))
            })
            .anchor(Anchor::TopRight)
    }

    pub(crate) fn render_co_authors(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let potential_co_authors = self.potential_co_authors(cx);

        let (tooltip_label, icon) = if self.add_coauthors {
            (t!("Remove co-authored-by"), IconName::Person)
        } else {
            (t!("Add co-authored-by"), IconName::UserCheck)
        };

        if potential_co_authors.is_empty() {
            None
        } else {
            Some(
                IconButton::new("co-authors", icon)
                    .shape(ui::IconButtonShape::Square)
                    .icon_color(Color::Disabled)
                    .selected_icon_color(Color::Selected)
                    .toggle_state(self.add_coauthors)
                    .tooltip(move |_, cx| {
                        let title = format!(
                            "{}:{}{}",
                            tooltip_label,
                            if potential_co_authors.len() == 1 {
                                ""
                            } else {
                                "\n"
                            },
                            potential_co_authors
                                .iter()
                                .map(|(name, email)| format!(" {} <{}>", name, email))
                                .join("\n")
                        );
                        Tooltip::simple(title, cx)
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.add_coauthors = !this.add_coauthors;
                        cx.notify();
                    }))
                    .into_any_element(),
            )
        }
    }

    pub(super) fn render_git_commit_menu(
        &self,
        id: impl Into<ElementId>,
        keybinding_target: Option<FocusHandle>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let menu_open = self.commit_menu_handle.is_deployed();

        PopoverMenu::new(id.into())
            .trigger(crate::render_solid_split_button_chevron_trigger(
                "commit-split-button-right",
                menu_open,
            ))
            .with_handle(self.commit_menu_handle.clone())
            .menu({
                let git_panel = cx.entity();
                let has_previous_commit = self.head_commit(cx).is_some();
                let amend = self.amend_pending();
                let signoff = self.signoff_enabled;
                let skip_hooks = self.skip_hooks_enabled;

                move |window, cx| {
                    Some(ContextMenu::build(window, cx, |context_menu, _, _| {
                        context_menu
                            .when_some(keybinding_target.clone(), |el, keybinding_target| {
                                el.context(keybinding_target)
                            })
                            .when(has_previous_commit, |this| {
                                this.toggleable_entry(
                                    t!("Amend"),
                                    amend,
                                    IconPosition::Start,
                                    Some(Box::new(Amend)),
                                    {
                                        let git_panel = git_panel.downgrade();
                                        move |_, cx| {
                                            git_panel
                                                .update(cx, |git_panel, cx| {
                                                    git_panel.toggle_amend_pending(cx);
                                                })
                                                .ok();
                                        }
                                    },
                                )
                            })
                            .toggleable_entry(
                                t!("Signoff"),
                                signoff,
                                IconPosition::Start,
                                Some(Box::new(Signoff)),
                                move |window, cx| window.dispatch_action(Box::new(Signoff), cx),
                            )
                            .item(
                                ContextMenuEntry::new(t!("Skip Hooks"))
                                    .toggleable(IconPosition::Start, skip_hooks)
                                    .action(Box::new(SkipHooks))
                                    .handler(move |window, cx| {
                                        window.dispatch_action(Box::new(SkipHooks), cx)
                                    })
                                    .documentation_aside(DocumentationSide::Left, |_| {
                                        Label::new("git commit --no-verify").into_any_element()
                                    }),
                            )
                            .when(has_previous_commit, |this| {
                                this.separator().action(
                                    t!("Undo Last Commit"),
                                    git::Uncommit.boxed_clone(),
                                )
                            })
                    }))
                }
            })
            .anchor(Anchor::TopRight)
            .offset(gpui::Point {
                x: px(0.),
                y: px(2.),
            })
    }

    pub fn configure_commit_button(&self, cx: &mut Context<Self>) -> (bool, SharedString) {
        if self.generate_commit_message_task.is_some() {
            (false, t!("Generating…"))
        } else if self.has_unstaged_conflicts() {
            (false, t!("You must resolve conflicts before committing"))
        } else if !self.has_staged_changes() && !self.has_tracked_changes() && !self.amend_pending {
            (false, t!("No changes to commit"))
        } else if self.pending_commit.is_some() {
            (false, t!("Commit in progress"))
        } else if !self.has_commit_message(cx) {
            (false, t!("No commit message"))
        } else if !self.has_write_access(cx) {
            (false, t!("You do not have write access to this project"))
        } else {
            (true, self.commit_button_title())
        }
    }

    pub fn commit_button_title(&self) -> SharedString {
        if self.amend_pending {
            t!("Amend")
        } else {
            t!("Commit")
        }
    }

    pub(super) fn toggle_fill_commit_editor(
        &mut self,
        _: &ToggleFillCommitEditor,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.commit_editor_expanded = !self.commit_editor_expanded;
        self.commit_editor.update(cx, |editor, _cx| {
            if self.commit_editor_expanded {
                editor.set_mode(EditorMode::Full {
                    scale_ui_elements_with_buffer_font_size: false,
                    show_active_line_background: false,
                    sizing_behavior: SizingBehavior::ExcludeOverscrollMargin,
                })
            } else {
                editor.set_mode(EditorMode::AutoHeight {
                    min_lines: 1,
                    max_lines: Some(MAX_PANEL_EDITOR_LINES),
                })
            }
        });

        cx.notify();
    }

    pub(super) fn expand_commit_editor(
        &mut self,
        _: &ExpandCommitEditor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    CommitModal::toggle(workspace, None, window, cx)
                })
                .ok();
        })
    }

    pub(super) fn render_git_changes_actions_menu(
        &self,
        id: impl Into<ElementId>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let has_tracked_changes = self.has_tracked_changes();
        let has_staged_tracked_changes = self.has_staged_tracked_changes();
        let has_staged_changes = self.has_staged_changes();
        let has_unstaged_changes = self.has_unstaged_changes();
        let has_new_changes = self.new_count > 0;
        let has_stash_items = self.stash_entries.entries.len() > 0;
        let group_by = GitPanelSettings::get_global(cx).group_by;

        let publish_label = self.publish_menu_label(cx);
        let focus_handle = self.focus_handle.clone();
        let menu_open = self.changes_actions_menu_handle.is_deployed();

        PopoverMenu::new(id.into())
            .trigger(
                IconButton::new("changes-actions-more", IconName::Ellipsis)
                    .icon_size(IconSize::Medium)
                    .toggle_state(menu_open),
            )
            .with_handle(self.changes_actions_menu_handle.clone())
            .menu(move |window, cx| {
                Some(git_panel_context_menu(
                    has_tracked_changes,
                    has_staged_tracked_changes,
                    has_staged_changes,
                    has_unstaged_changes,
                    has_new_changes,
                    has_stash_items,
                    group_by,
                    false,
                    publish_label.clone(),
                    focus_handle.clone(),
                    window,
                    cx,
                ))
            })
            .anchor(Anchor::TopRight)
            .offset(gpui::Point {
                x: px(0.),
                y: px(2.),
            })
    }

    pub(super) fn render_changes_header(
        &self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        if matches!(self.git_access, Some(GitAccess::No)) {
            return None;
        }

        self.active_repository.as_ref()?;

        Some(
            v_flex()
                .w_full()
                .flex_none()
                .child(
                    h_flex()
                        .h(self.list_item_height())
                        .w_full()
                        .pl_2p5()
                        .pr_2()
                        .child(
                            Label::new(t!("Source Control"))
                                .weight(gpui::FontWeight::BOLD)
                                .size(LabelSize::Small),
                        ),
                )
                .child(
            h_flex()
                .min_h(Tab::container_height(cx))
                .w_full()
                .pl_1()
                .pr_2()
                .flex_none()
                .flex_wrap()
                .gap_1()
                .justify_between()
                .child(
                    h_flex()
                        .id("changes-section-toggle")
                        .gap_1()
                        .pl_1()
                        .h(self.list_item_height())
                        .flex_1()
                        .cursor_pointer()
                        .child(
                            Icon::new(if self.changes_collapsed {
                                IconName::ChevronRight
                            } else {
                                IconName::ChevronDown
                            })
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                        )
                        .child(
                            Label::new(t!("Changes"))
                                .weight(gpui::FontWeight::BOLD)
                                .size(LabelSize::Small),
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.changes_collapsed = !this.changes_collapsed;
                            cx.notify();
                        })),
                )
                .child(
                    h_flex()
                        .gap_1()
                        .child(
                            IconButton::new("toolbar-commit", IconName::Check)
                                .icon_size(IconSize::Medium)
                                .tooltip(Tooltip::for_action_title_in(
                                    t!("Commit"),
                                    &git::Commit,
                                    &self.focus_handle,
                                ))
                                .on_click(|_, _, cx| {
                                    cx.defer(|cx| {
                                        cx.dispatch_action(&git::Commit);
                                    })
                                }),
                        )
                        .child(
                            IconButton::new("toolbar-refresh", IconName::ArrowCircle)
                                .icon_size(IconSize::Medium)
                                .tooltip(Tooltip::text(t!("Refresh")))
                                .on_click(|_, _, cx| {
                                    cx.defer(|cx| {
                                        cx.dispatch_action(&git::Fetch);
                                    })
                                }),
                        )
                        .child(self.render_view_options_menu("view_options_menu"))
                        .child(self.render_git_changes_actions_menu("git-changes-actions-menu", cx)),
                ),
                ),
        )
    }

    pub(super) fn publish_menu_label(&self, cx: &App) -> Option<SharedString> {
        if !self.can_push_and_pull(cx) {
            return None;
        }
        let branch = self.active_repository.as_ref()?.read(cx).branch.clone()?;
        match branch.upstream.as_ref() {
            None => Some(t!("Publish")),
            Some(upstream) if matches!(upstream.tracking, UpstreamTracking::Gone) => {
                Some(t!("Republish"))
            }
            Some(_) => None,
        }
    }

    pub(crate) fn render_remote_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let branch = self.active_repository.as_ref()?.read(cx).branch.clone();
        if !self.can_push_and_pull(cx) {
            return None;
        }
        Some(
            h_flex()
                .gap_1()
                .flex_shrink_0()
                .when_some(branch, |this, branch| {
                    let focus_handle = Some(self.focus_handle(cx));

                    this.children(render_remote_button(
                        "remote-button",
                        &branch,
                        focus_handle,
                        true,
                        self.pending_remote_operation,
                        self.remote_action_menu_handle.clone(),
                    ))
                })
                .into_any_element(),
        )
    }

    pub fn render_footer(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        self.active_repository.as_ref()?;
        let commit_editor_focused = self.commit_editor.focus_handle(cx).contains_focused(window, cx);
        let settings = ThemeSettings::get_global(cx);
        let panel_editor_style =
            git_commit_editor_style(settings.git_commit_buffer_font_size(cx), cx);
        let enable_coauthors = self.render_co_authors(cx);

        let max_title_length = GitPanelSettings::get_global(cx).commit_title_max_length;
        let title_exceeds_limit = if max_title_length > 0 {
            self.commit_editor
                .read(cx)
                .text(cx)
                .lines()
                .next()
                .is_some_and(|title| commit_title_exceeds_limit(title, max_title_length))
        } else {
            false
        };

        let footer = v_flex()
            .when(self.commit_editor_expanded, |this| this.flex_1().min_h_0())
            .when(title_exceeds_limit, |this| {
                this.child(
                    h_flex()
                        .px_2()
                        .py_1()
                        .gap_1()
                        .border_t_1()
                        .border_color(cx.theme().status().warning_border)
                        .bg(cx.theme().status().warning_background.opacity(0.5))
                        .child(
                            Icon::new(IconName::Warning)
                                .size(IconSize::XSmall)
                                .color(Color::Warning),
                        )
                        .child(
                            Label::new(t!(
                                "Commit message title exceeds {max_title_length}-character limit.",
                                max_title_length = max_title_length
                            ))
                            .size(LabelSize::Small),
                        ),
                )
            })
            .child(
                v_flex()
                    .id("commit-editor-container")
                    .w_full()
                    .px_2()
                    .pb_2()
                    .gap_2()
                    .when(self.commit_editor_expanded, |this| this.flex_1().min_h_0())
                    .child(
                        div()
                            .id("commit-input-box")
                            .w_full()
                            .when(self.commit_editor_expanded, |this| this.flex_1().min_h_0())
                            .rounded_sm()
                            .border_1()
                            .border_color(if title_exceeds_limit {
                                cx.theme().status().warning_border
                            } else if commit_editor_focused {
                                cx.theme().status().info
                            } else {
                                cx.theme().colors().border
                            })
                            .bg(gpui::rgb(0x3c3c3c))
                            .min_h_8()
                            .py_0p5()
                            .px_2()
                            .cursor_text()
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                window.focus(&this.commit_editor.focus_handle(cx), cx);
                            }))
                            .on_action(|&crab_actions::editor::MoveUp, _, cx| {
                                cx.stop_propagation();
                            })
                            .on_action(|&crab_actions::editor::MoveDown, _, cx| {
                                cx.stop_propagation();
                            })
                            .child(EditorElement::new(
                                &self.commit_editor,
                                panel_editor_style,
                            )),
                    )
                    .child(
                        h_flex()
                            .id("commit-footer")
                            .w_full()
                            .justify_between()
                            .child(
                                h_flex()
                                    .flex_1()
                                    .gap_0p5()
                                    .children(enable_coauthors)
                                    .child(self.render_commit_button(cx)),
                            ),
                    ),
            );

        Some(footer)
    }

    pub(super) fn render_commit_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (can_commit, tooltip) = self.configure_commit_button(cx);
        let title = self.commit_button_title();
        let commit_tooltip_focus_handle = self.commit_editor.focus_handle(cx);
        let options = self.commit_options();
        let amend = options.amend;
        let signoff = options.signoff;
        let no_verify = options.no_verify;

        let label_color = if self.pending_commit.is_some() {
            Color::Disabled
        } else {
            Color::Custom(gpui::white())
        };

        let merging = !self.amend_pending
            && self
                .active_repository
                .as_ref()
                .is_some_and(|repo| repo.read(cx).merge.message.is_some());
        let title = if merging { t!("Continue") } else { title };
        let left_id = format!("split-button-left-{}", title);
        let left = if merging {
            ButtonLike::new_rounded_all(left_id)
        } else {
            ButtonLike::new_rounded_left(left_id)
        };

        let left = left
                    .track_focus(&self.commit_button_focus_handle)
                    .layer(ElevationIndex::ModalSurface)
                    .size(ButtonSize::Medium)
                    .full_width()
                    .style(ButtonStyle::Tinted(ui::TintColor::Solid))
                    .disabled(!can_commit || self.modal_open)
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                Icon::new(IconName::Check)
                                    .size(IconSize::XSmall)
                                    .color(label_color),
                            )
                            .child(
                                Label::new(title.clone())
                                    .size(LabelSize::Small)
                                    .color(label_color),
                            ),
                    )
                    .on_click({
                        let git_panel = cx.weak_entity();
                        move |_, window, cx| {
                            git_panel
                                .update(cx, |git_panel, cx| {
                                    let options = git_panel.commit_options();
                                    git_panel.commit_changes(options, window, cx);
                                })
                                .ok();
                        }
                    })
                    .tooltip({
                        let handle = commit_tooltip_focus_handle.clone();
                        move |_window, cx| {
                            if can_commit {
                                Tooltip::with_meta_in(
                                    tooltip.clone(),
                                    Some(&git::Commit),
                                    format!(
                                        "git commit{}{}{}",
                                        if amend { " --amend" } else { "" },
                                        if signoff { " --signoff" } else { "" },
                                        if no_verify { " --no-verify" } else { "" }
                                    ),
                                    &handle.clone(),
                                    cx,
                                )
                            } else {
                                Tooltip::simple(tooltip.clone(), cx)
                            }
                        }
                    });

        v_flex()
            .id("commit-wrapper")
            .key_context("CommitButton")
            .w_full()
            .on_hover(cx.listener(move |this, hovered, _, cx| {
                this.show_placeholders =
                    *hovered && !this.has_staged_changes() && !this.has_unstaged_conflicts();
                cx.notify()
            }))
            .child(if merging {
                div().w_full().child(left).into_any_element()
            } else {
                split_commit_button(
                    left,
                    self.render_git_commit_menu(
                        ElementId::Name(format!("split-button-right-{}", title).into()),
                        Some(commit_tooltip_focus_handle),
                        cx,
                    )
                    .into_any_element(),
                )
                .into_any_element()
            })
    }

    pub(super) fn render_pending_amend(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .py_1p5()
            .px_2()
            .gap_1p5()
            .justify_between()
            .border_t_1()
            .border_color(cx.theme().colors().border.opacity(0.8))
            .child(
                div()
                    .flex_grow_1()
                    .overflow_hidden()
                    .max_w(relative(0.85))
                    .child(
                        Label::new(t!("This will update your most recent commit."))
                            .size(LabelSize::Small)
                            .truncate(),
                    ),
            )
            .child(
                Button::new("cancel", t!("Cancel"))
                    .label_size(LabelSize::Small)
                    .layer(ElevationIndex::ModalSurface)
                    .on_click(cx.listener(|this, _, _, cx| this.set_amend_pending(false, cx))),
            )
    }

    pub(super) fn render_previous_commit(
        &self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let active_repository = self.active_repository.as_ref()?;
        let branch = active_repository.read(cx).branch.as_ref()?;
        let commit = branch.most_recent_commit.as_ref()?.clone();
        let workspace = self.workspace.clone();
        let this = cx.entity();

        Some(
            h_flex()
                .p_1p5()
                .gap_1p5()
                .justify_between()
                .border_t_1()
                .border_color(cx.theme().colors().border.opacity(0.8))
                .child(
                    div()
                        .id("commit-msg-hover")
                        .cursor_pointer()
                        .px_1()
                        .rounded_sm()
                        .line_clamp(1)
                        .hover(|s| s.bg(cx.theme().colors().element_hover))
                        .child(
                            Label::new(commit.subject.clone())
                                .size(LabelSize::Small)
                                .truncate(),
                        )
                        .on_click({
                            let commit = commit.clone();
                            let repo = active_repository.downgrade();
                            move |_, window, cx| {
                                CommitView::open(
                                    commit.sha.to_string(),
                                    repo.clone(),
                                    workspace.clone(),
                                    None,
                                    None,
                                    window,
                                    cx,
                                );
                            }
                        })
                        .hoverable_tooltip({
                            let repo = active_repository.clone();
                            move |window, cx| {
                                GitPanelMessageTooltip::new(
                                    this.clone(),
                                    commit.sha.clone(),
                                    repo.clone(),
                                    window,
                                    cx,
                                )
                                .into()
                            }
                        }),
                )
                .child(
                    h_flex()
                        .gap_0p5()
                        .when(commit.has_parent, |this| {
                            let has_unstaged = self.has_unstaged_changes();
                            this.child(
                                IconButton::new("undo", IconName::Undo)
                                    .icon_size(IconSize::Medium)
                                    .tooltip(move |_window, cx| {
                                        Tooltip::with_meta(
                                            t!("Uncommit"),
                                            Some(&git::Uncommit),
                                            if has_unstaged {
                                                "git reset HEAD^ --soft"
                                            } else {
                                                "git reset HEAD^"
                                            },
                                            cx,
                                        )
                                    })
                                    .on_click(
                                        cx.listener(|this, _, window, cx| {
                                            this.uncommit(window, cx)
                                        }),
                                    ),
                            )
                        })
                        .child(
                            IconButton::new("git-graph-button", IconName::GitGraph)
                                .icon_size(IconSize::Medium)
                                .tooltip(|_window, cx| {
                                    Tooltip::for_action(
                                        t!("Open Git Graph"),
                                        &crate::git_graph::Open,
                                        cx,
                                    )
                                })
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(crate::git_graph::Open.boxed_clone(), cx)
                                }),
                        ),
                ),
        )
    }

}
