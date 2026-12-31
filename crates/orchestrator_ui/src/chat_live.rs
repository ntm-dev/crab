//! A chat drawn as a diagram while it works, in a tab of its own: the chat's agent is a node,
//! each subagent it starts another one with an arrow from the agent it works for, and the node
//! picked shows in the sidebar what it did (see [`crate::activity`]). It is only looked at:
//! nothing on it can be moved or changed, and it is not one of the saved diagrams.

use crate::{
    activity::{ActivityPanel, AgentPicked, Scope, state_icon, state_label},
    chrome,
    edge_paths::{EdgePathCache, auto_place, edge_shapes},
    follow::framing,
    geometry::{Point, Rect, Size, bounds_of_rects, fit, node_at, node_rect, zoom_at},
    history::text_box_up_to,
    interaction::{Pan, pinch_zoom_factor, scroll_zoom_factor, scrolled},
    minimap::{MapNode, MinimapState, MinimapView},
    results::format_duration,
    run::{NodeRun, context_label},
    style::{
        CONTROL_SEPARATOR_WIDTH, CONTROLS_MARGIN, INSPECTOR_PADDING, NodeText, Palette,
    },
    toolbar::{
        SIDEBAR_SCROLL_ROOM, Sidebar, fit_view_button, follow_button, sidebar_grip, toolbar_box,
    },
    view::{
        Motion, NodeBadge, NodeCard, NodeStatus, node_cards, paint_dots, paint_edges,
        paint_running_borders, render_card, render_card_badges, render_controls,
    },
};
use agent_chat::{ActivityFeed, AgentActivity, AgentState, OpenChatLive, ToolStatus};
use gpui::{
    AnyView, Bounds, CursorStyle, DispatchPhase, Entity, EventEmitter, FocusHandle, Focusable, Hsla,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PinchEvent, Pixels, ScrollHandle,
    ScrollWheelEvent, Subscription, Task, WeakEntity, canvas,
};
use i18n::t;
use language::LanguageRegistry;
use orchestrator::{Diagram, Edge, Node};
use std::{cell::Cell, rc::Rc, sync::Arc};
use ui::{LoadingBar, prelude::*};
use util::truncate_and_trailoff;
use workspace::{
    ItemNavHistory, Workspace, WorkspaceId,
    item::{Item, ItemEvent},
};

/// How much of the chat's title its tab shows; the tooltip has all of it.
const TAB_TITLE_CHARS: usize = 28;

/// The node of the chat's own agent; the others go by the tool call that started them.
const ROOT: &str = "chat";
/// The tallest an agent's request gets before it scrolls, in pixels: its steps matter more.
const TASK_MAX_HEIGHT: f32 = 110.;
/// How much of the selection's color is in the background of the picked node.
const PICKED_TINT: f32 = 0.18;

/// Opens the live view of the chat `action` names, or shows the one open already.
pub(crate) fn open(
    workspace: &mut Workspace,
    action: &OpenChatLive,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let open = workspace.find_item_in_windows::<ChatLiveView>(cx, |view, cx| {
        view.feed.read(cx).chat() == action.chat
    });
    if let Some(view) = open {
        workspace.activate_item_in_windows(&view, window, cx);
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
    nav_history: Option<ItemNavHistory>,
    focus_handle: FocusHandle,
    pan: Option<Pan>,
    /// Whether the viewport was moved by hand: until then every agent is kept in sight.
    moved: bool,
    /// Whether the view goes to the agents at work each time another one starts.
    following: bool,
    /// The agents at work the view last went to.
    followed: Vec<String>,
    minimap: MinimapState,
    bounds: Rc<Cell<Bounds<Pixels>>>,
    edge_paths: EdgePathCache,
    sidebar: Sidebar,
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

/// The background of the card of the agent picked: its border says how the agent is doing.
pub(crate) fn picked_background(palette: &Palette) -> Hsla {
    palette
        .node_background
        .blend(palette.edge_selected.opacity(PICKED_TINT))
}

/// What a chat did, for the side of the chat itself (see [`agent_chat::ChatDetails`]): that of
/// its own agent, or of the subagent picked in the list of them.
struct ChatDetailsView {
    feed: Entity<ActivityFeed>,
    panel: Entity<ActivityPanel>,
    /// The tool call that started the subagent shown; `None` for the chat's own agent.
    picked: Option<SharedString>,
    scroll: ScrollHandle,
    task_scroll: ScrollHandle,
    _changes: Subscription,
    _picks: Subscription,
}

pub(crate) fn chat_details(
    languages: Arc<LanguageRegistry>,
    chat: &str,
    workspace: WeakEntity<Workspace>,
    cx: &mut App,
) -> Option<AnyView> {
    let feed = agent_chat::chat_activity(languages, chat, cx)?;
    Some(cx.new(|cx| ChatDetailsView::new(feed, workspace, cx)).into())
}

impl ChatDetailsView {
    fn new(
        feed: Entity<ActivityFeed>,
        workspace: WeakEntity<Workspace>,
        cx: &mut Context<Self>,
    ) -> Self {
        let panel = cx.new(|cx| {
            ActivityPanel::new(feed.clone(), Scope::Agent(None), false, workspace, cx)
        });
        Self {
            _changes: cx.observe(&feed, |_, _, cx| cx.notify()),
            _picks: cx.subscribe(&panel, |view, _, AgentPicked(id), cx| {
                view.pick(Some(id.clone()), cx)
            }),
            feed,
            panel,
            picked: None,
            scroll: ScrollHandle::new(),
            task_scroll: ScrollHandle::new(),
        }
    }

    fn pick(&mut self, agent: Option<SharedString>, cx: &mut Context<Self>) {
        self.panel.update(cx, |panel, cx| {
            panel.set_scope(Scope::Agent(agent.clone()), cx)
        });
        self.picked = agent;
        self.scroll.set_offset(Default::default());
        self.task_scroll.set_offset(Default::default());
        cx.notify();
    }
}

impl Render for ChatDetailsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::from_theme(cx);
        let root = v_flex()
            .debug_selector(|| "chat-details".into())
            .size_full()
            .bg(palette.controls_background);
        let agents = self.feed.read(cx).agents().clone();
        let agent = agents
            .iter()
            .find(|agent| agent.id == self.picked)
            .or(agents.first());
        let Some(agent) = agent else {
            // It says why there is nothing yet.
            return root.p(px(INSPECTOR_PADDING)).child(self.panel.clone());
        };
        let back = agent.id.is_some().then(|| {
            h_flex()
                .flex_none()
                .px(px(INSPECTOR_PADDING))
                .pt(px(INSPECTOR_PADDING))
                .child(
                    div().debug_selector(|| "chat-details-back".into()).child(
                        Button::new("chat-details-back", t!("Back"))
                            .label_size(LabelSize::Small)
                            .size(ButtonSize::Compact)
                            .start_icon(Icon::new(IconName::ArrowLeft).size(IconSize::Small))
                            .on_click(cx.listener(|view, _, _, cx| view.pick(None, cx))),
                    ),
                )
        });
        let content = render_agent(
            agent,
            None,
            &self.panel,
            &self.task_scroll,
            &palette,
            window,
            cx,
        );
        let content = div()
            .id("chat-details-body")
            .pr(px(SIDEBAR_SCROLL_ROOM))
            .child(content);
        root.children(back)
            .child(div().flex_1().min_h_0().child(chrome::scrolled(
                "chat-details-scrollbar",
                content,
                &self.scroll,
                window,
                cx,
            )))
    }
}

/// What `agent` is, was asked and, in `panel`, did, for a sidebar. `open_chat` opens the chat it
/// is of, where that is not in sight.
pub(crate) fn render_agent(
    agent: &AgentActivity,
    open_chat: Option<Button>,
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
    let open_chat = open_chat.map(|open_chat| {
        div().debug_selector(|| "chat-live-open-chat".into()).child(
            open_chat
                .label_size(LabelSize::Small)
                .size(ButtonSize::Compact)
                .start_icon(Icon::new(IconName::Chat).size(IconSize::Small)),
        )
    });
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
                        .child(state_icon(
                            "chat-live-agent-state",
                            agent.icon,
                            agent.state,
                            cx,
                        ))
                        .child(
                            div().flex_1().min_w_0().child(
                                Label::new(agent.title.clone())
                                    .size(LabelSize::Small)
                                    .truncate(),
                            ),
                        )
                        .children(open_chat),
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
                view.sync_follow(cx);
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
            nav_history: None,
            focus_handle: cx.focus_handle(),
            pan: None,
            moved: false,
            following: false,
            followed: Vec::new(),
            minimap: MinimapState::default(),
            bounds: Rc::default(),
            edge_paths: EdgePathCache::default(),
            sidebar: Sidebar::default(),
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
        self.sidebar.scroll.set_offset(Default::default());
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
        self.following = false;
        cx.notify();
    }

    fn toggle_follow(&mut self, cx: &mut Context<Self>) {
        self.following = !self.following;
        self.followed.clear();
        self.sync_follow(cx);
        cx.notify();
    }

    fn working_agents(&self, cx: &App) -> Vec<String> {
        self.feed
            .read(cx)
            .agents()
            .iter()
            .filter(|agent| agent.state == AgentState::Working)
            .map(node_id)
            .collect()
    }

    /// While following, moves the view to the agents at work when another one has started. One
    /// that ends leaves the view where it is, so those still at work do not jump about.
    fn sync_follow(&mut self, cx: &App) {
        if !self.following {
            return;
        }
        let working = self.working_agents(cx);
        if working.is_empty() {
            self.followed.clear();
            return;
        }
        if working.iter().all(|id| self.followed.contains(id)) {
            return;
        }
        let Some(world) = self
            .diagram
            .nodes
            .iter()
            .filter(|node| working.contains(&node.id))
            .map(node_rect)
            .reduce(|a, b| bounds_of_rects(&a, &b))
        else {
            return;
        };
        let area = self.bounds.get().size;
        self.diagram.viewport = framing(
            &self.diagram.viewport,
            &world,
            Size {
                width: f32::from(area.width),
                height: f32::from(area.height),
            },
        );
        self.moved = true;
        self.followed = working;
    }

    /// Moves the view as the user asked, which ends following while there is an agent to follow.
    fn move_by_hand(&mut self, viewport: orchestrator::Viewport, cx: &mut Context<Self>) {
        if self.following && !self.working_agents(cx).is_empty() {
            self.following = false;
        }
        self.set_viewport(viewport, cx);
    }

    fn press(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle, cx);
        self.pan = Some(Pan::new(self.local(event.position), self.diagram.viewport));
        cx.notify();
    }

    fn drag(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let at = self.local(event.position);
        if let Some(viewport) = self.pan.as_mut().and_then(|pan| pan.moved_to(at)) {
            self.move_by_hand(viewport, cx);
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
        self.move_by_hand(viewport, cx);
        cx.stop_propagation();
    }

    fn pinch(&mut self, event: &PinchEvent, cx: &mut Context<Self>) {
        let viewport = zoom_at(
            &self.diagram.viewport,
            self.local(event.position),
            pinch_zoom_factor(event.delta),
        );
        self.move_by_hand(viewport, cx);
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
        let toolbar = toolbar_box(&palette)
            .child(div().debug_selector(|| "diagram-follow".into()).child(
                follow_button(self.following, t!("Keep the agents at work in view"))
                    .on_click(cx.listener(|view, _, _, cx| view.toggle_follow(cx))),
            ))
            .child(div().debug_selector(|| "diagram-fit-view".into()).child(
                fit_view_button()
                    .on_click(cx.listener(|view, _, _, cx| view.keep_all_in_sight(cx))),
            ));
        let dragging = self.pan.is_some_and(|pan| !pan.is_click());
        let text = NodeText::of(cx);
        let mut badges = Vec::new();
        let cards: Vec<Div> = cards
            .into_iter()
            .filter_map(|card| {
                let agent = agent_of(&card.id)?;
                let card = NodeCard {
                    icon: Some(agent.icon),
                    subagent: agent.id.is_some(),
                    ..card
                };
                badges.extend(render_card_badges(&card, view.zoom, &text, &palette));
                let selected = self.selected == card.id;
                let run = node_run(agent);
                Some(
                    render_card(&card, view.zoom, selected, Some(&run), &palette, cx)
                        .when(selected, |card| card.bg(picked_background(&palette)))
                        .cursor(if dragging {
                            CursorStyle::ClosedHand
                        } else {
                            CursorStyle::PointingHand
                        }),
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
            .children(cards)
            .child(borders)
            .children(badges)
            .child(render_controls(
                &palette,
                Self::zoom_by,
                Self::keep_all_in_sight,
                cx,
            ))
            .children(self.render_minimap(&palette, cx))
            .child(
                h_flex()
                    .absolute()
                    .top(px(CONTROLS_MARGIN))
                    .left(px(CONTROLS_MARGIN))
                    .right(px(CONTROLS_MARGIN))
                    .justify_end()
                    .child(toolbar),
            )
    }

    fn resize_sidebar(&mut self, pointer: gpui::Point<Pixels>, cx: &mut Context<Self>) {
        if self.sidebar.resize_to(pointer, self.bounds.get().size.width) {
            cx.notify();
        }
    }

    fn end_sidebar_resize(&mut self, cx: &mut Context<Self>) {
        if self.sidebar.end_resize() {
            cx.notify();
        }
    }

    /// What the picked agent is, was asked and did. Its left edge can be dragged.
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
            Some(open_chat),
            &self.panel,
            &self.task_scroll,
            palette,
            window,
            cx,
        );
        // The room for the scrollbar comes on top of the content's own padding.
        let content = div()
            .id("chat-live-sidebar-body")
            .pr(px(SIDEBAR_SCROLL_ROOM))
            .child(content);
        let grip = sidebar_grip("chat-live-sidebar-resize").on_mouse_down(
            MouseButton::Left,
            cx.listener(|view, event: &MouseDownEvent, _, cx| {
                view.sidebar.start_resize(event.position);
                cx.stop_propagation();
                cx.notify();
            }),
        );
        let resizing = self.sidebar.is_resizing().then(|| {
            chrome::follow_drag(
                cx.entity().downgrade(),
                Self::resize_sidebar,
                Self::end_sidebar_resize,
            )
        });
        Some(
            v_flex()
                .debug_selector(|| "chat-live-sidebar".into())
                .relative()
                .flex_none()
                .w(px(self.sidebar.width()))
                .h_full()
                .bg(palette.controls_background)
                .border_l(px(CONTROL_SEPARATOR_WIDTH))
                .border_color(palette.controls_separator)
                .child(chrome::scrolled(
                    "chat-live-sidebar-scrollbar",
                    content,
                    &self.sidebar.scroll,
                    window,
                    cx,
                ))
                .child(grip)
                .children(resizing),
        )
    }
}

impl MinimapView for ChatLiveView {
    fn minimap(&self) -> &MinimapState {
        &self.minimap
    }

    fn minimap_mut(&mut self) -> &mut MinimapState {
        &mut self.minimap
    }

    fn map_nodes(&self) -> Vec<MapNode> {
        self.diagram
            .nodes
            .iter()
            .map(|node| MapNode {
                rect: node_rect(node),
                color: None,
                faint: false,
            })
            .collect()
    }

    fn map_viewport(&self) -> (orchestrator::Viewport, gpui::Size<Pixels>) {
        (self.diagram.viewport, self.bounds.get().size)
    }

    fn move_from_map(&mut self, viewport: orchestrator::Viewport, cx: &mut Context<Self>) {
        self.move_by_hand(viewport, cx);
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
                .relative()
                .items_center()
                .justify_center()
                .when(feed.is_reading(), |this| {
                    this.child(LoadingBar::new("chat-live-loading").delayed().at_top())
                })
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

impl ChatLiveView {
    fn chat_title(&self) -> String {
        self.diagram
            .nodes
            .first()
            .map(|node| node.title.clone())
            .unwrap_or_default()
    }
}

impl Item for ChatLiveView {
    type Event = ItemEvent;

    fn to_item_events(event: &ItemEvent, f: &mut dyn FnMut(ItemEvent)) {
        f(*event)
    }

    fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
        let title = truncate_and_trailoff(&self.chat_title(), TAB_TITLE_CHARS);
        t!("Live: {title}", title = title)
    }

    fn tab_tooltip_text(&self, _: &App) -> Option<SharedString> {
        Some(t!("Live: {title}", title = self.chat_title()))
    }

    fn tab_icon(&self, _: &Window, _: &App) -> Option<Icon> {
        Some(Icon::new(IconName::Eye))
    }

    fn added_to_workspace(
        &mut self,
        workspace: &mut Workspace,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.workspace = workspace.weak_handle();
        self.panel
            .update(cx, |panel, _| panel.set_workspace(workspace.weak_handle()));
    }

    fn set_nav_history(&mut self, history: ItemNavHistory, _: &mut Window, _: &mut Context<Self>) {
        self.nav_history = Some(history);
    }

    fn deactivated(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(history) = &mut self.nav_history {
            history.push::<()>(None, None, cx);
        }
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
        self.pan = None;
        Task::ready(Some(cx.entity()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        activity::tests::{agent, nested},
        run::tests::{FakeStarter, open_in_workspace, runnable},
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
    async fn a_long_title_is_cut_on_the_tab_and_whole_in_its_tooltip(cx: &mut TestAppContext) {
        let title = "Read the notes, then write a summary of them with a heading and a list";
        let mut chat = agent(None, None, Vec::new());
        chat.title = title.into();
        let (view, _, cx) = open_view(vec![chat], cx);
        view.read_with(cx, |view, cx| {
            let tab = view.tab_content_text(0, cx);
            assert!(tab.starts_with("Live: Read the notes") && tab.ends_with('…'), "{tab}");
            assert!(tab.chars().count() < 40, "{tab}");
            let tooltip = view.tab_tooltip_text(cx).expect("a tooltip");
            assert!(tooltip.ends_with(title), "{tooltip}");
        });
    }

    #[gpui::test]
    async fn back_and_forward_come_to_workflow_and_live_tabs(cx: &mut TestAppContext) {
        let (diagram, _directory, cx) = open_in_workspace(
            runnable(),
            std::rc::Rc::new(FakeStarter::default()),
            cx,
        )
        .await;
        let workspace = diagram
            .read_with(cx, |diagram, _| diagram.workspace.clone())
            .and_then(|workspace| workspace.upgrade())
            .expect("the workspace it is in");
        let live = workspace.update_in(cx, |workspace, window, cx| {
            let feed = cx.new(|_| ActivityFeed::of_agents(nested()));
            let handle = workspace.weak_handle();
            let live = cx.new(|cx| ChatLiveView::new(feed, handle, cx));
            workspace.add_item_to_active_pane(Box::new(live.clone()), None, true, window, cx);
            live
        });
        let active = |cx: &mut VisualTestContext| {
            workspace.read_with(cx, |workspace, cx| {
                workspace.active_item(cx).expect("a tab").item_id()
            })
        };
        for _ in 0..2 {
            assert_eq!(active(cx), live.entity_id());
            workspace
                .update_in(cx, |workspace, window, cx| {
                    workspace.go_back(workspace.active_pane().downgrade(), window, cx)
                })
                .await
                .expect("goes back");
            assert_eq!(active(cx), diagram.entity_id());
            workspace
                .update_in(cx, |workspace, window, cx| {
                    workspace.go_forward(workspace.active_pane().downgrade(), window, cx)
                })
                .await
                .expect("goes forward");
        }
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
        assert!(cx.debug_bounds("diagram-subagent-badge-outer").is_some());
        assert!(cx.debug_bounds("diagram-subagent-badge-inner").is_some());
        assert!(cx.debug_bounds("diagram-subagent-badge-chat").is_none());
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
    async fn dragging_its_edge_resizes_the_sidebar(cx: &mut TestAppContext) {
        let (_, _, cx) = open_view(nested(), cx);
        let width = |cx: &mut VisualTestContext| {
            f32::from(cx.debug_bounds("chat-live-sidebar").unwrap().size.width)
        };
        let before = width(cx);
        let drag = |by: f32, cx: &mut VisualTestContext| {
            let grip = cx.debug_bounds("chat-live-sidebar-resize").unwrap().center();
            let to = grip + point(px(by), px(0.));
            cx.simulate_mouse_down(grip, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
            cx.run_until_parked();
        };
        drag(-120., cx);
        assert_eq!(width(cx), before + 120.);
        cx.simulate_mouse_move(point(px(100.), px(100.)), None, Modifiers::none());
        assert_eq!(width(cx), before + 120., "it is let go of");
        drag(2000., cx);
        assert!(width(cx) > 200., "it stays wide enough to read");
        drag(-2000., cx);
        let canvas = cx.debug_bounds("chat-live-canvas").unwrap().size.width;
        assert!(canvas >= px(320.), "the diagram stays in sight");
    }

    #[gpui::test]
    async fn the_details_of_a_chat_go_to_its_subagents_and_back(cx: &mut TestAppContext) {
        init(cx);
        let feed = cx.new(|_| ActivityFeed::of_agents(nested()));
        let (view, cx) = cx.add_window_view(|_, cx| {
            ChatDetailsView::new(feed, WeakEntity::new_invalid(), cx)
        });
        cx.simulate_resize(gpui::size(px(400.), px(800.)));
        cx.run_until_parked();
        let click = |selector: &'static str, cx: &mut VisualTestContext| {
            let button = cx.debug_bounds(selector).expect(selector).center();
            cx.simulate_click(button, Modifiers::none());
            cx.run_until_parked();
        };
        assert!(cx.debug_bounds("activity-step-first").is_some(), "the chat's own steps");
        assert!(cx.debug_bounds("chat-details-back").is_none());
        assert!(cx.debug_bounds("chat-live-open-chat").is_none(), "it is open");

        click("activity-tab-agents", cx);
        click("activity-agent-inner", cx);
        assert_eq!(view.read_with(cx, |view, _| view.picked.clone()), Some("inner".into()));
        assert!(cx.debug_bounds("activity-step-deep").is_some());
        assert!(cx.debug_bounds("activity-step-first").is_none());

        click("chat-details-back", cx);
        assert!(cx.debug_bounds("activity-step-first").is_some());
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

    #[gpui::test]
    async fn following_goes_to_the_agents_at_work_until_the_view_is_moved(
        cx: &mut TestAppContext,
    ) {
        let (view, feed, cx) = open_view(nested(), cx);
        let click = |selector: &'static str, cx: &mut VisualTestContext| {
            let button = cx.debug_bounds(selector).expect(selector).center();
            cx.simulate_click(button, Modifiers::none());
            cx.run_until_parked();
        };
        let from_middle = |cx: &mut VisualTestContext| {
            let canvas = cx.debug_bounds("chat-live-canvas").unwrap().center();
            let card = cx.debug_bounds("diagram-node-inner").unwrap().center();
            (
                f32::from(card.x - canvas.x).abs(),
                f32::from(card.y - canvas.y).abs(),
            )
        };
        click("diagram-follow", cx);
        assert!(from_middle(cx).0 > 50., "nothing is at work yet");

        feed.update(cx, |feed, cx| {
            let mut agents = nested();
            agents[2].state = AgentState::Working;
            feed.set_agents(agents, cx)
        });
        cx.run_until_parked();
        let (x, y) = from_middle(cx);
        assert!(x < 2. && y < 2., "the agent at work is in the middle: {x} {y}");

        let map = cx.debug_bounds("diagram-minimap").expect("the map is drawn");
        cx.simulate_click(map.origin + point(px(12.), px(60.)), Modifiers::none());
        cx.run_until_parked();
        assert!(from_middle(cx).0 > 50., "a press in the map moves the view");
        assert!(!view.read_with(cx, |view, _| view.following));

        click("diagram-fit-view", cx);
        assert!(!view.read_with(cx, |view, _| view.moved));
        click("diagram-minimap-hide", cx);
        assert!(cx.debug_bounds("diagram-minimap").is_none());
        assert!(cx.debug_bounds("diagram-minimap-show").is_some());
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
