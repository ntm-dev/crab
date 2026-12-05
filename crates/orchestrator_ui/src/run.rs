//! Running a diagram: the toolbar's "Run" button turns the diagram into a workflow and hands it
//! to agent chat, which carries it out with one chat per node. While it runs, and after, each
//! node shows how its task is doing: a colored border, the status, the attempt when it was
//! retried, and why it failed. Double-clicking a node whose task has a chat opens that chat.
//!
//! Agent chat is reached through [`RunStarter`], so tests can run a diagram without making
//! chats.

use crate::{
    node_chat::{AgentChatOpener, ChatOpener},
    style::{NODE_BORDER_WIDTH, NODE_PADDING, NODE_SELECTED_BORDER_WIDTH, node_border},
    view::{DiagramView, NodeBadge, NodeStatus, node_status_color},
};
use agent_chat::RunHandle;
use gpui::{App, Context, Hsla, SharedString, Subscription, Window};
use i18n::t;
use orchestrator::{Run, Status, Workflow};
use settings::SettingsStore;
use std::rc::Rc;
use ui::prelude::*;
use workspace::Workspace;

/// Border of a node card whose task is in a run, in world units: thicker than the plain border,
/// so the status color stands out.
pub const NODE_STATUS_BORDER_WIDTH: f32 = 2.0;
/// Text size of the badges along the bottom of a node card, in world units.
pub const NODE_BADGE_FONT_SIZE: f32 = 10.0;
/// Distance of the badges from the bottom of a node card, in world units.
pub const NODE_BADGE_INSET: f32 = 4.0;
/// Space between two badges, in world units.
pub const NODE_BADGE_GAP: f32 = 6.0;

/// Starts runs and opens the chats of their tasks. [`AgentChatRuns`] is the real one.
pub trait RunStarter {
    /// Starts the workflow of diagram `diagram_id`. `None` when it was refused; the starter has
    /// told the user why.
    fn start(
        &self,
        workspace: &mut Workspace,
        diagram_id: &str,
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
}

/// Runs diagrams with agent chat.
pub struct AgentChatRuns;

impl RunStarter for AgentChatRuns {
    fn start(
        &self,
        workspace: &mut Workspace,
        diagram_id: &str,
        workflow: Workflow,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Option<RunHandle> {
        agent_chat::run_diagram(workspace, diagram_id, workflow, window, cx)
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
}

/// The run a [`DiagramView`] shows, and how it starts new ones.
pub(crate) struct Running {
    starter: Rc<dyn RunStarter>,
    /// Opens the chats of the inspector's "Assign to agent" and "Explain".
    pub(crate) opener: Rc<dyn ChatOpener>,
    handle: Option<RunHandle>,
    _observation: Option<Subscription>,
    _settings: Option<Subscription>,
}

impl Default for Running {
    fn default() -> Self {
        Self {
            starter: Rc::new(AgentChatRuns),
            opener: Rc::new(AgentChatOpener),
            handle: None,
            _observation: None,
            _settings: None,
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
        NodeStatus::Done => t!("Done"),
        NodeStatus::Failed => t!("Failed"),
    }
}

fn status_badge_color(status: NodeStatus) -> Color {
    match status {
        NodeStatus::Idle | NodeStatus::Blocked => Color::Muted,
        NodeStatus::Ready => Color::Warning,
        NodeStatus::Running => Color::Info,
        NodeStatus::Done => Color::Success,
        NodeStatus::Failed => Color::Error,
    }
}

/// How task `id` is doing in `run`; `None` when the run has no such task (the node was added
/// after the run started).
pub(crate) fn node_run(run: &Run, id: &str) -> Option<NodeRun> {
    let state = run.states.get(id)?;
    let status = node_status(state.status);
    let mut badges = vec![NodeBadge {
        label: status_label(status),
        color: status_badge_color(status),
    }];
    if state.attempts > 1 {
        badges.push(NodeBadge {
            label: t!("Attempt {count}", count = state.attempts),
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
        status @ (NodeStatus::Running | NodeStatus::Done | NodeStatus::Failed),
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
    h_flex()
        .debug_selector(move || format!("diagram-node-status-{id}"))
        .absolute()
        .left(px(NODE_PADDING * zoom))
        .right(px(NODE_PADDING * zoom))
        .bottom(px(NODE_BADGE_INSET * zoom))
        .gap(px(NODE_BADGE_GAP * zoom))
        .overflow_hidden()
        .text_size(px(NODE_BADGE_FONT_SIZE * zoom))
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

impl DiagramView {
    /// The run the diagram shows, if any.
    pub fn run_handle(&self) -> Option<&RunHandle> {
        self.running.handle.as_ref()
    }

    /// Shows `handle` on the nodes, and redraws whenever it changes.
    pub fn show_run(&mut self, handle: RunHandle, cx: &mut Context<Self>) {
        self.running._observation = Some(handle.observe(cx));
        self.running.handle = Some(handle);
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn set_run_starter(&mut self, starter: Rc<dyn RunStarter>) {
        self.running.starter = starter;
    }

    /// How node `id`'s task is doing in the run shown, if it is in it.
    pub(crate) fn node_run(&self, id: &str, cx: &App) -> Option<NodeRun> {
        node_run(self.running.handle.as_ref()?.run(cx), id)
    }

    /// Follows agent chat for a diagram opened in the app: the inspector offers the agents
    /// enabled there, kept up to date with the settings, and the diagram's latest run shows.
    pub(crate) fn follow_agent_chat(&mut self, cx: &mut Context<Self>) {
        self.update_agents(cx);
        self.running._settings =
            Some(cx.observe_global::<SettingsStore>(|view, cx| view.update_agents(cx)));
        if self.running.handle.is_none()
            && let Some(handle) = agent_chat::run_for_diagram(&self.diagram.id, cx)
        {
            self.show_run(handle, cx);
        }
    }

    fn update_agents(&mut self, cx: &mut Context<Self>) {
        let agents = agent_chat::workflow_agent_ids(cx);
        if agents != self.editing.agents {
            self.set_agents(agents, cx);
        }
    }

    /// The "Run" button: refuses a diagram that is not a valid workflow, or one already
    /// running, with a message under the toolbar; otherwise starts it.
    pub(crate) fn run_diagram(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let still_running = self
            .running
            .handle
            .as_ref()
            .is_some_and(|handle| handle.is_live() && !handle.run(cx).is_finished());
        if still_running {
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
        let diagram_id = self.diagram.id.clone();
        let view = cx.entity().downgrade();
        // Deferred: starting a run can open or activate items in the workspace, which would
        // update this view while it is still being updated.
        window.defer(cx, move |window, cx| {
            let started = workspace
                .update(cx, |workspace, cx| {
                    starter.start(workspace, &diagram_id, workflow, window, cx)
                })
                .ok()
                .flatten();
            if let Some(handle) = started {
                view.update(cx, |view, cx| view.show_run(handle, cx)).ok();
            }
        });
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
mod tests {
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
    struct FakeStarter {
        started: RefCell<Vec<(String, Workflow)>>,
        opened: RefCell<Vec<String>>,
    }

    impl RunStarter for FakeStarter {
        fn start(
            &self,
            _: &mut Workspace,
            diagram_id: &str,
            workflow: Workflow,
            _: &mut Window,
            _: &mut Context<Workspace>,
        ) -> Option<RunHandle> {
            self.started
                .borrow_mut()
                .push((diagram_id.to_string(), workflow.clone()));
            Run::new(workflow).ok().map(RunHandle::from_saved)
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
    }

    /// "plan" then "build", both with a prompt.
    fn runnable() -> Diagram {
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
    async fn open_in_workspace(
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
                view.set_run_starter(starter);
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
    fn run_with_plan(status: Status, attempts: u32, error: Option<&str>) -> RunHandle {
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
                (view.glowing_cards(cx).len(), view.wants_animation_frames(cx))
            })
        };
        assert_eq!(state(cx), (1, true), "animation is on by default");

        view.update(cx, |view, cx| {
            view.change_settings(|settings| settings.animation = false, cx)
        });
        cx.run_until_parked();
        assert_eq!(state(cx), (0, false), "no glow, no frames requested");
        let running = view.read_with(cx, |view, cx| view.running_ids(cx));
        assert_eq!(running, ["plan"], "the task still runs");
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
        assert_eq!(drawn_border(&view, false, Some(NodeStatus::Blocked), cx), pink);
        assert_eq!(drawn_border(&view, false, Some(NodeStatus::Ready), cx), pink);
        for status in [NodeStatus::Done, NodeStatus::Failed] {
            let color = cx.update(|_, cx| node_status_color(status, cx));
            assert_eq!(drawn_border(&view, false, Some(status), cx), Some(color), "{status:?}");
        }

        // A node with no color of its own has the diagram's, and with none the theme's.
        let build_border = cx.update(|_, cx| node_border(false, cx).0);
        view.update(cx, |view, cx| {
            view.change_settings(|settings| settings.node_color = Some("#3b82f6".into()), cx)
        });
        cx.run_until_parked();
        assert_eq!(drawn_border(&view, false, None, cx), pink, "its own color first");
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
        assert_eq!(drawn_border(&view, false, None, cx), Some(build_border), "the theme's");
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
                (view.running_cards(cx).len(), view.glowing_cards(cx).len(), view.wants_animation_frames(cx))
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
        assert_eq!(palette.flow_dot, running, "the dashes are drawn in the Running color");

        // Animation off: the dashes stay, and nothing asks for another frame.
        view.update(cx, |view, cx| {
            view.change_settings(|settings| settings.animation = false, cx)
        });
        cx.run_until_parked();
        assert_eq!(dashed(cx), (1, 0, false), "still dashed, no frames requested");

        // Done: solid, in the status color.
        view.update(cx, |view, cx| {
            view.show_run(run_with_plan(Status::Done, 1, None), cx)
        });
        cx.run_until_parked();
        assert_eq!(dashed(cx), (0, 0, false));
        let done = cx.update(|_, cx| node_status_color(NodeStatus::Done, cx));
        assert_eq!(drawn_border(&view, false, Some(NodeStatus::Done), cx), Some(done));
    }

    #[gpui::test]
    async fn a_two_line_title_and_the_prompt_fit_in_the_default_card(cx: &mut TestAppContext) {
        init(cx);
        let mut diagram = runnable();
        diagram.nodes[0].title =
            "A rather long task title that has to wrap onto a second line and then some more".into();
        let (_directory, store) = saved(&diagram);
        let (_view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        cx.run_until_parked();
        assert_eq!(crate::style::NODE_FONT_SIZE, 12. + 2., "two units bigger than xyflow's");
        let card = cx.debug_bounds("diagram-node-plan").unwrap();
        let title = cx.debug_bounds("diagram-node-title-plan").unwrap();
        let prompt = cx.debug_bounds("diagram-node-prompt-plan").unwrap();
        assert!(title.size.height <= px(2. * 14. * 1.7), "at most two lines: {title:?}");
        assert!(title.size.height > px(14. * 1.7), "and it does wrap: {title:?}");
        assert!(title.bottom() <= prompt.top(), "{title:?} {prompt:?}");
        assert!(title.top() >= card.top() && prompt.bottom() <= card.bottom(), "{card:?}");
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
        assert_eq!(running.badges.len(), 1, "{running:?}");
        assert_eq!(running.badges[0].label.as_ref(), "Running");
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
        assert_eq!(labels, ["Failed", "Attempt 2", "tests failed"]);
        assert_eq!(failed.badges[2].color, Color::Error);
        let expected = cx.update(|_, cx| node_status_color(NodeStatus::Failed, cx));
        assert_eq!(border_of("plan", cx), (expected, NODE_STATUS_BORDER_WIDTH));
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

    fn double_click(position: gpui::Point<gpui::Pixels>, cx: &mut VisualTestContext) {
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
}
