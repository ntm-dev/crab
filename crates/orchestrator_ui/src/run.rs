//! Running a diagram: the toolbar's "Run" button turns the diagram into a workflow and hands it
//! to agent chat, which carries it out with one chat per node. While it runs, and after, each
//! node shows how its task is doing: a colored border, the status, the attempt when it was
//! retried, and why it failed. Double-clicking a node whose task has a chat opens that chat.
//!
//! Agent chat is reached through [`RunStarter`], so tests can run a diagram without making
//! chats.

use crate::{
    node_chat::{AgentChatOpener, ChatOpener},
    style::{NODE_BORDER_WIDTH, NODE_PADDING, NODE_SELECTED_BORDER_WIDTH, NodeText, node_border},
    view::{DiagramView, NodeBadge, NodeStatus, node_status_color},
};
use agent_chat::{ActivityFeed, PastRun, RunHandle};
use gpui::{App, Context, Hsla, ScrollHandle, SharedString, Subscription, Task, Window};
use i18n::t;
use orchestrator::{Diagram, Run, Spent, Status, Workflow};
use settings::SettingsStore;
use std::rc::Rc;
use ui::{prelude::*, rems_from_px};
use workspace::Workspace;

/// Border of a node card whose task is in a run, in world units: thicker than the plain border,
/// so the status color stands out.
pub const NODE_STATUS_BORDER_WIDTH: f32 = 2.0;
/// Distance of the badges from the bottom of a node card, in world units.
pub const NODE_BADGE_INSET: f32 = 4.0;
/// Space between two badges, in world units.
pub const NODE_BADGE_GAP: f32 = 6.0;
/// Diameter of the round mark of a done (or failed) task in the card's top right corner, in
/// world units.
pub const NODE_MARK_SIZE: f32 = 16.0;
/// Distance of that mark from the card's top and right borders, in world units.
pub const NODE_MARK_INSET: f32 = 6.0;

/// Starts runs and opens the chats of their tasks. [`AgentChatRuns`] is the real one.
pub trait RunStarter {
    /// Starts `workflow`, the workflow of `diagram`. `None` when it was refused; the starter has
    /// told the user why.
    fn start(
        &self,
        workspace: &mut Workspace,
        diagram: &Diagram,
        workflow: Workflow,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Option<RunHandle>;

    /// Opens the chat of task `task_id`; returns whether it has one.
    fn open_task_chat(
        &self,
        workspace: &mut Workspace,
        run: &RunHandle,
        task_id: &str,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> bool;

    /// Opens a terminal in the folder task `task_id` works in; returns whether it has a chat.
    fn open_task_terminal(
        &self,
        workspace: &mut Workspace,
        run: &RunHandle,
        task_id: &str,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> bool;

    /// Has the paused tasks of `run` go on now.
    fn continue_paused(
        &self,
        workspace: &mut Workspace,
        run: &RunHandle,
        cx: &mut Context<Workspace>,
    ) {
        agent_chat::continue_paused_run(workspace, run, cx)
    }

    /// Every run of diagram `diagram_id`, newest first.
    fn history(&self, diagram_id: &str, cx: &App) -> gpui::Task<Vec<PastRun>>;

    /// Follows what chat `chat` does; `None` when agent chat is off.
    fn activity(
        &self,
        languages: std::sync::Arc<language::LanguageRegistry>,
        chat: &str,
        cx: &mut App,
    ) -> Option<gpui::Entity<ActivityFeed>>;
}

/// Runs diagrams with agent chat.
pub struct AgentChatRuns;

impl RunStarter for AgentChatRuns {
    fn start(
        &self,
        workspace: &mut Workspace,
        diagram: &Diagram,
        workflow: Workflow,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Option<RunHandle> {
        agent_chat::run_diagram(workspace, diagram, workflow, window, cx)
    }

    fn open_task_chat(
        &self,
        workspace: &mut Workspace,
        run: &RunHandle,
        task_id: &str,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> bool {
        agent_chat::open_task_chat(workspace, run, task_id, window, cx)
    }

    fn open_task_terminal(
        &self,
        workspace: &mut Workspace,
        run: &RunHandle,
        task_id: &str,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> bool {
        agent_chat::open_task_terminal(workspace, run, task_id, window, cx)
    }

    fn history(&self, diagram_id: &str, cx: &App) -> gpui::Task<Vec<PastRun>> {
        agent_chat::runs_of_diagram(diagram_id, cx)
    }

    fn activity(
        &self,
        languages: std::sync::Arc<language::LanguageRegistry>,
        chat: &str,
        cx: &mut App,
    ) -> Option<gpui::Entity<ActivityFeed>> {
        agent_chat::chat_activity(languages, chat, cx)
    }
}

impl Running {
    pub(crate) fn activity_feed(
        &self,
        workspace: &gpui::WeakEntity<Workspace>,
        chat: &str,
        cx: &mut App,
    ) -> Option<gpui::Entity<ActivityFeed>> {
        let languages = workspace
            .upgrade()?
            .read(cx)
            .app_state()
            .languages
            .clone();
        self.starter.activity(languages, chat, cx)
    }
}

/// The run a [`DiagramView`] shows, and how it starts new ones.
pub(crate) struct Running {
    starter: Rc<dyn RunStarter>,
    /// Opens the chats of the inspector's "Assign to agent" and "Explain".
    pub(crate) opener: Rc<dyn ChatOpener>,
    handle: Option<RunHandle>,
    /// The past run picked in the history, while it is looked at: nothing can be edited.
    pub(crate) viewing: Option<crate::history::Viewing>,
    /// Whether the diagram was found to have run before, so the toolbar offers its history
    /// (see [`DiagramView::has_history`]).
    pub(crate) has_runs: bool,
    /// Reads whether the diagram has runs (see [`DiagramView::check_history`]).
    pub(crate) _history_check: Option<Task<()>>,
    _observation: Option<Subscription>,
    _settings: Option<Subscription>,
    /// Follows agent chat's models, for the inspector's choices.
    _models: Option<Subscription>,
    /// Hears of runs started elsewhere (see [`DiagramView::pick_up_live_run`]).
    _live_runs: Option<Subscription>,
    /// Whether the view follows the run, keeping its running tasks in the middle (see
    /// [`crate::follow`]).
    pub(crate) follow: bool,
    /// The running tasks the view last moved to while following.
    pub(crate) followed: Vec<String>,
    /// The files each finished task changed, by its result's commit; `None` while being read
    /// (see [`crate::changed_files`]).
    pub(crate) changed_files: collections::HashMap<
        String,
        Option<Result<Vec<agent_chat::ChangedFile>, gpui::SharedString>>,
    >,
    /// The files the whole run changed, for the results drawer.
    pub(crate) run_files: Option<crate::changed_files::RunFiles>,
    /// The result shown in the inspector, as markdown, once it is read (see [`crate::history`]).
    pub(crate) result_markdown: Option<(SharedString, gpui::Entity<markdown::Markdown>)>,
    /// Whether the inspector shows results as the agent wrote them instead of as a preview.
    pub(crate) raw_result: bool,
    /// Where the inspector's result of a task is scrolled to, for its scrollbar.
    pub(crate) result_scroll: ScrollHandle,
    /// Where the prompt of a past run's task is scrolled to, for its scrollbar.
    pub(crate) viewed_prompt_scroll: ScrollHandle,
    /// Which tab the inspector shows of what the selected node's task did in the run.
    pub(crate) task_tab: crate::history::TaskTab,
    /// What the chat of the selected node's task did, by the chat, while its tab is shown.
    pub(crate) activity: Option<(String, gpui::Entity<crate::activity::ActivityPanel>)>,
    /// Where the prompt a task was sent is scrolled to, for its scrollbar.
    pub(crate) sent_prompt_scroll: ScrollHandle,
    /// The messages over the run's status bar (see [`crate::run_feed`]).
    pub(crate) feed: crate::run_feed::RunFeed,
    /// Draws the status bar again now and then while a run goes, for how long ago it started.
    pub(crate) clock: Option<Task<()>>,
    /// The results drawer under the diagram (see [`crate::results`]).
    pub(crate) drawer: crate::results::Drawer,
    /// The nodes the coordinator of the run shown added (see [`crate::added_nodes`]).
    pub(crate) added: crate::added_nodes::AddedNodes,
    /// The subagents of the run shown (see [`crate::subagent_nodes`]).
    pub(crate) subagents: crate::subagent_nodes::Subagents,
    /// The added tasks kept in the diagram, by run (see [`crate::added_nodes::KeptIds`]).
    pub(crate) kept: crate::added_nodes::KeptIds,
    /// The nodes picked to get a message (see [`crate::broadcast`]).
    pub(crate) picked: std::collections::BTreeSet<String>,
}

impl Default for Running {
    fn default() -> Self {
        Self {
            starter: Rc::new(AgentChatRuns),
            opener: Rc::new(AgentChatOpener),
            handle: None,
            viewing: None,
            has_runs: false,
            _history_check: None,
            _observation: None,
            _settings: None,
            _models: None,
            _live_runs: None,
            follow: false,
            followed: Vec::new(),
            changed_files: Default::default(),
            run_files: None,
            result_markdown: None,
            raw_result: false,
            result_scroll: ScrollHandle::new(),
            viewed_prompt_scroll: ScrollHandle::new(),
            task_tab: Default::default(),
            activity: None,
            sent_prompt_scroll: ScrollHandle::new(),
            feed: Default::default(),
            clock: None,
            drawer: Default::default(),
            added: Default::default(),
            subagents: Default::default(),
            kept: Default::default(),
            picked: Default::default(),
        }
    }
}

/// How a node's task is doing in a run, as drawn on its card.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct NodeRun {
    pub status: NodeStatus,
    pub badges: Vec<NodeBadge>,
}

pub(crate) fn node_status(status: Status) -> NodeStatus {
    match status {
        Status::Blocked => NodeStatus::Blocked,
        Status::Ready => NodeStatus::Ready,
        Status::Running => NodeStatus::Running,
        Status::Paused => NodeStatus::Paused,
        Status::Done => NodeStatus::Done,
        Status::Failed => NodeStatus::Failed,
    }
}

pub(crate) fn status_label(status: NodeStatus) -> SharedString {
    match status {
        NodeStatus::Idle => t!("Not run"),
        NodeStatus::Blocked => t!("Waiting"),
        NodeStatus::Ready => t!("Ready"),
        NodeStatus::Running => t!("Running"),
        NodeStatus::Paused => t!("Paused"),
        NodeStatus::Done => t!("Done"),
        NodeStatus::Failed => t!("Failed"),
    }
}

fn status_badge_color(status: NodeStatus) -> Color {
    match status {
        NodeStatus::Idle | NodeStatus::Blocked => Color::Muted,
        NodeStatus::Ready | NodeStatus::Paused => Color::Warning,
        NodeStatus::Running => Color::Info,
        NodeStatus::Done => Color::Success,
        NodeStatus::Failed => Color::Error,
    }
}

fn token_amount(tokens: u64) -> String {
    if tokens < 1_000 {
        tokens.to_string()
    } else if tokens < 1_000_000 {
        format!("{:.1}k", tokens as f64 / 1_000.0)
    } else {
        format!("{:.1}M", tokens as f64 / 1_000_000.0)
    }
}

/// How much a subagent's conversation holds. Not worded like [`spent_label`], which leaves out
/// what was read from the cache: the two are no amounts to compare.
pub(crate) fn context_label(tokens: u64) -> SharedString {
    t!("{amount} context", amount = token_amount(tokens))
}

/// What an agent used, such as `12.3k tokens · $0.04`; `None` when nothing is known.
pub(crate) fn spent_label(spent: &Spent) -> Option<SharedString> {
    if spent.is_empty() {
        return None;
    }
    let mut label = t!("{amount} tokens", amount = token_amount(spent.tokens())).to_string();
    if spent.micro_usd > 0 {
        let dollars = spent.usd();
        label.push_str(" · ");
        label.push_str(&if dollars < 0.01 {
            format!("${dollars:.4}")
        } else {
            format!("${dollars:.2}")
        });
    }
    Some(label.into())
}

/// How task `id` is doing in `run`; `None` when the run has no such task (the node was added
/// after the run started).
pub(crate) fn node_run(run: &Run, id: &str) -> Option<NodeRun> {
    let state = run.states.get(id)?;
    let status = node_status(state.status);
    // A done or failed task shows a mark in its corner instead (see [`render_corner_mark`]).
    let mut badges = Vec::new();
    if !matches!(status, NodeStatus::Done | NodeStatus::Failed) {
        badges.push(NodeBadge {
            label: status_label(status),
            color: status_badge_color(status),
        });
    }
    if state.attempts > 1 {
        badges.push(NodeBadge {
            label: t!("Attempt {count}", count = state.attempts),
            color: Color::Muted,
        });
    }
    if let Some(label) = spent_label(&run.spent_by(id)) {
        badges.push(NodeBadge {
            label,
            color: Color::Muted,
        });
    }
    if let Some(error) = &state.error {
        badges.push(NodeBadge {
            label: SharedString::from(error.clone()),
            color: Color::Error,
        });
    }
    Some(NodeRun { status, badges })
}

/// Border color and width of a card. A task that is running, done or failed shows its status
/// color. Otherwise the node's `color` is the border (then the theme's); a selection only makes
/// that border thicker, so the color can be seen while it is edited. A selected node with no
/// color of its own has the theme's selection color.
pub(crate) fn card_border(
    selected: bool,
    status: Option<NodeStatus>,
    color: Option<Hsla>,
    cx: &App,
) -> (Hsla, f32) {
    if let Some(
        status @ (NodeStatus::Running | NodeStatus::Paused | NodeStatus::Done | NodeStatus::Failed),
    ) = status
    {
        return (node_status_color(status, cx), NODE_STATUS_BORDER_WIDTH);
    }
    match (color, selected) {
        (Some(color), true) => (color, NODE_SELECTED_BORDER_WIDTH),
        (Some(color), false) => (color, NODE_BORDER_WIDTH),
        (None, true) => node_border(true, cx),
        // Waiting or ready with no color of its own: the status color, as before.
        (None, false) => match status {
            Some(status) if status != NodeStatus::Idle => {
                (node_status_color(status, cx), NODE_STATUS_BORDER_WIDTH)
            }
            _ => node_border(false, cx),
        },
    }
}

pub(crate) fn run_refused_message(error: &anyhow::Error) -> SharedString {
    t!(
        "Couldn't run the agent workflow: {error}",
        error = format!("{error:#}")
    )
}

/// The badges along the bottom of the card of node `id`.
pub(crate) fn render_run_badges(id: &str, run: &NodeRun, zoom: f32, cx: &App) -> Div {
    let id = id.to_string();
    let text = NodeText::of(cx);
    h_flex()
        .debug_selector(move || format!("diagram-node-status-{id}"))
        .absolute()
        .left(px(NODE_PADDING * zoom))
        .right(px(NODE_PADDING * zoom))
        .bottom(px(NODE_BADGE_INSET * zoom))
        .gap(px(NODE_BADGE_GAP * zoom))
        .overflow_hidden()
        .text_size(px(text.small * zoom))
        .line_height(px(text.small_line * zoom))
        .children(run.badges.iter().map(|badge| {
            div()
                .flex_none()
                .when(badge.color == Color::Error, |error| {
                    error.flex_1().min_w_0()
                })
                .truncate()
                .text_color(badge.color.color(cx))
                .child(badge.label.clone())
        }))
}

/// The round mark of a finished task in the top right corner of its card: a check on green
/// when it is done, an exclamation mark on red when it failed (a cross reads as a close button).
/// One icon draws the disc and cuts the sign out of it, so the sign stays centered at any zoom.
pub(crate) fn render_corner_mark(id: &str, run: &NodeRun, zoom: f32, cx: &App) -> Option<Div> {
    let (name, icon) = match run.status {
        NodeStatus::Done => ("done", IconName::NodeDone),
        NodeStatus::Failed => ("failed", IconName::NodeFailed),
        _ => return None,
    };
    let color = node_status_color(run.status, cx);
    let id = id.to_string();
    Some(
        div()
            .debug_selector(move || format!("diagram-node-{name}-{id}"))
            .absolute()
            .top(px(NODE_MARK_INSET * zoom))
            .right(px(NODE_MARK_INSET * zoom))
            .size(px(NODE_MARK_SIZE * zoom))
            .child(
                Icon::new(icon)
                    .size(IconSize::Custom(rems_from_px(NODE_MARK_SIZE * zoom)))
                    .color(Color::Custom(color)),
            ),
    )
}

impl DiagramView {
    /// The run the diagram shows, if any.
    pub fn run_handle(&self) -> Option<&RunHandle> {
        self.running.handle.as_ref()
    }

    /// Sets the note of the run shown, and saves it with the run.
    pub(crate) fn set_run_note(&mut self, note: Option<String>, cx: &mut Context<Self>) {
        if let Some(handle) = self.running.handle.as_mut() {
            handle.set_note(note, cx);
            cx.notify();
        }
    }

    /// Shows `handle` on the nodes, and redraws whenever it changes.
    pub fn show_run(&mut self, handle: RunHandle, cx: &mut Context<Self>) {
        let live = handle.is_live();
        self.running._observation = Some(handle.observe(cx));
        self.running.handle = Some(handle);
        self.running.picked.clear();
        self.sync_added_nodes(cx);
        // A run just started belongs at the top of an open history.
        let drawer = &self.running.drawer;
        if live && drawer.open && drawer.tab == crate::results::DrawerTab::History {
            self.load_history(cx);
        }
        cx.notify();
    }

    /// Shows no run on the nodes.
    pub(crate) fn clear_run(&mut self, cx: &mut Context<Self>) {
        self.running.handle = None;
        self.running.picked.clear();
        self.running._observation = None;
        self.sync_added_nodes(cx);
        cx.notify();
    }

    pub(crate) fn run_starter(&self) -> Rc<dyn RunStarter> {
        self.running.starter.clone()
    }

    /// Runs through `starter` from now on, and reads from it whether the diagram has runs.
    #[cfg(test)]
    pub(crate) fn set_run_starter(&mut self, starter: Rc<dyn RunStarter>, cx: &mut Context<Self>) {
        self.running.starter = starter;
        self.check_history(cx);
    }

    /// How node `id`'s task is doing in the run shown, if it is in it.
    pub(crate) fn node_run(&self, id: &str, cx: &App) -> Option<NodeRun> {
        let handle = self.running.handle.as_ref()?;
        let mut run = node_run(handle.run(cx), id)?;
        let now = orchestrator::now_ms();
        // A run nobody carries out starts nothing, whatever time it had set.
        if handle.is_live()
            && let Some(at) = handle.run(cx).starts_later(id, now)
        {
            for badge in &mut run.badges {
                if badge.label == status_label(NodeStatus::Ready) {
                    badge.label = t!(
                        "Starts at {time}",
                        time = orchestrator::schedule::clock_label(at, now)
                    );
                }
            }
        }
        // Crab closed while the task ran: it does not run any more, and never ended.
        if run.status == NodeStatus::Running && crate::follow::interrupted(handle, cx) {
            run.status = NodeStatus::Failed;
            run.badges
                .retain(|badge| badge.label != status_label(NodeStatus::Running));
            run.badges.push(NodeBadge {
                label: t!("Interrupted"),
                color: Color::Error,
            });
        }
        if self.running.picked.contains(id) {
            run.badges.push(NodeBadge {
                label: t!("Picked for a message"),
                color: Color::Info,
            });
        }
        for warning in self.file_clash_warnings(id, cx) {
            run.badges.push(NodeBadge {
                label: warning,
                color: Color::Warning,
            });
        }
        // A running card glows and its border moves: "Running" is written only when it can't.
        if run.status == NodeStatus::Running
            && self.drawn().settings.animation
            && !cx.reduce_motion()
        {
            run.badges
                .retain(|badge| badge.label != status_label(NodeStatus::Running));
        }
        Some(run)
    }

    /// Follows agent chat for a diagram opened in the app: the inspector offers the agents
    /// enabled there, kept up to date with the settings, and the diagram's latest run shows.
    pub(crate) fn follow_agent_chat(&mut self, cx: &mut Context<Self>) {
        agent_chat::load_workflow_models(cx);
        self.update_agents(cx);
        self.running._settings = Some(cx.observe_global::<SettingsStore>(|view, cx| {
            // An agent just turned on is asked for its models.
            agent_chat::load_workflow_models(cx);
            view.update_agents(cx)
        }));
        // The models arrive once each agent has answered.
        self.running._models =
            agent_chat::observe_workflow_agents(cx, |view, cx| view.update_agents(cx));
        self.running._live_runs = Some(agent_chat::observe_live_runs(cx, Self::pick_up_live_run));
        self.load_schedule(cx);
        if self.running.handle.is_none()
            && let Some(handle) = agent_chat::run_for_diagram(&self.diagram.id, cx)
        {
            self.show_run(handle, cx);
        }
        self.check_history(cx);
    }

    fn update_agents(&mut self, cx: &mut Context<Self>) {
        let agents = agent_chat::workflow_agent_ids(cx);
        if agents != self.editing.agents {
            self.set_agents(agents, cx);
        }
        let catalog = agent_chat::workflow_agents(cx);
        self.set_agent_catalog(catalog, cx);
    }

    /// The "Run" button: refuses a diagram that is not a valid workflow, or one already
    /// running, with a message under the toolbar; otherwise starts it.
    pub(crate) fn run_diagram(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // First: a new run is of the diagram as it is now, not of the past run being looked at.
        // And the run going on may be the one put aside while looking (`Viewing::previous`):
        // it must be shown again before the check below, or a second run would start beside it.
        self.stop_viewing(cx);
        // A question about the diagram as it was does not outlive a run.
        self.editing.ask_coordinator = None;
        let still_running = self
            .running
            .handle
            .as_ref()
            .is_some_and(|handle| handle.is_live() && !handle.run(cx).is_finished());
        if still_running || agent_chat::diagram_is_running(&self.diagram.id, cx) {
            self.show_message(t!("This agent workflow is already running."), cx);
            return;
        }
        let workflow = match self.diagram.to_workflow() {
            Ok(workflow) => workflow,
            Err(error) => {
                self.show_message(run_refused_message(&error), cx);
                return;
            }
        };
        let Some(workspace) = self.workspace.clone() else {
            return;
        };
        self.clear_message(cx);
        let starter = self.running.starter.clone();
        let diagram = self.diagram.clone();
        let view = cx.entity().downgrade();
        // Deferred: starting a run can open or activate items in the workspace, which would
        // update this view while it is still being updated.
        window.defer(cx, move |window, cx| {
            let started = workspace
                .update(cx, |workspace, cx| {
                    starter.start(workspace, &diagram, workflow, window, cx)
                })
                .ok()
                .flatten();
            if let Some(handle) = started {
                view.update(cx, |view, cx| view.show_run(handle, cx)).ok();
            }
        });
    }

    /// Whether node `id`'s task has started in the run shown, and so has a chat and a folder.
    pub(crate) fn node_has_chat(&self, id: &str, cx: &App) -> bool {
        self.running.handle.as_ref().is_some_and(|handle| {
            handle
                .run(cx)
                .states
                .get(id)
                .is_some_and(|state| state.chat.is_some())
        })
    }

    /// Opens a terminal in the folder node `id`'s task works in, if it has started. Returns
    /// whether it has.
    pub(crate) fn open_node_terminal(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(handle) = self.running.handle.clone() else {
            return false;
        };
        let Some(workspace) = self
            .workspace
            .clone()
            .filter(|_| self.node_has_chat(id, cx))
        else {
            return false;
        };
        self.editing.gesture = None;
        let starter = self.running.starter.clone();
        let id = id.to_string();
        // Deferred like opening a chat: the terminal takes the focus.
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    starter.open_task_terminal(workspace, &handle, &id, window, cx)
                })
                .ok();
        });
        true
    }

    /// Opens the chat of node `id`'s task, if it has one. Returns whether it does.
    pub(crate) fn open_node_chat(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(handle) = self.running.handle.clone() else {
            return false;
        };
        let has_chat = handle
            .run(cx)
            .states
            .get(id)
            .is_some_and(|state| state.chat.is_some());
        let Some(workspace) = self.workspace.clone().filter(|_| has_chat) else {
            return false;
        };
        // The chat takes the focus, so the release of this press may never reach the view;
        // the node must not keep following the pointer.
        self.editing.gesture = None;
        let starter = self.running.starter.clone();
        let id = id.to_string();
        // Deferred for the same reason as starting a run.
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    starter.open_task_chat(workspace, &handle, &id, window, cx)
                })
                .ok();
        });
        true
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::view::tests::{init, saved};
    use gpui::{
        Entity, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, TestAppContext,
        VisualTestContext,
    };
    use orchestrator::Diagram;
    use std::cell::RefCell;

    /// Records what it was asked and starts nothing: the run it returns is a saved one.
    #[derive(Default)]
    pub(crate) struct FakeStarter {
        started: RefCell<Vec<(String, Workflow)>>,
        opened: RefCell<Vec<String>>,
        terminals: RefCell<Vec<String>>,
        /// What [`RunStarter::history`] answers.
        pub(crate) history: RefCell<Vec<PastRun>>,
    }

    impl FakeStarter {
        /// The ids of the diagrams it was asked to run, in order.
        pub(crate) fn started_ids(&self) -> Vec<String> {
            let started = self.started.borrow();
            started.iter().map(|(id, _)| id.clone()).collect()
        }
    }

    impl RunStarter for FakeStarter {
        fn start(
            &self,
            _: &mut Workspace,
            diagram: &Diagram,
            workflow: Workflow,
            _: &mut Window,
            _: &mut Context<Workspace>,
        ) -> Option<RunHandle> {
            self.started
                .borrow_mut()
                .push((diagram.id.clone(), workflow.clone()));
            let mut run = Run::new(workflow).ok()?;
            run.diagram = Some(diagram.clone());
            Some(RunHandle::from_saved(run))
        }

        fn open_task_chat(
            &self,
            _: &mut Workspace,
            run: &RunHandle,
            task_id: &str,
            _: &mut Window,
            cx: &mut Context<Workspace>,
        ) -> bool {
            self.opened.borrow_mut().push(task_id.to_string());
            run.run(cx)
                .states
                .get(task_id)
                .is_some_and(|state| state.chat.is_some())
        }

        fn open_task_terminal(
            &self,
            _: &mut Workspace,
            run: &RunHandle,
            task_id: &str,
            _: &mut Window,
            cx: &mut Context<Workspace>,
        ) -> bool {
            self.terminals.borrow_mut().push(task_id.to_string());
            run.run(cx)
                .states
                .get(task_id)
                .is_some_and(|state| state.chat.is_some())
        }

        fn history(&self, _: &str, _: &App) -> gpui::Task<Vec<PastRun>> {
            gpui::Task::ready(self.history.borrow().clone())
        }

        fn activity(
            &self,
            _: std::sync::Arc<language::LanguageRegistry>,
            _: &str,
            cx: &mut App,
        ) -> Option<gpui::Entity<ActivityFeed>> {
            Some(cx.new(|_| ActivityFeed::of_agents(crate::activity::tests::nested())))
        }
    }

    /// "plan" then "build", both with a prompt.
    #[test]
    fn what_a_task_used_is_a_badge_and_the_run_total_is_labelled() {
        let mut run = Run::new(runnable().to_workflow().unwrap()).unwrap();
        let plan = run.workflow.tasks[0].id.clone();
        assert_eq!(spent_label(&Spent::default()), None);
        assert!(
            node_run(&run, &plan)
                .unwrap()
                .badges
                .iter()
                .all(|badge| !badge.label.contains("tokens"))
        );

        run.start(&plan).unwrap();
        run.set_spent(
            &plan,
            Spent {
                input_tokens: 9_000,
                output_tokens: 3_300,
                micro_usd: 36_134,
            },
        );
        let badges = node_run(&run, &plan).unwrap().badges;
        assert!(
            badges
                .iter()
                .any(|badge| badge.label == "12.3k tokens · $0.04")
        );
        assert_eq!(
            spent_label(&run.total_spent()).as_deref(),
            Some("12.3k tokens · $0.04")
        );
        let small = Spent {
            input_tokens: 40,
            output_tokens: 2,
            micro_usd: 1_500,
        };
        assert_eq!(spent_label(&small).as_deref(), Some("42 tokens · $0.0015"));
        let no_cost = Spent {
            input_tokens: 2_500_000,
            ..Spent::default()
        };
        assert_eq!(spent_label(&no_cost).as_deref(), Some("2.5M tokens"));
        assert_eq!(context_label(20_886), "20.9k context");
    }

    pub(crate) fn runnable() -> Diagram {
        let mut diagram = Diagram::new("Release");
        let plan = diagram.add_node("Plan", 0., 0.);
        let build = diagram.add_node("Build", 400., 200.);
        diagram.connect(&plan, &build).unwrap();
        for node in &mut diagram.nodes {
            node.prompt = format!("do {}", node.id);
        }
        diagram
    }

    /// `diagram` open in a tab of a real workspace, running through `starter`.
    pub(crate) async fn open_in_workspace(
        diagram: Diagram,
        starter: Rc<FakeStarter>,
        cx: &mut TestAppContext,
    ) -> (
        Entity<DiagramView>,
        tempfile::TempDir,
        &mut VisualTestContext,
    ) {
        init(cx);
        cx.update(|cx| workspace::AppState::test(cx));
        let (directory, store) = saved(&diagram);
        let project = project::Project::test(fs::FakeFs::new(cx.executor()), [], cx).await;
        let (multi_workspace, cx) = cx
            .add_window_view(|window, cx| workspace::MultiWorkspace::test_new(project, window, cx));
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
        let view = workspace.update_in(cx, |workspace, window, cx| {
            let view = cx.new(|cx| {
                let mut view = DiagramView::new(diagram, store, cx);
                view.set_run_starter(starter, cx);
                view
            });
            workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx);
            view
        });
        cx.run_until_parked();
        (view, directory, cx)
    }

    fn click_run(cx: &mut VisualTestContext) {
        let button = cx
            .debug_bounds("diagram-run")
            .expect("the run button is drawn");
        cx.simulate_click(button.center(), Modifiers::none());
        cx.run_until_parked();
    }

    fn status_of(
        view: &Entity<DiagramView>,
        id: &str,
        cx: &mut VisualTestContext,
    ) -> Option<NodeStatus> {
        view.read_with(cx, |view, cx| view.node_run(id, cx).map(|run| run.status))
    }

    #[gpui::test]
    async fn the_run_button_converts_the_diagram_and_starts_it(cx: &mut TestAppContext) {
        let diagram = runnable();
        let id = diagram.id.clone();
        let expected = diagram.to_workflow().unwrap();
        let starter = Rc::new(FakeStarter::default());
        let (view, _directory, cx) = open_in_workspace(diagram, starter.clone(), cx).await;
        assert!(view.read_with(cx, |view, _| view.run_handle().is_none()));
        assert!(cx.debug_bounds("diagram-node-status-plan").is_none());

        click_run(cx);

        assert_eq!(*starter.started.borrow(), [(id, expected)]);
        assert!(view.read_with(cx, |view, _| view.run_handle().is_some()));
        assert_eq!(status_of(&view, "plan", cx), Some(NodeStatus::Ready));
        assert_eq!(status_of(&view, "build", cx), Some(NodeStatus::Blocked));
        assert!(cx.debug_bounds("diagram-node-status-plan").is_some());
        assert!(view.read_with(cx, |view, _| view.message().is_none()));
    }

    #[gpui::test]
    async fn a_diagram_that_is_not_a_workflow_is_refused_with_a_message(cx: &mut TestAppContext) {
        let mut diagram = runnable();
        // Drawn by hand into the file: `connect` refuses a loop.
        diagram.edges.push(orchestrator::Edge {
            from: "build".into(),
            to: "plan".into(),
            from_side: None,
            to_side: None,
            kind: orchestrator::EdgeKind::AfterSuccess,
            wait_minutes: None,
        });
        let starter = Rc::new(FakeStarter::default());
        let (view, _directory, cx) = open_in_workspace(diagram, starter.clone(), cx).await;

        click_run(cx);

        assert!(starter.started.borrow().is_empty(), "nothing is started");
        assert!(view.read_with(cx, |view, _| view.run_handle().is_none()));
        let message = view.read_with(cx, |view, _| view.message().cloned());
        let message = message.expect("the user is told why");
        assert!(
            message.starts_with("Couldn't run the agent workflow: ") && message.contains("loop"),
            "{message}"
        );
        assert!(cx.debug_bounds("diagram-connect-message").is_some());

        // A node without a prompt is refused too.
        view.update(cx, |view, cx| {
            view.edit(|diagram| diagram.edges.pop(), cx);
            view.edit(|diagram| diagram.nodes[1].prompt.clear(), cx);
        });
        click_run(cx);
        assert!(starter.started.borrow().is_empty());
        let message = view.read_with(cx, |view, _| view.message().cloned());
        assert!(message.is_some_and(|message| message.contains("empty prompt")));
    }

    /// A run of [`runnable`] with `plan` in `status` after `attempts` attempts.
    pub(crate) fn run_with_plan(status: Status, attempts: u32, error: Option<&str>) -> RunHandle {
        let mut run = Run::new(runnable().to_workflow().unwrap()).unwrap();
        let state = run.states.get_mut("plan").unwrap();
        state.status = status;
        state.attempts = attempts;
        state.error = error.map(str::to_string);
        state.chat = (attempts > 0).then(|| "chat-plan".to_string());
        RunHandle::from_saved(run)
    }

    #[gpui::test]
    async fn animation_off_means_no_glow_and_no_animation_frames(cx: &mut TestAppContext) {
        init(cx);
        let (_directory, store) = saved(&runnable());
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(runnable(), store, cx));
        view.update(cx, |view, cx| {
            view.show_run(run_with_plan(Status::Running, 1, None), cx)
        });
        cx.run_until_parked();
        let state = |cx: &mut VisualTestContext| {
            view.read_with(cx, |view, cx| {
                (
                    view.glowing_cards(cx).len(),
                    view.wants_animation_frames(cx),
                )
            })
        };
        assert_eq!(state(cx), (1, true), "animation is on by default");
        let labels = |cx: &mut VisualTestContext| {
            view.read_with(cx, |view, cx| {
                view.node_run("plan", cx)
                    .unwrap()
                    .badges
                    .iter()
                    .map(|badge| badge.label.to_string())
                    .collect::<Vec<_>>()
            })
        };
        assert!(labels(cx).is_empty(), "the glow says it runs");

        view.update(cx, |view, cx| {
            view.change_settings(|settings| settings.animation = false, cx)
        });
        cx.run_until_parked();
        assert_eq!(state(cx), (0, false), "no glow, no frames requested");
        let running = view.read_with(cx, |view, cx| view.running_ids(cx));
        assert_eq!(running, ["plan"], "the task still runs");
        assert_eq!(labels(cx), ["Running"], "written when nothing moves");
    }

    /// The border color the card of "plan" is drawn with (the `Div`'s own style).
    fn drawn_border(
        view: &Entity<DiagramView>,
        selected: bool,
        status: Option<NodeStatus>,
        cx: &mut VisualTestContext,
    ) -> Option<Hsla> {
        use crate::{appearance::palette_with, style::Palette, view::render_card};
        view.read_with(cx, |view, cx| {
            let card = view.node_cards()[0].clone();
            let palette = palette_with(&view.diagram.settings, Palette::from_theme(cx));
            let run = status.map(|status| NodeRun {
                status,
                badges: Vec::new(),
            });
            render_card(&card, 1., selected, run.as_ref(), &palette, cx)
                .style()
                .border_color
        })
    }

    #[gpui::test]
    async fn a_nodes_color_is_the_border_of_a_card_that_is_not_in_a_run(cx: &mut TestAppContext) {
        init(cx);
        let mut diagram = runnable();
        diagram.nodes[0].color = Some("#ff0072".into());
        let (_directory, store) = saved(&diagram);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        cx.run_until_parked();
        let pink = Some(crate::appearance::parse_color("#ff0072").unwrap());

        // The regression: no run at all, and the border stayed the theme's.
        assert_eq!(drawn_border(&view, false, None, cx), pink);
        assert_eq!(drawn_border(&view, false, Some(NodeStatus::Idle), cx), pink);
        // The width is the plain one, not the status one.
        let (_, width) = cx.update(|_, cx| card_border(false, None, pink, cx));
        assert_eq!(width, crate::style::NODE_BORDER_WIDTH);

        // The regression of editing a color: the node is selected then, and the selection used
        // to hide the color. Selected, it keeps its color and gets the thicker border.
        assert_eq!(drawn_border(&view, true, None, cx), pink);
        let (_, selected_width) = cx.update(|_, cx| card_border(true, None, pink, cx));
        assert_eq!(selected_width, crate::style::NODE_SELECTED_BORDER_WIDTH);
        // With no color of its own, a selected node has the theme's selection color.
        let selection = cx.update(|_, cx| node_border(true, cx).0);
        let (plain_color, _) = cx.update(|_, cx| card_border(true, None, None, cx));
        assert_eq!(plain_color, selection);
        // Waiting and ready tasks keep the node's color; running, done and failed ones show
        // the status.
        assert_eq!(
            drawn_border(&view, false, Some(NodeStatus::Blocked), cx),
            pink
        );
        assert_eq!(
            drawn_border(&view, false, Some(NodeStatus::Ready), cx),
            pink
        );
        for status in [NodeStatus::Done, NodeStatus::Failed] {
            let color = cx.update(|_, cx| node_status_color(status, cx));
            assert_eq!(
                drawn_border(&view, false, Some(status), cx),
                Some(color),
                "{status:?}"
            );
        }

        // A node with no color of its own has the diagram's, and with none the theme's.
        let build_border = cx.update(|_, cx| node_border(false, cx).0);
        view.update(cx, |view, cx| {
            view.change_settings(|settings| settings.node_color = Some("#3b82f6".into()), cx)
        });
        cx.run_until_parked();
        assert_eq!(
            drawn_border(&view, false, None, cx),
            pink,
            "its own color first"
        );
        view.update(cx, |view, cx| {
            view.set_node_color("plan", None, cx);
        });
        cx.run_until_parked();
        assert_eq!(
            drawn_border(&view, false, None, cx),
            Some(crate::appearance::parse_color("#3b82f6").unwrap()),
            "the diagram's default"
        );
        view.update(cx, |view, cx| {
            view.change_settings(|settings| settings.node_color = None, cx)
        });
        cx.run_until_parked();
        assert_eq!(
            drawn_border(&view, false, None, cx),
            Some(build_border),
            "the theme's"
        );
    }

    #[gpui::test]
    async fn a_running_card_has_a_dashed_border_and_a_finished_one_a_solid_one(
        cx: &mut TestAppContext,
    ) {
        init(cx);
        let (_directory, store) = saved(&runnable());
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(runnable(), store, cx));
        cx.run_until_parked();
        let dashed = |cx: &mut VisualTestContext| {
            view.read_with(cx, |view, cx| {
                (
                    view.running_cards(cx).len(),
                    view.glowing_cards(cx).len(),
                    view.wants_animation_frames(cx),
                )
            })
        };
        assert_eq!(dashed(cx), (0, 0, false), "no run, no dashes");

        view.update(cx, |view, cx| {
            view.show_run(run_with_plan(Status::Running, 1, None), cx)
        });
        cx.run_until_parked();
        assert_eq!(dashed(cx), (1, 1, true), "dashes that move");
        assert_eq!(
            drawn_border(&view, false, Some(NodeStatus::Running), cx),
            Some(gpui::transparent_black()),
            "the card's own border is hidden: the dashes are the border"
        );
        let running = cx.update(|_, cx| node_status_color(NodeStatus::Running, cx));
        let palette = cx.update(|_, cx| crate::style::Palette::from_theme(cx));
        assert_eq!(
            palette.flow_dot, running,
            "the dashes are drawn in the Running color"
        );

        // Animation off: the dashes stay, and nothing asks for another frame.
        view.update(cx, |view, cx| {
            view.change_settings(|settings| settings.animation = false, cx)
        });
        cx.run_until_parked();
        assert_eq!(
            dashed(cx),
            (1, 0, false),
            "still dashed, no frames requested"
        );

        // Done: solid, in the status color.
        view.update(cx, |view, cx| {
            view.show_run(run_with_plan(Status::Done, 1, None), cx)
        });
        cx.run_until_parked();
        assert_eq!(dashed(cx), (0, 0, false));
        let done = cx.update(|_, cx| node_status_color(NodeStatus::Done, cx));
        assert_eq!(
            drawn_border(&view, false, Some(NodeStatus::Done), cx),
            Some(done)
        );
    }

    #[gpui::test]
    async fn a_two_line_title_and_the_prompt_fit_in_the_default_card(cx: &mut TestAppContext) {
        init(cx);
        let mut diagram = runnable();
        diagram.nodes[0].title =
            "A rather long task title that has to wrap onto a second line and then some more"
                .into();
        let (_directory, store) = saved(&diagram);
        let (_view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        cx.run_until_parked();
        let card = cx.debug_bounds("diagram-node-plan").unwrap();
        let title = cx.debug_bounds("diagram-node-title-plan").unwrap();
        let prompt = cx.debug_bounds("diagram-node-prompt-plan").unwrap();
        assert!(
            title.size.height <= px(2. * 14. * 1.7),
            "at most two lines: {title:?}"
        );
        assert!(
            title.size.height > px(14. * 1.7),
            "and it does wrap: {title:?}"
        );
        assert!(title.bottom() <= prompt.top(), "{title:?} {prompt:?}");
        assert!(
            title.top() >= card.top() && prompt.bottom() <= card.bottom(),
            "{card:?}"
        );
    }

    #[gpui::test]
    async fn the_badges_do_not_cover_the_prompt(cx: &mut TestAppContext) {
        init(cx);
        let mut diagram = runnable();
        diagram.nodes[1].prompt = "Build every crate, then run the tests. ".repeat(10);
        let (_directory, store) = saved(&diagram);
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        view.update(cx, |view, cx| {
            view.show_run(run_with_plan(Status::Done, 1, None), cx)
        });
        cx.run_until_parked();
        // "build" waits: its "Waiting" badge goes under the prompt, not over it.
        let prompt = cx
            .debug_bounds("diagram-node-prompt-build")
            .expect("prompt drawn");
        let badges = cx
            .debug_bounds("diagram-node-status-build")
            .expect("badges drawn");
        assert!(
            prompt.bottom() <= badges.top(),
            "{prompt:?} over {badges:?}"
        );
    }

    #[gpui::test]
    async fn node_colors_follow_the_runs_task_status(cx: &mut TestAppContext) {
        init(cx);
        let (_directory, store) = saved(&runnable());
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(runnable(), store, cx));
        cx.run_until_parked();
        let border_of = |id: &str, cx: &mut VisualTestContext| {
            view.read_with(cx, |view, cx| {
                let status = view.node_run(id, cx).map(|run| run.status);
                card_border(view.selected() == Some(id), status, None, cx)
            })
        };
        let plain = cx.update(|_, cx| node_border(false, cx));
        assert_eq!(border_of("plan", cx), plain, "no run, no status");

        view.update(cx, |view, cx| {
            view.show_run(run_with_plan(Status::Running, 1, None), cx)
        });
        cx.run_until_parked();
        let running = view
            .read_with(cx, |view, cx| view.node_run("plan", cx))
            .unwrap();
        assert_eq!(running.status, NodeStatus::Running);
        // Animation is on: the glow, not a word, says it runs.
        assert!(running.badges.is_empty(), "{running:?}");
        let expected = cx.update(|_, cx| node_status_color(NodeStatus::Running, cx));
        assert_eq!(border_of("plan", cx), (expected, NODE_STATUS_BORDER_WIDTH));
        assert!(cx.debug_bounds("diagram-node-status-plan").is_some());

        view.update(cx, |view, cx| {
            view.show_run(run_with_plan(Status::Failed, 2, Some("tests failed")), cx)
        });
        cx.run_until_parked();
        let failed = view
            .read_with(cx, |view, cx| view.node_run("plan", cx))
            .unwrap();
        assert_eq!(failed.status, NodeStatus::Failed);
        let labels: Vec<&str> = failed
            .badges
            .iter()
            .map(|badge| badge.label.as_ref())
            .collect();
        // A red mark in the corner says it failed; the badges say how.
        assert_eq!(labels, ["Attempt 2", "tests failed"]);
        assert_eq!(failed.badges[1].color, Color::Error);
        let expected = cx.update(|_, cx| node_status_color(NodeStatus::Failed, cx));
        assert_eq!(border_of("plan", cx), (expected, NODE_STATUS_BORDER_WIDTH));
        assert!(cx.debug_bounds("diagram-node-done-plan").is_none());
        let cross = cx
            .debug_bounds("diagram-node-failed-plan")
            .expect("mark drawn");
        let card = cx.debug_bounds("diagram-node-plan").unwrap();
        assert_in_top_right_corner(cross, card);

        // Done: a green check in the top right corner, and no "Done" written.
        view.update(cx, |view, cx| {
            view.show_run(run_with_plan(Status::Done, 1, None), cx)
        });
        cx.run_until_parked();
        let done = view
            .read_with(cx, |view, cx| view.node_run("plan", cx))
            .unwrap();
        assert!(done.badges.is_empty(), "{done:?}");
        let check = cx
            .debug_bounds("diagram-node-done-plan")
            .expect("check drawn");
        let card = cx.debug_bounds("diagram-node-plan").unwrap();
        assert_in_top_right_corner(check, card);
        assert_eq!(
            view.read_with(cx, |view, cx| view
                .node_run("build", cx)
                .map(|run| run.status)),
            Some(NodeStatus::Blocked)
        );
    }

    #[gpui::test]
    async fn a_node_removed_during_a_run_just_loses_its_status(cx: &mut TestAppContext) {
        init(cx);
        let (_directory, store) = saved(&runnable());
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(runnable(), store, cx));
        view.update(cx, |view, cx| {
            view.show_run(run_with_plan(Status::Running, 1, None), cx)
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("diagram-node-status-plan").is_some());

        view.update(cx, |view, cx| view.delete_node("plan", cx));
        cx.run_until_parked();

        assert!(cx.debug_bounds("diagram-node-plan").is_none());
        assert!(cx.debug_bounds("diagram-node-status-plan").is_none());
        assert!(cx.debug_bounds("diagram-node-status-build").is_some());
        assert!(view.read_with(cx, |view, _| view.run_handle().is_some()));
        // The run still has the task; the diagram no longer draws it.
        assert_eq!(status_of(&view, "plan", cx), Some(NodeStatus::Running));

        // Undo brings the node back with its status.
        view.update(cx, |view, cx| view.undo(cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("diagram-node-status-plan").is_some());
    }

    #[gpui::test]
    async fn a_workflow_and_a_live_view_move_whole_to_a_window_of_their_own(
        cx: &mut TestAppContext,
    ) {
        use crate::chat_live::ChatLiveView;
        use agent_chat::ActivityFeed;
        use workspace::Workspace;

        init(cx);
        cx.update(|cx| workspace::AppState::test(cx));
        let diagram = runnable();
        let id = diagram.id.clone();
        let (directory, _) = saved(&diagram);
        let project = project::Project::test(fs::FakeFs::new(cx.executor()), [], cx).await;
        let (multi_workspace, cx) = cx
            .add_window_view(|window, cx| workspace::MultiWorkspace::test_new(project, window, cx));
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
        let open = |cx: &mut VisualTestContext| {
            workspace
                .update_in(cx, |workspace, window, cx| {
                    let store = orchestrator::DiagramStore::new(directory.path().to_path_buf());
                    crate::open_diagram(workspace, &id, store, window, cx)
                })
                .expect("the diagram opens");
            cx.run_until_parked();
        };
        open(cx);
        let view = workspace.read_with(cx, |workspace, cx| {
            workspace
                .items_of_type::<DiagramView>(cx)
                .next()
                .expect("the tab is open")
        });
        let live = workspace.update_in(cx, |workspace, window, cx| {
            let feed = cx.new(|_| ActivityFeed::of_agents(Vec::new()));
            let handle = workspace.weak_handle();
            let live = cx.new(|cx| ChatLiveView::new(feed, handle, cx));
            workspace.add_item_to_active_pane(Box::new(live.clone()), None, true, window, cx);
            live
        });
        view.update(cx, |view, cx| {
            view.edit(|diagram| diagram.add_node("Not saved yet", 0., 400.), cx)
        });
        let items = |workspace: &Entity<Workspace>, cx: &mut VisualTestContext| {
            workspace.read_with(cx, |workspace, cx| {
                workspace.items(cx).map(|item| item.item_id()).collect::<Vec<_>>()
            })
        };
        let moving: [Box<dyn workspace::ItemHandle>; 2] =
            [Box::new(view.clone()), Box::new(live)];
        for item in moving {
            let item_id = item.item_id();
            workspace.update_in(cx, |workspace, window, cx| {
                let pane = workspace.active_pane().clone();
                workspace.open_item_in_auxiliary_window(item, pane, true, window, cx)
            });
            cx.run_until_parked();
            assert!(!items(&workspace, cx).contains(&item_id));
            let (window, other) = workspace
                .read_with(cx, |workspace, cx| workspace.auxiliary_workspaces(cx))
                .remove(0);
            assert_eq!(items(&other, cx), [item_id]);
            if item_id == view.entity_id() {
                open(cx);
                assert!(
                    !items(&workspace, cx).contains(&item_id),
                    "opening it goes to its window instead of opening it twice"
                );
                assert_eq!(
                    view.read_with(cx, |view, _| view.workspace.clone()),
                    Some(other.downgrade())
                );
            }
            window
                .update(cx, |_, window, cx| {
                    window.dispatch_action(Box::new(workspace::CloseWindow), cx)
                })
                .expect("the window is open");
            cx.run_until_parked();
            assert!(items(&workspace, cx).contains(&item_id));
        }
        assert_eq!(
            view.read_with(cx, |view, _| view.workspace.clone()),
            Some(workspace.downgrade())
        );
        assert!(view.read_with(cx, |view, _| {
            view.diagram.nodes.iter().any(|node| node.title == "Not saved yet")
        }));
    }

    #[gpui::test]
    async fn a_diagram_opened_in_the_app_offers_the_agents_enabled_in_agent_chat(
        cx: &mut TestAppContext,
    ) {
        use gpui::UpdateGlobal as _;

        init(cx);
        cx.update(|cx| workspace::AppState::test(cx));
        let diagram = runnable();
        let id = diagram.id.clone();
        let (directory, _) = saved(&diagram);
        let project = project::Project::test(fs::FakeFs::new(cx.executor()), [], cx).await;
        let (multi_workspace, cx) = cx
            .add_window_view(|window, cx| workspace::MultiWorkspace::test_new(project, window, cx));
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
        workspace
            .update_in(cx, |workspace, window, cx| {
                let store = orchestrator::DiagramStore::new(directory.path().to_path_buf());
                crate::open_diagram(workspace, &id, store, window, cx)
            })
            .expect("the diagram opens");
        cx.run_until_parked();
        let view = workspace.read_with(cx, |workspace, cx| {
            workspace
                .items_of_type::<DiagramView>(cx)
                .next()
                .expect("the tab is open")
        });
        let agents = |cx: &mut VisualTestContext| {
            view.read_with(cx, |view, _| {
                view.editing
                    .agents
                    .iter()
                    .map(|agent| agent.to_string())
                    .collect::<Vec<_>>()
            })
        };
        assert_eq!(agents(cx), ["claude", "codex", "opencode"]);

        cx.update(|_, cx| {
            SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |content| {
                    let shown = &mut content.agent_chat.get_or_insert_default().agents;
                    shown.get_or_insert_default().codex = Some(false);
                })
            })
        });
        cx.run_until_parked();
        assert_eq!(agents(cx), ["claude", "opencode"]);
    }

    /// The mark sits inside the card, in its top right corner.
    fn assert_in_top_right_corner(
        mark: gpui::Bounds<gpui::Pixels>,
        card: gpui::Bounds<gpui::Pixels>,
    ) {
        assert!(
            card.contains(&mark.origin) && card.contains(&mark.bottom_right()),
            "mark {mark:?} is not inside {card:?}"
        );
        assert!(
            card.right() - mark.right() < px(12.) && mark.top() - card.top() < px(12.),
            "mark {mark:?} is not in the top right corner of {card:?}"
        );
        let close = |a: gpui::Pixels, b: gpui::Pixels| (a - b).abs() <= px(0.5);
        assert!(
            close(mark.size.width, mark.size.height),
            "{mark:?} is not round"
        );
    }

    pub(crate) fn double_click(position: gpui::Point<gpui::Pixels>, cx: &mut VisualTestContext) {
        for click_count in [1, 2] {
            cx.simulate_event(MouseDownEvent {
                button: MouseButton::Left,
                position,
                modifiers: Modifiers::none(),
                click_count,
                first_mouse: false,
            });
            cx.simulate_event(MouseUpEvent {
                button: MouseButton::Left,
                position,
                modifiers: Modifiers::none(),
                click_count,
            });
        }
        cx.run_until_parked();
    }

    #[gpui::test]
    async fn double_clicking_a_node_with_a_chat_opens_that_chat(cx: &mut TestAppContext) {
        let starter = Rc::new(FakeStarter::default());
        let (view, _directory, cx) = open_in_workspace(runnable(), starter.clone(), cx).await;
        let center = |selector: &'static str, cx: &mut VisualTestContext| {
            cx.debug_bounds(selector)
                .expect("the node is drawn")
                .center()
        };
        let plan = center("diagram-node-plan", cx);
        let build = center("diagram-node-build", cx);

        // No run yet: nothing to open.
        double_click(plan, cx);
        assert!(starter.opened.borrow().is_empty());

        view.update(cx, |view, cx| {
            view.show_run(run_with_plan(Status::Running, 1, None), cx)
        });
        cx.run_until_parked();
        // A single click only selects.
        cx.simulate_click(plan, Modifiers::none());
        cx.run_until_parked();
        assert!(starter.opened.borrow().is_empty());

        double_click(plan, cx);
        assert_eq!(*starter.opened.borrow(), ["plan"]);
        // "build" has not started, so it has no chat.
        double_click(build, cx);
        assert_eq!(*starter.opened.borrow(), ["plan"]);
    }

    #[gpui::test]
    async fn a_node_that_started_can_open_a_terminal_and_one_that_did_not_cannot(
        cx: &mut TestAppContext,
    ) {
        let starter = Rc::new(FakeStarter::default());
        let (view, _directory, cx) = open_in_workspace(runnable(), starter.clone(), cx).await;
        let open = |id: &'static str, cx: &mut VisualTestContext| {
            let opened = view.update_in(cx, |view, window, cx| {
                view.open_node_terminal(id, window, cx)
            });
            cx.run_until_parked();
            opened
        };
        assert!(!open("plan", cx), "no run yet");

        view.update(cx, |view, cx| {
            view.show_run(run_with_plan(Status::Running, 1, None), cx)
        });
        cx.run_until_parked();
        assert!(view.read_with(cx, |view, cx| view.node_has_chat("plan", cx)));
        assert!(!view.read_with(cx, |view, cx| view.node_has_chat("build", cx)));
        assert!(open("plan", cx));
        assert!(!open("build", cx), "build has not started");
        assert_eq!(*starter.terminals.borrow(), ["plan"]);
    }
}
