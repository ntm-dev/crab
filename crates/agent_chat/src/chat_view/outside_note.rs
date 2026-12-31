//! A chat that shows a session running outside Crab: the note over its composer that says so, and
//! what sending a message to it does (see [`crate::outside_sessions`]).

use super::{ChatView, composer::note_surface};
use crate::{
    agent_panel::{chat_roots, mini_spinner, open_chat},
    outside_sessions::{place, refresh, root_of, what_it_does},
    session::Prompt,
    terminal_chats::{show_terminal, terminal_of},
    workflow_run::show,
};
use agent_harness::{RunningSession, RunningState, SessionProcess};
use anyhow::Result;
use gpui::{
    AnyElement, AsyncWindowContext, Context, PromptButton, PromptLevel, WeakEntity, Window, px,
};
use i18n::t;
use ui::{Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::item::ItemEvent;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum TakingOver {
    #[default]
    No,
    Asking,
    Ending,
}

/// Whether the chat can still be written to there once its agent has nothing left to do. Such a
/// session is only listed while it works, so one that is not listed has not ended.
fn window_stays(running: &RunningSession) -> bool {
    running.process == SessionProcess::Service
}

/// Whether the user lets the session outside `view` shows be ended, having been told what that
/// cuts off. One that ended by itself needs no asking.
async fn agreed(view: &WeakEntity<ChatView>, cx: &mut AsyncWindowContext) -> Result<bool> {
    let mut cut_off = look(view, cx).await?;
    loop {
        let Seen::Running(doing) = &cut_off else {
            return Ok(true);
        };
        let agent = view.read_with(cx, |view, cx| {
            let session = view.session.read(cx);
            let stays = session.outside().is_some_and(window_stays);
            stays.then(|| session.kind().label())
        })?;
        let detail = format!(
            "{}\n\n{}",
            match agent {
                Some(agent) => t!(
                    "Two places can't write the same chat. {agent} stops what it is doing there, and the chat goes on here with your message. Its window stays open: don't write in this chat there any more.",
                    agent = agent
                ),
                None => t!(
                    "Two places can't write the same chat. The session outside Crab is ended, and the chat goes on here with your message."
                ),
            },
            doing.clone().unwrap_or_else(|| {
                t!("It is doing nothing right now, so nothing is cut off.").to_string()
            })
        );
        let answer = view.update_in(cx, |_, window, cx| {
            window.prompt(
                PromptLevel::Warning,
                &t!("End the session outside Crab?"),
                Some(&detail),
                &[
                    PromptButton::new(t!("End It and Continue Here")),
                    PromptButton::cancel(t!("Cancel")),
                ],
                cx,
            )
        })?;
        if answer.await.ok() != Some(0) {
            return Ok(false);
        }
        let was_idle = doing.is_none();
        cut_off = look(view, cx).await?;
        // It may have begun something while the question was open, which the user was not told.
        if !(was_idle && matches!(cut_off, Seen::Running(Some(_)))) {
            return Ok(true);
        }
    }
}

enum Seen {
    Ended,
    /// With what ending it cuts off.
    Running(Option<String>),
}

/// How the session outside is right now: what was last listed may be some seconds old.
async fn look(view: &WeakEntity<ChatView>, cx: &mut AsyncWindowContext) -> Result<Seen> {
    let listed = view.update(cx, |view, cx| {
        let kind = view.session.read(cx).kind();
        refresh(&view.store, kind, cx)
    })?;
    listed.await.log_err();
    view.read_with(cx, |view, cx| {
        let session = view.session.read(cx);
        if session.outside_ended() && !session.outside().is_some_and(window_stays) {
            Seen::Ended
        } else {
            Seen::Running(what_it_does(session))
        }
    })
}

impl ChatView {
    /// Whether this chat only shows a session running outside Crab.
    pub(crate) fn is_outside(&self, cx: &App) -> bool {
        self.session.read(cx).outside().is_some()
    }

    /// Asks before the session outside is ended, then goes on with its chat here, starting with
    /// what is in the composer. That stays there until all of it worked.
    pub(super) fn ask_to_take_over(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.taking_over != TakingOver::No {
            return;
        }
        self.taking_over = TakingOver::Asking;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let agreed = agreed(&this, cx).await.log_err().unwrap_or_default();
            this.update_in(cx, |this, window, cx| {
                if agreed {
                    this.take_over(window, cx);
                } else {
                    this.taking_over = TakingOver::No;
                    cx.notify();
                }
            })
            .log_err();
        })
        .detach();
    }

    /// What is in the composer, which stays there.
    fn written(&self, cx: &App) -> Prompt {
        let text = self.composer.read(cx).text(cx);
        Prompt {
            skills: self
                .composer_skills
                .iter()
                .filter(|skill| text.contains(&format!("${}", skill.name)))
                .cloned()
                .collect(),
            attachments: self.attachments.clone(),
            text,
        }
    }

    fn take_over(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self.session.clone();
        let roots = chat_roots(&self.project, cx);
        let root = shown
            .read(cx)
            .outside()
            .and_then(|running| root_of(running, &roots));
        let taking = self
            .store
            .update(cx, |store, cx| store.take_over(&shown, root, cx));
        self.taking_over = TakingOver::Ending;
        cx.notify();
        let workspace = self.workspace.clone();
        // Kept to send it even when the tab is closed meanwhile.
        let written = self.written(cx);
        cx.spawn_in(window, async move |this, cx| {
            let taken = taking.await;
            let written = this
                .update(cx, |this, cx| {
                    this.taking_over = TakingOver::No;
                    cx.notify();
                    this.written(cx)
                })
                .unwrap_or(written);
            match taken {
                Ok(session) => {
                    session.update(cx, |session, cx| session.send_message(written, cx));
                    workspace
                        .update_in(cx, |workspace, window, cx| {
                            open_chat(workspace, session, window, cx)
                        })
                        .log_err();
                    // Closed once the other is there, so that no other tab shows in between.
                    this.update(cx, |_, cx| cx.emit(ItemEvent::CloseItem))
                        .log_err();
                }
                Err(error) => {
                    log::error!("taking over a session: {error:#}");
                    let message = t!(
                        "Couldn't continue the chat in Crab: {error}",
                        error = format!("{error:#}")
                    )
                    .to_string();
                    workspace
                        .update(cx, |workspace, cx| show(workspace, message, cx))
                        .log_err();
                }
            }
        })
        .detach();
    }

    pub(super) fn render_outside_note(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let session = self.session.read(cx);
        let running = session.outside()?;
        let state = match &running.state {
            _ if self.taking_over == TakingOver::Ending => t!("Ending it…"),
            _ if session.outside_ended() && window_stays(running) => t!("Idle"),
            _ if session.outside_ended() => t!("Ended"),
            RunningState::Working => t!("Working"),
            RunningState::Waiting { .. } => t!("Waiting for your answer there"),
            RunningState::Idle => t!("Idle"),
        };
        let text = if session.outside_ended() && !window_stays(running) {
            t!("This session ran outside and has ended. Send a message to continue it here.")
        } else {
            t!(
                "This session runs outside, and you are reading along. Sending a message ends it there and continues it here; Crab asks first."
            )
        };
        let at_work = session.is_working() && self.taking_over != TakingOver::Ending;
        let shown_in = (!session.outside_ended())
            .then(|| terminal_of(&self.workspace, running, cx))
            .flatten()
            .map(|terminal| terminal.downgrade());
        Some(
            note_surface(true, cx)
                .debug_selector(|| "agent-outside-note".into())
                .gap(px(2.))
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_x(px(6.))
                        .child(
                            Icon::new(IconName::Terminal)
                                .size(IconSize::Small)
                                .color(Color::Warning),
                        )
                        .child(
                            Label::new(format!("{} ·", place(running))).size(LabelSize::Small),
                        )
                        .when(at_work, |this| {
                            this.child(mini_spinner(
                                format!("agent-outside-note-working-{}", running.id).into(),
                                cx,
                            ))
                        })
                        .child(Label::new(state).size(LabelSize::Small))
                        .when_some(shown_in, |this, terminal| {
                            let workspace = self.workspace.clone();
                            this.child(
                                div()
                                    .debug_selector(|| "agent-outside-show-terminal".into())
                                    .ml_auto()
                                    .child(
                                        // The note starts with a terminal icon already.
                                        IconButton::new(
                                            "agent-outside-show-terminal",
                                            IconName::ArrowUpRight,
                                        )
                                        .icon_size(IconSize::Small)
                                        .aria_label(t!("Show Terminal"))
                                        .tooltip(Tooltip::text(t!("Show Terminal")))
                                        .on_click(move |_, window, cx| {
                                            show_terminal(&workspace, &terminal, window, cx)
                                        }),
                                    ),
                            )
                        }),
                )
                .child(
                    Label::new(text)
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AgentKind, session::tests::new_store};
    use agent_harness::{AgentEvent, ToolCall};
    use gpui::{Entity, TestAppContext, VisualTestContext};
    use project::{FakeFs, Project};
    use workspace::Workspace;

    struct Setup {
        workspace: Entity<Workspace>,
        view: Entity<ChatView>,
        _directory: tempfile::TempDir,
    }

    /// A tab that shows session `id`, which runs a command right now.
    async fn setup<'a>(
        id: &str,
        cx: &'a mut TestAppContext,
    ) -> (Setup, &'a mut VisualTestContext) {
        setup_with(AgentKind::Claude, SessionProcess::Foreground(77), id, cx).await
    }

    async fn setup_with<'a>(
        kind: AgentKind,
        process: SessionProcess,
        id: &str,
        cx: &'a mut TestAppContext,
    ) -> (Setup, &'a mut VisualTestContext) {
        cx.update(|cx| {
            workspace::AppState::test(cx);
            editor::init(cx);
            crate::chat_panel::init(cx);
        });
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        store.update(cx, |store, _| {
            store.skip_plan_usage();
            store.without_opencode_service(directory.path());
        });
        let running = RunningSession {
            id: id.into(),
            agent: kind.harness_id(),
            title: "Fix the login".into(),
            cwd: "/crab/outside".into(),
            state: RunningState::Working,
            process,
            started_at: 1,
            web_id: None,
        };
        let events = vec![
            AgentEvent::UserMessage {
                text: "Fix the login".into(),
            },
            AgentEvent::ToolCall {
                id: "one".into(),
                call: ToolCall::Exec {
                    command: "cargo test".into(),
                },
            },
        ];
        let session = store.update(cx, |store, cx| {
            store.add_outside(kind, running, events, cx)
        });
        let project = Project::test(FakeFs::new(cx.executor()), [], cx).await;
        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
        let view = workspace.update_in(cx, |workspace, window, cx| {
            let weak_workspace = cx.entity().downgrade();
            let view =
                cx.new(|cx| ChatView::new(session, store, project, weak_workspace, window, cx));
            workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx);
            view
        });
        view.update_in(cx, |view, window, cx| {
            view.composer
                .update(cx, |editor, cx| editor.set_text("go on", window, cx));
        });
        cx.run_until_parked();
        let setup = Setup {
            workspace,
            view,
            _directory: directory,
        };
        (setup, cx)
    }

    fn send(setup: &Setup, cx: &mut VisualTestContext) {
        setup.view.update_in(cx, |view, window, cx| {
            view.send(&crate::Send, window, cx);
        });
        cx.run_until_parked();
    }

    fn typed(setup: &Setup, cx: &mut VisualTestContext) -> String {
        setup
            .view
            .read_with(cx, |view, cx| view.composer.read(cx).text(cx))
    }

    fn tabs(setup: &Setup, cx: &mut VisualTestContext) -> Vec<Entity<ChatView>> {
        setup.workspace.read_with(cx, |workspace, cx| {
            workspace.items_of_type::<ChatView>(cx).collect()
        })
    }

    fn until(cx: &mut VisualTestContext, mut done: impl FnMut(&mut VisualTestContext) -> bool) {
        for _ in 0..500 {
            cx.run_until_parked();
            if done(cx) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("it never got that far");
    }

    fn answer(setup: &Setup, button: &str, cx: &mut VisualTestContext) {
        send(setup, cx);
        until(cx, |cx| cx.has_pending_prompt());
        let (_, detail) = cx.pending_prompt().expect("the user is asked");
        assert!(detail.contains("cargo test"), "{detail}");
        cx.simulate_prompt_answer(button);
        until(cx, |cx| {
            setup
                .view
                .read_with(cx, |view, _| view.taking_over == TakingOver::No)
        });
    }

    /// The test agent lists the session `stays` and fails to stop it. It lists no other.
    #[gpui::test]
    async fn a_session_goes_on_outside_unless_the_user_agrees_and_it_ended(
        cx: &mut TestAppContext,
    ) {
        let (setup, cx) = setup("stays", cx).await;
        assert!(cx.debug_bounds("agent-outside-note").is_some());
        for button in ["Cancel", "End It and Continue Here"] {
            answer(&setup, button, cx);
            assert_eq!(tabs(&setup, cx), vec![setup.view.clone()]);
            assert!(setup.view.read_with(cx, |view, cx| view.is_outside(cx)));
            assert_eq!(typed(&setup, cx), "go on", "nothing the user wrote is lost");
        }
    }

    #[gpui::test]
    async fn a_chat_whose_window_stays_open_is_asked_about_even_when_idle(
        cx: &mut TestAppContext,
    ) {
        let (setup, cx) =
            setup_with(AgentKind::Opencode, SessionProcess::Service, "idle", cx).await;
        send(&setup, cx);
        until(cx, |cx| cx.has_pending_prompt());
        assert!(setup.view.read_with(cx, |view, cx| {
            view.session.read(cx).outside_ended()
        }));
        let (_, detail) = cx.pending_prompt().expect("the user is asked");
        for part in ["window stays open", "doing nothing right now"] {
            assert!(detail.contains(part), "{part} in {detail}");
        }
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        assert_eq!(tabs(&setup, cx), vec![setup.view.clone()]);
        assert_eq!(typed(&setup, cx), "go on");
    }

    #[gpui::test]
    async fn a_session_that_ended_goes_on_in_crab(cx: &mut TestAppContext) {
        let (setup, cx) = setup("ended", cx).await;
        send(&setup, cx);
        until(cx, |cx| {
            let tabs = tabs(&setup, cx);
            tabs.len() == 1 && tabs[0] != setup.view
        });
        assert!(!cx.has_pending_prompt());
        tabs(&setup, cx)[0].read_with(cx, |view, cx| {
            let session = view.session().read(cx);
            assert!(session.outside().is_none());
            let metadata = session.metadata();
            assert_eq!(metadata.native_session_id.as_deref(), Some("ended"));
            assert!(metadata.fork_source.is_none() && metadata.fork_context.is_none());
            let said = serde_json::to_string(&session.serialized_entries(cx)).unwrap();
            for part in ["Fix the login", "Looking at it.", "go on"] {
                assert!(said.contains(part), "{part} in {said}");
            }
        });
    }
}
