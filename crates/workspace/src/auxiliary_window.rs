use gpui::{
    AnyWindowHandle, App, AsyncWindowContext, Bounds, Context, Entity, Render, Subscription, Task,
    WeakEntity, Window, WindowBounds, WindowHandle, px, size,
};
use project::ProjectPath;
use ui::prelude::*;
use util::ResultExt;
use uuid::Uuid;

use crate::{
    CloseWindow, DisableCompactAuxiliaryWindow, DisableWindowAlwaysOnTop,
    EnableCompactAuxiliaryWindow, EnableWindowAlwaysOnTop, Event as WorkspaceEvent, Item,
    ItemHandle, MultiWorkspace, Pane, PaneGroup, SplitDirection, TabBarSettings,
    ToggleCompactAuxiliaryWindow, ToggleWindowAlwaysOnTop, Workspace, WorkspaceId,
    build_serialized_pane_group, client_side_decorations,
    persistence::model::{SerializedAuxiliaryWindow, SerializedPaneGroup},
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
        let subscription = cx.subscribe_in(
            &workspace,
            window,
            |_, workspace, event, window, cx| match event {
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
            },
        );
        let mut subscriptions = vec![subscription];
        if let Some(main) = workspace
            .read(cx)
            .auxiliary_main()
            .and_then(|main| main.workspace.upgrade())
        {
            subscriptions.push(cx.observe_release_in(&main, window, |_, _, window, _| {
                window.remove_window();
            }));
        }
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
            _subscriptions: subscriptions,
        }
    }

    pub fn workspace(&self) -> &Entity<Workspace> {
        &self.workspace
    }

    fn serialize(&self, window: &mut Window, cx: &mut App) -> SerializedAuxiliaryWindow {
        let workspace = self.workspace.read(cx);
        let root = workspace.center.root.clone();
        let active_pane = workspace.active_pane().clone();
        let compact = workspace.is_auxiliary_compact();
        SerializedAuxiliaryWindow {
            bounds: window.inner_window_bounds().into(),
            display: window.display(cx).and_then(|display| display.uuid().ok()),
            compact,
            always_on_top: window.is_window_always_on_top(),
            center_group: build_serialized_pane_group(&root, Some(&active_pane), window, cx),
        }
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
        self.serialize_auxiliary_main(cx);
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
        let possible = if move_item {
            item.can_move_to_window(cx)
        } else {
            item.can_split(cx)
        };
        if !possible {
            return;
        }
        let always_on_top = window.is_window_always_on_top();
        let Some((auxiliary, auxiliary_workspace)) =
            self.open_auxiliary_window(None, None, always_on_top, window, cx)
        else {
            return;
        };
        let move_from = move_item.then(|| (window.window_handle(), source_pane));
        let task = clone_item_into_window(
            item,
            self.database_id,
            auxiliary.into(),
            move |_, cx| Some(auxiliary_workspace.read(cx).active_pane().clone()),
            move_from,
            cx,
        );
        cx.spawn(async move |_, cx| {
            if !task.await? {
                auxiliary.update(cx, |_, window, _| window.remove_window())?;
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    fn open_auxiliary_window(
        &mut self,
        window_bounds: Option<WindowBounds>,
        display_uuid: Option<Uuid>,
        always_on_top: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<(WindowHandle<AuxiliaryWindow>, Entity<Workspace>)> {
        let main = match self.auxiliary_main.clone() {
            Some(main) => main,
            None => AuxiliaryMain {
                window: window.window_handle(),
                workspace: self.weak_self.clone(),
            },
        };
        let main_workspace = main.workspace.upgrade()?;
        let display = window.display(cx);
        let display_uuid =
            display_uuid.or_else(|| display.as_ref().and_then(|display| display.uuid().ok()));
        let mut options = (self.app_state.build_window_options)(display_uuid, cx);
        options.window_bounds = Some(window_bounds.unwrap_or_else(|| {
            WindowBounds::Windowed(Bounds::centered(
                display.map(|display| display.id()),
                size(px(AUXILIARY_WINDOW_SIZE.0), px(AUXILIARY_WINDOW_SIZE.1)),
                cx,
            ))
        }));
        let project = self.project.clone();
        let app_state = self.app_state.clone();
        let database_id = self.database_id;
        let auxiliary = cx
            .open_window(options, move |window, cx| {
                if always_on_top {
                    window.set_window_always_on_top(true);
                }
                let workspace = cx.new(|cx| {
                    let mut workspace = Workspace::new(database_id, project, app_state, window, cx);
                    workspace.make_auxiliary(main, window, cx);
                    workspace
                });
                cx.new(|cx| AuxiliaryWindow::new(workspace, window, cx))
            })
            .log_err()?;
        if main_workspace == cx.entity() {
            self.auxiliary_windows.push(auxiliary);
        } else {
            main_workspace.update(cx, |main_workspace, _| {
                main_workspace.auxiliary_windows.push(auxiliary);
            });
        }
        let auxiliary_workspace = auxiliary.read(cx).ok()?.workspace.clone();
        Some((auxiliary, auxiliary_workspace))
    }

    pub(crate) async fn restore_serialized_auxiliary_windows(
        workspace: WeakEntity<Workspace>,
        workspace_id: WorkspaceId,
        states: Vec<SerializedAuxiliaryWindow>,
        cx: &mut AsyncWindowContext,
    ) -> Vec<Option<Box<dyn ItemHandle>>> {
        let mut restored_items = Vec::new();
        if states.is_empty() {
            return restored_items;
        }
        for state in states {
            let SerializedAuxiliaryWindow {
                bounds,
                display,
                compact,
                always_on_top,
                center_group,
            } = state;
            let Some((auxiliary, auxiliary_workspace)) = workspace
                .update_in(cx, |workspace, window, cx| {
                    workspace.open_auxiliary_window(
                        Some(bounds.into()),
                        display,
                        always_on_top,
                        window,
                        cx,
                    )
                })
                .ok()
                .flatten()
            else {
                continue;
            };
            let task = auxiliary.update(cx, |_, window, cx| {
                window.spawn(cx, async move |cx| {
                    restore_auxiliary_center(
                        auxiliary_workspace,
                        workspace_id,
                        center_group,
                        compact,
                        cx,
                    )
                    .await
                })
            });
            match task {
                Ok(task) => match task.await {
                    Some(items) => restored_items.extend(items),
                    None => {
                        auxiliary
                            .update(cx, |_, window, _| window.remove_window())
                            .log_err();
                    }
                },
                Err(error) => log::error!("failed to restore auxiliary window: {error:#}"),
            }
        }
        cx.update(|window, _| window.activate_window()).log_err();
        restored_items
    }

    /// The windows items of this workspace were moved into.
    pub fn auxiliary_workspaces(&self, cx: &App) -> Vec<(AnyWindowHandle, Entity<Workspace>)> {
        self.auxiliary_windows
            .iter()
            .filter_map(|auxiliary| {
                let workspace = auxiliary.read(cx).ok()?.workspace.clone();
                Some(((*auxiliary).into(), workspace))
            })
            .collect()
    }

    /// The workspace with the panels: this one, or the one this window's items came from.
    pub fn main_handle(&self) -> WeakEntity<Workspace> {
        self.auxiliary_main
            .as_ref()
            .map_or_else(|| self.weak_self.clone(), |main| main.workspace.clone())
    }

    /// Calls `action` with the workspace that has the panels, and brings its window to the front
    /// when that is not this one.
    pub fn in_main_window(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        action: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
    ) {
        let Some(main) = self.auxiliary_main.clone() else {
            action(self, window, cx);
            return;
        };
        let Some(workspace) = main.workspace.upgrade() else {
            return;
        };
        cx.defer(move |cx| {
            main.window
                .update(cx, |_, window, cx| {
                    show_workspace(&workspace, window, cx);
                    workspace.update(cx, |workspace, cx| action(workspace, window, cx));
                })
                .log_err();
        });
    }

    /// The other windows of this project that items can be in.
    fn other_workspaces(&self, cx: &App) -> Vec<(AnyWindowHandle, Entity<Workspace>)> {
        let main = self
            .auxiliary_main
            .as_ref()
            .and_then(|main| Some((main.window, main.workspace.upgrade()?)));
        let Some((window, workspace)) = main else {
            return self.auxiliary_workspaces(cx);
        };
        let this = self.weak_self.entity_id();
        let mut others = workspace.read(cx).auxiliary_workspaces(cx);
        others.retain(|(_, workspace)| workspace.entity_id() != this);
        others.insert(0, (window, workspace));
        others
    }

    /// The first open item of type `T` that `matches`, in this window or another one of this
    /// project. Go to it with [`Workspace::activate_item_in_windows`].
    pub fn find_item_in_windows<T: Item>(
        &self,
        cx: &App,
        matches: impl Fn(&T, &App) -> bool,
    ) -> Option<Entity<T>> {
        self.items_of_type::<T>(cx)
            .find(|item| matches(item.read(cx), cx))
            .or_else(|| {
                self.other_workspaces(cx)
                    .into_iter()
                    .find_map(|(_, workspace)| {
                        workspace
                            .read(cx)
                            .items_of_type::<T>(cx)
                            .find(|item| matches(item.read(cx), cx))
                    })
            })
    }

    /// Goes to the tab of `item`, and to its window if that is another one of this project.
    pub fn activate_item_in_windows(
        &mut self,
        item: &dyn ItemHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.activate_item(item, true, true, window, cx) {
            return true;
        }
        let item_id = item.item_id();
        let Some((other_window, workspace)) = self
            .other_workspaces(cx)
            .into_iter()
            .find(|(_, workspace)| workspace.read(cx).pane_for_item_id(item_id).is_some())
        else {
            return false;
        };
        let item = item.boxed_clone();
        cx.defer(move |cx| {
            other_window
                .update(cx, |_, window, cx| {
                    show_workspace(&workspace, window, cx);
                    workspace.update(cx, |workspace, cx| {
                        workspace.activate_item(item.as_ref(), true, true, window, cx)
                    });
                })
                .log_err();
        });
        true
    }

    /// Moves `item` into `pane` of this window from the other window of this project it is open
    /// in. `None` when it is in no other.
    pub fn bring_item_from_other_window(
        &mut self,
        item: Box<dyn ItemHandle>,
        pane: Entity<Pane>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Task<anyhow::Result<bool>>> {
        let item_id = item.item_id();
        let source = self
            .other_workspaces(cx)
            .into_iter()
            .find_map(|(window, workspace)| {
                Some((window, workspace.read(cx).pane_for_item_id(item_id)?))
            })?;
        Some(clone_item_into_window(
            item,
            self.database_id,
            window.window_handle(),
            move |_, _| Some(pane),
            Some(source),
            cx,
        ))
    }

    pub(crate) fn serialize_auxiliary_main(&self, cx: &mut App) {
        let Some(main) = self.auxiliary_main.clone() else {
            return;
        };
        cx.defer(move |cx| {
            main.window
                .update(cx, |_, window, cx| {
                    main.workspace.update(cx, |workspace, cx| {
                        workspace.serialize_workspace(window, cx)
                    })
                })
                .ok();
        });
    }

    pub(crate) fn serialize_auxiliary_windows(
        &self,
        cx: &mut App,
    ) -> Vec<SerializedAuxiliaryWindow> {
        self.auxiliary_windows
            .iter()
            .filter_map(|auxiliary| {
                auxiliary
                    .update(cx, |auxiliary, window, cx| auxiliary.serialize(window, cx))
                    .ok()
            })
            .collect()
    }

    pub(crate) fn flush_auxiliary_item_serialization(
        &self,
        cx: &mut App,
    ) -> Vec<Task<anyhow::Result<()>>> {
        let mut tasks = Vec::new();
        for (_, workspace) in self.auxiliary_workspaces(cx) {
            workspace.update(cx, |workspace, cx| {
                let items = workspace
                    .panes
                    .iter()
                    .flat_map(|pane| pane.read(cx).items())
                    .filter_map(|item| item.to_serializable_item_handle(cx))
                    .collect::<Vec<_>>();
                for item in items {
                    if let Some(task) = item.serialize(workspace, false, cx) {
                        tasks.push(task);
                    }
                }
            });
        }
        tasks
    }

    fn compact_auxiliary_main(&self) -> Option<(AnyWindowHandle, Entity<Workspace>)> {
        if !self.auxiliary_compact {
            return None;
        }
        let main = self.auxiliary_main.as_ref()?;
        Some((main.window, main.workspace.upgrade()?))
    }

    pub(crate) fn split_into_auxiliary_main(
        &mut self,
        item: Option<Box<dyn ItemHandle>>,
        direction: SplitDirection,
        move_from: Option<Entity<Pane>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((main_window, main_workspace)) = self.compact_auxiliary_main() else {
            return false;
        };
        if item.as_ref().is_some_and(|item| !item.can_split(cx)) {
            return false;
        }
        let database_id = main_workspace.read(cx).database_id();
        let move_from = move_from.map(|pane| (window.window_handle(), pane));
        let target_pane = move |window: &mut Window, cx: &mut App| {
            Some(main_workspace.update(cx, |workspace, cx| {
                let pane = workspace.active_pane().clone();
                workspace.split_pane(pane, direction, window, cx)
            }))
        };
        cx.defer(move |cx| match item {
            Some(item) => {
                clone_item_into_window(item, database_id, main_window, target_pane, move_from, cx)
                    .detach_and_log_err(cx)
            }
            None => {
                main_window
                    .update(cx, |_, window, cx| {
                        target_pane(window, cx);
                        window.activate_window();
                    })
                    .log_err();
            }
        });
        true
    }

    pub(crate) fn split_active_item_into_auxiliary_main(
        &mut self,
        clone: bool,
        direction: SplitDirection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let pane = self.active_pane.clone();
        let Some(item) = pane.read(cx).active_item() else {
            return false;
        };
        let move_from = (!clone).then_some(pane);
        self.split_into_auxiliary_main(Some(item), direction, move_from, window, cx)
    }

    pub(crate) fn split_path_into_auxiliary_main(
        &self,
        path: ProjectPath,
        allow_preview: bool,
        split_direction: Option<SplitDirection>,
        cx: &mut Context<Self>,
    ) -> Option<Task<anyhow::Result<Box<dyn ItemHandle>>>> {
        let (main_window, main_workspace) = self.compact_auxiliary_main()?;
        Some(cx.spawn(async move |_, cx| {
            main_window
                .update(cx, |_, window, cx| {
                    window.activate_window();
                    main_workspace.update(cx, |workspace, cx| {
                        workspace.split_path_preview(
                            path,
                            allow_preview,
                            split_direction,
                            window,
                            cx,
                        )
                    })
                })?
                .await
        }))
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
                    item.move_to_window(database_id, window, cx),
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
}

async fn restore_auxiliary_center(
    workspace: Entity<Workspace>,
    workspace_id: WorkspaceId,
    center_group: SerializedPaneGroup,
    compact: bool,
    cx: &mut AsyncWindowContext,
) -> Option<Vec<Option<Box<dyn ItemHandle>>>> {
    let project = cx
        .update(|_, cx| workspace.read(cx).project().clone())
        .ok()?;
    let (root, active_pane, items) = center_group
        .deserialize(&project, workspace_id, workspace.downgrade(), cx)
        .await?;
    cx.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.remove_panes(workspace.center.root.clone(), window, cx);
            workspace.center = PaneGroup::with_root(root);
            workspace.center.set_is_center(true);
            workspace.center.mark_positions(cx);
            let active_pane = active_pane.unwrap_or_else(|| workspace.center.first_pane());
            workspace.set_active_pane(&active_pane, window, cx);
            workspace.set_auxiliary_compact(compact, cx);
        })
    })
    .ok()?;
    Some(items)
}

/// Brings `window` to the front with `workspace` shown in it.
fn show_workspace(workspace: &Entity<Workspace>, window: &mut Window, cx: &mut App) {
    window.activate_window();
    if let Some(windows) = window.root::<MultiWorkspace>().flatten() {
        windows.update(cx, |windows, cx| {
            windows.activate(workspace.clone(), None, window, cx)
        });
    }
}

/// Puts a copy of `item` in the target window, or `item` itself when it moves there.
fn clone_item_into_window(
    item: Box<dyn ItemHandle>,
    database_id: Option<WorkspaceId>,
    target_window: AnyWindowHandle,
    target_pane: impl FnOnce(&mut Window, &mut App) -> Option<Entity<Pane>> + 'static,
    move_from: Option<(AnyWindowHandle, Entity<Pane>)>,
    cx: &mut App,
) -> Task<anyhow::Result<bool>> {
    let item_id = item.item_id();
    let moves = move_from.is_some();
    cx.spawn(async move |cx| {
        let clone = target_window
            .update(cx, |_, window, cx| {
                if moves {
                    item.move_to_window(database_id, window, cx)
                } else {
                    item.clone_on_split(database_id, window, cx)
                }
            })?
            .await;
        let Some(clone) = clone else {
            return Ok(false);
        };
        target_window.update(cx, |_, window, cx| {
            if let Some(pane) = target_pane(window, cx) {
                pane.update(cx, |pane, cx| {
                    pane.add_item(clone, true, true, None, window, cx);
                });
            }
            window.activate_window();
        })?;
        if let Some((source_window, source_pane)) = move_from {
            source_window.update(cx, |_, window, cx| {
                source_pane.update(cx, |pane, cx| {
                    pane.remove_item(item_id, false, true, window, cx);
                });
            })?;
        }
        Ok(true)
    })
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
        CloseIntent, WorkspaceDb,
        item::test::{TestItem, TestProjectItem},
        tests::init_test,
    };
    use fs::FakeFs;
    use gpui::{AnyWindowHandle, TestAppContext};
    use project::Project;
    use serde_json::json;
    use util::path;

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

    /// An item with one of itself only: it goes to another window whole, and can't be split.
    struct MoveOnlyItem {
        focus_handle: gpui::FocusHandle,
    }

    impl gpui::EventEmitter<()> for MoveOnlyItem {}

    impl gpui::Focusable for MoveOnlyItem {
        fn focus_handle(&self, _: &App) -> gpui::FocusHandle {
            self.focus_handle.clone()
        }
    }

    impl Render for MoveOnlyItem {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().track_focus(&self.focus_handle)
        }
    }

    impl Item for MoveOnlyItem {
        type Event = ();

        fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
            "Move only".into()
        }

        fn can_move_to_window(&self) -> bool {
            true
        }

        fn move_to_window(
            &mut self,
            _: Option<WorkspaceId>,
            _: &mut Window,
            cx: &mut Context<Self>,
        ) -> Task<Option<Entity<Self>>> {
            Task::ready(Some(cx.entity()))
        }
    }

    #[gpui::test]
    async fn test_item_that_cannot_be_split_moves_whole_and_comes_back(cx: &mut TestAppContext) {
        init_test(cx);
        let project = Project::test(FakeFs::new(cx.executor()), [], cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project.clone(), window, cx));
        let item = cx.new(|cx| MoveOnlyItem {
            focus_handle: cx.focus_handle(),
        });
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.add_item_to_active_pane(Box::new(item.clone()), None, true, window, cx)
        });
        let pane = workspace.read_with(cx, |workspace, _| workspace.active_pane().clone());
        let open = |move_item: bool, cx: &mut gpui::VisualTestContext| {
            workspace.update_in(cx, |workspace, window, cx| {
                workspace.open_item_in_auxiliary_window(
                    Box::new(item.clone()),
                    pane.clone(),
                    move_item,
                    window,
                    cx,
                )
            });
            cx.run_until_parked();
            workspace.read_with(cx, |workspace, _| workspace.auxiliary_windows.clone())
        };
        assert!(open(false, cx).is_empty(), "it can't be copied");

        for _ in 0..2 {
            let auxiliary = open(true, cx)[0];
            assert_eq!(pane.read_with(cx, |pane, _| pane.items_len()), 0);
            let auxiliary_workspace = auxiliary
                .read_with(cx, |auxiliary, _| auxiliary.workspace().clone())
                .unwrap();
            assert_eq!(
                auxiliary_workspace.read_with(cx, |workspace, cx| workspace
                    .active_item(cx)
                    .map(|item| item.item_id())),
                Some(item.entity_id())
            );
            let find = |workspace: &Entity<Workspace>, cx: &mut gpui::VisualTestContext| {
                workspace.read_with(cx, |workspace, cx| {
                    workspace.find_item_in_windows::<MoveOnlyItem>(cx, |_, _| true)
                })
            };
            assert_eq!(find(&workspace, cx), Some(item.clone()));
            assert_eq!(find(&auxiliary_workspace, cx), Some(item.clone()));
            assert!(workspace.update_in(cx, |workspace, window, cx| {
                workspace.activate_item_in_windows(&item, window, cx)
            }));
            cx.run_until_parked();
            assert_eq!(pane.read_with(cx, |pane, _| pane.items_len()), 0);

            auxiliary
                .update(cx, |auxiliary, window, cx| {
                    auxiliary.close_window(&CloseWindow, window, cx)
                })
                .unwrap();
            cx.run_until_parked();
            assert_eq!(
                pane.read_with(cx, |pane, _| pane.active_item().map(|item| item.item_id())),
                Some(item.entity_id())
            );
        }

        open(true, cx);
        let brought = workspace.update_in(cx, |workspace, window, cx| {
            workspace.bring_item_from_other_window(Box::new(item.clone()), pane.clone(), window, cx)
        });
        assert!(brought.expect("it is in another window").await.unwrap());
        cx.run_until_parked();
        assert_eq!(pane.read_with(cx, |pane, _| pane.items_len()), 1);
        assert!(
            workspace.read_with(cx, |workspace, cx| workspace
                .auxiliary_workspaces(cx)
                .is_empty()),
            "a window left without items closes"
        );
    }

    #[gpui::test]
    async fn test_auxiliary_windows_are_serialized_and_restored(cx: &mut TestAppContext) {
        init_test(cx);
        cx.update(crate::register_serializable_item::<TestItem>);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(path!("/root"), json!({ "a.txt": "" })).await;
        let project = Project::test(fs, [path!("/root").as_ref()], cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project.clone(), window, cx));
        let database = cx.update(|_, cx| WorkspaceDb::global(cx));
        let workspace_id = database.next_id().await.unwrap();
        workspace.update(cx, |workspace, _| workspace.set_database_id(workspace_id));

        let item = cx.new(|cx| TestItem::new(cx).with_label("A"));
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.add_item_to_active_pane(Box::new(item.clone()), None, true, window, cx);
        });
        let pane = workspace.read_with(cx, |workspace, _| workspace.active_pane().clone());
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.open_item_in_auxiliary_window(Box::new(item), pane.clone(), true, window, cx)
        });
        cx.run_until_parked();
        let auxiliary = workspace.read_with(cx, |workspace, _| workspace.auxiliary_windows[0]);
        auxiliary
            .update(cx, |_, window, cx| {
                window.dispatch_action(Box::new(EnableCompactAuxiliaryWindow), cx);
                window.dispatch_action(Box::new(EnableWindowAlwaysOnTop), cx);
            })
            .unwrap();
        cx.run_until_parked();
        cx.executor()
            .advance_clock(crate::SERIALIZATION_THROTTLE_TIME);
        cx.run_until_parked();

        let serialized = database.auxiliary_windows(workspace_id).unwrap();
        assert_eq!(serialized.len(), 1);
        assert!(serialized[0].compact);
        assert!(serialized[0].always_on_top);
        match &serialized[0].center_group {
            SerializedPaneGroup::Pane(pane) => {
                assert!(pane.active);
                assert_eq!(pane.children.len(), 1);
                assert_eq!(pane.children[0].kind.as_ref(), "TestItem");
            }
            group => panic!("unexpected auxiliary center group {group:?}"),
        }

        let serialized_workspace = database.workspace_for_id(workspace_id).unwrap();
        let restored = cx
            .update(|_, cx| {
                cx.open_window(Default::default(), |window, cx| {
                    cx.new(|cx| {
                        let mut workspace = Workspace::test_new(project.clone(), window, cx);
                        workspace.set_database_id(workspace_id);
                        workspace
                    })
                })
            })
            .unwrap();
        restored
            .update(cx, |_, window, cx| {
                Workspace::load_workspace(serialized_workspace, Vec::new(), window, cx)
            })
            .unwrap()
            .await
            .unwrap();
        cx.run_until_parked();

        let restored_auxiliary = restored
            .read_with(cx, |workspace, _| workspace.auxiliary_windows.clone())
            .unwrap();
        assert_eq!(restored_auxiliary.len(), 1);
        let restored_auxiliary = restored_auxiliary[0];
        assert!(
            restored_auxiliary
                .update(cx, |_, window, _| window.is_window_always_on_top())
                .unwrap()
        );
        restored_auxiliary
            .read_with(cx, |auxiliary, cx| {
                let workspace = auxiliary.workspace().read(cx);
                assert!(workspace.is_auxiliary());
                assert!(workspace.is_auxiliary_compact());
                assert_eq!(workspace.database_id(), Some(workspace_id));
                assert_eq!(workspace.items(cx).count(), 1);
            })
            .unwrap();
    }

    #[gpui::test]
    async fn test_closing_main_window_closes_auxiliary_windows_and_keeps_state(
        cx: &mut TestAppContext,
    ) {
        init_test(cx);
        cx.update(crate::register_serializable_item::<TestItem>);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(path!("/root"), json!({ "a.txt": "" })).await;
        let project = Project::test(fs, [path!("/root").as_ref()], cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project.clone(), window, cx));
        let database = cx.update(|_, cx| WorkspaceDb::global(cx));
        let workspace_id = database.next_id().await.unwrap();
        workspace.update(cx, |workspace, _| workspace.set_database_id(workspace_id));

        let item = cx.new(|cx| TestItem::new(cx).with_label("A"));
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.add_item_to_active_pane(Box::new(item.clone()), None, true, window, cx);
        });
        let pane = workspace.read_with(cx, |workspace, _| workspace.active_pane().clone());
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.open_item_in_auxiliary_window(Box::new(item), pane, false, window, cx)
        });
        cx.run_until_parked();
        let auxiliary: AnyWindowHandle =
            workspace.read_with(cx, |workspace, _| workspace.auxiliary_windows[0].into());
        cx.executor()
            .advance_clock(crate::SERIALIZATION_THROTTLE_TIME);
        cx.run_until_parked();
        assert_eq!(database.auxiliary_windows(workspace_id).unwrap().len(), 1);

        let task = workspace.update_in(cx, |workspace, window, cx| {
            workspace.prepare_to_close(CloseIntent::CloseWindow, window, cx)
        });
        cx.run_until_parked();
        assert!(task.await.unwrap());
        assert_eq!(database.auxiliary_windows(workspace_id).unwrap().len(), 1);

        let released = workspace.downgrade();
        drop(workspace);
        cx.update(|window, _| window.remove_window());
        cx.run_until_parked();
        cx.executor()
            .advance_clock(crate::SERIALIZATION_THROTTLE_TIME);
        cx.run_until_parked();

        assert!(released.upgrade().is_none());
        assert!(!cx.windows().contains(&auxiliary));
        assert_eq!(database.auxiliary_windows(workspace_id).unwrap().len(), 1);
    }

    #[gpui::test]
    async fn test_closing_main_window_saves_auxiliary_items_without_merging(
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

        let auxiliary_item = auxiliary_window
            .read_with(cx, |auxiliary, cx| {
                auxiliary
                    .workspace()
                    .read(cx)
                    .items(cx)
                    .next()
                    .unwrap()
                    .downcast::<TestItem>()
                    .unwrap()
            })
            .unwrap();

        let task = workspace.update_in(cx, |workspace, window, cx| {
            workspace.prepare_to_close(CloseIntent::CloseWindow, window, cx)
        });
        cx.run_until_parked();

        assert!(cx.windows().contains(&auxiliary));
        assert_eq!(pane.read_with(cx, |pane, _| pane.items_len()), 0);
        assert_ne!(auxiliary_item, item);
        assert_eq!(auxiliary_item.read_with(cx, |item, _| item.save_count), 1);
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

    #[gpui::test]
    async fn test_compact_auxiliary_window_splits_into_main_window(cx: &mut TestAppContext) {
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
        auxiliary
            .update(cx, |_, window, cx| {
                window.dispatch_action(Box::new(EnableCompactAuxiliaryWindow), cx);
            })
            .unwrap();
        cx.run_until_parked();

        auxiliary
            .update(cx, |_, window, cx| {
                auxiliary_workspace.update(cx, |workspace, cx| {
                    let pane = workspace.active_pane().clone();
                    workspace
                        .split_and_clone(pane, SplitDirection::Right, window, cx)
                        .detach();
                })
            })
            .unwrap();
        cx.run_until_parked();

        auxiliary_workspace.read_with(cx, |workspace, cx| {
            assert!(workspace.is_auxiliary_compact());
            assert_eq!(workspace.panes().len(), 1);
            assert_eq!(workspace.items(cx).count(), 1);
        });
        workspace.read_with(cx, |workspace, cx| {
            assert_eq!(workspace.panes().len(), 2);
            assert_eq!(workspace.active_pane().read(cx).items_len(), 1);
        });

        auxiliary
            .update(cx, |_, window, cx| {
                auxiliary_workspace.update(cx, |workspace, cx| {
                    workspace.move_item_to_pane_in_direction(
                        &crate::MoveItemToPaneInDirection {
                            direction: SplitDirection::Right,
                            focus: true,
                            clone: false,
                        },
                        window,
                        cx,
                    )
                })
            })
            .unwrap();
        cx.run_until_parked();

        let auxiliary: AnyWindowHandle = auxiliary.into();
        assert!(!cx.windows().contains(&auxiliary));
        workspace.read_with(cx, |workspace, cx| {
            assert_eq!(workspace.panes().len(), 3);
            assert_eq!(workspace.active_pane().read(cx).items_len(), 1);
        });
    }
}
