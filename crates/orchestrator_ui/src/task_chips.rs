//! The chips under the inspector's prompt: how the selected node's task runs. Each opens a menu
//! of what agent chat offers: the agent (its harness, shown with its mark), the permission mode,
//! the agent's own "agent" option where it has one (opencode), the model and the effort. A chip
//! shows what the task runs with, its own choice or else the default; a choice goes through
//! [`DiagramView::edit`], so it is saved and undone like any other change.

use crate::view::DiagramView;
use agent_chat::{WorkflowAgent, WorkflowChoice, WorkflowModel};
use gpui::{Anchor, Context, Hsla, WeakEntity};
use i18n::t;
use orchestrator::Node;
use std::rc::Rc;
use ui::{ButtonLike, ContextMenu, ContextMenuEntry, PopoverMenu, Tooltip, prelude::*};

/// The option of a model that picks one of the harness's own agents (opencode's).
pub(crate) const AGENT_OPTION: &str = "agent";

pub(crate) type Pick = Rc<dyn Fn(&mut DiagramView, &mut Context<DiagramView>)>;

/// One line of a chip's menu.
#[derive(Clone)]
pub(crate) struct Item {
    pub(crate) label: SharedString,
    pub(crate) icon: Option<(IconName, Color)>,
    pub(crate) chosen: bool,
    pub(crate) pick: Pick,
}

/// A chip: what is chosen, and the menu to choose another.
pub(crate) struct Chip {
    /// Its debug selector is `diagram-inspector-{name}`.
    pub(crate) name: &'static str,
    pub(crate) mark: Option<(IconName, Color)>,
    pub(crate) label: SharedString,
    pub(crate) tooltip: SharedString,
    pub(crate) items: Vec<Item>,
}

/// The mark of an agent, in its brand color when it has one.
fn agent_mark(agent: &WorkflowAgent) -> (IconName, Color) {
    let color = agent.tint.map_or(Color::Muted, |tint: Hsla| Color::Custom(tint));
    (agent.icon, color)
}

pub(crate) fn render_chip(chip: Chip, node: &str, view: WeakEntity<DiagramView>) -> AnyElement {
    let selector = format!("diagram-inspector-{}", chip.name);
    let trigger = ButtonLike::new(SharedString::from(format!("{selector}-{node}")))
        .size(ButtonSize::Compact)
        .tooltip(Tooltip::text(chip.tooltip))
        .child(
            h_flex()
                .gap_1()
                .px_1()
                .children(
                    chip.mark
                        .map(|(icon, color)| Icon::new(icon).size(IconSize::XSmall).color(color)),
                )
                .child(Label::new(chip.label).size(LabelSize::Small))
                .child(
                    Icon::new(IconName::ChevronDown)
                        .size(IconSize::XSmall)
                        .color(Color::Muted),
                ),
        );
    let items = chip.items;
    let menu = PopoverMenu::new(SharedString::from(format!("{selector}-menu-{node}")))
        .trigger(trigger)
        .anchor(Anchor::TopLeft)
        .attach(Anchor::BottomLeft)
        .menu(move |window, cx| {
            let items = items.clone();
            let view = view.clone();
            Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                for item in items {
                    let view = view.clone();
                    let pick = item.pick.clone();
                    let mut entry = ContextMenuEntry::new(item.label)
                        .toggleable(IconPosition::End, item.chosen)
                        .handler(move |_, cx| {
                            view.update(cx, |view, cx| pick(view, cx)).ok();
                        });
                    if let Some((icon, color)) = item.icon {
                        entry = entry.icon(icon).icon_color(color);
                    }
                    menu = menu.item(entry);
                }
                menu
            }))
        });
    div()
        .debug_selector(move || selector)
        .child(menu)
        .into_any_element()
}

/// The label of the choice spelled `id` among `choices`.
fn label_of(choices: &[WorkflowChoice], id: Option<&str>) -> Option<SharedString> {
    choices
        .iter()
        .find(|choice| Some(choice.id.as_ref()) == id)
        .map(|choice| choice.label.clone())
}

/// The items of a menu of `choices`, `chosen` checked; picking one runs `pick` with its id.
fn choice_items(
    choices: &[WorkflowChoice],
    chosen: Option<&str>,
    node: &str,
    pick: impl Fn(&mut DiagramView, &str, String, &mut Context<DiagramView>) + 'static,
) -> Vec<Item> {
    let pick = Rc::new(pick);
    choices
        .iter()
        .map(|choice| {
            let (node, picked, pick) = (node.to_string(), choice.id.to_string(), pick.clone());
            Item {
                label: choice.label.clone(),
                icon: None,
                chosen: Some(choice.id.as_ref()) == chosen,
                pick: Rc::new(move |view, cx| pick(view, &node, picked.clone(), cx)),
            }
        })
        .collect()
}

impl DiagramView {
    /// The model node `node`'s task runs on: its own, or the agent's default.
    pub(crate) fn node_model<'a>(
        &self,
        agent: Option<&'a WorkflowAgent>,
        node: &Node,
    ) -> Option<&'a WorkflowModel> {
        let models = &agent?.models;
        match node.settings.model.as_deref() {
            Some(model) => models.iter().find(|m| m.id.as_ref() == model),
            None => models.first(),
        }
    }

    /// The chips of node `node`, in order: the agent, its permission, its own agent, the model
    /// and the effort; those the agent or the model doesn't offer are left out.
    pub(crate) fn task_chips(&self, node: &Node) -> Vec<Chip> {
        let id = node.id.as_str();
        let settings = &node.settings;
        let agent = self.agent_choices(node.agent.as_deref());
        let mut chips = Vec::new();

        // The agent: every enabled one; the node's own is shown even if it is not enabled.
        chips.push(Chip {
            name: "harness",
            mark: agent.map(agent_mark),
            label: agent
                .map(|agent| agent.label.clone())
                .or_else(|| node.agent.clone().map(SharedString::from))
                .unwrap_or_else(|| t!("Default")),
            tooltip: t!("Agent"),
            items: self
                .editing
                .catalog
                .iter()
                .map(|choice| {
                    let (node, picked) = (id.to_string(), choice.id.to_string());
                    Item {
                        label: choice.label.clone(),
                        icon: Some(agent_mark(choice)),
                        chosen: agent.is_some_and(|agent| agent.id == choice.id),
                        pick: Rc::new(move |view, cx| {
                            view.set_node_agent(&node, Some(picked.clone()), cx)
                        }),
                    }
                })
                .collect(),
        });
        let Some(agent) = agent else {
            return chips;
        };

        let permission = settings
            .permission
            .as_deref()
            .unwrap_or(agent.default_permission.as_ref());
        if let Some(label) = label_of(&agent.permissions, Some(permission)) {
            chips.push(Chip {
                name: "permission",
                mark: Some((IconName::Lock, Color::Muted)),
                label,
                tooltip: t!("Permission"),
                items: choice_items(&agent.permissions, Some(permission), id, |view, node, picked, cx| {
                    view.set_node_settings(node, |settings| settings.permission = Some(picked.clone()), cx)
                }),
            });
        }

        let model = self.node_model(Some(agent), node);
        if let Some(option) = model.and_then(|model| {
            model
                .options
                .iter()
                .find(|option| option.id.as_ref() == AGENT_OPTION)
        }) {
            let chosen = settings
                .options
                .get(AGENT_OPTION)
                .map_or(option.default_choice.as_ref(), String::as_str);
            chips.push(Chip {
                name: "agent-option",
                mark: Some((IconName::Person, Color::Muted)),
                label: label_of(&option.choices, Some(chosen))
                    .unwrap_or_else(|| option.label.clone()),
                tooltip: option.label.clone(),
                items: choice_items(&option.choices, Some(chosen), id, |view, node, picked, cx| {
                    view.set_node_settings(
                        node,
                        |settings| {
                            settings.options.insert(AGENT_OPTION.to_string(), picked.clone());
                        },
                        cx,
                    )
                }),
            });
        }

        // The model: what agent chat found, or the node's own while it is not among them.
        let model_label = match (model, settings.model.as_ref()) {
            (Some(model), _) => Some(model.label.clone()),
            (None, Some(own)) => Some(SharedString::from(own.clone())),
            (None, None) => None,
        };
        if let Some(label) = model_label {
            let models: Vec<WorkflowChoice> = agent
                .models
                .iter()
                .map(|model| WorkflowChoice {
                    id: model.id.clone(),
                    label: model.label.clone(),
                })
                .collect();
            chips.push(Chip {
                name: "model",
                mark: Some((IconName::Sparkle, Color::Muted)),
                label,
                tooltip: t!("Model"),
                items: choice_items(
                    &models,
                    model.map(|model| model.id.as_ref()),
                    id,
                    |view, node, picked, cx| view.set_node_model(node, picked, cx),
                ),
            });
        }

        if let Some(model) = model.filter(|model| !model.efforts.is_empty()) {
            let effort = settings
                .effort
                .as_deref()
                .or(model.default_effort.as_deref());
            if let Some(label) = label_of(&model.efforts, effort) {
                chips.push(Chip {
                    name: "effort",
                    mark: Some((IconName::BoltFilled, Color::Muted)),
                    label,
                    tooltip: t!("Effort"),
                    items: choice_items(&model.efforts, effort, id, |view, node, picked, cx| {
                        view.set_node_settings(node, |settings| settings.effort = Some(picked.clone()), cx)
                    }),
                });
            }
        }
        chips
    }

    /// The chips of node `node`, for the inspector.
    pub(crate) fn render_task_chips(&self, node: &Node, cx: &mut Context<Self>) -> Div {
        let view = cx.entity().downgrade();
        h_flex().flex_wrap().gap_1().children(
            self.task_chips(node)
                .into_iter()
                .map(|chip| render_chip(chip, &node.id, view.clone())),
        )
    }
}
