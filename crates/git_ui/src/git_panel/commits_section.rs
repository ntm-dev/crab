use super::*;

fn abort_merge(repository: Entity<Repository>, window: &mut Window, cx: &mut App) {
    let answer = window.prompt(
        PromptLevel::Warning,
        &t!("Abort the merge?"),
        Some(&t!("The conflicts you resolved so far are lost.")),
        &[
            PromptButton::new(t!("Abort Merge")),
            PromptButton::cancel(t!("Cancel")),
        ],
        cx,
    );
    cx.spawn(async move |cx| {
        if answer.await != Ok(0) {
            return anyhow::Ok(());
        }
        repository
            .update(cx, |repository, cx| repository.merge_abort(cx))
            .await?
    })
    .detach_and_prompt_err(&t!("Failed to abort the merge"), window, cx, |error, _, _| {
        Some(error.to_string())
    });
}

impl GitPanel {
    pub(super) fn render_commits_section(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let repo = self.active_repository.clone()?;
        let collapsed = self.commits_collapsed;
        let colors = cx.theme().colors();
        let hover_bg = colors.ghost_element_hover;
        let border_variant = colors.border_variant;
        let branch_name: Option<SharedString> = repo
            .read(cx)
            .branch
            .as_ref()
            .map(|branch| branch.name().to_string().into());

        let header = self
            .section_drag_handle(
                h_flex().id("commits-header"),
                SECTION_COMMITS,
                t!("Commits").into(),
                cx,
            )
            .h(self.list_item_height())
            .w_full()
            .pl_2p5()
            .pr_2()
            .gap_1()
            .cursor_pointer()
            .border_t_1()
            .border_color(border_variant)
            .hover(|style| style.bg(hover_bg))
            .items_baseline()
            .child(
                div().self_center().child(
                    Icon::new(if collapsed {
                        IconName::ChevronRight
                    } else {
                        IconName::ChevronDown
                    })
                    .size(IconSize::XSmall)
                    .color(Color::Muted),
                ),
            )
            .child(Label::new(t!("Commits")))
            .children(branch_name.clone().map(|name| {
                Label::new(name)
                    .size(LabelSize::Small)
                    .color(Color::Muted)
                    .single_line()
                    .truncate()
            }))
            .child(div().flex_1())
            .child(
                div()
                    .self_center()
                    .child(self.render_commits_actions_menu()),
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.commits_collapsed = !this.commits_collapsed;
                if !this.commits_collapsed {
                    this.reset_commit_history_scroll(cx);
                }
                cx.notify();
            }));

        let upstream = repo
            .read(cx)
            .branch
            .as_ref()
            .and_then(|branch| branch.upstream.clone());
        let sync_row = upstream.map(|upstream| {
            let upstream_name: SharedString = upstream
                .stripped_ref_name()
                .unwrap_or(upstream.ref_name.as_ref())
                .to_string()
                .into();
            let status = upstream.tracking.status();
            let (ahead, behind) = status.map(|s| (s.ahead, s.behind)).unwrap_or((0, 0));
            let text: SharedString = if ahead == 0 && behind == 0 {
                t!("Up to date with {upstream}")
                    .replace("{upstream}", &upstream_name)
                    .into()
            } else {
                t!("{ahead} ahead, {behind} behind {upstream}")
                    .replace("{ahead}", &ahead.to_string())
                    .replace("{behind}", &behind.to_string())
                    .replace("{upstream}", &upstream_name)
                    .into()
            };
            h_flex()
                .id("commits-sync-row")
                .h(self.list_item_height())
                .w_full()
                .pl_5()
                .pr_2()
                .gap_1p5()
                .cursor_pointer()
                .hover(|style| style.bg(hover_bg))
                .child(
                    Icon::new(IconName::ArrowCircle)
                        .size(IconSize::Small)
                        .color(Color::Muted),
                )
                .child(Label::new(text).single_line().truncate())
                .on_click(move |_, _, cx| {
                    cx.defer(move |cx| {
                        if behind > 0 {
                            cx.dispatch_action(&git::Pull);
                        } else if ahead > 0 {
                            cx.dispatch_action(&git::Push);
                        } else {
                            cx.dispatch_action(&git::Fetch);
                        }
                    })
                })
        });

        let conflict_count = repo
            .read(cx)
            .cached_status()
            .filter(|entry| entry.status.is_conflicted())
            .count();
        let merge_row = (conflict_count > 0 || repo.read(cx).merge.message.is_some())
            .then(|| {
                let resolved = conflict_count == 0;
                let state = repo.read(cx);
                let message = state.merge.message.clone()?;
                let first_line = message.lines().next().unwrap_or_default();
                let incoming: SharedString = first_line
                    .split('\'')
                    .nth(1)
                    .unwrap_or("MERGE_HEAD")
                    .to_string()
                    .into();
                let current: SharedString = branch_name
                    .clone()
                    .unwrap_or_else(|| SharedString::from("HEAD"));
                let text: SharedString = if resolved {
                    t!("Merging {incoming} into {current}")
                } else {
                    t!("Resolve conflicts to continue merging {incoming} into {current}")
                }
                .replace("{incoming}", &incoming)
                .replace("{current}", &current)
                .into();
                let row_color = if resolved {
                    Color::Warning
                } else {
                    Color::Error
                };
                let count_text: SharedString = if resolved {
                    SharedString::default()
                } else if conflict_count == 1 {
                    t!("1 conflict").to_string().into()
                } else {
                    t!("{count} conflicts")
                        .replace("{count}", &conflict_count.to_string())
                        .into()
                };
                let tooltip_title: SharedString = t!("Merging {incoming} into {current}")
                    .replace("{incoming}", &incoming)
                    .replace("{current}", &current)
                    .into();
                let tooltip_detail: SharedString = if resolved {
                    t!("All conflicts resolved. Commit to complete the merge.")
                        .to_string()
                        .into()
                } else if conflict_count == 1 {
                    t!("Resolve 1 conflict before continuing")
                        .to_string()
                        .into()
                } else {
                    t!("Resolve {count} conflicts before continuing")
                        .replace("{count}", &conflict_count.to_string())
                        .into()
                };
                Some(
                    h_flex()
                        .id("commits-merge-row")
                        .group("commits-merge-row")
                        .h(self.list_item_height())
                        .w_full()
                        .pl_5()
                        .pr_2()
                        .gap_1p5()
                        .hover(|style| style.bg(hover_bg))
                        .child(
                            Icon::new(IconName::Warning)
                                .size(IconSize::Small)
                                .color(row_color),
                        )
                        .child(Label::new(text).color(row_color).single_line().truncate())
                        .when(!resolved, |this| {
                            this.child(
                                Label::new(count_text)
                                    .size(LabelSize::Small)
                                    .color(Color::Muted)
                                    .single_line(),
                            )
                        })
                        .child(
                            h_flex()
                                .id("commits-merge-actions")
                                .ml_auto()
                                .gap_0p5()
                                .w_0()
                                .overflow_hidden()
                                .group_hover("commits-merge-row", |style| style.w_auto())
                                .child(
                                    IconButton::new("merge-continue", IconName::PlayFilled)
                                        .icon_size(IconSize::Small)
                                        .hover_background(row_action_hover(cx))
                                        .tooltip(Tooltip::text(t!("Continue Merge")))
                                        .on_click(|_, _, cx| {
                                            cx.defer(|cx| {
                                                cx.dispatch_action(&git::Commit);
                                            })
                                        }),
                                )
                                .child(
                                    IconButton::new("merge-abort", IconName::XCircle)
                                        .icon_size(IconSize::Small)
                                        .hover_background(row_action_hover(cx))
                                        .tooltip(Tooltip::text(t!("Abort Merge")))
                                        .on_click({
                                            let repo = repo.clone();
                                            move |_, window, cx| {
                                                abort_merge(repo.clone(), window, cx)
                                            }
                                        }),
                                ),
                        )
                        .tooltip(move |_, cx| {
                            Tooltip::with_meta(
                                tooltip_title.clone(),
                                None,
                                tooltip_detail.clone(),
                                cx,
                            )
                        }),
                )
            })
            .flatten();

        let merge_children = (merge_row.is_some() && conflict_count > 0).then(|| {
            let path_style = self.project.read(cx).path_style(cx);
            let incoming: SharedString = repo
                .read(cx)
                .merge
                .message
                .as_ref()
                .and_then(|message| message.lines().next())
                .and_then(|line| line.split('\'').nth(1))
                .unwrap_or("MERGE_HEAD")
                .to_string()
                .into();
            let conflict_entries: Vec<GitStatusEntry> = self
                .entries
                .iter()
                .filter_map(GitListEntry::status_entry)
                .filter(|entry| entry.status.is_conflicted())
                .unique_by(|entry| entry.repo_path.clone())
                .cloned()
                .collect();
            let merge_remote = self.git_remote(cx);
            let merge_avatars: std::cell::RefCell<HashMap<(RepoPath, SharedString), AnyElement>> =
                std::cell::RefCell::new(HashMap::default());
            for entry in &conflict_entries {
                let Some(file_commits) = self.merge_commits.get(&entry.repo_path) else {
                    continue;
                };
                for commit in file_commits.current.iter().chain(&file_commits.incoming) {
                    let email =
                        (!commit.author_email.is_empty()).then(|| commit.author_email.clone());
                    let avatar = CommitAvatar::new(&commit.sha, email, merge_remote.as_ref())
                        .size(px(14.))
                        .render(window, cx);
                    merge_avatars
                        .borrow_mut()
                        .insert((entry.repo_path.clone(), commit.sha.clone()), avatar);
                }
            }
            let conflicts_label: SharedString = if conflict_count == 1 {
                t!("1 conflict").to_string().into()
            } else {
                t!("{count} conflicts")
                    .replace("{count}", &conflict_count.to_string())
                    .into()
            };
            let chevron = |expanded: bool| {
                Icon::new(if expanded {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .size(IconSize::XSmall)
                .color(Color::Muted)
            };
            let guide_color = cx.theme().colors().border_variant;
            let tree_row = |id: SharedString, depth: usize| {
                h_flex()
                    .id(id)
                    .relative()
                    .h(self.list_item_height())
                    .w_full()
                    .pl(px(20.0 + 14.0 * depth as f32))
                    .pr_2()
                    .gap_1p5()
                    .cursor_pointer()
                    .hover(|style| style.bg(hover_bg))
                    .children((1..=depth).map(|level| {
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left(px(25.0 + 14.0 * (level as f32 - 1.0)))
                            .w(px(1.0))
                            .bg(guide_color)
                    }))
            };
            let accent = cx.theme().colors().text_accent;
            let now = OffsetDateTime::now_utc();
            let local_offset =
                time::UtcOffset::current_local_offset().unwrap_or(time::UtcOffset::UTC);
            let commit_rows =
                |kind: &'static str, path: &RepoPath, commits: &[git::repository::MergeCommit]| {
                    commits
                        .iter()
                        .map(|commit| {
                            let path = path.clone();
                            let when = OffsetDateTime::from_unix_timestamp(commit.timestamp)
                                .map(|time| {
                                    time_format::format_localized_timestamp(
                                        time,
                                        now,
                                        local_offset,
                                        time_format::TimestampFormat::Relative,
                                    )
                                })
                                .unwrap_or_default();
                            let meta: SharedString = format!("{}, {}", commit.author, when).into();
                            let sha = commit.sha.to_string();
                            let status = commit.status.clone();
                            let repo = repo.downgrade();
                            let workspace = self.workspace.clone();
                            let group: SharedString = format!("merge-{kind}-{sha}").into();
                            let open_path = path.clone();
                            let compare_path = path.clone();
                            let compare_sha = sha.clone();
                            let compare_repo = repo.clone();
                            let compare_workspace = workspace.clone();
                            tree_row(group.clone(), 4)
                                .group(group.clone())
                                .child(
                                    merge_avatars
                                        .borrow_mut()
                                        .remove(&(path.clone(), commit.sha.clone()))
                                        .unwrap_or_else(|| {
                                            Icon::new(IconName::Person)
                                                .size(IconSize::Small)
                                                .color(Color::Muted)
                                                .into_any_element()
                                        }),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_ui(cx)
                                        .group_hover(group.clone(), move |style| {
                                            style.text_color(accent)
                                        })
                                        .child(commit.subject.clone()),
                                )
                                .child(
                                    Label::new(meta)
                                        .size(LabelSize::Small)
                                        .color(Color::Muted)
                                        .single_line()
                                        .truncate(),
                                )
                                .child(
                                    h_flex()
                                        .ml_auto()
                                        .gap_0p5()
                                        .child(
                                            h_flex()
                                                .id(ElementId::Name(format!("{group}-actions").into()))
                                                .w_0()
                                                .overflow_hidden()
                                                .group_hover(group.clone(), |style| style.w_auto())
                                                .child(
                                                    IconButton::new(
                                                        SharedString::from(format!("{group}-open")),
                                                        IconName::File,
                                                    )
                                                    .icon_size(IconSize::Small)
                                                    .hover_background(row_action_hover(cx))
                                                    .tooltip(Tooltip::text(t!("Open File")))
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            let Some(repository) =
                                                                this.active_repository.clone()
                                                            else {
                                                                return;
                                                            };
                                                            let Some(project_path) = repository
                                                                .read(cx)
                                                                .repo_path_to_project_path(
                                                                    &open_path, cx,
                                                                )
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
                                                        },
                                                    )),
                                                )
                                                .child(
                                                    IconButton::new(
                                                        SharedString::from(format!(
                                                            "{group}-compare"
                                                        )),
                                                        IconName::Diff,
                                                    )
                                                    .icon_size(IconSize::Small)
                                                    .hover_background(row_action_hover(cx))
                                                    .tooltip(Tooltip::text(t!("Open Changes")))
                                                    .on_click({
                                                        let sha = compare_sha.clone();
                                                        let repo = compare_repo.clone();
                                                        let workspace = compare_workspace.clone();
                                                        let path = compare_path.clone();
                                                        move |_, window, cx| {
                                                            CommitView::open_at_file(
                                                                sha.clone(),
                                                                repo.clone(),
                                                                workspace.clone(),
                                                                path.clone(),
                                                                window,
                                                                cx,
                                                            );
                                                        }
                                                    }),
                                                ),
                                        )
                                        .child(
                                            Label::new(status)
                                                .size(LabelSize::Small)
                                                .color(Color::Modified),
                                        ),
                                )
                                .on_click({
                                    let path = path.clone();
                                    move |event, window, cx| {
                                        // Single click previews (replaced by the next
                                        // click); double click keeps the tab.
                                        CommitView::open_file_in_commit(
                                            sha.clone(),
                                            repo.clone(),
                                            workspace.clone(),
                                            path.clone(),
                                            true,
                                            event.click_count() <= 1,
                                            window,
                                            cx,
                                        );
                                    }
                                })
                                .into_any_element()
                        })
                        .collect::<Vec<_>>()
                };

            let conflicts_header = tree_row("merge-conflicts-header".into(), 1)
                .child(chevron(self.merge_conflicts_expanded))
                .child(Label::new(conflicts_label).single_line())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.merge_conflicts_expanded = !this.merge_conflicts_expanded;
                    cx.notify();
                }));
            let conflict_file_rows =
                self.merge_conflicts_expanded
                    .then(|| {
                        conflict_entries
                            .iter()
                            .enumerate()
                            .flat_map(|(ix, entry)| {
                                let file_commits = self
                                    .merge_commits
                                    .get(&entry.repo_path)
                                    .cloned()
                                    .unwrap_or_default();
                                let section_header = |kind: &'static str,
                                                  label: SharedString,
                                                  name: SharedString,
                                                  expanded: bool,
                                                  toggle: fn(&mut Self) -> &mut bool| {
                                let group: SharedString =
                                    format!("merge-{kind}-header-{ix}").into();
                                tree_row(group.clone(), 3)
                                    .group(group.clone())
                                    .child(chevron(expanded))
                                    .child(
                                        Icon::new(IconName::DiffSplit)
                                            .size(IconSize::Small)
                                            .color(Color::Muted),
                                    )
                                    .child(Label::new(label).single_line())
                                    .child(
                                        Label::new(name)
                                            .size(LabelSize::Small)
                                            .color(Color::Muted)
                                            .single_line()
                                            .truncate(),
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let flag = toggle(this);
                                        *flag = !*flag;
                                        cx.notify();
                                    }))
                                    .into_any_element()
                            };
                                let mut rows: Vec<AnyElement> = Vec::new();
                                let group: SharedString = format!("merge-file-{ix}").into();
                                let name: SharedString = entry.display_name(path_style).into();
                                let parent: Option<SharedString> =
                                    entry.parent_dir(path_style).map(Into::into);
                                let open_entry = entry.clone();
                                let diff_entry = entry.clone();
                                let file_row = tree_row(group.clone(), 2)
                                    .group(group.clone())
                                    .child(chevron(true))
                                    .child(
                                        Icon::new(IconName::File)
                                            .size(IconSize::Small)
                                            .color(Color::Error),
                                    )
                                    .child(Label::new(name).color(Color::Error).single_line())
                                    .children(parent.map(|parent| {
                                        Label::new(parent)
                                            .size(LabelSize::Small)
                                            .color(Color::Muted)
                                            .single_line()
                                            .truncate()
                                    }))
                                    .child(
                                        h_flex()
                                            .id(("merge-file-actions", ix))
                                            .ml_auto()
                                            .gap_0p5()
                                            .w_0()
                                            .overflow_hidden()
                                            .group_hover(group.clone(), |style| style.w_auto())
                                            .child(
                                                IconButton::new(
                                                    SharedString::from(format!("merge-open-{ix}")),
                                                    IconName::File,
                                                )
                                                .icon_size(IconSize::Small)
                                                .hover_background(row_action_hover(cx))
                                                .tooltip(Tooltip::text(t!("Open File")))
                                                .on_click(cx.listener({
                                                    let entry = open_entry.clone();
                                                    move |this, _, window, cx| {
                                                        this.open_files_for_entries(
                                                            std::slice::from_ref(&entry),
                                                            window,
                                                            cx,
                                                        );
                                                    }
                                                })),
                                            )
                                            .child(
                                                IconButton::new(
                                                    SharedString::from(format!("merge-diff-{ix}")),
                                                    IconName::Diff,
                                                )
                                                .icon_size(IconSize::Small)
                                                .hover_background(row_action_hover(cx))
                                                .tooltip(Tooltip::text(t!("Open Changes")))
                                                .on_click(cx.listener({
                                                    let entry = diff_entry.clone();
                                                    move |this, _, window, cx| {
                                                        this.workspace
                                                            .update(cx, |workspace, cx| {
                                                                ProjectDiff::deploy_at(
                                                                    workspace,
                                                                    Some(entry.clone()),
                                                                    window,
                                                                    cx,
                                                                );
                                                            })
                                                            .ok();
                                                    }
                                                })),
                                            ),
                                    )
                                    .child(
                                        Label::new("!").size(LabelSize::Small).color(Color::Error),
                                    )
                                    .on_click(cx.listener({
                                        let entry = open_entry.clone();
                                        move |this, _, window, cx| {
                                            this.open_files_for_entries(
                                                std::slice::from_ref(&entry),
                                                window,
                                                cx,
                                            );
                                        }
                                    }));
                                rows.push(file_row.into_any_element());
                                rows.push(section_header(
                                    "current",
                                    t!("Current changes").to_string().into(),
                                    branch_name.clone().unwrap_or_default(),
                                    self.merge_current_expanded,
                                    |this| &mut this.merge_current_expanded,
                                ));
                                if self.merge_current_expanded {
                                    rows.extend(commit_rows(
                                        "current",
                                        &entry.repo_path,
                                        &file_commits.current,
                                    ));
                                }
                                rows.push(section_header(
                                    "incoming",
                                    t!("Incoming changes").to_string().into(),
                                    incoming.clone(),
                                    self.merge_incoming_expanded,
                                    |this| &mut this.merge_incoming_expanded,
                                ));
                                if self.merge_incoming_expanded {
                                    rows.extend(commit_rows(
                                        "incoming",
                                        &entry.repo_path,
                                        &file_commits.incoming,
                                    ));
                                }
                                rows
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();

            v_flex()
                .w_full()
                .child(conflicts_header)
                .children(conflict_file_rows)
        });

        let compare_expanded = self.base_compare_expanded;
        let compare_label: SharedString = match &self.base_compare {
            Some((base, _)) => t!("Compare Working Tree with {base}")
                .replace("{base}", base)
                .into(),
            None => t!("Compare with base branch").to_string().into(),
        };
        let compare_branch_hint: Option<SharedString> = self
            .base_compare
            .as_ref()
            .and(branch_name.clone())
            .map(|name| t!("on {branch}").replace("{branch}", &name).into());
        let open_compare = |_: &ClickEvent, _: &mut Window, cx: &mut App| {
            cx.defer(|cx| {
                cx.dispatch_action(&crate::project_diff::DeployBranchDiff);
            })
        };
        let compare_children: Vec<AnyElement> = if compare_expanded {
            self.base_compare
                .as_ref()
                .map(|(_, compare)| {
                    [
                        (
                            "compare-behind",
                            IconName::ArrowDown,
                            t!("{count} behind").replace("{count}", &compare.behind.to_string()),
                        ),
                        (
                            "compare-ahead",
                            IconName::ArrowUp,
                            t!("{count} ahead").replace("{count}", &compare.ahead.to_string()),
                        ),
                        (
                            "compare-files",
                            IconName::File,
                            t!("{count} files changed")
                                .replace("{count}", &compare.files_changed.to_string()),
                        ),
                    ]
                    .into_iter()
                    .map(|(id, icon, text)| {
                        h_flex()
                            .id(id)
                            .h(self.list_item_height())
                            .w_full()
                            .pl(px(34.0))
                            .pr_2()
                            .gap_1p5()
                            .cursor_pointer()
                            .hover(|style| style.bg(hover_bg))
                            .child(Icon::new(icon).size(IconSize::Small).color(Color::Muted))
                            .child(
                                Label::new(SharedString::from(text))
                                    .single_line()
                                    .truncate(),
                            )
                            .on_click(open_compare)
                            .into_any_element()
                    })
                    .collect()
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let has_compare = self.base_compare.is_some();
        let compare_row = h_flex()
            .id("commits-compare-row")
            .h(self.list_item_height())
            .w_full()
            .pl_1p5()
            .pr_2()
            .gap_1p5()
            .cursor_pointer()
            .hover(|style| style.bg(hover_bg))
            .child(
                Icon::new(if !has_compare {
                    IconName::Diff
                } else if compare_expanded {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .size(IconSize::Small)
                .color(Color::Muted),
            )
            .child(Label::new(compare_label).single_line().truncate())
            .children(compare_branch_hint.map(|hint| {
                Label::new(hint)
                    .size(LabelSize::Small)
                    .color(Color::Muted)
                    .single_line()
                    .truncate()
            }))
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.base_compare.is_some() {
                    this.base_compare_expanded = !this.base_compare_expanded;
                    cx.notify();
                } else {
                    cx.defer(|cx| {
                        cx.dispatch_action(&crate::project_diff::DeployBranchDiff);
                    });
                }
            }));

        let body = (!collapsed).then(|| {
            v_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .children(merge_row)
                .children(merge_children)
                .children(sync_row)
                .child(compare_row)
                .children(compare_children)
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .overflow_hidden()
                        .child(self.render_history_tab(window, cx)),
                )
        });

        Some(
            self.section_container(SECTION_COMMITS, cx)
                .child(header)
                .children(body)
                .into_any_element(),
        )
    }

    pub(super) fn refresh_base_compare(&mut self, cx: &mut Context<Self>) {
        let Some(repository) = self.active_repository.clone() else {
            return;
        };
        let (head, changes, branch) = {
            let repository = repository.read(cx);
            (
                repository
                    .head_commit
                    .as_ref()
                    .map(|commit| commit.sha.to_string())
                    .unwrap_or_default(),
                repository.cached_status().count(),
                repository
                    .branch
                    .as_ref()
                    .map(|branch| branch.name().to_string())
                    .unwrap_or_default(),
            )
        };
        let key = SharedString::from(format!("{head}|{changes}|{branch}"));
        if self.base_compare_key.as_ref() == Some(&key) {
            return;
        }
        self.base_compare_key = Some(key);
        let default_branch = repository.update(cx, |repository, _| repository.default_branch(true));
        self.base_compare_task = cx.spawn(async move |this, cx| {
            let loaded = async {
                let base = default_branch.await.ok()?.ok()??;
                let receiver = repository.update(cx, |repository, cx| {
                    repository.base_compare(base.to_string(), cx)
                });
                let compare = receiver.await.ok()?.ok()?;
                Some((base, compare))
            }
            .await;
            this.update(cx, |this, cx| {
                this.base_compare = loaded;
                cx.notify();
            })
            .ok();
        });
    }

    pub(super) fn refresh_merge_commits(&mut self, cx: &mut Context<Self>) {
        let Some(repository) = self.active_repository.clone() else {
            return;
        };
        let (key, paths): (Option<SharedString>, Vec<RepoPath>) = {
            let repository = repository.read(cx);
            let paths: Vec<RepoPath> = repository
                .cached_status()
                .filter(|entry| entry.status.is_conflicted())
                .map(|entry| entry.repo_path)
                .collect();
            let key = repository.merge.message.as_ref().map(|message| {
                let head = repository
                    .head_commit
                    .as_ref()
                    .map(|commit| commit.sha.to_string())
                    .unwrap_or_default();
                let paths = paths
                    .iter()
                    .map(|path| path.as_unix_str().to_string())
                    .collect::<Vec<_>>()
                    .join(",");
                SharedString::from(format!("{message}|{head}|{paths}"))
            });
            (key, paths)
        };
        if key == self.merge_commits_key {
            return;
        }
        self.merge_commits_key = key.clone();
        if key.is_none() {
            self.merge_commits.clear();
            return;
        }
        let receivers: Vec<_> = paths
            .into_iter()
            .map(|path| {
                let receiver = repository.update(cx, |repository, cx| {
                    repository.merge_commits(path.as_unix_str().to_string(), cx)
                });
                (path, receiver)
            })
            .collect();
        self.merge_commits_task = cx.spawn(async move |this, cx| {
            let mut loaded = HashMap::default();
            for (path, receiver) in receivers {
                if let Ok(Ok(commits)) = receiver.await {
                    loaded.insert(path, commits);
                }
            }
            this.update(cx, |this, cx| {
                this.merge_commits = loaded;
                cx.notify();
            })
            .ok();
        });
    }
}
