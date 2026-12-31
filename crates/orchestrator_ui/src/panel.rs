//! The "Agent Workflows" panel in the activity bar, below the chats: the diagrams saved under the
//! app's data directory, newest first. A click selects a row and opens the diagram in a tab.

use crate::{
    NewDiagram, ToggleFocus,
    edge_paths::auto_place,
    events::{self, ChangeKind, DiagramEvents},
    view::{DiagramView, display_title},
};
use agent_chat::AgentChatSettings;
use anyhow::Result;
use db::kvp::KeyValueStore;
use editor::{Editor, EditorEvent};
use gpui::{
    Action, AnyElement, App, AsyncWindowContext, Context, DismissEvent, Entity, EventEmitter,
    FocusHandle, Focusable, MouseButton, MouseDownEvent, Pixels, Point, PromptButton, PromptLevel,
    Rems, Render, ScrollHandle, Subscription, Task, TextStyleRefinement, WeakEntity, Window,
    anchored, deferred, relative, rems,
};
use i18n::{n, t};
use orchestrator::{
    Diagram, DiagramStore, DiagramSummary, LoadError, Run, Status, diagrams_directory,
};
use settings::{DockSide, Settings as _};
use std::{path::PathBuf, time::SystemTime};
use ui::{ContextMenu, ContextMenuEntry, PopoverMenu, Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::{
    Toast, Workspace,
    dock::{DockPosition, Panel, PanelEvent},
    notifications::NotificationId,
};

const DEFAULT_WIDTH: f32 = 300.;
const ACTIVATION_PRIORITY: u32 = 10;

const SPACING: f32 = 8.;
const TOOLBAR_PADDING_TOP: f32 = 8.;
const TOOLBAR_PADDING_BOTTOM: f32 = 4.;
const TOOLBAR_HEIGHT: f32 = 29.;
const LIST_PADDING_TOP: f32 = 4.;
const LIST_GAP: f32 = 2.;
const ROW_GAP: f32 = 2.;
const ROW_PADDING_Y: f32 = 6.;
const ROW_CORNER_RADIUS: f32 = 8.;
const EMPTY_BUTTON_HEIGHT: f32 = 36.;
const EMPTY_BUTTON_GAP: f32 = 10.;
const EMPTY_BUTTON_CORNER_RADIUS: f32 = 6.;
const RENAME_FIELD_HEIGHT: f32 = 21.;
/// The rename field's line height, as a multiple of the title's font size: with its border it
/// fits in [`RENAME_FIELD_HEIGHT`].
const RENAME_FIELD_LINE_HEIGHT: f32 = 1.3;
const RENAME_FIELD_PADDING_X: f32 = 4.;
const RENAME_FIELD_CORNER_RADIUS: f32 = 4.;

/// Font sizes in pixels at the default UI size.
const TITLE_FONT_SIZE: f32 = 13.;
const DETAILS_FONT_SIZE: f32 = 11.;
const HINT_FONT_SIZE: f32 = 12.;
const DEFAULT_FONT_SIZE: f32 = 16.;

const SECONDS_PER_MINUTE: u64 = 60;
const SECONDS_PER_HOUR: u64 = 60 * SECONDS_PER_MINUTE;
const SECONDS_PER_DAY: u64 = 24 * SECONDS_PER_HOUR;

fn font_size(pixels_at_default: f32) -> Rems {
    rems(pixels_at_default / DEFAULT_FONT_SIZE)
}

struct RenameField {
    id: String,
    editor: Entity<Editor>,
    _subscription: Subscription,
}

struct RowMenu {
    menu: Entity<ContextMenu>,
    position: Point<Pixels>,
    _dismiss: Subscription,
}

/// Where the panel keeps the order picked in its sort menu.
const SORT_KEY: &str = "diagram_panel_sort";

/// The order of the list, picked in the toolbar's sort menu. Broken files always go last.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SortBy {
    /// Last changed first.
    #[default]
    Modified,
    /// By title, A to Z.
    Name,
    /// Last made first.
    Created,
    /// The most nodes first.
    Nodes,
    /// Last run first.
    LastRun,
    /// Last failed run first.
    LastFailed,
    /// Last run that carried out every task first.
    LastSucceeded,
}

impl SortBy {
    const ALL: [SortBy; 7] = [
        SortBy::Modified,
        SortBy::Name,
        SortBy::Created,
        SortBy::Nodes,
        SortBy::LastRun,
        SortBy::LastFailed,
        SortBy::LastSucceeded,
    ];

    fn label(self) -> SharedString {
        match self {
            SortBy::Modified => t!("Last modified"),
            SortBy::Name => t!("Name"),
            SortBy::Created => t!("Last created"),
            SortBy::Nodes => t!("Number of nodes"),
            SortBy::LastRun => t!("Last run"),
            SortBy::LastFailed => t!("Last failed run"),
            SortBy::LastSucceeded => t!("Last successful run"),
        }
    }

    /// How the order is saved.
    fn key(self) -> &'static str {
        match self {
            SortBy::Modified => "modified",
            SortBy::Name => "name",
            SortBy::Created => "created",
            SortBy::Nodes => "nodes",
            SortBy::LastRun => "last_run",
            SortBy::LastFailed => "last_failed",
            SortBy::LastSucceeded => "last_succeeded",
        }
    }

    fn from_key(key: &str) -> Option<SortBy> {
        SortBy::ALL.into_iter().find(|sort| sort.key() == key)
    }

    /// Whether the order needs the diagrams' runs.
    fn needs_runs(self) -> bool {
        matches!(
            self,
            SortBy::LastRun | SortBy::LastFailed | SortBy::LastSucceeded
        )
    }

    /// The time a row shows, and sorts by when the order is by a time: none when the diagram has
    /// no such time (it never ran, or was made before that was recorded).
    fn time_of(self, summary: &DiagramSummary, runs: &DiagramRunsById) -> Option<SystemTime> {
        let runs = runs.get(&summary.id).copied().unwrap_or_default();
        match self {
            SortBy::Modified | SortBy::Name | SortBy::Nodes => Some(summary.modified),
            SortBy::Created => summary.created,
            SortBy::LastRun => runs.last_run,
            SortBy::LastFailed => runs.last_failed,
            SortBy::LastSucceeded => runs.last_succeeded,
        }
    }
}

type DiagramRunsById = collections::HashMap<String, agent_chat::DiagramRuns>;

/// Puts `entries` in the order `sort`: a diagram without the time it sorts by goes after those
/// with one; ties go last changed first. Broken files go last, by name.
fn sort_entries(
    entries: &mut [Result<DiagramSummary, LoadError>],
    sort: SortBy,
    runs: &DiagramRunsById,
) {
    entries.sort_by(|a, b| match (a, b) {
        (Ok(a), Ok(b)) => {
            let by_key = match sort {
                SortBy::Name => display_title(&a.title)
                    .to_lowercase()
                    .cmp(&display_title(&b.title).to_lowercase()),
                SortBy::Nodes => b.node_count.cmp(&a.node_count),
                _ => {
                    // Newest first, and none after any.
                    let (a, b) = (sort.time_of(a, runs), sort.time_of(b, runs));
                    b.cmp(&a)
                }
            };
            by_key
                .then_with(|| b.modified.cmp(&a.modified))
                .then_with(|| a.id.cmp(&b.id))
        }
        (Ok(_), Err(_)) => std::cmp::Ordering::Less,
        (Err(_), Ok(_)) => std::cmp::Ordering::Greater,
        (Err(a), Err(b)) => a.file_name.cmp(&b.file_name),
    });
}

/// Opens diagram `id` in a tab of the active pane, or activates its tab if it is already open.
/// A diagram that cannot be loaded opens nothing and returns the error.
pub fn open_diagram(
    workspace: &mut Workspace,
    id: &str,
    store: DiagramStore,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Result<()> {
    let open =
        workspace.find_item_in_windows::<DiagramView>(cx, |view, _| view.diagram_id() == id);
    if let Some(view) = open {
        workspace.activate_item_in_windows(&view, window, cx);
        return Ok(());
    }
    let diagram = store.load(id)?;
    let view = cx.new(|cx| {
        let mut view = DiagramView::new(diagram, store, cx);
        view.follow_agent_chat(cx);
        view
    });
    workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx);
    Ok(())
}

pub struct DiagramPanel {
    workspace: WeakEntity<Workspace>,
    /// Where `store` reads and writes: each opened tab gets its own store on the same directory.
    directory: PathBuf,
    store: DiagramStore,
    /// The store's list at the last refresh, in the order of `sort`: broken files last.
    entries: Vec<Result<DiagramSummary, LoadError>>,
    sort: SortBy,
    /// When each diagram last ran, failed and succeeded, as last read, for the orders by runs.
    runs: DiagramRunsById,
    /// When the diagrams run by themselves, as last read.
    schedules: orchestrator::schedule::Schedules,
    /// Whether the panel is the app's: it reads the runs and saves its order. A test's panel does
    /// neither, so it depends on nothing outside its directory.
    in_app: bool,
    selected: Option<String>,
    renaming: Option<RenameField>,
    row_menu: Option<RowMenu>,
    list_scroll: ScrollHandle,
    focus_handle: FocusHandle,
    /// Refreshes the list when a tab saves its diagram.
    _changes: Subscription,
    /// Redraws the list as runs start and end, for the rows marked as running.
    _live_runs: Subscription,
    _reading_runs: Option<Task<()>>,
}

impl DiagramPanel {
    pub fn new(
        workspace: WeakEntity<Workspace>,
        directory: PathBuf,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut panel = Self {
            workspace,
            store: DiagramStore::new(directory.clone()),
            directory,
            entries: Vec::new(),
            sort: SortBy::default(),
            runs: DiagramRunsById::default(),
            schedules: Default::default(),
            in_app: false,
            selected: None,
            renaming: None,
            row_menu: None,
            list_scroll: ScrollHandle::new(),
            focus_handle: cx.focus_handle(),
            _changes: events::subscribe(cx, |panel: &mut Self, _, cx| panel.refresh(cx)),
            _live_runs: agent_chat::observe_live_runs(cx, |_, cx| cx.notify()),
            _reading_runs: None,
        };
        panel.refresh(cx);
        panel
    }

    pub async fn load(
        workspace: WeakEntity<Workspace>,
        mut cx: AsyncWindowContext,
    ) -> Result<Entity<Self>> {
        let directory = diagrams_directory(paths::data_dir());
        workspace.update_in(&mut cx, |_, _, cx| {
            let workspace = cx.entity().downgrade();
            let sort = KeyValueStore::global(cx)
                .read_kvp(SORT_KEY)
                .log_err()
                .flatten()
                .and_then(|key| SortBy::from_key(&key))
                .unwrap_or_default();
            cx.new(|cx| {
                let mut panel = Self::new(workspace, directory, cx);
                panel.in_app = true;
                panel.sort = sort;
                panel.refresh(cx);
                panel
            })
        })
    }

    /// Lists the diagrams in `sort`'s order, and saves it for next time.
    pub(crate) fn set_sort(&mut self, sort: SortBy, cx: &mut Context<Self>) {
        self.sort = sort;
        if self.in_app {
            let db = KeyValueStore::global(cx);
            db::write_and_log(cx, move || async move {
                db.write_kvp(SORT_KEY.into(), sort.key().into()).await
            });
        }
        self.refresh(cx);
    }

    /// Reads again when each diagram last ran, for the orders by runs, and sorts by it.
    fn read_runs(&mut self, cx: &mut Context<Self>) {
        if !self.in_app || !self.sort.needs_runs() {
            return;
        }
        let reading = agent_chat::runs_of_diagrams(cx);
        self._reading_runs = Some(cx.spawn(async move |this, cx| {
            let runs = reading.await;
            this.update(cx, |this, cx| this.set_runs(runs, cx))
                .log_err();
        }));
    }

    pub(crate) fn set_runs(&mut self, runs: DiagramRunsById, cx: &mut Context<Self>) {
        self.runs = runs;
        sort_entries(&mut self.entries, self.sort, &self.runs);
        cx.notify();
    }

    /// A store on the panel's directory, for a tab to own.
    pub(crate) fn store_for_tab(&self) -> DiagramStore {
        DiagramStore::new(self.directory.clone())
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.entries = self.store.list();
        if let Some(schedules) = self.store.schedules().load().log_err() {
            self.schedules = schedules;
        }
        sort_entries(&mut self.entries, self.sort, &self.runs);
        self.read_runs(cx);
        if let Some(selected) = &self.selected
            && self.summary(selected).is_none()
        {
            self.selected = None;
        }
        cx.notify();
    }

    fn summary(&self, id: &str) -> Option<&DiagramSummary> {
        self.entries
            .iter()
            .filter_map(|entry| entry.as_ref().ok())
            .find(|summary| summary.id == id)
    }

    fn select(&mut self, id: &str, cx: &mut Context<Self>) {
        self.selected = Some(id.to_string());
        cx.notify();
    }

    /// Selects the row and opens its diagram in a tab. A diagram whose file is gone or unreadable
    /// opens nothing: the list is refreshed and the error is shown.
    fn open(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.select(id, cx);
        let store = self.store_for_tab();
        let Some(opened) = self
            .workspace
            .update(cx, |workspace, cx| {
                open_diagram(workspace, id, store, window, cx)
            })
            .log_err()
        else {
            return;
        };
        if let Err(error) = opened {
            self.refresh(cx);
            self.show_error(open_error_message(&error), cx);
        }
    }

    fn new_diagram(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.create_diagram(cx) {
            Ok(id) => self.open(&id, window, cx),
            Err(error) => self.show_error(create_error_message(&error), cx),
        }
    }

    pub(crate) fn create_diagram(&mut self, cx: &mut Context<Self>) -> Result<String> {
        let diagram = self
            .store
            .save_new(Diagram::new(&t!("New agent workflow")))?;
        self.selected = Some(diagram.id.clone());
        self.refresh(cx);
        DiagramEvents::emit(&diagram.id, ChangeKind::Created, None, cx);
        Ok(diagram.id)
    }

    /// Asks for a workflow TOML file, saves it as a new diagram and opens that.
    fn import_diagram(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(t!("Import from TOML")),
        });
        cx.spawn_in(window, async move |panel, cx| {
            let Ok(Ok(Some(paths))) = chosen.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let read = cx
                .background_spawn(async move { std::fs::read_to_string(&path) })
                .await;
            panel
                .update_in(cx, |panel, window, cx| {
                    match read
                        .map_err(anyhow::Error::from)
                        .and_then(|source| panel.import_workflow(&source, cx))
                    {
                        Ok(id) => panel.open(&id, window, cx),
                        Err(error) => panel.show_error(import_error_message(&error), cx),
                    }
                })
                .log_err();
        })
        .detach();
    }

    fn export(&mut self, id: &str, cx: &mut Context<Self>) {
        match self.store.load(id) {
            Ok(diagram) => {
                self.workspace
                    .update(cx, |workspace, cx| export_diagram(&diagram, workspace, cx))
                    .log_err();
            }
            Err(error) => self.show_error(export_error_message(&error), cx),
        }
    }

    /// Saves the workflow written as TOML in `source` as a new diagram and returns its id. Its
    /// boxes sit where the file says, or, when it does not say so for all, like the view's "Auto
    /// layout" puts them. A file that is not a valid workflow saves nothing.
    pub(crate) fn import_workflow(
        &mut self,
        source: &str,
        cx: &mut Context<Self>,
    ) -> Result<String> {
        let (mut diagram, all_placed) = Diagram::from_toml(source)?;
        if !all_placed {
            auto_place(&mut diagram);
        }
        let diagram = self.store.save_new(diagram)?;
        self.selected = Some(diagram.id.clone());
        self.refresh(cx);
        DiagramEvents::emit(&diagram.id, ChangeKind::Created, None, cx);
        Ok(diagram.id)
    }

    /// Saves a copy of diagram `id`, titled after it, and opens the copy.
    fn duplicate_diagram(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(title) = self
            .summary(id)
            .map(|summary| display_title(&summary.title))
        else {
            return;
        };
        let title = t!("{title} copy", title = title);
        match self.store.duplicate(id, &title) {
            Ok(copy) => {
                self.refresh(cx);
                DiagramEvents::emit(&copy.id, ChangeKind::Created, None, cx);
                self.open(&copy.id, window, cx);
            }
            Err(error) => self.show_error(
                t!(
                    "Couldn't duplicate the agent workflow: {error}",
                    error = format!("{error:#}")
                ),
                cx,
            ),
        }
    }

    fn rename_diagram(&mut self, id: &str, title: &str, cx: &mut Context<Self>) -> Result<()> {
        self.store.rename(id, title)?;
        self.refresh(cx);
        DiagramEvents::emit(id, ChangeKind::Renamed, None, cx);
        Ok(())
    }

    /// Refused while the diagram's run is going: deleting takes its scratchpad, where its tasks
    /// may be working. The scratchpad goes last, and only when none of its worktrees must stay.
    fn delete_diagram(&mut self, id: &str, cx: &mut Context<Self>) -> Result<()> {
        if agent_chat::diagram_is_running(id, cx) {
            anyhow::bail!("{}", t!("Stop its run before deleting it."));
        }
        self.store.delete(id)?;
        self.refresh(cx);
        DiagramEvents::emit(id, ChangeKind::Deleted, None, cx);
        let deleting = agent_chat::delete_runs_of_diagram(self.workspace.clone(), id, cx);
        let scratchpad = self.store.scratchpad(id);
        cx.spawn(async move |this, cx| {
            let deleted = match deleting.await {
                Ok(0) => {
                    cx.background_spawn(async move {
                        match scratchpad {
                            Some(scratchpad) => agent_chat::delete_scratchpad(&scratchpad),
                            None => Ok(0),
                        }
                    })
                    .await
                }
                other => other,
            };
            let message = match deleted {
                Ok(0) => return,
                Ok(count) => t!(
                    "Kept {count} worktrees of its runs, which are in use or hold something that is not saved elsewhere. Look for their chats in Chats.",
                    count = count
                ),
                Err(error) => t!(
                    "Couldn't delete the runs of the agent workflow: {error}",
                    error = format!("{error:#}")
                ),
            };
            this.update(cx, |this, cx| this.show_error(message, cx))
                .log_err();
        })
        .detach();
        Ok(())
    }

    fn show_error(&self, message: SharedString, cx: &mut Context<Self>) {
        self.workspace
            .update(cx, |workspace, cx| {
                workspace.show_toast(error_toast(message), cx)
            })
            .log_err();
    }

    fn start_rename(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(current) = self.summary(&id).map(|summary| summary.title.clone()) else {
            return;
        };
        let editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            // A single-line editor writes at the default size with the buffer's line height, a
            // line taller than the field; the title's size keeps it inside the border.
            editor.set_text_style_refinement(TextStyleRefinement {
                font_size: Some(font_size(TITLE_FONT_SIZE).into()),
                line_height: Some(relative(RENAME_FIELD_LINE_HEIGHT)),
                ..Default::default()
            });
            editor.set_text(current, window, cx);
            editor.select_all(&Default::default(), window, cx);
            editor
        });
        let subscription = cx.subscribe_in(
            &editor,
            window,
            |this, _, event: &EditorEvent, window, cx| {
                if matches!(event, EditorEvent::Blurred) {
                    this.finish_rename(true, window, cx);
                }
            },
        );
        window.focus(&editor.focus_handle(cx), cx);
        self.renaming = Some(RenameField {
            id,
            editor,
            _subscription: subscription,
        });
        cx.notify();
    }

    /// A blank title is not saved: the diagram keeps its old one. Nor is an unchanged one, so
    /// the diagram does not move to the top of the list for nothing.
    fn finish_rename(&mut self, save: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(field) = self.renaming.take() else {
            return;
        };
        if save {
            let text = field.editor.read(cx).text(cx);
            let title = text.trim();
            let unchanged = self
                .summary(&field.id)
                .is_some_and(|summary| summary.title == title);
            if !title.is_empty()
                && !unchanged
                && let Err(error) = self.rename_diagram(&field.id, title, cx)
            {
                self.show_error(
                    t!(
                        "Couldn't rename the agent workflow: {error}",
                        error = format!("{error:#}")
                    ),
                    cx,
                );
            }
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn confirm_delete(
        &mut self,
        id: String,
        title: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let answer = window.prompt(
            PromptLevel::Warning,
            &t!("Delete \"{title}\"?", title = title),
            Some(&t!(
                "Its runs go with it, with the chats, worktrees and branches of their tasks. This cannot be undone."
            )),
            &[
                PromptButton::new(t!("Delete")),
                PromptButton::cancel(t!("Cancel")),
            ],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await.ok() != Some(0) {
                return;
            }
            this.update(cx, |this, cx| {
                if let Err(error) = this.delete_diagram(&id, cx) {
                    this.show_error(
                        t!(
                            "Couldn't delete the agent workflow: {error}",
                            error = format!("{error:#}")
                        ),
                        cx,
                    );
                }
            })
            .log_err();
        })
        .detach();
    }

    fn show_row_menu(
        &mut self,
        id: String,
        title: SharedString,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let panel = cx.entity().downgrade();
        let has_nodes = self
            .summary(&id)
            .is_some_and(|summary| summary.node_count > 0);
        let menu = ContextMenu::build(window, cx, move |menu, _, _| {
            menu.entry(t!("Rename"), None, {
                let (panel, id) = (panel.clone(), id.clone());
                move |window, cx| {
                    panel
                        .update(cx, |panel, cx| panel.start_rename(id.clone(), window, cx))
                        .log_err();
                }
            })
            .entry(t!("Duplicate"), None, {
                let (panel, id) = (panel.clone(), id.clone());
                move |window, cx| {
                    panel
                        .update(cx, |panel, cx| panel.duplicate_diagram(&id, window, cx))
                        .log_err();
                }
            })
            .item(
                ContextMenuEntry::new(t!("Export to TOML"))
                    .disabled(!has_nodes)
                    .handler({
                        let (panel, id) = (panel.clone(), id.clone());
                        move |_, cx| {
                            panel
                                .update(cx, |panel, cx| panel.export(&id, cx))
                                .log_err();
                        }
                    }),
            )
            .separator()
            .entry(t!("Delete…"), None, move |window, cx| {
                panel
                    .update(cx, |panel, cx| {
                        panel.confirm_delete(id.clone(), title.clone(), window, cx)
                    })
                    .log_err();
            })
        });
        let dismiss = cx.subscribe_in(&menu, window, |this, _, _: &DismissEvent, _, cx| {
            this.row_menu = None;
            cx.notify();
        });
        window.focus(&menu.focus_handle(cx), cx);
        self.row_menu = Some(RowMenu {
            menu,
            position,
            _dismiss: dismiss,
        });
        cx.notify();
    }

    fn render_toolbar(&self, cx: &Context<Self>) -> impl IntoElement {
        h_flex()
            .flex_none()
            .gap(px(SPACING / 2.))
            .px(px(SPACING))
            .pt(px(TOOLBAR_PADDING_TOP))
            .pb(px(TOOLBAR_PADDING_BOTTOM))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .h(px(TOOLBAR_HEIGHT))
                    .px(px(SPACING))
                    .text_size(font_size(TITLE_FONT_SIZE))
                    .text_color(cx.theme().colors().text)
                    .child(div().truncate().child(t!("Agent Workflows"))),
            )
            .child(self.render_sort_menu(cx))
            .child(
                div()
                    .debug_selector(|| "diagram-panel-import".into())
                    .child(
                        IconButton::new("diagram-panel-import", IconName::FileCode)
                            .icon_size(IconSize::Small)
                            .icon_color(Color::Muted)
                            .tooltip(Tooltip::text(t!("Import from TOML")))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.import_diagram(window, cx)),
                            ),
                    ),
            )
            .child(
                div().debug_selector(|| "diagram-panel-new".into()).child(
                    IconButton::new("diagram-panel-new", IconName::Plus)
                        .icon_size(IconSize::Small)
                        .icon_color(Color::Muted)
                        .tooltip(Tooltip::for_action_title(
                            t!("New Agent Workflow"),
                            &NewDiagram,
                        ))
                        .on_click(cx.listener(|this, _, window, cx| this.new_diagram(window, cx))),
                ),
            )
    }

    /// The toolbar's sort button: a menu of the orders, the current one checked.
    fn render_sort_menu(&self, cx: &Context<Self>) -> impl IntoElement {
        let panel = cx.entity().downgrade();
        let current = self.sort;
        div().debug_selector(|| "diagram-panel-sort".into()).child(
            PopoverMenu::new("diagram-panel-sort")
                .trigger_with_tooltip(
                    IconButton::new("diagram-panel-sort-button", IconName::ArrowDown10)
                        .icon_size(IconSize::Small)
                        .icon_color(Color::Muted),
                    Tooltip::text(t!("Sort by")),
                )
                .anchor(gpui::Anchor::TopRight)
                .menu(move |window, cx| {
                    let panel = panel.clone();
                    Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                        for sort in SortBy::ALL {
                            let panel = panel.clone();
                            menu = menu.toggleable_entry(
                                sort.label(),
                                sort == current,
                                IconPosition::End,
                                None,
                                move |_, cx| {
                                    panel
                                        .update(cx, |panel, cx| panel.set_sort(sort, cx))
                                        .log_err();
                                },
                            );
                        }
                        menu
                    }))
                }),
        )
    }

    fn render_empty_state(&self, cx: &Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let text = colors.text;
        let muted = colors.text_muted;
        let hover = colors.element_hover;
        v_flex()
            .debug_selector(|| "diagram-panel-empty".into())
            .px(px(SPACING))
            .pt(px(LIST_PADDING_TOP))
            .child(
                div()
                    .px(px(SPACING))
                    .pb(px(SPACING))
                    .text_size(font_size(HINT_FONT_SIZE))
                    .text_color(colors.text_placeholder)
                    .child(t!("No agent workflows yet.")),
            )
            .child(
                h_flex()
                    .id("diagram-panel-empty-new")
                    .debug_selector(|| "diagram-panel-empty-new".into())
                    .h(px(EMPTY_BUTTON_HEIGHT))
                    .gap(px(EMPTY_BUTTON_GAP))
                    .px(px(SPACING))
                    .rounded(px(EMPTY_BUTTON_CORNER_RADIUS))
                    .text_size(font_size(TITLE_FONT_SIZE))
                    .text_color(muted)
                    .cursor_pointer()
                    .hover(move |style| style.bg(hover).text_color(text))
                    .on_click(cx.listener(|this, _, window, cx| this.new_diagram(window, cx)))
                    .child(
                        Icon::new(IconName::Plus)
                            .size(IconSize::Small)
                            .color(Color::Muted),
                    )
                    .child(t!("New Agent Workflow")),
            )
    }

    fn rename_field(&self, editor: &Entity<Editor>, cx: &Context<Self>) -> AnyElement {
        let colors = cx.theme().colors();
        div()
            .debug_selector(|| "diagram-rename-field".into())
            .flex_1()
            .min_w_0()
            .h(font_size(RENAME_FIELD_HEIGHT))
            .px(px(RENAME_FIELD_PADDING_X))
            .flex()
            .items_center()
            .rounded(px(RENAME_FIELD_CORNER_RADIUS))
            .border_1()
            .border_color(colors.border_focused)
            .bg(colors.editor_background)
            .text_color(colors.text)
            .cursor_text()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| {
                this.finish_rename(true, window, cx)
            }))
            .on_action(cx.listener(|this, _: &menu::Cancel, window, cx| {
                this.finish_rename(false, window, cx)
            }))
            .child(
                div()
                    .debug_selector(|| "diagram-rename-text".into())
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .child(editor.clone()),
            )
            .into_any_element()
    }

    fn render_row(
        &self,
        summary: &DiagramSummary,
        now: SystemTime,
        cx: &Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors();
        let text = colors.text;
        let details_color = colors.text_placeholder;
        let selected = self.selected.as_deref() == Some(summary.id.as_str());
        let hover_background = if selected {
            colors.element_selected
        } else {
            colors.element_hover
        };
        // The time the list is sorted by: when the diagram last ran, for an order by runs.
        let age = self
            .sort
            .time_of(summary, &self.runs)
            .map(|time| format_age(now.duration_since(time).map_or(0, |age| age.as_secs())));
        let title_text = display_title(&summary.title);
        let title = match self
            .renaming
            .as_ref()
            .filter(|field| field.id == summary.id)
        {
            Some(field) => self.rename_field(&field.editor, cx),
            None => div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(font_size(TITLE_FONT_SIZE))
                .child(title_text.clone())
                .into_any_element(),
        };
        let selector = format!("diagram-row-{}", summary.id);
        let next_run = self
            .schedules
            .get(&summary.id)
            .and_then(|schedule| schedule.next);
        let live = agent_chat::live_run_of_diagram(&summary.id, cx);
        let live = live.as_ref().map(|handle| handle.run(cx));
        let now_ms = orchestrator::now_ms();
        let nodes = RowNodes::of(summary, live, now_ms);
        let clock = (next_run.is_some() || nodes.timed > 0).then(|| {
            let next_task = live.and_then(|run| run.next_timed_start(now_ms));
            let label = |at| orchestrator::schedule::clock_label(at, now_ms);
            let tooltip = match (next_task, next_run) {
                (Some(at), _) => t!("Next task starts at {time}", time = label(at)),
                (None, Some(at)) => t!("Next run: {time}", time = label(at)),
                (None, None) => t!("Some nodes start on a timer"),
            };
            let (name, color) = if nodes.is_held_by_a_timer() {
                ("waiting", Color::Warning)
            } else {
                ("scheduled", Color::Muted)
            };
            let selector = format!("diagram-row-{name}-{}", summary.id);
            div()
                .id(SharedString::from(selector.clone()))
                .debug_selector(move || selector)
                .flex_none()
                .tooltip(Tooltip::text(tooltip))
                .child(
                    Icon::new(IconName::Clock)
                        .size(IconSize::Small)
                        .color(color),
                )
        });
        let id = summary.id.clone();
        let menu_id = summary.id.clone();
        v_flex()
            .id(SharedString::from(selector.clone()))
            .debug_selector(move || selector)
            .w_full()
            .gap(px(ROW_GAP))
            .px(px(SPACING))
            .py(px(ROW_PADDING_Y))
            .rounded(px(ROW_CORNER_RADIUS))
            .text_color(if selected { text } else { colors.text_muted })
            .when(selected, |this| this.bg(colors.element_selected))
            .hover(move |style| style.bg(hover_background).text_color(text))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, window, cx| this.open(&id, window, cx)))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.show_row_menu(
                        menu_id.clone(),
                        title_text.clone(),
                        event.position,
                        window,
                        cx,
                    )
                }),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap(px(SPACING))
                    .child(title)
                    .children(clock)
                    .children(nodes.any_running.then(|| {
                        let selector = format!("diagram-row-running-{}", summary.id);
                        div()
                            .id(SharedString::from(selector.clone()))
                            .debug_selector(move || selector)
                            .flex_none()
                            .tooltip(Tooltip::text(t!("Running")))
                            .child(crate::run_status::running_icon(
                                "running-icon",
                                IconSize::Small,
                                true,
                                cx,
                            ))
                    }))
                    .child(
                        div()
                            .flex_none()
                            .text_size(font_size(DETAILS_FONT_SIZE))
                            .text_color(details_color)
                            .children(age),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .truncate()
                    .text_size(font_size(DETAILS_FONT_SIZE))
                    .text_color(details_color)
                    .child(nodes.label()),
            )
            .into_any_element()
    }

    /// A file that is not a readable diagram: shown so it is not silently lost, but it cannot be
    /// selected, opened, renamed or deleted from here.
    fn render_broken_row(&self, error: &LoadError, cx: &Context<Self>) -> AnyElement {
        let selector = format!("diagram-broken-{}", error.file_name);
        h_flex()
            .id(SharedString::from(selector.clone()))
            .debug_selector(move || selector)
            .w_full()
            .gap(px(SPACING))
            .px(px(SPACING))
            .py(px(ROW_PADDING_Y))
            .rounded(px(ROW_CORNER_RADIUS))
            .text_size(font_size(TITLE_FONT_SIZE))
            .text_color(cx.theme().colors().text_muted)
            .tooltip(Tooltip::text(error.reason.clone()))
            .child(
                Icon::new(IconName::Warning)
                    .size(IconSize::Small)
                    .color(Color::Warning),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(error.file_name.clone()),
            )
            .into_any_element()
    }

    fn render_list(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = SystemTime::now();
        let list = v_flex()
            .id("diagram-list")
            .px(px(SPACING))
            .pt(px(LIST_PADDING_TOP))
            .pb(px(SPACING))
            .gap(px(LIST_GAP))
            .children(self.entries.iter().map(|entry| match entry {
                Ok(summary) => self.render_row(summary, now, cx),
                Err(error) => self.render_broken_row(error, cx),
            }));
        crate::chrome::scrolled("diagram-list-scrollbar", list, &self.list_scroll, window, cx)
    }
}

/// The [`NewDiagram`] action: creates a diagram in `panel` and opens it in a tab. It runs inside a
/// workspace update, so it opens the tab and shows errors on `workspace` directly instead of
/// going through the panel's handle, which would update the workspace a second time.
pub(crate) fn new_diagram_in_workspace(
    workspace: &mut Workspace,
    panel: &Entity<DiagramPanel>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let (created, store) = panel.update(cx, |panel, cx| {
        (panel.create_diagram(cx), panel.store_for_tab())
    });
    let message = match created {
        Ok(id) => match open_diagram(workspace, &id, store, window, cx) {
            Ok(()) => return,
            Err(error) => {
                panel.update(cx, |panel, cx| panel.refresh(cx));
                open_error_message(&error)
            }
        },
        Err(error) => create_error_message(&error),
    };
    workspace.show_toast(error_toast(message), cx);
}

/// Asks where to save `diagram` as a workflow TOML file, which "Import from TOML" reads back,
/// and writes it there. A diagram that cannot run yet is refused before asking.
pub(crate) fn export_diagram(
    diagram: &Diagram,
    workspace: &mut Workspace,
    cx: &mut Context<Workspace>,
) {
    let source = match diagram.to_toml() {
        Ok(source) => source,
        Err(error) => {
            workspace.show_toast(error_toast(export_error_message(&error)), cx);
            return;
        }
    };
    // The folder of a remote project is not on this machine.
    let directory = workspace
        .root_paths(cx)
        .into_iter()
        .next()
        .filter(|_| workspace.project().read(cx).is_local())
        .map_or_else(|| paths::home_dir().clone(), |root| root.to_path_buf());
    let picked = cx.prompt_for_new_path(&directory, Some(&export_file_name(&diagram.title)));
    cx.spawn(async move |workspace, cx| {
        let written = match picked.await {
            Ok(Ok(Some(path))) => {
                cx.background_spawn(async move {
                    std::fs::write(&path, source)?;
                    anyhow::Ok(path)
                })
                .await
            }
            Ok(Err(error)) => Err(error),
            Ok(Ok(None)) | Err(_) => return,
        };
        let message = match written {
            Ok(path) => t!(
                "Saved the agent workflow to {path}",
                path = path.display().to_string()
            ),
            Err(error) => export_error_message(&error),
        };
        workspace
            .update(cx, |workspace, cx| {
                workspace.show_toast(error_toast(message), cx)
            })
            .log_err();
    })
    .detach();
}

/// The title as a file name every system takes.
fn export_file_name(title: &str) -> String {
    let title = display_title(title).replace(
        |character: char| character.is_control() || r#"/\:*?"<>|"#.contains(character),
        "-",
    );
    format!("{}.toml", title.trim().trim_matches('.'))
}

fn export_error_message(error: &anyhow::Error) -> SharedString {
    t!(
        "Couldn't export the agent workflow: {error}",
        error = format!("{error:#}")
    )
}

fn error_toast(message: SharedString) -> Toast {
    Toast::new(
        NotificationId::unique::<DiagramPanel>(),
        message.to_string(),
    )
    .autohide()
}

fn create_error_message(error: &anyhow::Error) -> SharedString {
    t!(
        "Couldn't create an agent workflow: {error}",
        error = format!("{error:#}")
    )
}

fn import_error_message(error: &anyhow::Error) -> SharedString {
    t!(
        "Couldn't import the agent workflow: {error}",
        error = format!("{error:#}")
    )
}

fn open_error_message(error: &anyhow::Error) -> SharedString {
    t!(
        "Couldn't open the agent workflow: {error}",
        error = format!("{error:#}")
    )
}

/// How long ago something changed, in the same short units as the chat list.
fn format_age(seconds: u64) -> String {
    if seconds < SECONDS_PER_MINUTE {
        return t!("now").to_string();
    }
    let minutes = seconds / SECONDS_PER_MINUTE;
    if seconds < SECONDS_PER_HOUR {
        return t!("{count}m", count = minutes).to_string();
    }
    let hours = seconds / SECONDS_PER_HOUR;
    if seconds < SECONDS_PER_DAY {
        return t!("{count}h", count = hours).to_string();
    }
    let days = seconds / SECONDS_PER_DAY;
    if days < 7 {
        return t!("{count}d", count = days).to_string();
    }
    if days < 30 {
        return t!("{count}w", count = days / 7).to_string();
    }
    if days < 365 {
        return t!("{count}mo", count = days / 30).to_string();
    }
    t!("{count}y", count = days / 365).to_string()
}

fn node_count_label(count: usize) -> SharedString {
    if count == 1 {
        t!("{count} node", count = count)
    } else {
        t!("{count} nodes", count = count)
    }
}

/// What a row says about the nodes of its diagram.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RowNodes {
    count: usize,
    /// Those that start on a timer; while the diagram runs, those of them yet to start.
    timed: usize,
    /// While the diagram runs: how many ended, done or failed, and whether any has started.
    run: Option<(usize, bool)>,
    /// Whether a node runs right now: a run whose nodes left all wait for their time has none.
    any_running: bool,
}

impl RowNodes {
    fn of(summary: &DiagramSummary, live: Option<&Run>, now: u64) -> Self {
        let Some(run) = live else {
            return Self {
                count: summary.node_count,
                timed: summary.timed_nodes,
                run: None,
                any_running: false,
            };
        };
        let (done, count, failed) = crate::history::run_counts(run);
        let started = run.states.values().any(|state| !state.tries.is_empty());
        Self {
            count,
            timed: run.timed_to_start(now),
            run: Some((done + failed, started)),
            any_running: run
                .states
                .values()
                .any(|state| state.status == Status::Running),
        }
    }

    /// Whether the run is under way with nodes left that a timer holds back.
    fn is_held_by_a_timer(&self) -> bool {
        self.timed > 0 && self.run.is_some_and(|(_, started)| started)
    }

    fn label(&self) -> String {
        let mut parts = vec![node_count_label(self.count)];
        match self.run {
            Some((ended, _)) => {
                parts.push(t!("{count} ran", count = ended));
                if self.timed > 0 {
                    parts.push(t!("{count} waiting for a timer", count = self.timed));
                }
            }
            None if self.timed > 0 => parts.push(t!("{count} timed", count = self.timed)),
            None => {}
        }
        parts.join(" · ")
    }
}

impl EventEmitter<PanelEvent> for DiagramPanel {}

impl Focusable for DiagramPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for DiagramPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = if self.entries.is_empty() {
            self.render_empty_state(cx).into_any_element()
        } else {
            self.render_list(window, cx).into_any_element()
        };
        v_flex()
            .id("diagram-panel")
            .key_context("DiagramPanel")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().colors().panel_background)
            .child(self.render_toolbar(cx))
            .child(div().flex_1().min_h_0().child(body))
            .when_some(self.row_menu.as_ref(), |this, row_menu| {
                this.child(
                    deferred(
                        anchored()
                            .position(row_menu.position)
                            .anchor(gpui::Anchor::TopLeft)
                            .child(row_menu.menu.clone()),
                    )
                    .with_priority(1),
                )
            })
    }
}

impl Panel for DiagramPanel {
    fn persistent_name() -> &'static str {
        "Diagram Panel"
    }

    fn panel_key() -> &'static str {
        "DiagramPanel"
    }

    /// The `agent_chat.diagram_panel_dock` setting's side, the left next to the chats by default.
    fn position(&self, _: &Window, cx: &App) -> DockPosition {
        match AgentChatSettings::get_global(cx).diagram_panel_dock {
            DockSide::Left => DockPosition::Left,
            DockSide::Right => DockPosition::Right,
        }
    }

    fn position_is_valid(&self, position: DockPosition) -> bool {
        matches!(position, DockPosition::Left | DockPosition::Right)
    }

    fn set_position(&mut self, position: DockPosition, _: &mut Window, cx: &mut Context<Self>) {
        let dock = match position {
            DockPosition::Left | DockPosition::Bottom => DockSide::Left,
            DockPosition::Right => DockSide::Right,
        };
        settings::update_settings_file(<dyn fs::Fs>::global(cx), cx, move |content, _| {
            content
                .agent_chat
                .get_or_insert_default()
                .diagram_panel_dock = Some(dock);
        });
    }

    /// Runs may have ended since the panel was last shown: an order by runs reads them again.
    fn set_active(&mut self, active: bool, _: &mut Window, cx: &mut Context<Self>) {
        if active {
            self.read_runs(cx);
        }
    }

    fn default_size(&self, _: &Window, _: &App) -> Pixels {
        px(DEFAULT_WIDTH)
    }

    fn icon(&self, _: &Window, _: &App) -> Option<IconName> {
        Some(IconName::ActivityWorkflow)
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some(n!("Agent Workflows"))
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }

    fn activation_priority(&self) -> u32 {
        ACTIVATION_PRIORITY
    }

    /// Shown whatever agent chat's setting is: diagrams do not depend on it.
    fn enabled(&self, _: &App) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Modifiers, TestAppContext, UpdateGlobal as _, VisualTestContext};
    use orchestrator::Diagram;
    use settings::SettingsStore;
    use std::{
        fs::File,
        path::Path,
        time::{Duration, SystemTime},
    };
    use workspace::item::Item as _;

    const MINUTE: Duration = Duration::from_secs(60);
    const HOUR: Duration = Duration::from_secs(60 * 60);

    fn init(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings = SettingsStore::test(cx);
            cx.set_global(settings);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });
    }

    fn open<'a>(
        directory: &Path,
        cx: &'a mut TestAppContext,
    ) -> (Entity<DiagramPanel>, &'a mut VisualTestContext) {
        init(cx);
        let directory = directory.to_path_buf();
        let (panel, cx) =
            cx.add_window_view(|_, cx| DiagramPanel::new(WeakEntity::new_invalid(), directory, cx));
        cx.run_until_parked();
        (panel, cx)
    }

    /// The panel open in the left dock of a real workspace, so it can open tabs and show toasts.
    async fn open_in_workspace<'a>(
        directory: &Path,
        cx: &'a mut TestAppContext,
    ) -> (
        Entity<Workspace>,
        Entity<DiagramPanel>,
        &'a mut VisualTestContext,
    ) {
        cx.update(|cx| {
            workspace::AppState::test(cx);
            crate::init(cx);
        });
        let project = project::Project::test(fs::FakeFs::new(cx.executor()), [], cx).await;
        // The multi-workspace root is what routes workspace actions such as `NewDiagram`.
        let (multi_workspace, cx) = cx
            .add_window_view(|window, cx| workspace::MultiWorkspace::test_new(project, window, cx));
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
        let directory = directory.to_path_buf();
        let panel = workspace.update_in(cx, |workspace, window, cx| {
            let weak = cx.entity().downgrade();
            let panel = cx.new(|cx| DiagramPanel::new(weak, directory, cx));
            workspace.add_panel(panel.clone(), window, cx);
            workspace.open_panel::<DiagramPanel>(window, cx);
            panel
        });
        cx.run_until_parked();
        (workspace, panel, cx)
    }

    /// The ids of the diagram tabs, in tab order.
    fn diagram_tabs(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Vec<String> {
        workspace.read_with(cx, |workspace, cx| {
            workspace
                .items_of_type::<DiagramView>(cx)
                .map(|view| view.read(cx).diagram_id().to_string())
                .collect()
        })
    }

    fn active_diagram(
        workspace: &Entity<Workspace>,
        cx: &mut VisualTestContext,
    ) -> Option<Entity<DiagramView>> {
        workspace.read_with(cx, |workspace, cx| {
            workspace.active_item_as::<DiagramView>(cx)
        })
    }

    fn active_diagram_id(
        workspace: &Entity<Workspace>,
        cx: &mut VisualTestContext,
    ) -> Option<String> {
        let view = active_diagram(workspace, cx)?;
        Some(view.read_with(cx, |view, _| view.diagram_id().to_string()))
    }

    /// Saves a diagram and backdates its file, so the list order does not depend on timing.
    fn save(directory: &Path, title: &str, age: Duration) -> String {
        let diagram = DiagramStore::new(directory.to_path_buf())
            .save_new(Diagram::new(title))
            .unwrap();
        File::options()
            .write(true)
            .open(directory.join(format!("{}.json", diagram.id)))
            .unwrap()
            .set_modified(SystemTime::now() - age)
            .unwrap();
        diagram.id
    }

    fn json_files(directory: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(directory)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .filter(|name| name.ends_with(".json"))
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    /// The rows as the panel lists them: a title, or `broken: <file name>`.
    fn rows(panel: &Entity<DiagramPanel>, cx: &mut VisualTestContext) -> Vec<String> {
        panel.read_with(cx, |panel, _| {
            panel
                .entries
                .iter()
                .map(|entry| match entry {
                    Ok(summary) => summary.title.clone(),
                    Err(error) => format!("broken: {}", error.file_name),
                })
                .collect()
        })
    }

    fn selected(panel: &Entity<DiagramPanel>, cx: &mut VisualTestContext) -> Option<String> {
        panel.read_with(cx, |panel, _| panel.selected.clone())
    }

    fn selector(text: String) -> &'static str {
        Box::leak(text.into_boxed_str())
    }

    fn row_selector(id: &str) -> &'static str {
        selector(format!("diagram-row-{id}"))
    }

    fn click(selector: &'static str, cx: &mut VisualTestContext) {
        let bounds = cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} is drawn"));
        cx.simulate_click(bounds.center(), Modifiers::none());
        cx.run_until_parked();
    }

    #[gpui::test]
    async fn the_panel_lists_saved_diagrams_newest_first(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let oldest = save(directory.path(), "Oldest", 72 * HOUR);
        let newest = save(directory.path(), "Newest", 2 * MINUTE);
        let middle = save(directory.path(), "Middle", 5 * HOUR);

        let (panel, cx) = open(directory.path(), cx);

        assert_eq!(rows(&panel, cx), ["Newest", "Middle", "Oldest"]);
        let tops: Vec<_> = [&newest, &middle, &oldest]
            .into_iter()
            .map(|id| {
                cx.debug_bounds(row_selector(id))
                    .unwrap_or_else(|| panic!("row {id} is drawn"))
                    .origin
                    .y
            })
            .collect();
        assert!(
            tops[0] < tops[1] && tops[1] < tops[2],
            "rows are drawn newest first: {tops:?}"
        );
    }

    #[gpui::test]
    async fn a_broken_diagram_file_is_listed_with_an_error_and_the_rest_still_show(
        cx: &mut TestAppContext,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let plan = save(directory.path(), "Plan", HOUR);
        let ship = save(directory.path(), "Ship", 2 * HOUR);
        std::fs::write(directory.path().join("broken.json"), "{ not a diagram").unwrap();

        let (panel, cx) = open(directory.path(), cx);

        assert_eq!(rows(&panel, cx), ["Plan", "Ship", "broken: broken.json"]);
        let reason = panel.read_with(cx, |panel, _| match panel.entries.last() {
            Some(Err(error)) => error.reason.clone(),
            other => panic!("the last row is the broken file, got {other:?}"),
        });
        assert!(!reason.is_empty(), "the row keeps why the file is broken");
        for id in [&plan, &ship] {
            assert!(
                cx.debug_bounds(row_selector(id)).is_some(),
                "row {id} is drawn"
            );
        }
        click("diagram-broken-broken.json", cx);
        assert_eq!(
            selected(&panel, cx),
            None,
            "a broken row cannot be selected"
        );
    }

    #[gpui::test]
    async fn an_empty_store_shows_an_empty_state_with_a_new_button(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let (panel, cx) = open(directory.path(), cx);

        assert!(rows(&panel, cx).is_empty());
        assert!(
            cx.debug_bounds("diagram-panel-empty").is_some(),
            "the empty state is drawn"
        );
        click("diagram-panel-empty-new", cx);

        let files = json_files(directory.path());
        assert_eq!(files.len(), 1, "the button creates a diagram: {files:?}");
        let id = selected(&panel, cx).expect("the new diagram is selected");
        assert_eq!(files, [format!("{id}.json")]);
        assert!(
            cx.debug_bounds("diagram-panel-empty").is_none(),
            "the empty state is gone"
        );
        assert!(
            cx.debug_bounds(row_selector(&id)).is_some(),
            "its row is drawn"
        );
    }

    #[gpui::test]
    async fn the_new_button_creates_a_file_named_after_a_fresh_id_and_selects_it(
        cx: &mut TestAppContext,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let existing = save(directory.path(), "Existing", HOUR);
        let (panel, cx) = open(directory.path(), cx);

        click("diagram-panel-new", cx);

        let id = selected(&panel, cx).expect("the new diagram is selected");
        assert_ne!(id, existing);
        assert!(directory.path().join(format!("{id}.json")).exists());
        assert_eq!(json_files(directory.path()).len(), 2);
        assert_eq!(rows(&panel, cx), ["New agent workflow", "Existing"]);
    }

    #[gpui::test]
    async fn creating_twice_gives_two_files_and_selects_the_second(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let (panel, cx) = open(directory.path(), cx);

        let first = panel
            .update(cx, |panel, cx| panel.create_diagram(cx))
            .unwrap();
        let second = panel
            .update(cx, |panel, cx| panel.create_diagram(cx))
            .unwrap();

        assert_ne!(first, second);
        assert_eq!(json_files(directory.path()).len(), 2);
        assert_eq!(selected(&panel, cx), Some(second));
    }

    #[gpui::test]
    async fn clicking_a_row_selects_it(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        save(directory.path(), "Plan", HOUR);
        let ship = save(directory.path(), "Ship", 2 * HOUR);
        let (panel, cx) = open(directory.path(), cx);
        assert_eq!(selected(&panel, cx), None);

        click(row_selector(&ship), cx);

        assert_eq!(selected(&panel, cx), Some(ship));
    }

    #[gpui::test]
    async fn the_sort_menu_orders_the_list(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let update = |id: &str, change: &dyn Fn(&mut Diagram)| {
            let store = DiagramStore::new(directory.path().to_path_buf());
            let mut diagram = store.load(id).unwrap();
            change(&mut diagram);
            store.save(&diagram).unwrap();
        };
        let beta = save(directory.path(), "beta", HOUR);
        let alpha = save(directory.path(), "Alpha", 3 * HOUR);
        let gamma = save(directory.path(), "Gamma", 2 * HOUR);
        update(&beta, &|diagram| diagram.created = Some(300));
        update(&alpha, &|diagram| {
            diagram.created = Some(100);
            diagram.add_node("One", 0., 0.);
            diagram.add_node("Two", 0., 0.);
        });
        update(&gamma, &|diagram| {
            diagram.created = None;
            diagram.add_node("One", 0., 0.);
        });
        // The updates touched every file: date them again.
        for (id, age) in [(&beta, HOUR), (&alpha, 3 * HOUR), (&gamma, 2 * HOUR)] {
            File::options()
                .write(true)
                .open(directory.path().join(format!("{id}.json")))
                .unwrap()
                .set_modified(SystemTime::now() - age)
                .unwrap();
        }
        std::fs::write(directory.path().join("broken.json"), "{").unwrap();
        let (panel, cx) = open(directory.path(), cx);
        assert!(cx.debug_bounds("diagram-panel-sort").is_some());
        let sorted = |sort: SortBy, cx: &mut VisualTestContext| {
            panel.update(cx, |panel, cx| panel.set_sort(sort, cx));
            rows(&panel, cx)
        };

        assert_eq!(
            sorted(SortBy::Modified, cx),
            ["beta", "Gamma", "Alpha", "broken: broken.json"]
        );
        assert_eq!(
            sorted(SortBy::Name, cx),
            ["Alpha", "beta", "Gamma", "broken: broken.json"],
            "by name, whatever the case"
        );
        assert_eq!(
            sorted(SortBy::Created, cx),
            ["beta", "Alpha", "Gamma", "broken: broken.json"],
            "one made before that was recorded goes last"
        );
        assert_eq!(
            sorted(SortBy::Nodes, cx),
            ["Alpha", "Gamma", "beta", "broken: broken.json"]
        );

        let at = |seconds: u64| Some(std::time::UNIX_EPOCH + Duration::from_secs(seconds));
        let runs: DiagramRunsById = [
            (
                alpha,
                agent_chat::DiagramRuns {
                    last_run: at(50),
                    last_failed: at(50),
                    last_succeeded: at(10),
                },
            ),
            (
                gamma,
                agent_chat::DiagramRuns {
                    last_run: at(40),
                    last_failed: None,
                    last_succeeded: at(40),
                },
            ),
        ]
        .into_iter()
        .collect();
        panel.update(cx, |panel, cx| panel.set_runs(runs, cx));
        assert_eq!(
            sorted(SortBy::LastRun, cx),
            ["Alpha", "Gamma", "beta", "broken: broken.json"],
            "one that never ran goes last"
        );
        assert_eq!(
            sorted(SortBy::LastFailed, cx),
            ["Alpha", "beta", "Gamma", "broken: broken.json"]
        );
        assert_eq!(
            sorted(SortBy::LastSucceeded, cx),
            ["Gamma", "Alpha", "beta", "broken: broken.json"]
        );
        assert!(
            SortBy::ALL
                .into_iter()
                .all(|sort| SortBy::from_key(sort.key()) == Some(sort))
        );
    }

    #[gpui::test]
    async fn duplicating_copies_the_diagram_and_opens_the_copy(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let ship = save(directory.path(), "Ship", HOUR);
        DiagramStore::new(directory.path().to_path_buf())
            .update(&ship, |diagram| {
                diagram.add_node("Build", 0., 0.);
            })
            .unwrap();
        let (workspace, panel, cx) = open_in_workspace(directory.path(), cx).await;

        panel.update_in(cx, |panel, window, cx| {
            panel.duplicate_diagram(&ship, window, cx)
        });
        cx.run_until_parked();

        assert_eq!(json_files(directory.path()).len(), 2);
        let copy = active_diagram_id(&workspace, cx).expect("the copy is open");
        assert_ne!(copy, ship);
        assert_eq!(selected(&panel, cx), Some(copy.clone()));
        let store = DiagramStore::new(directory.path().to_path_buf());
        let (original, duplicate) = (store.load(&ship).unwrap(), store.load(&copy).unwrap());
        assert_eq!(duplicate.title, "Ship copy");
        assert_eq!(duplicate.nodes, original.nodes);
        assert!(rows(&panel, cx).contains(&"Ship copy".to_string()));
    }

    #[gpui::test]
    async fn clicking_a_row_opens_the_diagram_in_a_tab(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        save(directory.path(), "Plan", HOUR);
        let ship = save(directory.path(), "Ship", 2 * HOUR);
        let (workspace, panel, cx) = open_in_workspace(directory.path(), cx).await;
        assert!(diagram_tabs(&workspace, cx).is_empty());

        click(row_selector(&ship), cx);

        assert_eq!(diagram_tabs(&workspace, cx), std::slice::from_ref(&ship));
        assert_eq!(active_diagram_id(&workspace, cx), Some(ship.clone()));
        let title = active_diagram(&workspace, cx)
            .unwrap()
            .read_with(cx, |view, cx| view.tab_content_text(0, cx));
        assert_eq!(title.as_ref(), "Ship");
        assert_eq!(selected(&panel, cx), Some(ship), "the row is selected too");
    }

    #[gpui::test]
    async fn opening_the_same_diagram_twice_activates_the_existing_tab(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let plan = save(directory.path(), "Plan", HOUR);
        let ship = save(directory.path(), "Ship", 2 * HOUR);
        let (workspace, _panel, cx) = open_in_workspace(directory.path(), cx).await;

        click(row_selector(&plan), cx);
        let first = active_diagram(&workspace, cx).expect("plan is open");
        click(row_selector(&plan), cx);
        assert_eq!(
            diagram_tabs(&workspace, cx),
            std::slice::from_ref(&plan),
            "a second click opens no second tab"
        );

        click(row_selector(&ship), cx);
        assert_eq!(active_diagram_id(&workspace, cx), Some(ship.clone()));
        click(row_selector(&plan), cx);

        assert_eq!(diagram_tabs(&workspace, cx), [plan.clone(), ship]);
        let active = active_diagram(&workspace, cx).expect("a diagram tab is active");
        assert_eq!(
            active.entity_id(),
            first.entity_id(),
            "the first tab of the diagram is activated again"
        );
    }

    #[gpui::test]
    async fn opening_a_diagram_whose_file_vanished_shows_an_error_and_opens_no_tab(
        cx: &mut TestAppContext,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let keep = save(directory.path(), "Keep", HOUR);
        let gone = save(directory.path(), "Gone", 2 * HOUR);
        let (workspace, panel, cx) = open_in_workspace(directory.path(), cx).await;
        std::fs::remove_file(directory.path().join(format!("{gone}.json"))).unwrap();

        click(row_selector(&gone), cx);

        assert!(diagram_tabs(&workspace, cx).is_empty(), "no tab is opened");
        let notifications = workspace.read_with(cx, |workspace, _| workspace.notification_ids());
        assert!(
            notifications.contains(&NotificationId::unique::<DiagramPanel>()),
            "an error is shown: {notifications:?}"
        );
        assert_eq!(rows(&panel, cx), ["Keep"], "the vanished row is gone");
        assert_eq!(selected(&panel, cx), None);
        click(row_selector(&keep), cx);
        assert_eq!(diagram_tabs(&workspace, cx), [keep]);
    }

    #[gpui::test]
    async fn new_diagram_opens_a_tab_immediately(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        save(directory.path(), "Existing", HOUR);
        let (workspace, panel, cx) = open_in_workspace(directory.path(), cx).await;

        click("diagram-panel-new", cx);

        let id = selected(&panel, cx).expect("the new diagram is selected");
        assert_eq!(diagram_tabs(&workspace, cx), std::slice::from_ref(&id));
        assert_eq!(active_diagram_id(&workspace, cx), Some(id));
        assert_eq!(rows(&panel, cx), ["New agent workflow", "Existing"]);
    }

    #[gpui::test]
    async fn the_new_diagram_action_opens_a_tab(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let (workspace, panel, cx) = open_in_workspace(directory.path(), cx).await;
        // Actions reach the workspace's handlers from whatever has focus inside it.
        workspace.update_in(cx, |workspace, window, cx| {
            window.focus(&workspace.active_pane().focus_handle(cx), cx)
        });

        cx.dispatch_action(NewDiagram);
        cx.run_until_parked();

        let id = selected(&panel, cx).expect("the new diagram is selected");
        assert_eq!(json_files(directory.path()), [format!("{id}.json")]);
        assert_eq!(diagram_tabs(&workspace, cx), std::slice::from_ref(&id));
        assert_eq!(active_diagram_id(&workspace, cx), Some(id));
    }

    #[gpui::test]
    async fn renaming_changes_the_title_but_not_the_id_or_the_file_name(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let id = save(directory.path(), "Draft", HOUR);
        let (panel, cx) = open(directory.path(), cx);

        panel.update_in(cx, |panel, window, cx| {
            panel.start_rename(id.clone(), window, cx)
        });
        cx.run_until_parked();
        // The text stays inside the field's border.
        let field = cx
            .debug_bounds("diagram-rename-field")
            .expect("field drawn");
        let text = cx.debug_bounds("diagram-rename-text").expect("text drawn");
        assert!(
            text.top() >= field.top() && text.bottom() <= field.bottom(),
            "text {text:?} spills out of the field {field:?}"
        );

        // Leaving the field without a change writes nothing.
        let file = directory.path().join(format!("{id}.json"));
        let modified = || std::fs::metadata(&file).unwrap().modified().unwrap();
        let before = modified();
        panel.update_in(cx, |panel, window, cx| {
            panel.finish_rename(true, window, cx)
        });
        cx.run_until_parked();
        assert_eq!(modified(), before);

        panel.update_in(cx, |panel, window, cx| {
            panel.start_rename(id.clone(), window, cx)
        });
        let editor = panel.read_with(cx, |panel, _| {
            panel
                .renaming
                .as_ref()
                .map(|field| field.editor.clone())
                .expect("a rename field is open")
        });
        editor.update_in(cx, |editor, window, cx| {
            editor.set_text("Release plan", window, cx)
        });
        panel.update_in(cx, |panel, window, cx| {
            panel.finish_rename(true, window, cx)
        });
        cx.run_until_parked();

        assert_eq!(rows(&panel, cx), ["Release plan"]);
        assert_eq!(json_files(directory.path()), [format!("{id}.json")]);
        let saved = DiagramStore::new(directory.path().to_path_buf())
            .load(&id)
            .unwrap();
        assert_eq!((saved.id, saved.title.as_str()), (id, "Release plan"));
    }

    #[gpui::test]
    async fn deleting_asks_first_then_removes_the_file_and_the_row(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let keep = save(directory.path(), "Keep", HOUR);
        let old = save(directory.path(), "Old", 2 * HOUR);
        let (panel, cx) = open(directory.path(), cx);
        click(row_selector(&old), cx);

        panel.update_in(cx, |panel, window, cx| {
            panel.confirm_delete(old.clone(), "Old".into(), window, cx)
        });
        cx.run_until_parked();
        assert!(cx.has_pending_prompt(), "deleting asks first");
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        assert_eq!(rows(&panel, cx), ["Keep", "Old"], "cancel keeps it");

        panel.update_in(cx, |panel, window, cx| {
            panel.confirm_delete(old.clone(), "Old".into(), window, cx)
        });
        cx.run_until_parked();
        cx.simulate_prompt_answer("Delete");
        cx.run_until_parked();

        assert_eq!(json_files(directory.path()), [format!("{keep}.json")]);
        assert_eq!(rows(&panel, cx), ["Keep"]);
        assert!(
            cx.debug_bounds(row_selector(&old)).is_none(),
            "its row is gone"
        );
        assert_eq!(
            selected(&panel, cx),
            None,
            "the deleted row is not selected"
        );
    }

    #[gpui::test]
    async fn the_panel_is_enabled_independently_of_agent_chat(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let (panel, cx) = open(directory.path(), cx);

        for agent_chat_enabled in [false, true] {
            cx.update(|_, cx| {
                SettingsStore::update_global(cx, |store, cx| {
                    store.update_user_settings(cx, |content| {
                        content.agent_chat.get_or_insert_default().enabled =
                            Some(agent_chat_enabled)
                    })
                })
            });
            let (enabled, icon) = panel.update_in(cx, |panel, window, cx| {
                (panel.enabled(cx), panel.icon(window, cx))
            });
            assert!(enabled, "agent chat enabled: {agent_chat_enabled}");
            assert_eq!(icon, Some(IconName::ActivityWorkflow));
        }
    }

    #[gpui::test]
    async fn a_workflow_file_is_imported_as_a_laid_out_diagram(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let (panel, cx) = open(directory.path(), cx);
        let source = r#"
name = "Add login"
[[task]]
id = "api"
prompt = "Write the endpoint"
[[task]]
id = "ui"
agent = "codex"
prompt = "Write the form"
depends_on = ["api"]
"#;

        let id = panel
            .update(cx, |panel, cx| panel.import_workflow(source, cx))
            .unwrap();
        cx.run_until_parked();

        let diagram = DiagramStore::new(directory.path().to_path_buf())
            .load(&id)
            .unwrap();
        assert_eq!(diagram.title, "Add login");
        assert_eq!(diagram.nodes.len(), 2);
        assert_eq!(diagram.nodes[1].agent.as_deref(), Some("codex"));
        assert_eq!(diagram.nodes[1].prompt, "Write the form");
        assert!(diagram.edges.iter().any(|edge| edge.joins("api", "ui")));
        assert!(
            diagram.nodes[0].x < diagram.nodes[1].x,
            "the task that runs first is laid out to the left"
        );
        assert_eq!(rows(&panel, cx), ["Add login"]);
    }

    #[gpui::test]
    async fn an_exported_diagram_is_imported_as_it_was_drawn(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let store = DiagramStore::new(directory.path().to_path_buf());
        let ship = save(directory.path(), "Ship", HOUR);
        let draft = save(directory.path(), "Draft", HOUR);
        store
            .update(&ship, |diagram| {
                let id = diagram.add_node("task", 120., 340.);
                let node = diagram.nodes.iter_mut().find(|node| node.id == id).unwrap();
                node.title = "Build it".into();
                node.prompt = "Build".into();
            })
            .unwrap();
        store
            .update(&draft, |diagram| {
                diagram.add_node("No prompt yet", 0., 0.);
            })
            .unwrap();
        let (_workspace, panel, cx) = open_in_workspace(directory.path(), cx).await;

        panel.update(cx, |panel, cx| panel.export(&draft, cx));
        cx.run_until_parked();
        assert!(!cx.did_prompt_for_new_path(), "a draft is refused at once");

        panel.update(cx, |panel, cx| panel.export(&ship, cx));
        cx.run_until_parked();
        assert!(cx.did_prompt_for_new_path());
        let file = directory.path().join("ship.toml");
        cx.simulate_new_path_selection(|_| Some(file.clone()));
        cx.run_until_parked();

        let source = std::fs::read_to_string(&file).unwrap();
        let copy = panel
            .update(cx, |panel, cx| panel.import_workflow(&source, cx))
            .unwrap();
        let (original, copy) = (store.load(&ship).unwrap(), store.load(&copy).unwrap());
        assert_ne!(copy.id, original.id);
        assert_eq!(copy.title, "Ship");
        assert_eq!(copy.nodes, original.nodes);
    }

    #[test]
    fn an_exported_file_is_named_after_the_title() {
        assert_eq!(export_file_name("Ship v1.2"), "Ship v1.2.toml");
        assert_eq!(export_file_name(" a/b\\c: \"d\"? "), "a-b-c- -d--.toml");
        assert_eq!(export_file_name("  "), "Untitled.toml");
    }

    #[gpui::test]
    async fn a_file_that_is_not_a_workflow_is_refused_and_saves_nothing(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let (panel, cx) = open(directory.path(), cx);

        for source in [
            "this is { not toml",
            "name = \"Empty\"",
            "name = \"x\"\n[[task]]\nid = \"a\"\nprompt = \"p\"\ndepends_on = [\"ghost\"]",
        ] {
            let result = panel.update(cx, |panel, cx| panel.import_workflow(source, cx));
            assert!(result.is_err(), "{source}");
        }
        assert!(json_files(directory.path()).is_empty());
        assert!(rows(&panel, cx).is_empty());
    }

    #[gpui::test]
    async fn the_panel_docks_where_the_setting_says(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let (panel, cx) = open(directory.path(), cx);

        for (side, expected) in [
            (DockSide::Right, DockPosition::Right),
            (DockSide::Left, DockPosition::Left),
        ] {
            cx.update(|_, cx| {
                SettingsStore::update_global(cx, |store, cx| {
                    store.update_user_settings(cx, |content| {
                        content
                            .agent_chat
                            .get_or_insert_default()
                            .diagram_panel_dock = Some(side)
                    })
                })
            });
            panel.update_in(cx, |panel, window, cx| {
                assert_eq!(panel.position(window, cx), expected);
            });
        }

        panel.update_in(cx, |panel, window, cx| {
            assert_eq!(panel.position(window, cx), DockPosition::Left);
            assert!(panel.position_is_valid(DockPosition::Left));
            assert!(panel.position_is_valid(DockPosition::Right));
            assert!(!panel.position_is_valid(DockPosition::Bottom));
            assert_eq!(panel.default_size(window, cx), px(300.));
            assert_eq!(panel.activation_priority(), 10);
            assert_eq!(panel.icon_tooltip(window, cx), Some("Agent Workflows"));
            assert!(panel.toggle_action().partial_eq(&ToggleFocus));
        });
        assert_eq!(DiagramPanel::persistent_name(), "Diagram Panel");
        assert_eq!(DiagramPanel::panel_key(), "DiagramPanel");
    }

    #[gpui::test]
    async fn a_tab_open_on_a_diagram_closes_cleanly_when_its_file_is_deleted_from_the_panel(
        cx: &mut TestAppContext,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let id = save(directory.path(), "Doomed", HOUR);
        let other = save(directory.path(), "Other", 2 * HOUR);
        let (workspace, panel, cx) = open_in_workspace(directory.path(), cx).await;
        click(row_selector(&id), cx);
        click(row_selector(&other), cx);
        assert_eq!(diagram_tabs(&workspace, cx).len(), 2);
        // A change is waiting to be saved when the diagram goes away.
        let view = workspace.read_with(cx, |workspace, cx| {
            workspace
                .items_of_type::<DiagramView>(cx)
                .find(|view| view.read(cx).diagram_id() == id)
                .unwrap()
        });
        view.update(cx, |view, cx| {
            view.edit(|diagram| diagram.add_node("Late", 0., 0.), cx)
        });

        panel.update(cx, |panel, cx| panel.delete_diagram(&id, cx).unwrap());
        cx.run_until_parked();
        cx.executor()
            .advance_clock(crate::interaction::SAVE_DELAY * 2);
        cx.run_until_parked();
        drop(view);
        cx.run_until_parked();

        assert_eq!(diagram_tabs(&workspace, cx), std::slice::from_ref(&other));
        assert_eq!(json_files(directory.path()), [format!("{other}.json")]);
    }

    #[gpui::test]
    async fn renaming_a_diagram_in_the_panel_updates_an_open_tab_title(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let id = save(directory.path(), "Draft", HOUR);
        let (workspace, panel, cx) = open_in_workspace(directory.path(), cx).await;
        click(row_selector(&id), cx);

        panel.update(cx, |panel, cx| {
            panel.rename_diagram(&id, "Release plan", cx).unwrap()
        });
        cx.run_until_parked();

        let view = active_diagram(&workspace, cx).unwrap();
        let title = view.read_with(cx, |view, cx| view.tab_content_text(0, cx));
        assert_eq!(title.as_ref(), "Release plan");

        // A later save from the tab keeps the new title on disk.
        view.update(cx, |view, cx| {
            view.edit(|diagram| diagram.add_node("Plan", 0., 0.), cx)
        });
        cx.executor()
            .advance_clock(crate::interaction::SAVE_DELAY * 2);
        cx.run_until_parked();
        let saved = DiagramStore::new(directory.path().to_path_buf())
            .load(&id)
            .unwrap();
        assert_eq!(
            (saved.title.as_str(), saved.nodes.len()),
            ("Release plan", 1)
        );
    }

    #[gpui::test]
    async fn the_panel_refreshes_when_a_diagram_is_saved_by_a_tab(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let id = save(directory.path(), "Plan", HOUR);
        let other = save(directory.path(), "Other", MINUTE);
        let (workspace, panel, cx) = open_in_workspace(directory.path(), cx).await;
        click(row_selector(&id), cx);
        let entry = |panel: &Entity<DiagramPanel>, cx: &mut VisualTestContext| {
            panel.read_with(cx, |panel, _| {
                let summary = panel.summary(&id).unwrap();
                let position = panel
                    .entries
                    .iter()
                    .position(|entry| entry.as_ref().is_ok_and(|entry| entry.id == id));
                (summary.node_count, position)
            })
        };
        assert_eq!(entry(&panel, cx), (0, Some(1)));

        let view = active_diagram(&workspace, cx).unwrap();
        view.update(cx, |view, cx| {
            view.edit(|diagram| diagram.add_node("Plan", 0., 0.), cx)
        });
        cx.executor()
            .advance_clock(crate::interaction::SAVE_DELAY * 2);
        cx.run_until_parked();

        assert_eq!(entry(&panel, cx), (1, Some(0)), "newest first, one node");
        assert_ne!(other, id);
    }

    #[test]
    fn ages_use_compact_units() {
        const DAY: u64 = 24 * 60 * 60;
        let cases = [
            (0, "now"),
            (59, "now"),
            (60, "1m"),
            (17 * 60, "17m"),
            (5 * 60 * 60, "5h"),
            (3 * DAY, "3d"),
            (14 * DAY, "2w"),
            (90 * DAY, "3mo"),
            (800 * DAY, "2y"),
        ];
        for (seconds, expected) in cases {
            assert_eq!(format_age(seconds), expected, "{seconds} seconds");
        }
    }

    #[test]
    fn node_counts_are_singular_for_one() {
        assert_eq!(node_count_label(0).as_ref(), "0 nodes");
        assert_eq!(node_count_label(1).as_ref(), "1 node");
        assert_eq!(node_count_label(3).as_ref(), "3 nodes");
    }

    /// Plan, then Build a minute after it by their arrow, and Docs ten minutes after it.
    fn timed_diagram() -> Diagram {
        let mut diagram = Diagram::new("Nightly");
        for title in ["Plan", "Build", "Docs"] {
            diagram.add_node(title, 0., 0.);
        }
        for node in &mut diagram.nodes {
            node.prompt = "do it".into();
        }
        diagram.connect("plan", "build").unwrap();
        diagram.connect("plan", "docs").unwrap();
        diagram.set_edge_wait("plan", "build", Some(1));
        diagram.nodes[2].start = Some(orchestrator::TaskStart::AfterMinutes(10));
        diagram
    }

    #[test]
    fn a_row_tells_the_nodes_that_ran_and_those_a_timer_holds_back() {
        let directory = tempfile::tempdir().unwrap();
        let store = DiagramStore::new(directory.path().to_path_buf());
        let diagram = store.save_new(timed_diagram()).unwrap();
        let summary = store.list().remove(0).unwrap();
        let mut run = Run::new(diagram.to_workflow().unwrap()).unwrap();
        let now = orchestrator::now_ms();
        let row = |run: Option<&Run>| {
            let nodes = RowNodes::of(&summary, run, now);
            (nodes.label(), nodes.is_held_by_a_timer())
        };
        assert_eq!(row(None), ("3 nodes · 2 timed".into(), false));
        assert_eq!(
            row(Some(&run)),
            ("3 nodes · 0 ran · 2 waiting for a timer".into(), false)
        );
        let any_running = |run: &Run| RowNodes::of(&summary, Some(run), now).any_running;
        assert!(!any_running(&run));
        run.start("plan").unwrap();
        assert!(row(Some(&run)).1, "a node runs and others wait");
        assert!(any_running(&run));
        run.finish("plan").unwrap();
        assert!(!any_running(&run), "the nodes left wait for their time");
        assert_eq!(
            row(Some(&run)),
            ("3 nodes · 1 ran · 2 waiting for a timer".into(), true)
        );
        for id in ["build", "docs"] {
            run.start(id).unwrap();
            run.finish(id).unwrap();
        }
        assert_eq!(row(Some(&run)), ("3 nodes · 3 ran".into(), false));
    }

    #[gpui::test]
    fn a_row_with_a_timed_node_has_a_clock(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let store = DiagramStore::new(directory.path().to_path_buf());
        let timed = store.save_new(timed_diagram()).unwrap().id;
        let plain = save(directory.path(), "Plain", HOUR);
        let (_panel, cx) = open(directory.path(), cx);
        let clock = |id: &str| selector(format!("diagram-row-scheduled-{id}"));
        assert!(cx.debug_bounds(clock(&timed)).is_some());
        assert!(cx.debug_bounds(clock(&plain)).is_none());
    }
}
