//! The note over the composer of a chat that carried out a node of a workflow. Once the node is
//! done the chat can still be talked to, but the workflow took what the node left at that moment:
//! the note says so, and lets the user hand over what is there now and run what comes after again.

use super::{ChatView, composer::TRAY_SIDE_INSET};
use crate::workflow_api::continue_run_at;
use crate::workflow_run::{Drivers, pause_label, runs_directory, show, use_new_result};
use crate::workflow_worktrees::workflow_of;
use gpui::{
    AnyElement, AppContext as _, Context, PromptButton, PromptLevel, SharedString, Subscription,
    Task, Window, px,
};
use i18n::t;
use orchestrator::{Pause, Run, Status};
use std::path::PathBuf;
use ui::prelude::*;
use util::ResultExt as _;

/// How a chat stands to the run it was made for.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Standing {
    /// Its node is done and the run ended: what the chat holds now may be used, which runs this
    /// many nodes again.
    Usable { after: usize },
    /// Its node is done and the workflow goes on.
    StillGoing,
    /// Its node is done, but has a part in how the coordinator split the work.
    Fixed,
    Failed,
    /// Its agent was cut off, and goes on in this chat.
    Paused(Pause),
    /// The node, or the whole workflow, ran again since.
    Superseded,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Node {
    run_path: PathBuf,
    id: String,
    title: SharedString,
    standing: Standing,
}

/// The saved run the chat belongs to, read once: one that nobody carries out does not change.
struct SavedNode {
    path: PathBuf,
    run: Run,
    is_latest: bool,
}

#[derive(Default)]
pub(super) struct WorkflowNote {
    node: Option<Node>,
    saved: Option<SavedNode>,
    using: bool,
    _reading: Option<Task<()>>,
    _runs: Option<Subscription>,
}

fn task_of<'a>(run: &'a Run, chat: &str) -> Option<&'a str> {
    run.states
        .iter()
        .find(|(_, state)| {
            state.chat.as_deref() == Some(chat)
                || state
                    .tries
                    .iter()
                    .any(|attempt| attempt.chat.as_deref() == Some(chat))
        })
        .map(|(id, _)| id.as_str())
}

/// `None` while the node works in the chat: what is said there does reach the workflow.
fn standing(run: &Run, id: &str, chat: &str, is_latest: bool) -> Option<Standing> {
    let state = run.states.get(id)?;
    if state.chat.as_deref() != Some(chat) || !is_latest {
        return Some(Standing::Superseded);
    }
    match state.status {
        Status::Running => None,
        Status::Paused => state.pause.clone().map(Standing::Paused),
        Status::Blocked | Status::Ready => Some(Standing::Superseded),
        Status::Failed => Some(Standing::Failed),
        Status::Done if !run.is_finished() => Some(Standing::StillGoing),
        Status::Done if run.may_use_result(id).is_err() => Some(Standing::Fixed),
        Status::Done => Some(Standing::Usable {
            after: run.tasks_after(id).len(),
        }),
    }
}

fn node(path: PathBuf, run: &Run, chat: &str, is_latest: bool) -> Option<Node> {
    let id = task_of(run, chat)?;
    let title = run
        .diagram
        .as_ref()
        .and_then(|diagram| diagram.nodes.iter().find(|node| node.id == id))
        .map(|node| node.title.clone())
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| id.to_string());
    Some(Node {
        run_path: path,
        id: id.to_string(),
        title: title.into(),
        standing: standing(run, id, chat, is_latest)?,
    })
}

fn saved_node(chat: &str) -> Option<SavedNode> {
    let runs = Run::saved_runs(&runs_directory());
    let found = runs.iter().position(|saved| task_of(&saved.run, chat).is_some())?;
    let run = &runs.get(found)?.run;
    let is_latest = !runs.iter().any(|other| {
        workflow_of(&other.run) == workflow_of(run) && other.run.started_at > run.started_at
    });
    let saved = runs.into_iter().nth(found)?;
    Some(SavedNode {
        path: saved.path,
        run: saved.run,
        is_latest,
    })
}

impl ChatView {
    /// Finds the workflow node this chat was made for and follows how it is doing.
    pub(super) fn follow_workflow_node(&mut self, cx: &mut Context<Self>) {
        if self.subagent.is_some() || !self.session.read(cx).metadata().workflow {
            return;
        }
        let chat = self.session.read(cx).metadata().id.clone();
        let reading = cx.background_spawn(async move { saved_node(&chat) });
        self.workflow_note._reading = Some(cx.spawn(async move |this, cx| {
            let saved = reading.await;
            this.update(cx, |this, cx| {
                this.workflow_note.saved = saved;
                this.sync_workflow_node(cx);
            })
            .ok();
        }));
        self.workflow_note._runs =
            Some(cx.observe_global::<Drivers>(|this, cx| this.sync_workflow_node(cx)));
        self.sync_workflow_node(cx);
    }

    fn sync_workflow_node(&mut self, cx: &mut Context<Self>) {
        let chat = self.session.read(cx).metadata().id.clone();
        let live = Drivers::runs(cx);
        let is_latest = |run: &Run| {
            !live.iter().any(|(_, other)| {
                workflow_of(other) == workflow_of(run) && other.started_at > run.started_at
            })
        };
        let saved = self.workflow_note.saved.as_ref();
        let found = live
            .iter()
            .find(|(_, run)| task_of(run, &chat).is_some())
            .map(|(path, run)| node(path.to_path_buf(), run, &chat, is_latest(run)))
            .or_else(|| {
                saved.map(|saved| {
                    let is_latest = saved.is_latest && is_latest(&saved.run);
                    node(saved.path.clone(), &saved.run, &chat, is_latest)
                })
            })
            .flatten();
        if self.workflow_note.node != found {
            self.workflow_note.node = found;
            cx.notify();
        }
    }

    fn use_workflow_result(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(node) = self.workflow_note.node.clone() else {
            return;
        };
        let Standing::Usable { after } = node.standing else {
            return;
        };
        if self.workflow_note.using || self.session.read(cx).is_working() {
            return;
        }
        let answer = (after > 0).then(|| {
            window.prompt(
                PromptLevel::Info,
                &t!("Run {count} nodes after \"{node}\" again?", count = after, node = node.title),
                Some(&t!(
                    "They start over in new chats from the files and the last reply of this chat as they are now. What they left before is replaced in this run, and their agents use tokens again."
                )),
                &[
                    PromptButton::new(t!("Run Again")),
                    PromptButton::cancel(t!("Cancel")),
                ],
                cx,
            )
        });
        self.workflow_note.using = true;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let agreed = match answer {
                Some(answer) => answer.await.ok() == Some(0),
                None => true,
            };
            let outcome = if agreed {
                let using = this.update_in(cx, |this, _, cx| {
                    let session = this.session.clone();
                    this.workspace.update(cx, |workspace, cx| {
                        use_new_result(workspace, node.run_path, node.id, session, cx)
                    })
                });
                match using {
                    Ok(Ok(using)) => using.await,
                    Ok(Err(error)) | Err(error) => Err(error),
                }
            } else {
                Ok(())
            };
            this.update(cx, |this, cx| {
                this.workflow_note.using = false;
                this.sync_workflow_node(cx);
                if let Err(error) = outcome {
                    log::error!("using the new result: {error:#}");
                    let message = t!(
                        "Couldn't use the new result: {error}",
                        error = format!("{error:#}")
                    )
                    .to_string();
                    this.workspace
                        .update(cx, |workspace, cx| show(workspace, message, cx))
                        .ok();
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn render_workflow_note(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let node = self.workflow_note.node.as_ref()?;
        let title = node.title.clone();
        let text = match &node.standing {
            Standing::Paused(pause) => t!(
                "Node \"{node}\" is paused. {reason}",
                node = title,
                reason = pause_label(pause, cx)
            ),
            Standing::Usable { .. } => t!(
                "Node \"{node}\" is done. What changes in this chat from here on does not go into the workflow.",
                node = title
            ),
            Standing::StillGoing => t!(
                "Node \"{node}\" is done. What changes in this chat from here on does not go into the workflow. Once the whole workflow has ended you can have it use the new result.",
                node = title
            ),
            Standing::Fixed => t!(
                "Node \"{node}\" is done. What changes in this chat from here on does not go into the workflow. The coordinator already worked from its result, so to use a new one run the workflow again.",
                node = title
            ),
            Standing::Failed => t!(
                "Node \"{node}\" failed. What changes in this chat from here on does not go into the workflow.",
                node = title
            ),
            Standing::Superseded => t!(
                "This is an earlier run of node \"{node}\". What changes in this chat does not go into the workflow.",
                node = title
            ),
        };
        let is_paused = matches!(node.standing, Standing::Paused(_));
        let button = match &node.standing {
            Standing::Paused(_) => Some(
                div()
                    .debug_selector(|| "agent-continue-workflow".into())
                    .child(
                        Button::new("agent-continue-workflow", t!("Continue"))
                            .label_size(LabelSize::Small)
                            .style(ButtonStyle::Outlined)
                            .disabled(self.session.read(cx).is_working())
                            .on_click(cx.listener(|this, _, window, cx| {
                                let Some(node) = this.workflow_note.node.clone() else {
                                    return;
                                };
                                let workspace = this.workspace.clone();
                                window.defer(cx, move |_, cx| {
                                    workspace
                                        .update(cx, |workspace, cx| {
                                            continue_run_at(workspace, &node.run_path, cx)
                                        })
                                        .log_err();
                                });
                            })),
                    ),
            ),
            Standing::Usable { after } => {
                let label = if *after == 0 {
                    t!("Use the new result")
                } else {
                    t!("Use the new result and run the nodes after it again")
                };
                Some(
                    div()
                        .debug_selector(|| "agent-use-workflow-result".into())
                        .child(
                            Button::new("agent-use-workflow-result", label)
                                .label_size(LabelSize::Small)
                                .style(ButtonStyle::Outlined)
                                .disabled(
                                    self.workflow_note.using || self.session.read(cx).is_working(),
                                )
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.use_workflow_result(window, cx)
                                })),
                        ),
                )
            }
            _ => None,
        };
        let colors = cx.theme().colors();
        Some(
            v_flex()
                .debug_selector(|| "agent-workflow-note".into())
                .mx(px(TRAY_SIDE_INSET))
                .mb(px(8.))
                .px(px(10.))
                .py(px(8.))
                .gap(px(6.))
                .items_start()
                .rounded_md()
                .border_1()
                .border_color(colors.border_variant)
                .bg(colors.elevated_surface_background)
                .child(
                    h_flex()
                        .w_full()
                        .items_start()
                        .gap(px(6.))
                        .child(
                            div().pt(px(2.)).child(
                                Icon::new(if is_paused {
                                    IconName::Warning
                                } else {
                                    IconName::Info
                                })
                                .size(IconSize::Small)
                                .color(if is_paused { Color::Warning } else { Color::Muted }),
                            ),
                        )
                        .child(
                            div().flex_1().min_w_0().child(
                                Label::new(text)
                                    .size(LabelSize::Small)
                                    .color(Color::Muted),
                            ),
                        ),
                )
                .children(button)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use orchestrator::Workflow;

    fn run() -> Run {
        Run::new(
            Workflow::parse(
                "name = \"w\"\n[[task]]\nid = \"api\"\nprompt = \"a\"\nretries = 1\n\
                 [[task]]\nid = \"ui\"\nprompt = \"b\"\ndepends_on = [\"api\"]\n",
            )
            .unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn a_chat_says_how_it_stands_to_its_node() {
        let mut run = run();
        run.start("api").unwrap();
        run.set_chat("api", "first").unwrap();
        assert_eq!(task_of(&run, "first"), Some("api"));
        assert_eq!(task_of(&run, "other"), None);
        assert_eq!(standing(&run, "api", "first", true), None, "it works there");
        let pause = Pause {
            cause: orchestrator::PauseCause::UsageLimit,
            message: "limit reached".into(),
            resume_at: Some(1),
            conflicted: Vec::new(),
        };
        run.pause("api", pause.clone()).unwrap();
        assert_eq!(
            standing(&run, "api", "first", true),
            Some(Standing::Paused(pause))
        );
        run.resume("api").unwrap();
        run.fail("api", "broke").unwrap();
        run.start("api").unwrap();
        run.set_chat("api", "second").unwrap();
        assert_eq!(task_of(&run, "first"), Some("api"));
        assert_eq!(
            standing(&run, "api", "first", true),
            Some(Standing::Superseded)
        );
        run.finish("api").unwrap();
        assert_eq!(
            standing(&run, "api", "second", true),
            Some(Standing::StillGoing)
        );
        run.start("ui").unwrap();
        run.set_chat("ui", "form").unwrap();
        run.fail("ui", "broke").unwrap();
        assert_eq!(standing(&run, "ui", "form", true), Some(Standing::Failed));
        assert_eq!(
            standing(&run, "api", "second", true),
            Some(Standing::Usable { after: 1 })
        );
        assert_eq!(
            standing(&run, "api", "second", false),
            Some(Standing::Superseded),
            "the workflow ran again since"
        );
    }
}
