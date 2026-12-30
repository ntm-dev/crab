//! What the agents of a chat did, beside a node: every tool they used, the MCP calls on their
//! own, the files and pages they left and the subagents they started. Shown in the inspector of
//! a workflow node for the chat of its task, and in the live view of a chat (see
//! [`crate::chat_live`]). It reads only what Crab recorded, never the agent's own files.

use crate::{
    history::text_box,
    results::{clock_time, format_duration},
    run::context_label,
    style::{INSPECTOR_PADDING, Palette},
};
use agent_chat::{ActivityFeed, ActivityStep, AgentActivity, AgentState, StepKind, ToolStatus};
use collections::HashMap;
use gpui::{
    Animation, AnimationExt as _, ElementId, Entity, EventEmitter, ScrollHandle, Stateful,
    Subscription, WeakEntity, pulsating_between,
};
use i18n::t;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use ui::{Tooltip, prelude::*};
use workspace::{Toast, Workspace, notifications::NotificationId};

/// How many steps are listed at first, and how many more each press adds: a long chat has
/// thousands.
const STEPS_SHOWN: usize = 60;
/// How far each level of subagents is moved in, in pixels.
const LEVEL_INDENT: f32 = 12.;
/// How long the icon of something at work takes to fade and come back.
const PULSE: Duration = Duration::from_millis(1400);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ActivityTab {
    #[default]
    All,
    Mcp,
    Files,
    Agents,
}

impl ActivityTab {
    const ALL: [ActivityTab; 4] = [
        ActivityTab::All,
        ActivityTab::Mcp,
        ActivityTab::Files,
        ActivityTab::Agents,
    ];

    fn key(self) -> &'static str {
        match self {
            ActivityTab::All => "all",
            ActivityTab::Mcp => "mcp",
            ActivityTab::Files => "files",
            ActivityTab::Agents => "agents",
        }
    }

    fn label(self) -> SharedString {
        match self {
            ActivityTab::All => t!("Steps"),
            ActivityTab::Mcp => "MCP".into(),
            ActivityTab::Files => t!("Files"),
            ActivityTab::Agents => t!("Subagents"),
        }
    }
}

/// Whose activity is listed.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Scope {
    /// The chat's own agent and every subagent, together.
    Everyone,
    /// One agent, by the tool call that started it; `None` is the chat's own.
    Agent(Option<SharedString>),
}

/// A subagent was pressed in the list of them: the tool call that started it.
pub(crate) struct AgentPicked(pub(crate) SharedString);

impl EventEmitter<AgentPicked> for ActivityPanel {}

pub(crate) struct ActivityPanel {
    feed: Entity<ActivityFeed>,
    workspace: WeakEntity<Workspace>,
    tab: ActivityTab,
    scope: Scope,
    /// Whether a press on a subagent narrows the panel to it. Off where whoever holds the panel
    /// picks whom it is about, on [`AgentPicked`].
    narrows: bool,
    /// The step whose input and output are open.
    open_step: Option<SharedString>,
    steps_shown: usize,
    input_scroll: ScrollHandle,
    output_scroll: ScrollHandle,
    _changes: Subscription,
}

/// A step with the agent that took it.
type OwnedStep<'a> = (usize, &'a ActivityStep);

/// The steps of the agents in `scope`, the latest first. Those with no time, of a chat saved
/// before times were kept, stay in the order they were taken, a subagent's after the one that
/// started it.
pub(crate) fn steps_in<'a>(agents: &'a [AgentActivity], scope: &Scope) -> Vec<OwnedStep<'a>> {
    fn walk<'a>(agents: &'a [AgentActivity], index: usize, steps: &mut Vec<OwnedStep<'a>>) {
        for step in agents.get(index).into_iter().flat_map(|agent| &agent.steps) {
            steps.push((index, step));
            if let Some(spawned) = step.spawned {
                walk(agents, spawned, steps);
            }
        }
    }
    let mut steps = Vec::new();
    match scope {
        Scope::Everyone => {
            let started: Vec<usize> = agents
                .iter()
                .flat_map(|agent| &agent.steps)
                .filter_map(|step| step.spawned)
                .collect();
            for index in (0..agents.len()).filter(|index| !started.contains(index)) {
                walk(agents, index, &mut steps);
            }
            if steps.iter().all(|(_, step)| step.started_at.is_some()) {
                steps.sort_by_key(|(_, step)| step.started_at);
            }
        }
        Scope::Agent(id) => {
            if let Some(index) = agents.iter().position(|agent| agent.id == *id) {
                steps.extend(agents[index].steps.iter().map(|step| (index, step)));
            }
        }
    }
    steps.reverse();
    steps
}

fn owners(agents: &[AgentActivity], scope: &Scope) -> Vec<usize> {
    match scope {
        Scope::Everyone => (0..agents.len()).collect(),
        Scope::Agent(id) => agents
            .iter()
            .position(|agent| agent.id == *id)
            .into_iter()
            .collect(),
    }
}

/// A file with whether an agent created it. One created and edited after counts as created.
fn files_in(agents: &[AgentActivity], scope: &Scope) -> Vec<(PathBuf, SharedString, bool)> {
    let mut files: Vec<(PathBuf, SharedString, bool)> = Vec::new();
    let mut places: HashMap<&Path, usize> = HashMap::default();
    for file in owners(agents, scope)
        .into_iter()
        .filter_map(|index| agents.get(index))
        .flat_map(|agent| &agent.files)
    {
        match places.get(file.path.as_path()) {
            Some(place) => files[*place].2 |= file.created,
            None => {
                places.insert(&file.path, files.len());
                files.push((file.path.clone(), file.label.clone(), file.created));
            }
        }
    }
    files
}

/// The subagents in `scope`, each with how many levels below it they are.
fn subagents_in(agents: &[AgentActivity], scope: &Scope) -> Vec<(usize, usize)> {
    let base = match scope {
        Scope::Everyone => 0,
        Scope::Agent(id) => match agents.iter().position(|agent| agent.id == *id) {
            Some(index) => index,
            None => return Vec::new(),
        },
    };
    (0..agents.len())
        .filter_map(|index| {
            let mut level = 0;
            let mut current = index;
            while current != base {
                current = agents.get(current)?.parent?;
                level += 1;
            }
            (level > 0).then(|| (index, level - 1))
        })
        .collect()
}

pub(crate) fn state_label(state: AgentState) -> SharedString {
    match state {
        AgentState::Working => t!("Running"),
        AgentState::Waiting => t!("Waiting for your answer"),
        AgentState::Done => t!("Done"),
        AgentState::Failed => t!("Failed"),
        AgentState::Stopped => t!("Stopped"),
    }
}

fn state_color(state: AgentState) -> Color {
    match state {
        AgentState::Working => Color::Accent,
        AgentState::Waiting | AgentState::Stopped => Color::Warning,
        AgentState::Done => Color::Success,
        AgentState::Failed => Color::Error,
    }
}

/// `icon` in the color of `state`, which its tooltip names; it pulses while something is at work.
pub(crate) fn state_icon(
    id: impl Into<ElementId>,
    icon: IconName,
    state: AgentState,
    cx: &App,
) -> Stateful<Div> {
    let color = state_color(state);
    let icon = Icon::new(icon).size(IconSize::XSmall).color(color);
    let icon = if state == AgentState::Working && !cx.reduce_motion() {
        let color = color.color(cx);
        icon.with_animation(
            "pulse",
            Animation::new(PULSE)
                .repeat()
                .with_easing(pulsating_between(0.35, 1.)),
            move |icon, opacity| icon.color(Color::Custom(color.opacity(opacity))),
        )
        .into_any_element()
    } else {
        icon.into_any_element()
    };
    div()
        .id(id)
        .flex_none()
        .tooltip(Tooltip::text(state_label(state)))
        .child(icon)
}

fn step_state(status: ToolStatus) -> AgentState {
    match status {
        ToolStatus::Running => AgentState::Working,
        ToolStatus::Completed => AgentState::Done,
        ToolStatus::Failed => AgentState::Failed,
        ToolStatus::Canceled => AgentState::Stopped,
    }
}

fn length(started_at: Option<u64>, ended_at: Option<u64>) -> Option<String> {
    Some(format_duration(ended_at?.saturating_sub(started_at?)))
}

fn muted(text: impl Into<SharedString>) -> Label {
    Label::new(text).size(LabelSize::Small).color(Color::Muted)
}

fn small(text: impl Into<SharedString>) -> Label {
    Label::new(text).size(LabelSize::XSmall).color(Color::Muted)
}

impl ActivityPanel {
    pub(crate) fn new(
        feed: Entity<ActivityFeed>,
        scope: Scope,
        narrows: bool,
        workspace: WeakEntity<Workspace>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            _changes: cx.observe(&feed, |_, _, cx| cx.notify()),
            feed,
            workspace,
            tab: ActivityTab::default(),
            scope,
            narrows,
            open_step: None,
            steps_shown: STEPS_SHOWN,
            input_scroll: ScrollHandle::new(),
            output_scroll: ScrollHandle::new(),
        }
    }

    /// The workspace files open in, once the view is in another window.
    pub(crate) fn set_workspace(&mut self, workspace: WeakEntity<Workspace>) {
        self.workspace = workspace;
    }

    pub(crate) fn set_scope(&mut self, scope: Scope, cx: &mut Context<Self>) {
        if self.scope == scope {
            return;
        }
        self.scope = scope;
        self.open_step = None;
        self.steps_shown = STEPS_SHOWN;
        cx.notify();
    }

    fn toggle_step(&mut self, id: SharedString, cx: &mut Context<Self>) {
        self.open_step = (self.open_step.as_ref() != Some(&id)).then_some(id);
        self.input_scroll.set_offset(Default::default());
        self.output_scroll.set_offset(Default::default());
        cx.notify();
    }

    fn open_file(&self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.workspace
            .update(cx, |workspace, cx| {
                // Opening one that is gone would show an empty file in its place.
                if !path.is_file() {
                    struct MissingFile;
                    workspace.show_toast(
                        Toast::new(
                            NotificationId::unique::<MissingFile>(),
                            t!("{path} is no longer there.", path = path.display()).to_string(),
                        )
                        .autohide(),
                        cx,
                    );
                    return;
                }
                workspace
                    .open_abs_path(path, Default::default(), window, cx)
                    .detach_and_log_err(cx);
            })
            .ok();
    }

    fn render_step(
        &self,
        (owner, step): OwnedStep,
        agents: &[AgentActivity],
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let open = self.open_step.as_ref() == Some(&step.id);
        let id = step.id.clone();
        let selector = format!("activity-step-{id}");
        let hover = palette.controls_hover;
        let by = (self.scope == Scope::Everyone && owner > 0)
            .then(|| agents.get(owner))
            .flatten()
            .map(|agent| {
                div()
                    .pl(px(INSPECTOR_PADDING * 2.))
                    .child(small(t!("by {agent}", agent = agent.title)).truncate())
            });
        let what = if step.kind == StepKind::Mcp {
            step.detail.clone()
        } else {
            format!("{} {}", step.label, step.detail).trim().to_string().into()
        };
        let row = v_flex()
            .id(SharedString::from(selector.clone()))
            .debug_selector(move || selector)
            .w_full()
            .px_1()
            .py_0p5()
            .rounded_sm()
            .cursor_pointer()
            .hover(move |style| style.bg(hover))
            .child(
                h_flex()
                    .w_full()
                    .gap_1p5()
                    .child(state_icon(
                        SharedString::from(format!("activity-state-{id}")),
                        step.icon,
                        step_state(step.status),
                        cx,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Label::new(what).size(LabelSize::Small).truncate()),
                    )
                    .children(length(step.started_at, step.ended_at).map(small)),
            )
            .children(by)
            .on_click(cx.listener(move |panel, _, _, cx| panel.toggle_step(id.clone(), cx)));
        let detail = open.then(|| self.render_step_detail(step, palette, window, cx));
        v_flex().w_full().child(row).children(detail)
    }

    fn render_step_detail(
        &self,
        step: &ActivityStep,
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let times = step.started_at.map(|started_at| {
            small(match step.ended_at {
                Some(ended_at) => {
                    format!("{} → {}", clock_time(started_at), clock_time(ended_at))
                }
                None => clock_time(started_at),
            })
        });
        let detail = self.feed.read(cx).step_detail(&step.id, cx);
        let (input, output) = detail
            .map(|detail| (detail.input, detail.output))
            .unwrap_or_default();
        let text = |text: String, cx: &App| {
            Label::new(text).size(LabelSize::XSmall).buffer_font(cx)
        };
        let nothing = match step.status {
            ToolStatus::Running => t!("Still running"),
            _ => t!("Nothing it gave back was recorded"),
        };
        v_flex()
            .debug_selector(|| "activity-step-detail".into())
            .w_full()
            .px_1()
            .pb_1()
            .gap_1()
            .children(times)
            .child(small(t!("Tool Input")))
            .child(text_box(
                "activity-step-input",
                &self.input_scroll,
                text(input, cx),
                palette,
                window,
                cx,
            ))
            .child(small(t!("Output")))
            .child(match output {
                Some(output) => text_box(
                    "activity-step-output",
                    &self.output_scroll,
                    text(output, cx),
                    palette,
                    window,
                    cx,
                ),
                None => div().child(small(nothing)),
            })
    }

    fn render_steps(
        &self,
        steps: Vec<OwnedStep>,
        agents: &[AgentActivity],
        palette: &Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let hidden = steps.len().saturating_sub(self.steps_shown);
        let rows: Vec<Div> = steps
            .into_iter()
            .take(self.steps_shown)
            .map(|step| self.render_step(step, agents, palette, window, cx))
            .collect();
        v_flex()
            .w_full()
            .children(rows)
            .children((hidden > 0).then(|| {
                Button::new(
                    "activity-more-steps",
                    t!("Show {count} earlier steps", count = hidden.min(STEPS_SHOWN)),
                )
                .label_size(LabelSize::Small)
                .on_click(cx.listener(|panel, _, _, cx| {
                    panel.steps_shown += STEPS_SHOWN;
                    cx.notify();
                }))
            }))
    }

    fn render_files(
        &self,
        agents: &[AgentActivity],
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let files = files_in(agents, &self.scope);
        let hover = palette.controls_hover;
        let row = |id: String, icon: IconName, color: Color, label: SharedString| {
            let selector = id.clone();
            let tooltip = label.clone();
            h_flex()
                .id(SharedString::from(id))
                .debug_selector(move || selector)
                .w_full()
                .px_1()
                .py_0p5()
                .gap_1p5()
                .rounded_sm()
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
                .tooltip(Tooltip::text(tooltip))
                .child(Icon::new(icon).size(IconSize::XSmall).color(color))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Label::new(label).size(LabelSize::Small).truncate_start()),
                )
        };
        let mut sections = Vec::new();
        for created in [true, false] {
            let group: Vec<_> = files.iter().filter(|file| file.2 == created).collect();
            if group.is_empty() {
                continue;
            }
            let (title, icon, color) = if created {
                (
                    t!("Created ({count})", count = group.len()),
                    IconName::AgentDocumentAdd,
                    Color::Created,
                )
            } else {
                (
                    t!("Edited ({count})", count = group.len()),
                    IconName::AgentPen,
                    Color::Modified,
                )
            };
            let rows: Vec<_> = group
                .into_iter()
                .map(|(path, label, _)| {
                    let path = path.clone();
                    row(format!("activity-file-{label}"), icon, color, label.clone()).on_click(
                        cx.listener(move |panel, _, window, cx| {
                            panel.open_file(path.clone(), window, cx)
                        }),
                    )
                })
                .collect();
            sections.push(v_flex().w_full().child(muted(title)).children(rows));
        }
        let artifacts: Vec<_> = owners(agents, &self.scope)
            .into_iter()
            .filter_map(|index| agents.get(index))
            .flat_map(|agent| &agent.artifacts)
            .collect();
        if !artifacts.is_empty() {
            let title = t!("Artifacts ({count})", count = artifacts.len());
            let rows: Vec<_> = artifacts
                .into_iter()
                .map(|artifact| {
                    let url = artifact.url.to_string();
                    row(
                        format!("activity-artifact-{url}"),
                        IconName::AgentGlobal,
                        Color::Accent,
                        artifact.title.clone(),
                    )
                    .on_click(move |_, _, cx| cx.open_url(&url))
                })
                .collect();
            sections.push(v_flex().w_full().child(muted(title)).children(rows));
        }
        if sections.is_empty() {
            return v_flex().child(muted(t!("No files created or edited")));
        }
        let ran_commands = steps_in(agents, &self.scope)
            .iter()
            .any(|(_, step)| step.kind == StepKind::Command);
        v_flex()
            .w_full()
            .gap(px(INSPECTOR_PADDING))
            .children(sections)
            .children(ran_commands.then(|| {
                small(t!(
                    "Files that the agent's commands created or changed are not listed here."
                ))
            }))
    }

    fn render_agents(
        &self,
        rows: Vec<(usize, usize)>,
        agents: &[AgentActivity],
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let hover = palette.controls_hover;
        let rows: Vec<_> = rows
            .into_iter()
            .filter_map(|(index, level)| {
                let agent = agents.get(index)?;
                let id = agent.id.clone()?;
                let selector = format!("activity-agent-{id}");
                let mut about = vec![state_label(agent.state).to_string()];
                about.extend(agent.model.as_ref().map(ToString::to_string));
                about.push(t!("{count} steps", count = agent.steps.len()).to_string());
                about.extend(agent.tokens.map(|tokens| context_label(tokens).to_string()));
                about.extend(length(agent.started_at, agent.ended_at));
                Some(
                    v_flex()
                        .id(SharedString::from(selector.clone()))
                        .debug_selector(move || selector)
                        .w_full()
                        .pl(px(4. + level as f32 * LEVEL_INDENT))
                        .pr_1()
                        .py_0p5()
                        .rounded_sm()
                        .child(
                            h_flex()
                                .w_full()
                                .gap_1p5()
                                .child(state_icon(
                                    SharedString::from(format!("activity-agent-state-{id}")),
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
                                ),
                        )
                        .child(
                            div()
                                .pl(px(INSPECTOR_PADDING * 2.))
                                .child(small(about.join(" · ")).truncate()),
                        )
                        .cursor_pointer()
                        .hover(move |style| style.bg(hover))
                        .on_click(cx.listener(move |panel, _, _, cx| {
                            panel.tab = ActivityTab::All;
                            if panel.narrows {
                                panel.set_scope(Scope::Agent(Some(id.clone())), cx);
                            }
                            cx.emit(AgentPicked(id.clone()));
                            cx.notify();
                        })),
                )
            })
            .collect();
        v_flex().w_full().children(rows)
    }
}

impl Render for ActivityPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::from_theme(cx);
        let feed = self.feed.read(cx);
        let agents = feed.agents().clone();
        let root = v_flex()
            .debug_selector(|| "activity-panel".into())
            .w_full()
            .gap(px(INSPECTOR_PADDING));
        if agents.is_empty() {
            let message = if feed.is_reading() {
                t!("Reading what the chat did…")
            } else {
                t!("The chat was deleted, so what it did is gone too.")
            };
            return root.child(muted(message));
        }
        let steps = steps_in(&agents, &self.scope);
        let calls: Vec<OwnedStep> = steps
            .iter()
            .copied()
            .filter(|(_, step)| step.kind == StepKind::Mcp)
            .collect();
        let subagents = subagents_in(&agents, &self.scope);
        let count = |tab: ActivityTab| match tab {
            ActivityTab::All => steps.len(),
            ActivityTab::Mcp => calls.len(),
            ActivityTab::Files => {
                files_in(&agents, &self.scope).len()
                    + owners(&agents, &self.scope)
                        .into_iter()
                        .filter_map(|index| agents.get(index))
                        .map(|agent| agent.artifacts.len())
                        .sum::<usize>()
            }
            ActivityTab::Agents => subagents.len(),
        };
        let tabs = ActivityTab::ALL.map(|tab| {
            let key = format!("activity-tab-{}", tab.key());
            let selector = key.clone();
            div().debug_selector(move || selector).child(
                Button::new(
                    SharedString::from(key),
                    format!("{} {}", tab.label(), count(tab)),
                )
                .label_size(LabelSize::Small)
                .size(ButtonSize::Compact)
                .toggle_state(self.tab == tab)
                .on_click(cx.listener(move |panel, _, _, cx| {
                    panel.tab = tab;
                    cx.notify();
                })),
            )
        });
        let narrowed = match &self.scope {
            Scope::Agent(Some(id)) if self.narrows => agents
                .iter()
                .find(|agent| agent.id.as_ref() == Some(id))
                .map(|agent| {
                    h_flex()
                        .w_full()
                        .gap_1()
                        .child(
                            div().debug_selector(|| "activity-everyone".into()).child(
                                IconButton::new("activity-everyone", IconName::ArrowLeft)
                                    .icon_size(IconSize::Small)
                                    .tooltip(Tooltip::text(t!("Show every agent")))
                                    .on_click(cx.listener(|panel, _, _, cx| {
                                        panel.set_scope(Scope::Everyone, cx)
                                    })),
                            ),
                        )
                        .child(
                            Label::new(agent.title.clone())
                                .size(LabelSize::Small)
                                .truncate(),
                        )
                }),
            _ => None,
        };
        let empty = |text: SharedString| v_flex().child(muted(text));
        let body = match self.tab {
            ActivityTab::All if steps.is_empty() => empty(t!("No tools used yet")),
            ActivityTab::All => self.render_steps(steps, &agents, &palette, window, cx),
            ActivityTab::Mcp if calls.is_empty() => empty(t!("No MCP calls")),
            ActivityTab::Mcp => self.render_steps(calls, &agents, &palette, window, cx),
            ActivityTab::Files => self.render_files(&agents, &palette, cx),
            ActivityTab::Agents if subagents.is_empty() => empty(t!("No subagents")),
            ActivityTab::Agents => self.render_agents(subagents, &agents, &palette, cx),
        };
        root.children(narrowed)
            .child(h_flex().flex_wrap().gap_1().children(tabs))
            .child(body)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use agent_chat::ActivityFile;

    pub(crate) fn step(id: &str, kind: StepKind, spawned: Option<usize>) -> ActivityStep {
        ActivityStep {
            id: id.to_string().into(),
            kind,
            icon: IconName::AgentWidget,
            label: "Tool".into(),
            detail: id.to_string().into(),
            status: ToolStatus::Completed,
            started_at: None,
            ended_at: None,
            spawned,
        }
    }

    pub(crate) fn agent(
        id: Option<&str>,
        parent: Option<usize>,
        steps: Vec<ActivityStep>,
    ) -> AgentActivity {
        AgentActivity {
            id: id.map(|id| id.to_string().into()),
            parent,
            title: id.unwrap_or("chat").to_string().into(),
            task: "task".into(),
            icon: IconName::AgentClaude,
            model: None,
            state: AgentState::Done,
            tokens: None,
            started_at: None,
            ended_at: None,
            steps,
            files: Vec::new(),
            artifacts: Vec::new(),
        }
    }

    /// A chat that started `outer`, which started `inner`.
    pub(crate) fn nested() -> Vec<AgentActivity> {
        vec![
            agent(
                None,
                None,
                vec![
                    step("first", StepKind::Mcp, None),
                    step("outer", StepKind::Agent, Some(1)),
                    step("last", StepKind::Command, None),
                ],
            ),
            agent(
                Some("outer"),
                Some(0),
                vec![step("inner", StepKind::Agent, Some(2))],
            ),
            agent(
                Some("inner"),
                Some(1),
                vec![step("deep", StepKind::Mcp, None)],
            ),
        ]
    }

    fn ids(steps: Vec<OwnedStep>) -> Vec<String> {
        steps
            .into_iter()
            .map(|(owner, step)| format!("{owner}:{}", step.id))
            .collect()
    }

    #[test]
    fn steps_are_listed_latest_first_by_time_or_else_in_the_order_taken() {
        let mut agents = nested();
        assert_eq!(
            ids(steps_in(&agents, &Scope::Everyone)),
            ["0:last", "2:deep", "1:inner", "0:outer", "0:first"]
        );
        assert_eq!(
            ids(steps_in(&agents, &Scope::Agent(Some("inner".into())))),
            ["2:deep"]
        );
        // The subagent went on in the background after the chat's last step.
        for (agent, step, at) in [(0, 0, 1), (0, 1, 2), (0, 2, 3), (1, 0, 4), (2, 0, 5)] {
            agents[agent].steps[step].started_at = Some(at);
        }
        assert_eq!(
            ids(steps_in(&agents, &Scope::Everyone)),
            ["2:deep", "1:inner", "0:last", "0:outer", "0:first"]
        );
    }

    #[test]
    fn an_agent_whose_start_is_unknown_still_has_its_steps_listed() {
        let mut agents = nested();
        agents.push(agent(
            Some("lost"),
            Some(0),
            vec![step("found", StepKind::Read, None)],
        ));
        assert_eq!(ids(steps_in(&agents, &Scope::Everyone))[0], "3:found");
    }

    #[test]
    fn subagents_are_listed_below_the_agent_in_scope() {
        let agents = nested();
        assert_eq!(subagents_in(&agents, &Scope::Everyone), [(1, 0), (2, 1)]);
        assert_eq!(
            subagents_in(&agents, &Scope::Agent(Some("outer".into()))),
            [(2, 0)]
        );
        assert!(subagents_in(&agents, &Scope::Agent(Some("inner".into()))).is_empty());
        assert!(subagents_in(&agents, &Scope::Agent(Some("gone".into()))).is_empty());
    }

    #[test]
    fn a_file_two_agents_touched_is_listed_once() {
        let mut agents = nested();
        let file = |created| ActivityFile {
            path: "/work/a.md".into(),
            label: "a.md".into(),
            created,
        };
        agents[0].files = vec![file(false)];
        agents[2].files = vec![file(true)];
        assert_eq!(
            files_in(&agents, &Scope::Everyone),
            [("/work/a.md".into(), "a.md".into(), true)]
        );
        assert!(!files_in(&agents, &Scope::Agent(None))[0].2);
    }
}
