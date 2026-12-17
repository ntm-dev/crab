use super::*;

impl GitPanel {
    pub(super) fn refresh_worktrees(&mut self, cx: &mut Context<Self>) {
        let Some(repo) = self.active_repository.clone() else {
            self.worktrees.clear();
            return;
        };
        let receiver = repo.update(cx, |repo, _| repo.worktrees());
        self.worktrees_task = cx.spawn(async move |this, cx| {
            let worktrees = receiver
                .await
                .ok()
                .and_then(|result| result.ok())
                .unwrap_or_default();
            this.update(cx, |this, cx| {
                if this.worktrees != worktrees {
                    this.worktrees = worktrees;
                    cx.notify();
                }
            })
            .ok();
        });
    }

    pub(super) fn render_worktrees_section(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let repo = self.active_repository.clone()?;
        let current_path = repo.read(cx).work_directory_abs_path.clone();
        let collapsed = self.worktrees_collapsed;
        let colors = cx.theme().colors();
        let hover_bg = colors.ghost_element_hover;
        let border_variant = colors.border_variant;
        let panel_background = colors.panel_background;

        let header = self
            .section_drag_handle(
                h_flex().id("worktrees-header"),
                SECTION_WORKTREES,
                t!("Worktrees").into(),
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
            .child(Label::new(t!("Worktrees")))
            .child(
                div().relative().top(px(0.75)).child(
                    Label::new(self.worktrees.len().to_string())
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                ),
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.worktrees_collapsed = !this.worktrees_collapsed;
                cx.notify();
            }));

        let rows = (!collapsed).then(|| {
            v_flex()
                .id("worktree-rows")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                // The scrollbar only sees the list through this handle.
                .track_scroll(&self.worktrees_scroll_handle)
                .children(self.worktrees.iter().enumerate().map(|(index, worktree)| {
                    let name: SharedString = worktree.display_name().to_string().into();
                    let detail: SharedString = if worktree.is_main {
                        t!("main worktree").into()
                    } else {
                        worktree
                            .path
                            .file_name()
                            .map(|name| name.to_string_lossy().to_string())
                            .unwrap_or_default()
                            .into()
                    };
                    let is_current = worktree.path.as_path() == current_path.as_ref();
                    h_flex()
                        .id(ElementId::Name(format!("worktree_{index}").into()))
                        .h(self.list_item_height())
                        .w_full()
                        .pl_2p5()
                        .pr_2()
                        .gap_1p5()
                        .items_baseline()
                        .cursor_pointer()
                        .hover(|style| style.bg(hover_bg))
                        .child(
                            div().self_center().child(
                                Icon::new(IconName::GitWorktree)
                                    .size(IconSize::Small)
                                    .color(if is_current {
                                        Color::Accent
                                    } else {
                                        Color::Muted
                                    }),
                            ),
                        )
                        .child(
                            Label::new(name)
                                .size(LabelSize::Small)
                                .single_line()
                                .truncate(),
                        )
                        .child(
                            div().min_w_0().flex_1().child(
                                Label::new(detail)
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted)
                                    .single_line()
                                    .truncate(),
                            ),
                        )
                        .when(!is_current, |row| {
                            let group: SharedString = format!("worktree-row-{index}").into();
                            let switch_action = crab_actions::SwitchWorktree {
                                path: worktree.path.clone(),
                                display_name: worktree.display_name().to_string(),
                            };
                            let new_window_action = crab_actions::OpenWorktreeInNewWindow {
                                path: worktree.path.clone(),
                            };
                            let menu_name: SharedString = worktree.display_name().to_string().into();
                            let menu_switch = switch_action.clone();
                            let menu_new_window = new_window_action.clone();
                            let current_button_action = switch_action;
                            let new_window_button_action = new_window_action;
                            row.group(group.clone())
                                .child(
                                    h_flex()
                                        .id(("worktree-actions", index))
                                        .gap_0p5()
                                        .w_0()
                                        .overflow_hidden()
                                        .group_hover(group.clone(), |style| style.w_auto())
                                        .child(
                                            IconButton::new(
                                                ("worktree-open-current", index),
                                                IconName::ExternalLinkIn,
                                            )
                                            .icon_size(IconSize::Medium)
                                            .hover_background(row_action_hover(cx))
                                            .tooltip(Tooltip::text(t!("Open in Current Window")))
                                            .on_click(move |_, _, cx| {
                                                cx.stop_propagation();
                                                let action = current_button_action.clone();
                                                cx.defer(move |cx| cx.dispatch_action(&action));
                                            }),
                                        )
                                        .child(
                                            IconButton::new(
                                                ("worktree-open-new-window", index),
                                                IconName::ExternalLink,
                                            )
                                            .icon_size(IconSize::Medium)
                                            .hover_background(row_action_hover(cx))
                                            .tooltip(Tooltip::text(t!("Open in New Window")))
                                            .on_click(move |_, _, cx| {
                                                cx.stop_propagation();
                                                let action = new_window_button_action.clone();
                                                cx.defer(move |cx| cx.dispatch_action(&action));
                                            }),
                                        ),
                                )
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    // Clicking the row asks where to open the worktree, in a
                                    // modal rather than a menu that opens over the rows.
                                    let name = menu_name.clone();
                                    let switch = menu_switch.boxed_clone();
                                    let new_window = menu_new_window.boxed_clone();
                                    this.workspace
                                        .update(cx, |workspace, cx| {
                                            WorktreeOpenModal::toggle(
                                                workspace, name, switch, new_window, window, cx,
                                            );
                                        })
                                        .ok();
                                }))
                        })
                }))
                // A track, so the bar takes its own column instead of lying over the rows.
                .custom_scrollbars(
                    Scrollbars::for_settings::<GitPanelListScrollbarAccessor>()
                        .tracked_scroll_handle(&self.worktrees_scroll_handle)
                        .with_track_along(ScrollAxes::Vertical, panel_background),
                    window,
                    cx,
                )
        });

        Some(
            self.section_container(SECTION_WORKTREES, cx)
                .border_t_1()
                .border_color(border_variant)
                .child(header)
                .children(rows)
                .into_any_element(),
        )
    }
}
