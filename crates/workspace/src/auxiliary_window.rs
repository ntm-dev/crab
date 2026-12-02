use gpui::{
    AnyWindowHandle, App, Bounds, Context, Entity, Render, Subscription, WeakEntity, Window,
    WindowBounds, WindowHandle, px, size,
};
use ui::prelude::*;
use util::ResultExt;

use crate::{
    CloseWindow, DisableCompactAuxiliaryWindow, DisableWindowAlwaysOnTop,
    EnableCompactAuxiliaryWindow, EnableWindowAlwaysOnTop, Event as WorkspaceEvent, ItemHandle,
    Pane, TabBarSettings, ToggleCompactAuxiliaryWindow, ToggleWindowAlwaysOnTop, Workspace,
    client_side_decorations,
};
use settings::Settings as _;

const AUXILIARY_WINDOW_SIZE: (f32, f32) = (1024., 768.);

#[derive(Clone)]
pub struct AuxiliaryMain {
    window: AnyWindowHandle,
    workspace: WeakEntity<Workspace>,
}

impl AuxiliaryMain {
    pub fn workspace(&self) -> &WeakEntity<Workspace> {
        &self.workspace
    }

    fn restore(&self, auxiliary: WindowHandle<AuxiliaryWindow>, cx: &mut App) {
        let workspace = self.workspace.clone();
        let restored = self.window.update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.restore_auxiliary_window(auxiliary, window, cx)
            })
        });
        match restored {
            Ok(Ok(task)) => task.detach_and_log_err(cx),
            _ => {
                auxiliary
                    .update(cx, |_, window, _| window.remove_window())
                    .log_err();
            }
        }
    }
}

pub struct AuxiliaryWindow {
    workspace: Entity<Workspace>,
    _subscriptions: Vec<Subscription>,
}

impl AuxiliaryWindow {
    fn new(workspace: Entity<Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let subscription =
            cx.subscribe_in(&workspace, window, |_, workspace, event, window, cx| {
                match event {
                    WorkspaceEvent::ItemRemoved { .. } | WorkspaceEvent::PaneRemoved => {
                        if workspace.read(cx).items(cx).next().is_none() {
                            window.remove_window();
                        }
                    }
                    WorkspaceEvent::PaneAdded(_) => {
                        workspace.update(cx, |workspace, cx| {
                            workspace.set_auxiliary_compact(false, cx)
                        });
                    }
                    WorkspaceEvent::ItemAdded { .. } | WorkspaceEvent::ActiveItemChanged => {
                        if workspace.read(cx).active_pane().read(cx).items_len() > 1 {
                            workspace.update(cx, |workspace, cx| {
                                workspace.set_auxiliary_compact(false, cx)
                            });
                        }
                    }
                    _ => {}
                }
            });
        let this = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            this.update(cx, |this, cx| {
                this.close_window(&CloseWindow, window, cx);
                false
            })
            .unwrap_or(true)
        });
        Self {
            workspace,
            _subscriptions: vec![subscription],
        }
    }

    pub fn workspace(&self) -> &Entity<Workspace> {
        &self.workspace
    }

    fn close_window(&mut self, _: &CloseWindow, window: &mut Window, cx: &mut Context<Self>) {
        let Some(handle) = window.window_handle().downcast::<Self>() else {
            return;
        };
        match self.workspace.read(cx).auxiliary_main().cloned() {
            Some(main) => cx.defer(move |cx| main.restore(handle, cx)),
            None => window.remove_window(),
        }
    }

    fn set_always_on_top(&mut self, always_on_top: bool, window: &mut Window, cx: &mut App) {
        self.workspace.update(cx, |workspace, cx| {
            workspace.set_window_always_on_top(always_on_top, window, cx);
        });
    }

    fn toggle_always_on_top(
        &mut self,
        _: &ToggleWindowAlwaysOnTop,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_always_on_top(!window.is_window_always_on_top(), window, cx);
    }

    fn enable_always_on_top(
        &mut self,
        _: &EnableWindowAlwaysOnTop,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_always_on_top(true, window, cx);
    }

    fn disable_always_on_top(
        &mut self,
        _: &DisableWindowAlwaysOnTop,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_always_on_top(false, window, cx);
    }

    fn set_compact(&mut self, compact: bool, cx: &mut App) {
        self.workspace.update(cx, |workspace, cx| {
            workspace.set_auxiliary_compact(compact, cx);
        });
    }

    fn toggle_compact(
        &mut self,
        _: &ToggleCompactAuxiliaryWindow,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let compact = !self.workspace.read(cx).is_auxiliary_compact();
        self.set_compact(compact, cx);
    }

    fn enable_compact(
        &mut self,
        _: &EnableCompactAuxiliaryWindow,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_compact(true, cx);
    }

    fn disable_compact(
        &mut self,
        _: &DisableCompactAuxiliaryWindow,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_compact(false, cx);
    }
}

impl Render for AuxiliaryWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ui_font = theme_settings::setup_ui_font(window, cx);
        let text_color = cx.theme().colors().text;

        let workspace = self.workspace.clone();
        let workspace_key_context = workspace.update(cx, |workspace, cx| workspace.key_context(cx));
        let root = workspace.update(cx, |workspace, cx| workspace.actions(h_flex(), window, cx));

        client_side_decorations(
            root.key_context(workspace_key_context)
                .relative()
                .size_full()
                .font(ui_font)
                .text_color(text_color)
                .on_action(cx.listener(Self::close_window))
                .on_action(cx.listener(Self::toggle_always_on_top))
                .on_action(cx.listener(Self::enable_always_on_top))
                .on_action(cx.listener(Self::disable_always_on_top))
                .on_action(cx.listener(Self::toggle_compact))
                .on_action(cx.listener(Self::enable_compact))
                .on_action(cx.listener(Self::disable_compact))
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .size_full()
                        .overflow_hidden()
                        .child(workspace.clone()),
                )
                .child(workspace.read(cx).modal_layer.clone()),
            window,
            cx,
        )
    }
}

impl Workspace {
    pub fn is_auxiliary(&self) -> bool {
        self.auxiliary_main.is_some()
    }

    pub fn auxiliary_main(&self) -> Option<&AuxiliaryMain> {
        self.auxiliary_main.as_ref()
    }

    pub fn is_auxiliary_compact(&self) -> bool {
        self.auxiliary_compact
    }

    pub fn set_auxiliary_compact(&mut self, compact: bool, cx: &mut Context<Self>) {
        if self.auxiliary_compact == compact || !self.is_auxiliary() {
            return;
        }
        self.auxiliary_compact = compact;
        for pane in &self.panes {
            pane.update(cx, |pane, cx| {
                if compact {
                    pane.set_should_display_tab_bar(|_, _| false);
                } else {
                    pane.set_should_display_tab_bar(|_, cx| TabBarSettings::get_global(cx).show);
                }
                pane.toolbar()
                    .update(cx, |toolbar, cx| toolbar.set_hide_primary(compact, cx));
                cx.notify();
            });
        }
        cx.notify();
    }

    fn make_auxiliary(&mut self, main: AuxiliaryMain, window: &mut Window, cx: &mut Context<Self>) {
        self.auxiliary_main = Some(main);
        let weak_self = self.weak_self.clone();
        self.app_state.workspace_store.update(cx, |store, _| {
            store.workspaces.retain(|(_, weak)| weak != &weak_self);
        });
        self.active_pane.update(cx, |pane, _| {
            pane.set_should_display_welcome_page(false);
        });
        let active_pane = self.active_pane.clone();
        self.status_bar = cx.new(|cx| crate::StatusBar::new(&active_pane, None, window, cx));
    }

    pub fn open_item_in_auxiliary_window(
        &mut self,
        item: Box<dyn ItemHandle>,
        source_pane: Entity<Pane>,
        move_item: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !item.can_split(cx) {
            return;
        }
        let main = match self.auxiliary_main.clone() {
            Some(main) => main,
            None => AuxiliaryMain {
                window: window.window_handle(),
                workspace: self.weak_self.clone(),
            },
        };
        let Some(main_workspace) = main.workspace.upgrade() else {
            return;
        };
        let display = window.display(cx);
        let display_uuid = display.as_ref().and_then(|display| display.uuid().ok());
        let mut options = (self.app_state.build_window_options)(display_uuid, cx);
        options.window_bounds = Some(WindowBounds::Windowed(Bounds::centered(
            display.map(|display| display.id()),
            size(px(AUXILIARY_WINDOW_SIZE.0), px(AUXILIARY_WINDOW_SIZE.1)),
            cx,
        )));
        let project = self.project.clone();
        let app_state = self.app_state.clone();
        let always_on_top = window.is_window_always_on_top();
        let Some(auxiliary) = cx
            .open_window(options, move |window, cx| {
                if always_on_top {
                    window.set_window_always_on_top(true);
                }
                let workspace = cx.new(|cx| {
                    let mut workspace = Workspace::new(None, project, app_state, window, cx);
                    workspace.make_auxiliary(main, window, cx);
                    workspace
                });
                cx.new(|cx| AuxiliaryWindow::new(workspace, window, cx))
            })
            .log_err()
        else {
            return;
        };
        if main_workspace == cx.entity() {
            self.auxiliary_windows.push(auxiliary);
        } else {
            main_workspace.update(cx, |main_workspace, _| {
                main_workspace.auxiliary_windows.push(auxiliary);
            });
        }

        let item_id = item.item_id();
        cx.spawn_in(window, async move |_, cx| {
            let clone = auxiliary
                .update(cx, |_, window, cx| item.clone_on_split(None, window, cx))?
                .await;
            let Some(clone) = clone else {
                auxiliary.update(cx, |_, window, _| window.remove_window())?;
                return anyhow::Ok(());
            };
            auxiliary.update(cx, |auxiliary, window, cx| {
                let pane = auxiliary.workspace.read(cx).active_pane().clone();
                pane.update(cx, |pane, cx| {
                    pane.add_item(clone, true, true, None, window, cx);
                });
                window.activate_window();
            })?;
            if move_item {
                source_pane.update_in(cx, |pane, window, cx| {
                    pane.remove_item(item_id, false, true, window, cx);
                })?;
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    pub(crate) fn restore_auxiliary_window(
        &mut self,
        auxiliary: WindowHandle<AuxiliaryWindow>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Task<anyhow::Result<()>> {
        self.auxiliary_windows.retain(|handle| *handle != auxiliary);
        let Ok((items, active_item_id)) = auxiliary.read_with(cx, |auxiliary, cx| {
            let workspace = auxiliary.workspace.read(cx);
            (
                workspace.items(cx).cloned().collect::<Vec<_>>(),
                workspace.active_item(cx).map(|item| item.item_id()),
            )
        }) else {
            return gpui::Task::ready(Ok(()));
        };
        let database_id = self.database_id;
        let clones = items
            .iter()
            .map(|item| {
                (
                    Some(item.item_id()) == active_item_id,
                    item.clone_on_split(database_id, window, cx),
                )
            })
            .collect::<Vec<_>>();
        let pane = self.active_pane.clone();
        cx.spawn_in(window, async move |_, cx| {
            let mut active_clone_id = None;
            for (is_active, task) in clones {
                let Some(clone) = task.await else {
                    continue;
                };
                if is_active {
                    active_clone_id = Some(clone.item_id());
                }
                pane.update_in(cx, |pane, window, cx| {
                    pane.add_item(clone, false, false, None, window, cx);
                })?;
            }
            pane.update_in(cx, |pane, window, cx| {
                if let Some(index) = active_clone_id.and_then(|id| pane.index_for_item_id(id)) {
                    pane.activate_item(index, true, true, window, cx);
                }
            })?;
            auxiliary.update(cx, |_, window, _| window.remove_window())?;
            anyhow::Ok(())
        })
    }

    pub(crate) fn restore_all_auxiliary_windows(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Task<()> {
        let tasks = self
            .auxiliary_windows
            .clone()
            .into_iter()
            .map(|auxiliary| self.restore_auxiliary_window(auxiliary, window, cx))
            .collect::<Vec<_>>();
        cx.spawn(async move |_, _| {
            for task in tasks {
                task.await.log_err();
            }
        })
    }
}

pub fn auxiliary_workspace_for_window(window: &Window, cx: &App) -> Option<Entity<Workspace>> {
    window
        .root::<AuxiliaryWindow>()
        .flatten()
        .map(|auxiliary| auxiliary.read(cx).workspace.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        CloseIntent,
        item::test::{TestItem, TestProjectItem},
        tests::init_test,
    };
    use fs::FakeFs;
    use gpui::{AnyWindowHandle, TestAppContext};
    use project::Project;

    #[gpui::test]
    async fn test_move_item_into_auxiliary_window_and_restore(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        let project = Project::test(fs, [], cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project.clone(), window, cx));

        let item = cx.new(|cx| TestItem::new(cx).with_label("A").with_dirty(true));
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.add_item_to_active_pane(Box::new(item.clone()), None, true, window, cx)
        });
        let pane = workspace.read_with(cx, |workspace, _| workspace.active_pane().clone());

        workspace.update_in(cx, |workspace, window, cx| {
            workspace.open_item_in_auxiliary_window(
                Box::new(item.clone()),
                pane.clone(),
                true,
                window,
                cx,
            )
        });
        cx.run_until_parked();

        let auxiliary_windows =
            workspace.read_with(cx, |workspace, _| workspace.auxiliary_windows.clone());
        assert_eq!(auxiliary_windows.len(), 1);
        let auxiliary = auxiliary_windows[0];
        assert_eq!(pane.read_with(cx, |pane, _| pane.items_len()), 0);

        let auxiliary_workspace = auxiliary
            .read_with(cx, |auxiliary, _| auxiliary.workspace().clone())
            .unwrap();
        auxiliary_workspace.read_with(cx, |workspace, cx| {
            assert!(workspace.is_auxiliary());
            assert_eq!(workspace.items(cx).count(), 1);
            assert!(workspace.items(cx).all(|item| item.is_dirty(cx)));
        });

        auxiliary
            .update(cx, |auxiliary, window, cx| {
                auxiliary.close_window(&CloseWindow, window, cx)
            })
            .unwrap();
        cx.run_until_parked();

        assert!(workspace.read_with(cx, |workspace, _| workspace.auxiliary_windows.is_empty()));
        pane.read_with(cx, |pane, cx| {
            assert_eq!(pane.items_len(), 1);
            assert!(pane.items().all(|item| item.is_dirty(cx)));
        });
        let auxiliary: AnyWindowHandle = auxiliary.into();
        assert!(!cx.windows().contains(&auxiliary));
    }

    #[gpui::test]
    async fn test_closing_main_window_restores_auxiliary_items_before_saving(
        cx: &mut TestAppContext,
    ) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        let project = Project::test(fs, [], cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project.clone(), window, cx));

        let item = cx.new(|cx| {
            TestItem::new(cx)
                .with_dirty(true)
                .with_project_items(&[TestProjectItem::new(1, "1.txt", cx)])
        });
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.add_item_to_active_pane(Box::new(item.clone()), None, true, window, cx)
        });
        let pane = workspace.read_with(cx, |workspace, _| workspace.active_pane().clone());
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.open_item_in_auxiliary_window(
                Box::new(item.clone()),
                pane.clone(),
                true,
                window,
                cx,
            )
        });
        cx.run_until_parked();
        assert_eq!(pane.read_with(cx, |pane, _| pane.items_len()), 0);
        let auxiliary_window =
            workspace.read_with(cx, |workspace, _| workspace.auxiliary_windows[0]);
        let auxiliary: AnyWindowHandle = auxiliary_window.into();
        auxiliary_window
            .read_with(cx, |auxiliary, cx| {
                let items = auxiliary.workspace().read(cx).items(cx).collect::<Vec<_>>();
                assert_eq!(items.len(), 1);
                assert!(items.iter().all(|item| item.is_dirty(cx)));
            })
            .unwrap();

        let task = workspace.update_in(cx, |workspace, window, cx| {
            workspace.prepare_to_close(CloseIntent::CloseWindow, window, cx)
        });
        cx.run_until_parked();

        assert!(!cx.windows().contains(&auxiliary));
        pane.read_with(cx, |pane, cx| {
            assert_eq!(pane.items_len(), 1);
            let restored = pane.items().next().unwrap().downcast::<TestItem>().unwrap();
            assert_ne!(restored, item);
            assert_eq!(restored.read(cx).save_count, 1);
        });
        assert!(task.await.unwrap());
    }

    #[gpui::test]
    async fn test_copy_item_into_auxiliary_window_closes_with_last_item(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        let project = Project::test(fs, [], cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project.clone(), window, cx));

        let item = cx.new(|cx| TestItem::new(cx).with_label("A"));
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.add_item_to_active_pane(Box::new(item.clone()), None, true, window, cx)
        });
        let pane = workspace.read_with(cx, |workspace, _| workspace.active_pane().clone());

        workspace.update_in(cx, |workspace, window, cx| {
            workspace.open_item_in_auxiliary_window(
                Box::new(item.clone()),
                pane.clone(),
                false,
                window,
                cx,
            )
        });
        cx.run_until_parked();

        assert_eq!(pane.read_with(cx, |pane, _| pane.items_len()), 1);
        let auxiliary = workspace.read_with(cx, |workspace, _| workspace.auxiliary_windows[0]);
        let auxiliary_pane = auxiliary
            .read_with(cx, |auxiliary, cx| {
                auxiliary.workspace().read(cx).active_pane().clone()
            })
            .unwrap();
        let auxiliary_item_id = auxiliary_pane.read_with(cx, |pane, _| {
            assert_eq!(pane.items_len(), 1);
            pane.items().next().unwrap().item_id()
        });
        assert_ne!(auxiliary_item_id, item.entity_id());

        auxiliary
            .update(cx, |_, window, cx| {
                auxiliary_pane.update(cx, |pane, cx| {
                    pane.remove_item(auxiliary_item_id, false, true, window, cx)
                })
            })
            .unwrap();
        cx.run_until_parked();

        let auxiliary: AnyWindowHandle = auxiliary.into();
        assert!(!cx.windows().contains(&auxiliary));
        assert_eq!(pane.read_with(cx, |pane, _| pane.items_len()), 1);
    }

    #[gpui::test]
    async fn test_auxiliary_window_always_on_top(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        let project = Project::test(fs, [], cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project.clone(), window, cx));

        let item = cx.new(|cx| TestItem::new(cx).with_label("A"));
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.add_item_to_active_pane(Box::new(item.clone()), None, true, window, cx);
            workspace.toggle_window_always_on_top(window, cx);
        });
        let pane = workspace.read_with(cx, |workspace, _| workspace.active_pane().clone());
        cx.update(|window, cx| {
            assert!(window.is_window_always_on_top());
            assert!(!window.is_action_available(&ToggleWindowAlwaysOnTop, cx));
        });

        workspace.update_in(cx, |workspace, window, cx| {
            workspace.open_item_in_auxiliary_window(Box::new(item), pane, false, window, cx)
        });
        cx.run_until_parked();
        let auxiliary = workspace.read_with(cx, |workspace, _| workspace.auxiliary_windows[0]);
        let is_always_on_top = |cx: &mut gpui::VisualTestContext| {
            auxiliary
                .update(cx, |_, window, _| window.is_window_always_on_top())
                .unwrap()
        };
        assert!(is_always_on_top(cx));

        auxiliary
            .update(cx, |_, window, cx| {
                assert!(window.is_action_available(&ToggleWindowAlwaysOnTop, cx));
                window.dispatch_action(Box::new(DisableWindowAlwaysOnTop), cx);
            })
            .unwrap();
        cx.run_until_parked();
        assert!(!is_always_on_top(cx));
        cx.update(|window, _| assert!(window.is_window_always_on_top()));

        auxiliary
            .update(cx, |_, window, cx| {
                window.dispatch_action(Box::new(ToggleWindowAlwaysOnTop), cx);
            })
            .unwrap();
        cx.run_until_parked();
        assert!(is_always_on_top(cx));
    }

    #[gpui::test]
    async fn test_auxiliary_window_compact_mode(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        let project = Project::test(fs, [], cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project.clone(), window, cx));

        let item = cx.new(|cx| TestItem::new(cx).with_label("A"));
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.add_item_to_active_pane(Box::new(item.clone()), None, true, window, cx);
        });
        let pane = workspace.read_with(cx, |workspace, _| workspace.active_pane().clone());
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.open_item_in_auxiliary_window(Box::new(item), pane, false, window, cx)
        });
        cx.run_until_parked();
        let auxiliary = workspace.read_with(cx, |workspace, _| workspace.auxiliary_windows[0]);
        let auxiliary_workspace = auxiliary
            .read_with(cx, |auxiliary, _| auxiliary.workspace().clone())
            .unwrap();
        let is_compact = |cx: &mut gpui::VisualTestContext| {
            auxiliary_workspace.read_with(cx, |workspace, cx| {
                (
                    workspace.is_auxiliary_compact(),
                    workspace.status_bar_visible(cx),
                )
            })
        };
        assert_eq!(is_compact(cx), (false, true));

        auxiliary
            .update(cx, |_, window, cx| {
                window.dispatch_action(Box::new(EnableCompactAuxiliaryWindow), cx);
            })
            .unwrap();
        cx.run_until_parked();
        assert_eq!(is_compact(cx), (true, false));

        auxiliary
            .update(cx, |_, window, cx| {
                window.dispatch_action(Box::new(ToggleCompactAuxiliaryWindow), cx);
            })
            .unwrap();
        cx.run_until_parked();
        assert_eq!(is_compact(cx), (false, true));

        auxiliary
            .update(cx, |_, window, cx| {
                window.dispatch_action(Box::new(ToggleCompactAuxiliaryWindow), cx);
            })
            .unwrap();
        cx.run_until_parked();
        assert_eq!(is_compact(cx), (true, false));

        workspace.update(cx, |workspace, cx| {
            workspace.set_auxiliary_compact(true, cx);
            assert!(!workspace.is_auxiliary_compact());
        });

        let second = cx.new(|cx| TestItem::new(cx).with_label("B"));
        auxiliary
            .update(cx, |auxiliary, window, cx| {
                auxiliary.workspace().update(cx, |workspace, cx| {
                    workspace.add_item_to_active_pane(Box::new(second), None, true, window, cx)
                })
            })
            .unwrap();
        cx.run_until_parked();
        assert_eq!(is_compact(cx), (false, true));
    }
}
