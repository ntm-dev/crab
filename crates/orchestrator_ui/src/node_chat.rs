//! The inspector's "Assign to agent" and "Explain" buttons: each opens a new agent chat with a
//! prompt about the selected node already in its composer, for the user to read and send. "Assign
//! to agent" hands over the node's task, with what the tasks before it reported in the diagram's
//! latest run; "Explain" asks the agent to explain the node without changing anything. Both use
//! the node's own agent, or the default one.
//!
//! Agent chat is reached through [`ChatOpener`], so tests can press the buttons without making
//! chats.

use crate::view::DiagramView;
use gpui::{App, Context, Window};
use i18n::t;
use orchestrator::{NodeBrief, Run, Status, brief_for_node, explain_prompt, render_task};
use ui::prelude::*;
use workspace::Workspace;

/// Opens a new chat with a prompt in its composer, not sent. [`AgentChatOpener`] is the real one.
pub trait ChatOpener {
    /// Opens a chat with `agent` (`None` for the default one) and `prompt` waiting in its
    /// composer. Returns whether it was opened; when it was not, the opener has told the user why.
    fn open(
        &self,
        workspace: &mut Workspace,
        agent: Option<&str>,
        prompt: String,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> bool;
}

/// Opens chats with agent chat.
pub struct AgentChatOpener;

impl ChatOpener for AgentChatOpener {
    fn open(
        &self,
        workspace: &mut Workspace,
        agent: Option<&str>,
        prompt: String,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> bool {
        agent_chat::open_chat_with_prompt(workspace, agent, prompt, window, cx)
    }
}

/// What a chat about a node asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NodeChat {
    /// Do the node's task.
    Assign,
    /// Explain the node, changing nothing.
    Explain,
}

/// `(task id, summary)` of the tasks of `brief.upstream` that finished in `run`, for
/// [`render_task`], which includes whatever it is given. A task that is not done is left out,
/// even when it holds a result from an attempt that did not finish; a done task that left no
/// result gets an empty summary, which `render_task` reports as such.
pub(crate) fn finished_upstream_summaries(run: &Run, brief: &NodeBrief) -> Vec<(String, String)> {
    brief
        .upstream
        .iter()
        .filter_map(|id| {
            let state = run.states.get(id)?;
            if state.status != Status::Done {
                return None;
            }
            let summary = state
                .result
                .as_ref()
                .map(|result| result.summary.clone())
                .unwrap_or_default();
            Some((id.clone(), summary))
        })
        .collect()
}

impl DiagramView {
    #[cfg(test)]
    pub(crate) fn set_chat_opener(&mut self, opener: std::rc::Rc<dyn ChatOpener>) {
        self.running.opener = opener;
    }

    /// Whether the buttons can be used: agent chat has told the view which agents are enabled.
    pub(crate) fn can_open_node_chats(&self) -> bool {
        !self.editing.agents.is_empty()
    }

    /// The task text "Assign to agent" hands over for node `id`, with the summaries of the tasks
    /// before it that finished in the run shown; `None` when there is no such node.
    pub(crate) fn node_task_text(&self, id: &str, cx: &App) -> Option<String> {
        let brief = brief_for_node(&self.diagram, id)?;
        let summaries = self
            .run_handle()
            .map(|handle| finished_upstream_summaries(handle.run(cx), &brief))
            .unwrap_or_default();
        Some(render_task(&brief, &summaries))
    }

    /// The agent and prompt of a `kind` chat about node `id`; `None` when there is no such node.
    fn node_chat_request(
        &self,
        id: &str,
        kind: NodeChat,
        cx: &App,
    ) -> Option<(Option<String>, String)> {
        let node = self.diagram.nodes.iter().find(|node| node.id == id)?;
        let prompt = match kind {
            NodeChat::Assign => self.node_task_text(id, cx)?,
            NodeChat::Explain => explain_prompt(&self.diagram, id)?,
        };
        Some((node.agent.clone(), prompt))
    }

    /// Opens a `kind` chat about node `id`. The prompt is made when the chat opens, from the
    /// diagram as it is then: a node removed in the meantime opens nothing.
    pub(crate) fn open_chat_about_node(
        &mut self,
        id: &str,
        kind: NodeChat,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_open_node_chats() {
            return;
        }
        let Some(workspace) = self.workspace.clone() else {
            return;
        };
        let opener = self.running.opener.clone();
        let view = cx.entity().downgrade();
        let id = id.to_string();
        // Deferred: opening a chat adds or activates items in the workspace, which would update
        // this view while it is still being updated.
        window.defer(cx, move |window, cx| {
            let Some((agent, prompt)) = view
                .read_with(cx, |view, cx| view.node_chat_request(&id, kind, cx))
                .ok()
                .flatten()
            else {
                return;
            };
            workspace
                .update(cx, |workspace, cx| {
                    opener.open(workspace, agent.as_deref(), prompt, window, cx)
                })
                .ok();
        });
    }

    /// The "Assign to agent" and "Explain" buttons of node `id` in the inspector.
    pub(crate) fn render_node_chat_buttons(&self, id: &str, cx: &mut Context<Self>) -> Div {
        let disabled = !self.can_open_node_chats();
        let button = |kind: NodeChat, cx: &mut Context<Self>| {
            let (name, label, icon) = match kind {
                NodeChat::Assign => (
                    "diagram-inspector-assign",
                    t!("Assign to agent"),
                    IconName::AgentBot,
                ),
                NodeChat::Explain => ("diagram-inspector-explain", t!("Explain"), IconName::CircleHelp),
            };
            let id = id.to_string();
            div().debug_selector(move || name.into()).child(
                Button::new(name, label)
                    .label_size(LabelSize::Small)
                    .size(ButtonSize::Compact)
                    .start_icon(Icon::new(icon).size(IconSize::Small))
                    .disabled(disabled)
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.open_chat_about_node(&id, kind, window, cx)
                    })),
            )
        };
        h_flex()
            .flex_wrap()
            .gap(px(INSPECTOR_BUTTON_GAP))
            .child(button(NodeChat::Assign, cx))
            .child(button(NodeChat::Explain, cx))
    }
}

/// Space between the inspector's chat buttons.
const INSPECTOR_BUTTON_GAP: f32 = crate::style::INSPECTOR_PADDING / 2.;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::tests::{init, saved};
    use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};
    use orchestrator::{Diagram, TaskResult};
    use std::{cell::RefCell, rc::Rc};

    /// Records the chats it is asked to open and opens none.
    #[derive(Default)]
    struct FakeOpener {
        opened: RefCell<Vec<(Option<String>, String)>>,
    }

    impl ChatOpener for FakeOpener {
        fn open(
            &self,
            _: &mut Workspace,
            agent: Option<&str>,
            prompt: String,
            _: &mut Window,
            _: &mut Context<Workspace>,
        ) -> bool {
            self.opened
                .borrow_mut()
                .push((agent.map(str::to_string), prompt));
            true
        }
    }

    /// "plan" and "check" before "build", and "docs" on its own; every node has a prompt, and
    /// "build" runs on codex.
    fn release() -> Diagram {
        let mut diagram = Diagram::new("Release");
        let plan = diagram.add_node("Plan", 0., 0.);
        let check = diagram.add_node("Check", 0., 200.);
        let build = diagram.add_node("Build", 400., 100.);
        diagram.add_node("Docs", 400., 300.);
        diagram.connect(&plan, &build).unwrap();
        diagram.connect(&check, &build).unwrap();
        for node in &mut diagram.nodes {
            node.prompt = format!("do {}", node.id);
        }
        diagram.nodes[2].agent = Some("codex".into());
        diagram
    }

    /// `diagram` open in a tab of a real workspace, opening chats through `opener`, with the
    /// agents claude and codex enabled.
    async fn open_in_workspace(
        diagram: Diagram,
        opener: Rc<FakeOpener>,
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
                view.set_chat_opener(opener);
                view.set_agents(vec!["claude".into(), "codex".into()], cx);
                view
            });
            workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx);
            view
        });
        cx.run_until_parked();
        (view, directory, cx)
    }

    fn select(view: &Entity<DiagramView>, id: &str, cx: &mut VisualTestContext) {
        let selection = Some(crate::Selection::Node(id.to_string()));
        view.update(cx, |view, cx| view.select(selection, cx));
        cx.run_until_parked();
    }

    fn click(selector: &'static str, cx: &mut VisualTestContext) {
        let button = cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} is drawn"));
        cx.simulate_click(button.center(), Modifiers::none());
        cx.run_until_parked();
    }

    #[gpui::test]
    async fn the_assign_button_opens_a_chat_with_the_task_text_filled_in_but_not_sent(
        cx: &mut TestAppContext,
    ) {
        let diagram = release();
        let brief = brief_for_node(&diagram, "build").unwrap();
        let opener = Rc::new(FakeOpener::default());
        let (view, _directory, cx) = open_in_workspace(diagram, opener.clone(), cx).await;
        select(&view, "build", cx);
        // The buttons are beside the "Prompt" label, above its field.
        let prompt = cx.debug_bounds("diagram-inspector-prompt").unwrap();
        for button in ["diagram-inspector-assign", "diagram-inspector-explain"] {
            let bounds = cx.debug_bounds(button).unwrap();
            assert!(bounds.bottom() <= prompt.top(), "{button} {bounds:?} above {prompt:?}");
        }

        click("diagram-inspector-assign", cx);

        // The opener fills the composer of a new chat and sends nothing; agent chat's own tests
        // check that of `open_chat_with_prompt`.
        assert_eq!(
            *opener.opened.borrow(),
            [(Some("codex".to_string()), render_task(&brief, &[]))],
            "the node's agent, with its task text and no results: nothing has run"
        );
        assert!(
            view.read_with(cx, |view, _| view.run_handle().is_none()),
            "nothing is run"
        );
    }

    #[gpui::test]
    async fn the_explain_button_opens_a_chat_with_the_explain_prompt(cx: &mut TestAppContext) {
        let diagram = release();
        let expected = explain_prompt(&diagram, "plan").unwrap();
        let opener = Rc::new(FakeOpener::default());
        let (view, _directory, cx) = open_in_workspace(diagram, opener.clone(), cx).await;
        select(&view, "plan", cx);

        click("diagram-inspector-explain", cx);

        assert_eq!(
            *opener.opened.borrow(),
            [(None, expected)],
            "a node without an agent uses the default one"
        );
    }

    #[gpui::test]
    async fn the_task_text_for_a_node_includes_summaries_of_finished_upstream_tasks_when_a_run_exists(
        cx: &mut TestAppContext,
    ) {
        let mut diagram = release();
        // A third task before "build", which fails after leaving a result.
        let lint = diagram.add_node("Lint", 0., 400.);
        diagram.nodes.last_mut().unwrap().prompt = "do lint".into();
        diagram.connect(&lint, "build").unwrap();
        let brief = brief_for_node(&diagram, "build").unwrap();
        assert_eq!(brief.upstream, ["plan", "check", lint.as_str()]);
        init(cx);
        let (_directory, store) = saved(&diagram);
        let workflow = diagram.to_workflow().unwrap();
        let (view, cx) = cx.add_window_view(|_, cx| DiagramView::new(diagram, store, cx));
        let text = |cx: &mut VisualTestContext| {
            view.read_with(cx, |view, cx| view.node_task_text("build", cx))
                .unwrap()
        };
        assert_eq!(text(cx), render_task(&brief, &[]), "no run, no results");

        let result = |summary: &str| {
            Some(TaskResult {
                commit: "abc123".into(),
                summary: summary.into(),
                ..Default::default()
            })
        };
        let mut run = Run::new(workflow).unwrap();
        for (id, status, summary) in [
            ("plan", Status::Done, Some("The plan is in PLAN.md.")),
            ("check", Status::Done, None),
            (lint.as_str(), Status::Failed, Some("Lint half done.")),
            ("docs", Status::Done, Some("Docs written.")),
        ] {
            let state = run.states.get_mut(id).unwrap();
            state.status = status;
            state.result = summary.and_then(result);
        }
        view.update(cx, |view, cx| {
            view.show_run(agent_chat::RunHandle::from_saved(run), cx)
        });

        let text = text(cx);
        assert_eq!(
            text,
            render_task(
                &brief,
                &[
                    ("plan".into(), "The plan is in PLAN.md.".into()),
                    ("check".into(), String::new()),
                ]
            )
        );
        assert!(text.contains("The plan is in PLAN.md."));
        assert!(text.contains("The task finished without a summary."));
        assert!(
            !text.contains("Lint half done."),
            "a task that did not finish is left out"
        );
        assert!(
            !text.contains("Docs written."),
            "a task that is not before this one is left out"
        );
    }

    #[gpui::test]
    async fn the_buttons_are_disabled_when_no_agent_is_enabled(cx: &mut TestAppContext) {
        let opener = Rc::new(FakeOpener::default());
        let (view, _directory, cx) = open_in_workspace(release(), opener.clone(), cx).await;
        view.update(cx, |view, cx| view.set_agents(Vec::new(), cx));
        select(&view, "plan", cx);

        click("diagram-inspector-assign", cx);
        click("diagram-inspector-explain", cx);
        assert!(
            opener.opened.borrow().is_empty(),
            "disabled buttons do nothing"
        );

        view.update(cx, |view, cx| view.set_agents(vec!["claude".into()], cx));
        cx.run_until_parked();
        click("diagram-inspector-explain", cx);
        assert_eq!(opener.opened.borrow().len(), 1, "enabled again");
    }

    #[gpui::test]
    async fn a_node_removed_before_its_chat_opens_opens_nothing(cx: &mut TestAppContext) {
        let opener = Rc::new(FakeOpener::default());
        let (view, _directory, cx) = open_in_workspace(release(), opener.clone(), cx).await;
        select(&view, "plan", cx);

        view.update_in(cx, |view, window, cx| {
            view.open_chat_about_node("plan", NodeChat::Assign, window, cx);
            view.open_chat_about_node("check", NodeChat::Explain, window, cx);
            view.delete_node("plan", cx);
        });
        cx.run_until_parked();

        let opened = opener.opened.borrow();
        assert_eq!(opened.len(), 1, "only the node still there: {opened:?}");
        assert!(opened[0].1.contains("`check`"));
    }
}
