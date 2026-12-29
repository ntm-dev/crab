//! A chat drawn as a diagram while it works, in a tab of its own: the chat's agent is a node,
//! each subagent it starts another one with an arrow from the agent it works for, and the node
//! picked shows in the sidebar what it did (see [`crate::activity`]). It is only looked at:
//! nothing on it can be moved or changed, and it is not one of the saved diagrams.

use crate::{
    activity::{ActivityPanel, AgentPicked, Scope, state_label, state_mark},
    chrome,
    edge_paths::{EdgePathCache, auto_place, edge_shapes},
    geometry::{Point, Rect, Size, fit, node_at, zoom_at},
    history::text_box_up_to,
    interaction::{Pan, pinch_zoom_factor, scroll_zoom_factor, scrolled},
    results::format_duration,
    run::{NodeRun, context_label},
    style::{CONTROL_SEPARATOR_WIDTH, INSPECTOR_PADDING, Palette, SIDEBAR_WIDTH},
    view::{
        Motion, NodeBadge, NodeCard, NodeStatus, node_cards, paint_dots, paint_edges,
        paint_running_borders, render_card, render_controls,
    },
};
use agent_chat::{ActivityFeed, AgentActivity, AgentState, OpenChatLive, ToolStatus};
use gpui::{
    Bounds, CursorStyle, DispatchPhase, Entity, EventEmitter, FocusHandle, Focusable, Hsla,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PinchEvent, Pixels, ScrollHandle,
    ScrollWheelEvent, Subscription, WeakEntity, canvas,
};
use i18n::t;
use orchestrator::{Diagram, Edge, Node};
use std::{cell::Cell, rc::Rc};
use ui::prelude::*;
use workspace::{
    Workspace,
    item::{Item, ItemEvent},
};

/// The node of the chat's own agent; the others go by the tool call that started them.
const ROOT: &str = "chat";
/// The tallest an agent's request gets before it scrolls, in pixels: its steps matter more.
const TASK_MAX_HEIGHT: f32 = 110.;
/// How far the ring of the picked node is from its card, in pixels.
const PICKED_RING_GAP: f32 = 4.;

/// Opens the live view of the chat `action` names, or shows the one open already.
pub(crate) fn open(
    workspace: &mut Workspace,
    action: &OpenChatLive,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let open = workspace
        .items_of_type::<ChatLiveView>(cx)
        .find(|view| view.read(cx).feed.read(cx).chat() == action.chat);
    if let Some(view) = open {
        workspace.activate_item(&view, true, true, window, cx);
        return;
    }
    let handle = workspace.weak_handle();
    let languages = workspace.app_state().languages.clone();
    let Some(feed) = agent_chat::chat_activity(languages, &action.chat, cx) else {
        return;
    };
    let view = cx.new(|cx| ChatLiveView::new(feed, handle, cx));
    workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx);
}

pub(crate) struct ChatLiveView {
    feed: Entity<ActivityFeed>,
    /// The agents as nodes. Built from the feed, never saved.
    diagram: Diagram,
    panel: Entity<ActivityPanel>,
    selected: String,
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    pan: Option<Pan>,
    /// Whether the viewport was moved by hand: until then every agent is kept in sight.
    moved: bool,
    bounds: Rc<Cell<Bounds<Pixels>>>,
    edge_paths: EdgePathCache,
    sidebar_scroll: ScrollHandle,
    task_scroll: ScrollHandle,
    _changes: Subscription,
    _picks: Subscription,
}

fn node_id(agent: &AgentActivity) -> String {
    agent
        .id
        .as_ref()
        .map_or_else(|| ROOT.to_string(), ToString::to_string)
}

/// What an agent is doing, under its name: the tool it is using, else what it was asked.
pub(crate) fn activity_line(agent: &AgentActivity) -> String {
    let step = match agent.state {
        AgentState::Working => agent
            .steps
            .iter()
            .rfind(|step| step.status == ToolStatus::Running)
            .or(agent.steps.last()),
        _ => None,
    };
    match step {
        Some(step) => format!("{} {}", step.label, step.detail),
        None => agent.task.to_string(),
    }
}

pub(crate) fn node_run(agent: &AgentActivity) -> NodeRun {
    let status = match agent.state {
        AgentState::Working => NodeStatus::Running,
        AgentState::Waiting => NodeStatus::Ready,
        AgentState::Done => NodeStatus::Done,
        AgentState::Failed => NodeStatus::Failed,
        AgentState::Stopped => NodeStatus::Blocked,
    };
    let mut badges = Vec::new();
    // A mark in the corner says it for the two others.
    if let Some(color) = match agent.state {
        AgentState::Working => Some(Color::Info),
        AgentState::Waiting => Some(Color::Warning),
        AgentState::Stopped => Some(Color::Muted),
        AgentState::Done | AgentState::Failed => None,
    } {
        badges.push(NodeBadge {
            label: state_label(agent.state),
            color,
        });
    }
    if !agent.steps.is_empty() {
        badges.push(NodeBadge {
            label: t!("{count} steps", count = agent.steps.len()),
            color: Color::Muted,
        });
    }
    if let Some(tokens) = agent.tokens {
        badges.push(NodeBadge {
            label: context_label(tokens),
            color: Color::Muted,
        });
    }
    NodeRun { status, badges }
}

/// The ring around the card at `bounds` of the agent picked: the border of the card says how the
/// agent is doing.
pub(crate) fn picked_ring(bounds: &Rect, palette: &Palette) -> Div {
    div()
        .absolute()
        .left(px(bounds.origin.x - PICKED_RING_GAP))
        .top(px(bounds.origin.y - PICKED_RING_GAP))
        .w(px(bounds.size.width + 2. * PICKED_RING_GAP))
        .h(px(bounds.size.height + 2. * PICKED_RING_GAP))
        .rounded_md()
        .border_1()
        .border_color(palette.edge_selected)
}

/// What `agent` is, was asked and, in `panel`, did, for a sidebar.
pub(crate) fn render_agent(
    agent: &AgentActivity,
    open_chat: Button,
    panel: &Entity<ActivityPanel>,
    task_scroll: &ScrollHandle,
    palette: &Palette,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let mut about = vec![state_label(agent.state).to_string()];
    about.extend(agent.model.as_ref().map(ToString::to_string));
    // A chat is come back to over days: only a subagent's length says how long it worked.
    if agent.id.is_some()
        && let (Some(started_at), Some(ended_at)) = (agent.started_at, agent.ended_at)
    {
        about.push(format_duration(ended_at.saturating_sub(started_at)));
    }
    about.extend(agent.tokens.map(|tokens| context_label(tokens).to_string()));
    let open_chat = div().debug_selector(|| "chat-live-open-chat".into()).child(
        open_chat
            .label_size(LabelSize::Small)
            .size(ButtonSize::Compact)
            .start_icon(Icon::new(IconName::Chat).size(IconSize::Small)),
    );
    let task = (!agent.task.is_empty()).then(|| {
        v_flex()
            .gap(px(INSPECTOR_PADDING / 2.))
            .child(
                Label::new(t!("Request"))
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .child(text_box_up_to(
                TASK_MAX_HEIGHT,
                "chat-live-task",
                task_scroll,
                Label::new(agent.task.clone()).size(LabelSize::Small),
                palette,
                window,
                cx,
            ))
    });
    v_flex()
        .p(px(INSPECTOR_PADDING))
        .gap(px(INSPECTOR_PADDING))
        .child(
            v_flex()
                .child(
                    h_flex()
                        .gap_1p5()
                        .child(state_mark(agent.state, "chat-live-agent-running", cx))
                        .child(
                            div().flex_1().min_w_0().child(
                                Label::new(agent.title.clone())
                                    .size(LabelSize::Small)
                                    .truncate(),
                            ),
                        )
                        .child(open_chat),
                )
                .child(
                    Label::new(about.join(" · "))
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                ),
        )
        .children(task)
        .child(panel.clone())
}

impl ChatLiveView {
    pub(crate) fn new(
        feed: Entity<ActivityFeed>,
        workspace: WeakEntity<Workspace>,
        cx: &mut Context<Self>,
    ) -> Self {
        let panel = cx.new(|cx| {
            ActivityPanel::new(
                feed.clone(),
                Scope::Agent(None),
                false,
                workspace.clone(),
                cx,
            )
        });
        let mut view = Self {
            _changes: cx.observe(&feed, |view, _, cx| {
                view.sync_nodes(cx);
                cx.emit(ItemEvent::UpdateTab);
                cx.notify();
            }),
            _picks: cx.subscribe(&panel, |view, _, AgentPicked(id), cx| {
                view.select(id.to_string(), cx)
            }),
            feed,
            diagram: Diagram::new(""),
            panel,
            selected: ROOT.to_string(),
            workspace,
            focus_handle: cx.focus_handle(),
            pan: None,
            moved: false,
            bounds: Rc::default(),
            edge_paths: EdgePathCache::default(),
            sidebar_scroll: ScrollHandle::new(),
            task_scroll: ScrollHandle::new(),
        };
        view.sync_nodes(cx);
        view
    }

    /// Makes the nodes and arrows those of the chat's agents, placing them again only when
    /// there are others than before.
    fn sync_nodes(&mut self, cx: &App) {
        let agents = self.feed.read(cx).agents().clone();
        let nodes: Vec<Node> = agents
            .iter()
            .map(|agent| Node {
                id: node_id(agent),
                title: agent.title.to_string(),
                prompt: activity_line(agent),
                agent: None,
                x: 0.,
                y: 0.,
                color: None,
                background: None,
                icon: None,
                width: None,
                height: None,
                settings: Default::default(),
                coordinator: false,
                integrator: false,
                start: None,
            })
            .collect();
        let edges: Vec<Edge> = agents
            .iter()
            .filter_map(|agent| {
                Some(Edge {
                    from: node_id(agents.get(agent.parent?)?),
                    to: node_id(agent),
                    from_side: None,
                    to_side: None,
                    kind: Default::default(),
                    wait_minutes: None,
                })
            })
            .collect();
        let known = &mut self.diagram.nodes;
        let same = self.diagram.edges == edges
            && known.len() == nodes.len()
            && known.iter().zip(&nodes).all(|(old, new)| old.id == new.id);
        if same {
            for (old, new) in known.iter_mut().zip(nodes) {
                old.title = new.title;
                old.prompt = new.prompt;
            }
            return;
        }
        self.diagram.nodes = nodes;
        self.diagram.edges = edges;
        auto_place(&mut self.diagram);
    }

    fn select(&mut self, id: String, cx: &mut Context<Self>) {
        if self.selected == id {
            return;
        }
        let scope = Scope::Agent((id != ROOT).then(|| SharedString::from(id.clone())));
        self.selected = id;
        self.panel.update(cx, |panel, cx| panel.set_scope(scope, cx));
        self.sidebar_scroll.set_offset(Default::default());
        self.task_scroll.set_offset(Default::default());
        cx.notify();
    }

    fn local(&self, position: gpui::Point<Pixels>) -> Point {
        let origin = self.bounds.get().origin;
        Point {
            x: f32::from(position.x - origin.x),
            y: f32::from(position.y - origin.y),
        }
    }

    fn set_viewport(&mut self, viewport: orchestrator::Viewport, cx: &mut Context<Self>) {
        self.moved = true;
        self.diagram.viewport = viewport;
        cx.notify();
    }

    fn zoom_by(&mut self, factor: f32, cx: &mut Context<Self>) {
        let size = self.bounds.get().size;
        let middle = Point {
            x: f32::from(size.width) / 2.,
            y: f32::from(size.height) / 2.,
        };
        self.set_viewport(zoom_at(&self.diagram.viewport, middle, factor), cx);
    }

    fn keep_all_in_sight(&mut self, cx: &mut Context<Self>) {
        self.moved = false;
        cx.notify();
    }

    fn press(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle, cx);
        self.pan = Some(Pan::new(self.local(event.position), self.diagram.viewport));
        cx.notify();
    }

    fn drag(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let at = self.local(event.position);
        if let Some(viewport) = self.pan.as_mut().and_then(|pan| pan.moved_to(at)) {
            self.set_viewport(viewport, cx);
        }
    }

    fn release(&mut self, position: gpui::Point<Pixels>, cx: &mut Context<Self>) {
        let Some(pan) = self.pan.take() else {
            return;
        };
        if pan.is_click()
            && let Some(id) = node_at(&self.diagram, &self.diagram.viewport, self.local(position))
        {
            self.select(id, cx);
        }
        cx.notify();
    }

    fn scroll(&mut self, event: &ScrollWheelEvent, window: &mut Window, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(window.line_height());
        let delta = Point {
            x: f32::from(delta.x),
            y: f32::from(delta.y),
        };
        let viewport = &self.diagram.viewport;
        let viewport = if event.modifiers.secondary() {
            zoom_at(
                viewport,
                self.local(event.position),
                scroll_zoom_factor(delta.y),
            )
        } else {
            scrolled(viewport, delta)
        };
        self.set_viewport(viewport, cx);
        cx.stop_propagation();
    }

    fn pinch(&mut self, event: &PinchEvent, cx: &mut Context<Self>) {
        let viewport = zoom_at(
            &self.diagram.viewport,
            self.local(event.position),
            pinch_zoom_factor(event.delta),
        );
        self.set_viewport(viewport, cx);
        cx.stop_propagation();
    }

    fn render_canvas(&mut self, palette: Palette, cx: &mut Context<Self>) -> Div {
        let agents = self.feed.read(cx).agents().clone();
        let area = self.bounds.get().size;
        if !self.moved {
            self.diagram.viewport = fit(
                &self.diagram.nodes,
                Size {
                    width: f32::from(area.width),
                    height: f32::from(area.height),
                },
            );
        }
        let view = self.diagram.viewport;
        let paths = self.edge_paths.paths(&self.diagram);
        let agent_of = |id: &str| agents.iter().find(|agent| node_id(agent) == id);
        let is_working =
            |id: &str| agent_of(id).is_some_and(|agent| agent.state == AgentState::Working);
        let edges = edge_shapes(
            &paths,
            &view,
            None,
            &|edge| is_working(&edge.to),
            &|_| false,
            &|_| None,
        );
        let cards = node_cards(&self.diagram, &view);
        let running: Vec<(Rect, Option<Hsla>)> = cards
            .iter()
            .filter(|card| is_working(&card.id))
            .map(|card| (card.bounds, None))
            .collect();
        let animating = !running.is_empty() && !cx.reduce_motion();
        let glowing = if animating { running.clone() } else { Vec::new() };
        let drawn_at = self.bounds.clone();
        let measured = cx.entity().downgrade();
        let this = measured.clone();
        let background = canvas(
            move |bounds, window, cx| {
                if drawn_at.replace(bounds).size != bounds.size {
                    // What fits is known only now, and this frame is drawn already.
                    window.defer(cx, move |_, cx| {
                        measured.update(cx, |_, cx| cx.notify()).ok();
                    });
                }
            },
            move |bounds, _, window, _| {
                paint_dots(bounds, &view, palette.dot, window);
                paint_edges(
                    bounds,
                    &edges,
                    &glowing,
                    None,
                    view.zoom,
                    &palette,
                    Motion::now(animating),
                    window,
                );
                if animating {
                    window.request_animation_frame();
                }
                // A pan follows the pointer and ends on release even outside the view.
                let moving = this.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble {
                        moving.update(cx, |view, cx| view.drag(event, cx)).ok();
                    }
                });
                window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble && event.button == MouseButton::Left {
                        this.update(cx, |view, cx| view.release(event.position, cx))
                            .ok();
                    }
                });
            },
        )
        .size_full();
        let borders = canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                paint_running_borders(bounds, &running, view.zoom, animating, &palette, window)
            },
        )
        .absolute()
        .size_full();
        let ring = cards
            .iter()
            .find(|card| card.id == self.selected)
            .map(|card| picked_ring(&card.bounds, &palette));
        let dragging = self.pan.is_some_and(|pan| !pan.is_click());
        let cards: Vec<Div> = cards
            .into_iter()
            .filter_map(|card| {
                let agent = agent_of(&card.id)?;
                let card = NodeCard {
                    icon: Some(agent.icon),
                    ..card
                };
                let selected = self.selected == card.id;
                let run = node_run(agent);
                Some(
                    render_card(&card, view.zoom, selected, Some(&run), &palette, cx).cursor(
                        if dragging {
                            CursorStyle::ClosedHand
                        } else {
                            CursorStyle::PointingHand
                        },
                    ),
                )
            })
            .collect();
        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .relative()
            .overflow_hidden()
            .bg(palette.background)
            .on_mouse_down(MouseButton::Left, cx.listener(Self::press))
            .on_scroll_wheel(cx.listener(Self::scroll))
            .on_pinch(cx.listener(|view, event, _, cx| view.pinch(event, cx)))
            .child(
                div()
                    .debug_selector(|| "chat-live-canvas".into())
                    .absolute()
                    .size_full()
                    .child(background),
            )
            .children(ring)
            .children(cards)
            .child(borders)
            .child(render_controls(
                &palette,
                Self::zoom_by,
                Self::keep_all_in_sight,
                cx,
            ))
    }

    /// What the picked agent is, was asked and did.
    fn render_sidebar(
        &self,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let agents = self.feed.read(cx).agents().clone();
        let agent = agents
            .iter()
            .find(|agent| node_id(agent) == self.selected)
            .or(agents.first())?;
        let chat = self.feed.read(cx).chat().to_string();
        let open_chat = Button::new("chat-live-open-chat", t!("Open chat")).on_click(cx.listener(
            move |view, _, window, cx| {
                let chat = chat.clone();
                view.workspace
                    .update(cx, |workspace, cx| {
                        agent_chat::open_chat_by_id(workspace, &chat, window, cx)
                    })
                    .ok();
            },
        ));
        let content = render_agent(
            agent,
            open_chat,
            &self.panel,
            &self.task_scroll,
            palette,
            window,
            cx,
        )
        .id("chat-live-sidebar-body")
        .pr(px(crate::toolbar::SIDEBAR_SCROLL_ROOM));
        Some(
            v_flex()
                .debug_selector(|| "chat-live-sidebar".into())
                .flex_none()
                .w(px(SIDEBAR_WIDTH))
                .h_full()
                .bg(palette.controls_background)
                .border_l(px(CONTROL_SEPARATOR_WIDTH))
                .border_color(palette.controls_separator)
                .child(chrome::scrolled(
                    "chat-live-sidebar-scrollbar",
                    content,
                    &self.sidebar_scroll,
                    window,
                    cx,
                )),
        )
    }
}

impl Render for ChatLiveView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::from_theme(cx);
        let root = div()
            .key_context("ChatLiveView")
            .track_focus(&self.focus_handle)
            .flex()
            .size_full()
            .bg(palette.background);
        if self.diagram.nodes.is_empty() {
            let feed = self.feed.read(cx);
            let message = if feed.is_reading() {
                t!("Reading what the chat did…")
            } else {
                t!("The chat was deleted, so what it did is gone too.")
            };
            return root
                .items_center()
                .justify_center()
                .child(Label::new(message).color(Color::Muted));
        }
        let sidebar = self.render_sidebar(&palette, window, cx);
        root.child(self.render_canvas(palette, cx)).children(sidebar)
    }
}

impl EventEmitter<ItemEvent> for ChatLiveView {}

impl Focusable for ChatLiveView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Item for ChatLiveView {
    type Event = ItemEvent;

    fn to_item_events(event: &ItemEvent, f: &mut dyn FnMut(ItemEvent)) {
        f(*event)
    }

    fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
        let title = self
            .diagram
            .nodes
            .first()
            .map(|node| node.title.clone())
            .unwrap_or_default();
        t!("Live: {title}", title = title)
    }

    fn tab_icon(&self, _: &Window, _: &App) -> Option<Icon> {
        Some(Icon::new(IconName::Eye))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        activity::tests::{agent, nested},
        view::tests::init,
    };
    use agent_chat::StepKind;
    use gpui::{Modifiers, TestAppContext, VisualTestContext, point};

    fn open_view(
        agents: Vec<AgentActivity>,
        cx: &mut TestAppContext,
    ) -> (
        Entity<ChatLiveView>,
        Entity<ActivityFeed>,
        &mut VisualTestContext,
    ) {
        init(cx);
        let feed = cx.new(|_| ActivityFeed::of_agents(agents));
        let (view, cx) = cx.add_window_view({
            let feed = feed.clone();
            move |_, cx| ChatLiveView::new(feed, WeakEntity::new_invalid(), cx)
        });
        cx.simulate_resize(gpui::size(px(1200.), px(800.)));
        cx.run_until_parked();
        (view, feed, cx)
    }

    #[gpui::test]
    async fn every_agent_is_a_node_and_a_click_shows_what_it_did(cx: &mut TestAppContext) {
        let (view, feed, cx) = open_view(nested(), cx);
        let left = |id: &'static str, cx: &mut VisualTestContext| {
            cx.debug_bounds(id).expect(id).origin.x
        };
        let chat = left("diagram-node-chat", cx);
        let outer = left("diagram-node-outer", cx);
        let inner = left("diagram-node-inner", cx);
        assert!(chat < outer && outer < inner, "each beside the one it works for");
        assert!(cx.debug_bounds("activity-step-first").is_some(), "its own steps");
        assert!(cx.debug_bounds("activity-step-deep").is_none());

        let node = cx.debug_bounds("diagram-node-inner").unwrap().center();
        cx.simulate_click(node, Modifiers::none());
        cx.run_until_parked();
        assert_eq!(view.read_with(cx, |view, _| view.selected.clone()), "inner");
        assert!(cx.debug_bounds("activity-step-deep").is_some());

        // The list of subagents picks nodes too.
        let node = cx.debug_bounds("diagram-node-chat").unwrap().center();
        cx.simulate_click(node, Modifiers::none());
        cx.run_until_parked();
        let tab = cx.debug_bounds("activity-tab-agents").unwrap().center();
        cx.simulate_click(tab, Modifiers::none());
        cx.run_until_parked();
        let row = cx.debug_bounds("activity-agent-outer").unwrap().center();
        cx.simulate_click(row, Modifiers::none());
        cx.run_until_parked();
        assert_eq!(view.read_with(cx, |view, _| view.selected.clone()), "outer");

        // A new agent gets a node, and everything stays in sight.
        feed.update(cx, |feed, cx| {
            let mut agents = nested();
            agents.push(agent(Some("late"), Some(0), Vec::new()));
            feed.set_agents(agents, cx)
        });
        cx.run_until_parked();
        let canvas = cx.debug_bounds("chat-live-canvas").unwrap();
        for id in ["chat", "outer", "inner", "late"] {
            let selector: &'static str = Box::leak(format!("diagram-node-{id}").into_boxed_str());
            let card = cx.debug_bounds(selector).expect(id);
            assert!(canvas.contains(&card.origin) && canvas.contains(&card.bottom_right()));
        }
    }

    #[gpui::test]
    async fn a_view_moved_by_hand_stays_where_it_was_put(cx: &mut TestAppContext) {
        let (view, feed, cx) = open_view(nested(), cx);
        let from = cx.debug_bounds("chat-live-canvas").unwrap().origin + point(px(20.), px(20.));
        cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(
            from + point(px(90.), px(40.)),
            MouseButton::Left,
            Modifiers::none(),
        );
        cx.simulate_mouse_up(
            from + point(px(90.), px(40.)),
            MouseButton::Left,
            Modifiers::none(),
        );
        cx.run_until_parked();
        let moved = view.read_with(cx, |view, _| view.diagram.viewport);
        feed.update(cx, |feed, cx| {
            let mut agents = nested();
            agents.push(agent(Some("late"), Some(0), Vec::new()));
            feed.set_agents(agents, cx)
        });
        cx.run_until_parked();
        assert_eq!(view.read_with(cx, |view, _| view.diagram.viewport), moved);
        let fit = cx.debug_bounds("diagram-fit").unwrap().center();
        cx.simulate_click(fit, Modifiers::none());
        cx.run_until_parked();
        assert_ne!(view.read_with(cx, |view, _| view.diagram.viewport), moved);
    }

    #[test]
    fn a_working_agent_says_what_it_is_doing() {
        let mut agents = nested();
        assert_eq!(activity_line(&agents[0]), "task");
        agents[0].state = AgentState::Working;
        assert_eq!(activity_line(&agents[0]), "Tool last");
        agents[0].steps[0].status = ToolStatus::Running;
        assert_eq!(activity_line(&agents[0]), "Tool first");
        assert_eq!(agents[0].steps[0].kind, StepKind::Mcp);
    }
}
