//! The subagents the agents of a run start, drawn on the diagram as small nodes joined to the
//! node they work for. They are only looked at: they are no part of the diagram, so they are
//! never saved, moved or connected, the diagram's own nodes stay where they were drawn, and its
//! arrows are not routed around them. Each node's subagents are placed together near it, where
//! they cover no other card (see [`place`]). A button in the toolbar hides them.

use crate::{
    activity::{ActivityPanel, AgentPicked, Scope},
    chat_live::{activity_line, node_run, picked_background, render_agent},
    edge_paths::{
        EdgePath, EdgePathCache, EdgeShape, OriginDirection, edge_shapes, segment_enters,
    },
    edit::Gesture,
    geometry::{Point, Position, Rect, Size, handle_point, node_at, node_rect},
    style::{NodeText, Palette},
    view::{DiagramView, NodeCard, NodeStatus, node_cards, render_card, render_card_badges},
};
use agent_chat::{ActivityFeed, AgentActivity};
use collections::HashMap;
use gpui::{App, Context, CursorStyle, Entity, ScrollHandle, Subscription, Window};
use i18n::t;
use orchestrator::{Diagram, Edge, EdgeKind, Node, Side, Viewport};
use std::rc::Rc;
use ui::prelude::*;

/// The size of a subagent's card, in world units: smaller than a node of the diagram.
const CARD: Size = Size {
    width: 184.,
    height: 72.,
};
/// The room between an agent's card and those of the subagents it started.
const LEVEL_GAP: f32 = 44.;
/// The room between the cards of two subagents of one agent.
const SIBLING_GAP: f32 = 20.;
/// The least room between a subagent's card and any card it does not belong to.
const CLEARANCE: f32 = 24.;
/// The room a subagent's card tries to keep from the arrows of the diagram.
const ARROW_CLEARANCE: f32 = 12.;
/// How far apart the places tried are, and how far from the agent they go.
const SHIFT_STEP: Size = Size {
    width: 16.,
    height: 28.,
};
const SHIFT_STEPS: (i32, i32) = (38, 36);
/// The least length of an arrow that turns into the side of a card, so that its head shows.
const TURN_ROOM: f32 = 26.;
/// What makes one place worse than another, in the world units of a longer way from the agent:
/// lying over the agent rather than under it (a diagram starts at the top of the view, so what is
/// over it is often out of sight), each arrow of the diagram a card covers, and each arrow to a
/// subagent that runs through another card.
const COST_ABOVE: f32 = 200.;
const COST_COVERED_ARROW: f32 = 320.;
const COST_BLOCKED_ARROW: f32 = 90.;

/// The subagents of one node of the diagram: each with the one it works for, as an index among
/// them; `None` works for the node's own agent.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Tree {
    owner: Rect,
    parents: Vec<Option<usize>>,
}

/// Where the subagents of one node go: the corner of each card from the corner of the node's,
/// and the sides the arrows from the node and those between subagents leave and arrive at.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Placed {
    offsets: Vec<Point>,
    from_node: (Side, Side),
    between: (Side, Side),
}

struct Shape {
    placed: Placed,
    cost: f32,
    above: bool,
    /// The furthest it can move to the left with its arrows still arriving at the right side.
    leftmost: f32,
}

/// For each subagent the room it and those under it take along one axis, `size` being what one
/// card takes. A subagent comes after the one it works for.
fn spans(parents: &[Option<usize>], size: f32) -> Vec<f32> {
    let mut below = vec![0_f32; parents.len()];
    let mut spans = vec![0_f32; parents.len()];
    for index in (0..parents.len()).rev() {
        spans[index] = size.max(below[index]);
        if let Some(parent) = parents[index] {
            let gap = if below[parent] > 0. { SIBLING_GAP } else { 0. };
            below[parent] += spans[index] + gap;
        }
    }
    spans
}

/// For each subagent how deep it is and the middle of its span, those of the node itself
/// starting at 0.
fn spread(parents: &[Option<usize>], size: f32) -> (Vec<(usize, f32)>, f32) {
    let spans = spans(parents, size);
    let mut taken = vec![0_f32; parents.len()];
    let mut total = 0_f32;
    let mut places: Vec<(usize, f32)> = Vec::with_capacity(parents.len());
    for (index, parent) in parents.iter().enumerate() {
        let (level, start) = match parent {
            Some(parent) => {
                let (level, middle) = places[*parent];
                let width: f32 = {
                    let children = parents
                        .iter()
                        .enumerate()
                        .filter(|(_, of)| **of == Some(*parent));
                    let (count, sum) = children.fold((0, 0.), |(count, sum), (child, _)| {
                        (count + 1, sum + spans[child])
                    });
                    sum + SIBLING_GAP * (count as f32 - 1.)
                };
                let start = middle - width / 2. + taken[*parent];
                taken[*parent] += spans[index] + SIBLING_GAP;
                (level + 1, start)
            }
            None => {
                let start = total;
                total += spans[index] + SIBLING_GAP;
                (0, start)
            }
        };
        places.push((level, start + spans[index] / 2.));
    }
    (places, (total - SIBLING_GAP).max(0.))
}

/// The ways to lay out a node's subagents before any is shifted: as a fan under the node, which
/// looks best for a few, and as a list beside its middle, which stays narrow for many; each
/// under the node and over it.
fn shapes(tree: &Tree) -> [Shape; 4] {
    let owner = tree.owner.size;
    let fan = |above: bool| {
        let (places, total) = spread(&tree.parents, CARD.width);
        let left = owner.width / 2. - total / 2.;
        let offsets = places
            .iter()
            .map(|(level, middle)| {
                let away = LEVEL_GAP + *level as f32 * (CARD.height + LEVEL_GAP);
                Point {
                    x: left + middle - CARD.width / 2.,
                    y: if above {
                        -away - CARD.height
                    } else {
                        owner.height + away
                    },
                }
            })
            .collect();
        let sides = if above {
            (Side::Top, Side::Bottom)
        } else {
            (Side::Bottom, Side::Top)
        };
        Shape {
            placed: Placed {
                offsets,
                from_node: sides,
                between: sides,
            },
            cost: 0.25 * (total - owner.width).max(0.),
            above,
            leftmost: f32::NEG_INFINITY,
        }
    };
    let list = |above: bool| {
        let (places, total) = spread(&tree.parents, CARD.height);
        let top = if above {
            -LEVEL_GAP - total
        } else {
            owner.height + LEVEL_GAP
        };
        let offsets = places
            .iter()
            .map(|(level, middle)| Point {
                x: owner.width / 2. + LEVEL_GAP + *level as f32 * (CARD.width + LEVEL_GAP),
                y: top + middle - CARD.height / 2.,
            })
            .collect();
        Shape {
            placed: Placed {
                offsets,
                from_node: (if above { Side::Top } else { Side::Bottom }, Side::Left),
                between: (Side::Right, Side::Left),
            },
            cost: 60. + 0.25 * total,
            above,
            leftmost: TURN_ROOM - LEVEL_GAP,
        }
    };
    [fan(false), list(false), fan(true), list(true)]
}

fn overlaps(a: &Rect, b: &Rect, room: f32) -> bool {
    a.origin.x < b.origin.x + b.size.width + room
        && b.origin.x < a.origin.x + a.size.width + room
        && a.origin.y < b.origin.y + b.size.height + room
        && b.origin.y < a.origin.y + a.size.height + room
}

fn shifted(point: Point, by: Point) -> Point {
    Point {
        x: point.x + by.x,
        y: point.y + by.y,
    }
}

/// Where the subagents of each of `trees` go. None of their cards comes near one of `cards`
/// (those of the diagram, the trees' owners included) or a subagent of another node; among such
/// places each tree gets the one nearest to its node that covers the fewest of `arrows`.
pub(crate) fn place(trees: &[Tree], cards: &[Rect], arrows: &[Vec<Point>]) -> Vec<Placed> {
    let mut taken = cards.to_vec();
    let mut all = Vec::with_capacity(trees.len());
    for tree in trees {
        let mut best: Option<(f32, Placed)> = None;
        for shape in shapes(tree) {
            let base = shape.cost + if shape.above { COST_ABOVE } else { 0. };
            let rects_at = |shift: Point| -> Vec<Rect> {
                shape
                    .placed
                    .offsets
                    .iter()
                    .map(|offset| Rect {
                        origin: shifted(shifted(tree.owner.origin, *offset), shift),
                        size: CARD,
                    })
                    .collect()
            };
            let cost_at = |shift: Point, rects: &[Rect]| {
                let covered = arrows
                    .iter()
                    .flat_map(|arrow| rects.iter().map(move |rect| (arrow, rect)))
                    .filter(|(arrow, rect)| {
                        let around = Rect {
                            origin: Point {
                                x: rect.origin.x - ARROW_CLEARANCE,
                                y: rect.origin.y - ARROW_CLEARANCE,
                            },
                            size: Size {
                                width: rect.size.width + 2. * ARROW_CLEARANCE,
                                height: rect.size.height + 2. * ARROW_CLEARANCE,
                            },
                        };
                        arrow
                            .windows(2)
                            .any(|piece| segment_enters(piece[0], piece[1], &around))
                    })
                    .count();
                let (from, to) = shape.placed.from_node;
                let start = handle_point(&tree.owner, Position::from(from));
                let blocked = rects
                    .iter()
                    .zip(&tree.parents)
                    .filter(|(rect, parent)| {
                        let end = handle_point(rect, Position::from(to));
                        parent.is_none()
                            && taken
                                .iter()
                                .any(|card| *card != tree.owner && segment_enters(start, end, card))
                    })
                    .count();
                base + shift.x.hypot(shift.y)
                    + COST_COVERED_ARROW * covered as f32
                    + COST_BLOCKED_ARROW * blocked as f32
            };
            // Under every card there is always room.
            let lowest = taken
                .iter()
                .map(|card| card.origin.y + card.size.height)
                .fold(f32::MIN, f32::max);
            let top = rects_at(Point::default())
                .iter()
                .map(|rect| rect.origin.y)
                .fold(f32::MAX, f32::min);
            let under_all = Point {
                x: 0.,
                y: (lowest + CLEARANCE - top).max(0.),
            };
            let away = if shape.above { -1. } else { 1. };
            let near = (0..=SHIFT_STEPS.1).flat_map(|down| {
                // To the right before to the left, where both are as good.
                (0..=SHIFT_STEPS.0)
                    .flat_map(|across| [across, -across])
                    .map(move |across| Point {
                        x: across as f32 * SHIFT_STEP.width,
                        y: away * down as f32 * SHIFT_STEP.height,
                    })
            });
            for shift in near.chain((!shape.above).then_some(under_all)) {
                let least = base + shift.x.hypot(shift.y);
                if shift.x < shape.leftmost || best.as_ref().is_some_and(|(cost, _)| least >= *cost)
                {
                    continue;
                }
                let rects = rects_at(shift);
                let is_free = rects
                    .iter()
                    .all(|rect| taken.iter().all(|card| !overlaps(rect, card, CLEARANCE)));
                if !is_free {
                    continue;
                }
                let cost = cost_at(shift, &rects);
                if best.as_ref().is_none_or(|(least, _)| cost < *least) {
                    let offsets = shape
                        .placed
                        .offsets
                        .iter()
                        .map(|offset| shifted(*offset, shift))
                        .collect();
                    best = Some((
                        cost,
                        Placed {
                            offsets,
                            ..shape.placed.clone()
                        },
                    ));
                }
            }
        }
        let Some((_, placed)) = best else {
            // Only cards at places that are not numbers leave none.
            all.push(Placed {
                offsets: vec![Point::default(); tree.parents.len()],
                from_node: (Side::Bottom, Side::Top),
                between: (Side::Bottom, Side::Top),
            });
            continue;
        };
        taken.extend(placed.offsets.iter().map(|offset| Rect {
            origin: shifted(tree.owner.origin, *offset),
            size: CARD,
        }));
        all.push(placed);
    }
    all
}

/// A subagent shown on the diagram.
#[derive(Clone)]
struct Shown {
    /// The node of the diagram it works for, in the end.
    owner: String,
    chat: String,
    /// The agents of the chat, and which of them it is.
    agents: Rc<Vec<AgentActivity>>,
    index: usize,
}

impl Shown {
    fn agent(&self) -> Option<&AgentActivity> {
        self.agents.get(self.index)
    }
}

/// What the places were worked out for: they stay until one of these changes.
#[derive(PartialEq)]
struct PlacedFor {
    trees: Vec<Tree>,
    ids: Vec<String>,
    cards: Vec<Rect>,
    edges: Vec<Edge>,
}

struct Picked {
    id: String,
    panel: Entity<ActivityPanel>,
    task_scroll: ScrollHandle,
    _picks: Subscription,
}

/// The subagents of the run shown (see the module).
#[derive(Default)]
pub(crate) struct Subagents {
    /// What the chat of each task that has one did.
    feeds: HashMap<String, (Entity<ActivityFeed>, Subscription)>,
    /// By the id of the node each is drawn as, in the order of `drawn`'s nodes.
    shown: Vec<Shown>,
    /// The subagents as nodes, with the arrows to them. Never saved.
    drawn: Option<Diagram>,
    places: Option<(PlacedFor, Vec<Placed>)>,
    paths: EdgePathCache,
    picked: Option<Picked>,
}

/// The parts of the subagents the diagram draws among its own.
pub(crate) struct SubagentLayer {
    pub(crate) edges: Vec<EdgeShape>,
    /// The cards of those at work.
    pub(crate) running: Vec<(Rect, Option<gpui::Hsla>)>,
    pub(crate) cards: Vec<Div>,
    pub(crate) badges: Vec<Div>,
}

/// The id of the node a subagent is drawn as. A node of the diagram is named after its title, in
/// letters, digits and dashes, so none has it.
fn node_id(owner: &str, agent: &str) -> String {
    format!("{owner}/subagent/{agent}")
}

impl DiagramView {
    /// Whether subagents are drawn. A choice about looking at the diagram: it is saved with it,
    /// but is not a change to undo.
    pub(crate) fn shows_subagents(&self) -> bool {
        self.diagram.settings.show_subagents
    }

    pub(crate) fn toggle_subagents(&mut self, cx: &mut Context<Self>) {
        self.diagram.settings.show_subagents = !self.diagram.settings.show_subagents;
        self.schedule_save(cx);
        cx.notify();
    }

    /// Reads again which subagents the run shown has, and places them when there are others or
    /// a card moved. While a node is dragged or resized its subagents go along and the others
    /// stay, so that nothing jumps under the pointer.
    pub(crate) fn sync_subagents(&mut self, cx: &mut Context<Self>) {
        let chats: Vec<(String, String)> = match self.run_handle() {
            Some(handle) if self.shows_subagents() => {
                let states = &handle.run(cx).states;
                self.canvas_nodes()
                    .filter_map(|node| {
                        let chat = states.get(&node.id)?.chat.clone()?;
                        Some((node.id.clone(), chat))
                    })
                    .collect()
            }
            _ => Vec::new(),
        };
        self.running
            .subagents
            .feeds
            .retain(|chat, _| chats.iter().any(|(_, other)| other == chat));
        for (_, chat) in &chats {
            if self.running.subagents.feeds.contains_key(chat) {
                continue;
            }
            let Some(feed) = self
                .workspace
                .clone()
                .and_then(|workspace| self.running.activity_feed(&workspace, chat, cx))
            else {
                continue;
            };
            let changes = cx.observe(&feed, |_, _, cx| cx.notify());
            self.running
                .subagents
                .feeds
                .insert(chat.clone(), (feed, changes));
        }

        let mut shown = Vec::new();
        let mut trees: Vec<(String, Tree)> = Vec::new();
        let base = self.shown_diagram().into_owned();
        for (owner, chat) in chats {
            let Some((feed, _)) = self.running.subagents.feeds.get(&chat) else {
                continue;
            };
            let agents = feed.read(cx).agents().clone();
            let Some(rect) = base
                .nodes
                .iter()
                .find(|node| node.id == owner)
                .map(node_rect)
            else {
                continue;
            };
            // The chat's own agent is the node; the subagents keep their order without it.
            let subagents: Vec<usize> = (0..agents.len())
                .filter(|index| agents[*index].id.is_some())
                .collect();
            if subagents.is_empty() {
                continue;
            }
            let parents = subagents
                .iter()
                .enumerate()
                .map(|(place, index)| {
                    let parent = agents[*index].parent?;
                    subagents[..place].iter().position(|other| *other == parent)
                })
                .collect();
            shown.extend(subagents.into_iter().map(|index| Shown {
                owner: owner.clone(),
                chat: chat.clone(),
                agents: agents.clone(),
                index,
            }));
            trees.push((
                owner,
                Tree {
                    owner: rect,
                    parents,
                },
            ));
        }
        if shown.is_empty() {
            self.running.subagents.shown = shown;
            self.running.subagents.drawn = None;
            self.running.subagents.places = None;
            self.running.subagents.picked = None;
            return;
        }

        let ids: Vec<String> = shown
            .iter()
            .map(|subagent| {
                let id = subagent.agent().and_then(|agent| agent.id.clone());
                node_id(&subagent.owner, &id.unwrap_or_default())
            })
            .collect();
        let placed_for = PlacedFor {
            trees: trees.iter().map(|(_, tree)| tree.clone()).collect(),
            ids: ids.clone(),
            cards: base.nodes.iter().map(node_rect).collect(),
            edges: base.edges.clone(),
        };
        let is_dragging = matches!(
            self.editing.gesture,
            Some(Gesture::MoveNode(_) | Gesture::ResizeNode(_))
        );
        let stays = self
            .running
            .subagents
            .places
            .as_ref()
            .is_some_and(|(before, _)| {
                *before == placed_for || (is_dragging && before.ids == placed_for.ids)
            });
        if !stays {
            let mut cache = std::mem::take(&mut self.edge_paths);
            let arrows: Vec<Vec<Point>> = cache
                .paths(&base)
                .iter()
                .map(|(_, path): &(Edge, EdgePath)| path.pieces())
                .collect();
            self.edge_paths = cache;
            let places = place(&placed_for.trees, &placed_for.cards, &arrows);
            self.running.subagents.places = Some((placed_for, places));
        }

        let places = self
            .running
            .subagents
            .places
            .as_ref()
            .map_or(&[][..], |(_, places)| places);
        let mut drawn = Diagram::new("");
        drawn.settings = base.settings;
        let mut next = 0;
        for ((owner, tree), placed) in trees.iter().zip(places) {
            let first = next;
            for (parent, offset) in tree.parents.iter().zip(&placed.offsets) {
                let (Some(id), Some(agent)) =
                    (ids.get(next), shown.get(next).and_then(Shown::agent))
                else {
                    break;
                };
                next += 1;
                let at = shifted(tree.owner.origin, *offset);
                drawn.nodes.push(Node {
                    id: id.clone(),
                    title: agent.title.to_string(),
                    prompt: activity_line(agent),
                    agent: None,
                    x: at.x,
                    y: at.y,
                    color: None,
                    background: None,
                    icon: None,
                    width: Some(CARD.width),
                    height: Some(CARD.height),
                    settings: Default::default(),
                    coordinator: false,
                    integrator: false,
                    start: None,
                });
                let (from, (from_side, to_side)) = match parent {
                    Some(parent) => (ids[first + parent].clone(), placed.between),
                    None => (owner.clone(), placed.from_node),
                };
                drawn.edges.push(Edge {
                    from,
                    to: id.clone(),
                    from_side: Some(from_side),
                    to_side: Some(to_side),
                    kind: EdgeKind::AfterFinish,
                    wait_minutes: None,
                });
            }
        }
        let subagents = &mut self.running.subagents;
        subagents.shown = shown;
        if subagents
            .picked
            .as_ref()
            .is_some_and(|picked| !drawn.nodes.iter().any(|node| node.id == picked.id))
        {
            subagents.picked = None;
        }
        subagents.drawn = Some(drawn);
    }

    /// The subagents as nodes, none while they are hidden.
    pub(crate) fn subagent_nodes(&self) -> &[Node] {
        self.running
            .subagents
            .drawn
            .as_ref()
            .map_or(&[], |drawn| &drawn.nodes)
    }

    fn subagent(&self, id: &str) -> Option<&Shown> {
        let place = self
            .subagent_nodes()
            .iter()
            .position(|node| node.id == id)?;
        self.running.subagents.shown.get(place)
    }

    /// The subagents of the nodes `owners` that are at work.
    pub(crate) fn running_subagents(&self, owners: &[String]) -> Vec<&Node> {
        self.subagent_nodes()
            .iter()
            .zip(&self.running.subagents.shown)
            .filter(|(_, subagent)| {
                owners.contains(&subagent.owner)
                    && subagent
                        .agent()
                        .is_some_and(|agent| node_run(agent).status == NodeStatus::Running)
            })
            .map(|(node, _)| node)
            .collect()
    }

    /// The subagent whose card is under `position` (view coordinates).
    pub(crate) fn subagent_at(&self, position: Point) -> Option<String> {
        let drawn = self.running.subagents.drawn.as_ref()?;
        node_at(drawn, &self.diagram.viewport, position)
    }

    pub(crate) fn picked_subagent(&self) -> Option<&str> {
        let picked = self.running.subagents.picked.as_ref()?;
        Some(&picked.id)
    }

    /// Lets go of the subagent picked, if any. Returns whether there was one.
    pub(crate) fn drop_picked_subagent(&mut self) -> bool {
        self.running.subagents.picked.take().is_some()
    }

    /// Shows in the sidebar what subagent `id` was asked and did.
    pub(crate) fn pick_subagent(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.picked_subagent() == Some(id) {
            return;
        }
        let Some((subagent, workspace)) = self.subagent(id).cloned().zip(self.workspace.clone())
        else {
            return;
        };
        let Some((feed, _)) = self.running.subagents.feeds.get(&subagent.chat) else {
            return;
        };
        let feed = feed.clone();
        let scope = Scope::Agent(subagent.agent().and_then(|agent| agent.id.clone()));
        self.select(None, cx);
        let panel = cx.new(|cx| ActivityPanel::new(feed, scope, false, workspace, cx));
        let owner = subagent.owner;
        self.running.subagents.picked = Some(Picked {
            id: id.to_string(),
            _picks: cx.subscribe(&panel, move |view, _, AgentPicked(agent), cx| {
                view.pick_subagent(&node_id(&owner, agent), cx)
            }),
            panel,
            task_scroll: ScrollHandle::new(),
        });
        cx.notify();
    }

    /// Opens the chat subagent `id` works in.
    pub(crate) fn open_subagent_chat(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(owner) = self.subagent(id).map(|subagent| subagent.owner.clone()) {
            self.open_node_chat(&owner, window, cx);
        }
    }

    pub(crate) fn render_subagents(
        &mut self,
        view: &Viewport,
        palette: &Palette,
        cx: &App,
    ) -> Option<SubagentLayer> {
        // Their arrows go around every card, the diagram's too.
        let mut all = self.running.subagents.drawn.clone()?;
        all.nodes.extend(self.shown_diagram().nodes.iter().cloned());
        let paths = self.running.subagents.paths.paths(&all);
        let drawn = self.running.subagents.drawn.as_ref()?;
        let runs: Vec<_> = self
            .running
            .subagents
            .shown
            .iter()
            .map(|subagent| subagent.agent().map(node_run))
            .collect();
        let is_running = |id: &str| {
            drawn.nodes.iter().zip(&runs).any(|(node, run)| {
                node.id == id
                    && run
                        .as_ref()
                        .is_some_and(|run| run.status == NodeStatus::Running)
            })
        };
        let edges = edge_shapes(
            &paths,
            view,
            None,
            &|edge| is_running(&edge.to),
            &|_| false,
            &|_| Some(OriginDirection::ToTask),
        );
        let text = NodeText::of(cx);
        let cursor = if self.grab_cursor() == CursorStyle::ClosedHand {
            CursorStyle::ClosedHand
        } else {
            CursorStyle::PointingHand
        };
        let mut layer = SubagentLayer {
            edges,
            running: Vec::new(),
            cards: Vec::new(),
            badges: Vec::new(),
        };
        for (card, run) in node_cards(drawn, view).into_iter().zip(&runs) {
            let card = NodeCard {
                subagent: true,
                ..card
            };
            if is_running(&card.id) {
                layer.running.push((card.bounds, None));
            }
            let is_picked = self.picked_subagent() == Some(card.id.as_str());
            layer.cards.push(
                render_card(&card, view.zoom, is_picked, run.as_ref(), palette, cx)
                    .when(is_picked, |card| card.bg(picked_background(palette)))
                    .cursor(cursor),
            );
            layer
                .badges
                .extend(render_card_badges(&card, view.zoom, &text, palette));
        }
        Some(layer)
    }

    /// The sidebar of the subagent picked.
    pub(crate) fn render_subagent_details(
        &self,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let picked = self.running.subagents.picked.as_ref()?;
        let agent = self.subagent(&picked.id)?.agent()?;
        let id = picked.id.clone();
        let open_chat = Button::new("diagram-subagent-open-chat", t!("Open chat")).on_click(
            cx.listener(move |view, _, window, cx| view.open_subagent_chat(&id, window, cx)),
        );
        Some(
            render_agent(
                agent,
                Some(open_chat),
                &picked.panel,
                &picked.task_scroll,
                palette,
                window,
                cx,
            )
            .debug_selector(|| "diagram-subagent-details".into()),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        geometry::to_screen,
        run::tests::{FakeStarter, open_in_workspace, runnable},
        view::tests::at,
    };
    use agent_chat::RunHandle;
    use gpui::{Modifiers, TestAppContext, VisualTestContext};
    use orchestrator::Run;

    fn card(x: f32, y: f32) -> Rect {
        Rect {
            origin: Point { x, y },
            size: crate::geometry::NODE_SIZE,
        }
    }

    fn rects(tree: &Tree, placed: &Placed) -> Vec<Rect> {
        placed
            .offsets
            .iter()
            .map(|offset| Rect {
                origin: shifted(tree.owner.origin, *offset),
                size: CARD,
            })
            .collect()
    }

    /// Places `trees` among `cards` and checks that no card touches another.
    fn placed_clear(trees: &[Tree], cards: &[Rect]) -> Vec<Vec<Rect>> {
        let placed = place(trees, cards, &[]);
        let placed: Vec<Vec<Rect>> = trees
            .iter()
            .zip(&placed)
            .map(|(tree, placed)| rects(tree, placed))
            .collect();
        let all: Vec<Rect> = placed.iter().flatten().copied().collect();
        for (index, rect) in all.iter().enumerate() {
            for card in cards {
                assert!(!overlaps(rect, card, CLEARANCE), "{rect:?} is on {card:?}");
            }
            for other in &all[index + 1..] {
                assert!(!overlaps(rect, other, 0.), "{rect:?} is on {other:?}");
            }
        }
        placed
    }

    #[test]
    fn a_few_subagents_fan_out_centered_under_their_node() {
        let owner = card(100., 50.);
        let tree = Tree {
            owner,
            parents: vec![None, None, Some(1)],
        };
        let placed = placed_clear(std::slice::from_ref(&tree), &[owner]);
        let [first, second, nested] = placed[0].as_slice() else {
            panic!("three subagents");
        };
        assert_eq!(
            first.origin.y,
            owner.origin.y + owner.size.height + LEVEL_GAP
        );
        assert_eq!(first.origin.y, second.origin.y);
        let middle = (first.origin.x + second.origin.x + CARD.width) / 2.;
        assert_eq!(middle, owner.origin.x + owner.size.width / 2.);
        assert_eq!(nested.origin.x, second.origin.x);
        assert_eq!(nested.origin.y, second.origin.y + CARD.height + LEVEL_GAP);
    }

    #[test]
    fn many_subagents_are_a_list_rather_than_a_wide_row() {
        let owner = card(0., 0.);
        let tree = Tree {
            owner,
            parents: vec![None; 8],
        };
        let placed = placed_clear(std::slice::from_ref(&tree), &[owner]);
        assert!(
            placed[0]
                .iter()
                .all(|rect| rect.origin.x == placed[0][0].origin.x)
        );
    }

    #[test]
    fn a_list_pushed_aside_leaves_room_for_the_heads_of_its_arrows() {
        let owner = card(40., 40.);
        let cards = [owner, card(400., 40.), card(400., 180.)];
        let tree = Tree {
            owner,
            parents: vec![None, None, None, Some(2)],
        };
        let placed = place(std::slice::from_ref(&tree), &cards, &[]);
        let (from, to) = placed[0].from_node;
        assert_eq!(to, Side::Left, "a list");
        let start = handle_point(&owner, Position::from(from));
        assert!(
            rects(&tree, &placed[0])
                .iter()
                .all(|rect| rect.origin.x - start.x >= TURN_ROOM)
        );
        placed_clear(&[tree], &cards);
    }

    #[test]
    fn subagents_keep_clear_of_every_card_and_of_each_other() {
        // A tight grid of nodes, every one with subagents, some of them nested.
        let cards: Vec<Rect> = (0..12)
            .map(|index| card((index % 4) as f32 * 300., (index / 4) as f32 * 130.))
            .collect();
        let trees: Vec<Tree> = cards
            .iter()
            .enumerate()
            .map(|(index, owner)| Tree {
                owner: *owner,
                parents: match index % 3 {
                    0 => vec![None],
                    1 => vec![None, Some(0), Some(0), None],
                    _ => vec![None; 5],
                },
            })
            .collect();
        placed_clear(&trees, &cards);
    }

    #[test]
    fn subagents_go_over_a_node_that_has_no_room_under_it() {
        let owner = card(0., 0.);
        let below: Vec<Rect> = (-3..=3)
            .flat_map(|across| (0..8).map(move |down| (across, down)))
            .map(|(across, down)| card(across as f32 * 260., 110. + down as f32 * 110.))
            .collect();
        let cards: Vec<Rect> = std::iter::once(owner).chain(below).collect();
        let tree = Tree {
            owner,
            parents: vec![None, None],
        };
        let placed = placed_clear(&[tree], &cards);
        assert!(placed[0].iter().all(|rect| rect.origin.y < owner.origin.y));
    }

    #[test]
    fn a_place_that_covers_no_arrow_is_better() {
        let (owner, next) = (card(0., 0.), card(0., 320.));
        let tree = Tree {
            owner,
            parents: vec![None],
        };
        let arrow = vec![Point { x: 120., y: 88. }, Point { x: 120., y: 320. }];
        let placed = place(
            std::slice::from_ref(&tree),
            &[owner, next],
            std::slice::from_ref(&arrow),
        );
        assert!(
            rects(&tree, &placed[0])
                .iter()
                .all(|rect| !segment_enters(arrow[0], arrow[1], rect))
        );
    }

    #[test]
    fn a_subagent_goes_over_its_node_rather_than_on_an_arrow_under_it() {
        let mut diagram = Diagram::new("Release");
        let survey = diagram.add_node("Survey", 40., 40.);
        let write = diagram.add_node("Write", 400., 40.);
        let document = diagram.add_node("Document", 180., 250.);
        let gather = diagram.add_node("Gather", 760., 110.);
        for (from, to) in [
            (&survey, &write),
            (&survey, &document),
            (&write, &gather),
            (&document, &gather),
        ] {
            diagram.connect(from, to).unwrap();
        }
        let cards: Vec<Rect> = diagram.nodes.iter().map(node_rect).collect();
        let arrows: Vec<Vec<Point>> = crate::edge_paths::edge_paths(&diagram)
            .iter()
            .map(|(_, path)| path.pieces())
            .collect();
        let tree = Tree {
            owner: cards[1],
            parents: vec![None],
        };
        let placed = place(std::slice::from_ref(&tree), &cards, &arrows);
        for rect in rects(&tree, &placed[0]) {
            assert!(
                !arrows
                    .iter()
                    .flat_map(|arrow| arrow.windows(2))
                    .any(|piece| segment_enters(piece[0], piece[1], &rect)),
                "{rect:?} is on an arrow"
            );
        }
    }

    /// [`runnable`] in a tab, with a run whose "plan" is done and has a chat. The chat started
    /// "outer", which started "inner" (see [`crate::activity::tests::nested`]).
    async fn open(
        cx: &mut TestAppContext,
    ) -> (
        Entity<DiagramView>,
        tempfile::TempDir,
        &mut VisualTestContext,
    ) {
        let diagram = runnable();
        let mut run = Run::new(diagram.to_workflow().unwrap()).unwrap();
        run.start("plan").unwrap();
        run.states.get_mut("plan").unwrap().chat = Some("chat-plan".into());
        let (view, directory, cx) =
            open_in_workspace(diagram, Rc::new(FakeStarter::default()), cx).await;
        view.update(cx, |view, cx| {
            view.show_run(RunHandle::from_saved(run), cx);
        });
        cx.run_until_parked();
        (view, directory, cx)
    }

    const OUTER: &str = "plan/subagent/outer";
    const INNER: &str = "plan/subagent/inner";

    fn ids(view: &DiagramView) -> Vec<String> {
        view.subagent_nodes()
            .iter()
            .map(|node| node.id.clone())
            .collect()
    }

    fn click(view: &Entity<DiagramView>, id: &str, cx: &mut VisualTestContext) {
        let position = view.read_with(cx, |view, _| {
            let node = view
                .subagent_nodes()
                .iter()
                .find(|node| node.id == id)
                .expect("a subagent");
            let rect = node_rect(node);
            let middle = Point {
                x: rect.origin.x + rect.size.width / 2.,
                y: rect.origin.y + rect.size.height / 2.,
            };
            let middle = to_screen(&view.viewport(), middle);
            let origin = view.bounds.get().origin;
            at(
                f32::from(origin.x) + middle.x,
                f32::from(origin.y) + middle.y,
            )
        });
        cx.simulate_click(position, Modifiers::none());
        cx.run_until_parked();
    }

    #[gpui::test]
    async fn the_subagents_of_a_task_are_nodes_with_a_badge_and_change_nothing_else(
        cx: &mut TestAppContext,
    ) {
        let (view, _directory, cx) = open(cx).await;
        view.read_with(cx, |view, _| {
            assert_eq!(ids(view), [OUTER, INNER]);
            let drawn = view.running.subagents.drawn.as_ref().unwrap();
            let arrows: Vec<_> = drawn
                .edges
                .iter()
                .map(|edge| (edge.from.as_str(), edge.to.as_str()))
                .collect();
            assert_eq!(arrows, [("plan", OUTER), (OUTER, INNER)]);
            assert_eq!(view.diagram.nodes, runnable().nodes);
            assert_eq!(view.shown_diagram().edges, runnable().edges);
        });
        for id in [OUTER, INNER] {
            let badge: &'static str = format!("diagram-subagent-badge-{id}").leak();
            assert!(cx.debug_bounds(badge).is_some(), "{id} has its badge");
        }
        assert!(cx.debug_bounds("diagram-subagent-badge-plan").is_none());
    }

    #[gpui::test]
    async fn a_press_on_a_subagent_shows_what_it_did_and_one_on_a_node_the_node(
        cx: &mut TestAppContext,
    ) {
        let (view, _directory, cx) = open(cx).await;
        click(&view, INNER, cx);
        view.read_with(cx, |view, _| {
            assert_eq!(view.picked_subagent(), Some(INNER));
            assert_eq!(view.selection(), None);
        });
        assert!(cx.debug_bounds("diagram-subagent-details").is_some());

        view.update(cx, |view, cx| {
            view.select(Some(crate::edit::Selection::Node("build".into())), cx)
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("diagram-subagent-details").is_none());
        view.read_with(cx, |view, _| assert_eq!(view.picked_subagent(), None));
    }

    #[gpui::test]
    async fn the_button_hides_the_subagents_and_undo_does_not_bring_them_back(
        cx: &mut TestAppContext,
    ) {
        let (view, directory, cx) = open(cx).await;
        view.update(cx, |view, cx| {
            view.add_node(cx);
        });
        let button = cx
            .debug_bounds("diagram-subagents")
            .expect("a button in the toolbar");
        cx.simulate_click(button.center(), Modifiers::none());
        cx.run_until_parked();
        view.read_with(cx, |view, _| assert!(ids(view).is_empty()));

        view.update(cx, |view, cx| view.undo(cx));
        cx.executor()
            .advance_clock(crate::interaction::SAVE_DELAY * 2);
        cx.run_until_parked();
        let id = view.read_with(cx, |view, _| {
            assert_eq!(view.diagram.nodes.len(), 2, "the new node was undone");
            assert!(ids(view).is_empty());
            view.diagram.id.clone()
        });
        let store = orchestrator::DiagramStore::new(directory.path().to_path_buf());
        assert!(!store.load(&id).unwrap().settings.show_subagents);
    }

    #[gpui::test]
    async fn subagents_go_along_with_a_dragged_node_and_are_placed_again_after(
        cx: &mut TestAppContext,
    ) {
        let (view, _directory, cx) = open(cx).await;
        let place = |view: &DiagramView| {
            let node = &view.subagent_nodes()[0];
            Point {
                x: node.x,
                y: node.y,
            }
        };
        let before = view.read_with(cx, |view, _| place(view));
        let origin = view.read_with(cx, |view, _| view.bounds.get().origin);
        let from = at(f32::from(origin.x) + 60., f32::from(origin.y) + 60.);
        let to = at(f32::from(origin.x) + 90., f32::from(origin.y) + 80.);
        cx.simulate_mouse_down(from, gpui::MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(to, gpui::MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            let now = place(view);
            assert_eq!((now.x - before.x, now.y - before.y), (30., 20.));
        });
        cx.simulate_mouse_up(to, gpui::MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            let cards: Vec<Rect> = view.diagram.nodes.iter().map(node_rect).collect();
            for node in view.subagent_nodes() {
                assert!(
                    cards
                        .iter()
                        .all(|card| !overlaps(&node_rect(node), card, CLEARANCE))
                );
            }
        });
    }
}
