//! What `/remote-control`, `/memory` and `/rewind` show over the message box.

use super::{ChatView, ui};
use crate::{
    agent_panel::mini_spinner,
    chat_style::{accent, icon, ink},
};
use agent_harness::{
    RemoteControlState,
    claude::{MemoryFile, MemoryScope, memory_files},
    view::single_line,
};
use anyhow::Context as _;
use gpui::{
    AnyElement, ClipboardItem, Context, Focusable as _, IntoElement, ParentElement, SharedString,
    Styled, Task, Window, div, px,
};
use i18n::t;
use ui::{Button, ButtonStyle, IconName, LabelSize, Tooltip, prelude::*};
use util::{ResultExt as _, paths::PathExt as _};

const LIST_MAX_HEIGHT: f32 = 240.;
const FILES_SHOWN: usize = 6;

pub(super) enum CommandCard {
    Memory(Vec<MemoryFile>),
    /// The message to go back to is still to be chosen.
    RewindTo,
    Rewind(Rewind),
}

pub(super) struct Rewind {
    /// The entry of the message to go back to before.
    index: usize,
    text: SharedString,
    /// The files that would be put back; `None` while Claude Code is asked.
    files: Option<Result<Vec<String>, SharedString>>,
    is_going_back: bool,
    _task: Task<()>,
}

/// A card over the message box: a title, a word on it and an optional close button.
pub(super) fn card(
    id: &'static str,
    title: impl IntoElement,
    note: impl IntoElement,
    close: Option<AnyElement>,
    cx: &App,
) -> Div {
    let colors = cx.theme().colors();
    v_flex()
        .debug_selector(move || id.into())
        .w_full()
        .mb(px(8.))
        .rounded(px(12.))
        .border_1()
        .border_color(colors.border)
        .bg(colors.elevated_surface_background)
        .overflow_hidden()
        .child(
            h_flex()
                .min_h(px(32.))
                .pl(px(14.))
                .pr(px(8.))
                .pt(px(8.))
                .gap(px(6.))
                .text_size(ui(12.))
                .child(title)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(colors.text_muted)
                        .child(note),
                )
                .children(close),
        )
}

pub(super) fn close_button(
    id: &'static str,
    cx: &Context<ChatView>,
    on_close: impl Fn(&mut ChatView, &mut Context<ChatView>) + 'static,
) -> AnyElement {
    icon_button(
        id,
        IconName::Close,
        t!("Close"),
        cx,
        move |this, window, cx| {
            on_close(this, cx);
            window.focus(&this.composer.focus_handle(cx), cx);
        },
    )
}

fn icon_button(
    id: &'static str,
    name: IconName,
    tooltip: SharedString,
    cx: &Context<ChatView>,
    on_click: impl Fn(&mut ChatView, &mut Window, &mut Context<ChatView>) + 'static,
) -> AnyElement {
    let hover = ink(0.08, cx);
    h_flex()
        .id(id)
        .debug_selector(move || id.into())
        .flex_none()
        .size(px(24.))
        .justify_center()
        .rounded(px(6.))
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .tooltip(Tooltip::text(tooltip))
        .child(icon(name, px(12.), cx.theme().colors().text_muted))
        .on_click(cx.listener(move |this, _, window, cx| on_click(this, window, cx)))
        .into_any_element()
}

fn card_text(text: impl IntoElement, cx: &App) -> Div {
    div()
        .px(px(14.))
        .pt(px(4.))
        .text_size(ui(13.))
        .text_color(cx.theme().colors().text_muted)
        .child(text)
}

fn card_buttons() -> Div {
    h_flex().flex_wrap().px(px(14.)).pt(px(8.)).pb(px(12.)).gap(px(6.))
}

impl ChatView {
    fn card_button(
        id: &'static str,
        label: SharedString,
        cx: &Context<Self>,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        div()
            .debug_selector(move || id.into())
            .child(
                Button::new(id, label)
                    .style(ButtonStyle::Outlined)
                    .label_size(LabelSize::Small)
                    .on_click(cx.listener(move |this, _, window, cx| on_click(this, window, cx))),
            )
            .into_any_element()
    }

    /// `/remote-control`, with the name to use or `off` after it.
    pub(super) fn run_remote_control(&mut self, argument: &str, cx: &mut Context<Self>) {
        let state = self.session.read(cx).remote_control().state;
        let is_on = matches!(
            state,
            RemoteControlState::Connecting | RemoteControlState::Connected
        );
        if argument.eq_ignore_ascii_case("off") {
            self.session
                .update(cx, |session, cx| session.turn_off_remote_control(cx));
        } else if is_on {
            self.toast(t!("Remote Control is on already."), cx);
        } else {
            let name = (!argument.is_empty()).then(|| argument.to_owned());
            let turned_on = self
                .session
                .update(cx, |session, cx| session.turn_on_remote_control(name, cx));
            if let Err(reason) = turned_on {
                self.toast(reason, cx);
            }
        }
    }

    pub(super) fn render_remote_control(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let now = self.session.read(cx).remote_control();
        let colors = cx.theme().colors();
        let turn_off = |label| {
            Self::card_button("agent-remote-control-off", label, cx, |this, _, cx| {
                this.session
                    .update(cx, |session, cx| session.turn_off_remote_control(cx))
            })
        };
        let header = |title: SharedString, mark: AnyElement| {
            card(
                "agent-remote-control",
                h_flex().flex_none().gap(px(6.)).child(mark).child(title),
                "",
                None,
                cx,
            )
        };
        let mark = |color| icon(IconName::RemoteControl, px(14.), color).into_any_element();
        let card = match now.state {
            RemoteControlState::Off => return None,
            RemoteControlState::Connecting => header(
                t!("Turning Remote Control on…"),
                mini_spinner("agent-remote-control-connecting".into(), cx).into_any_element(),
            )
            .child(card_buttons().child(turn_off(t!("Cancel")))),
            RemoteControlState::Connected => {
                let page = now.url.clone();
                let buttons = h_flex()
                    .flex_none()
                    .gap(px(2.))
                    .children(page.map(|page| {
                        let link = page.clone();
                        h_flex()
                            .gap(px(2.))
                            .child(icon_button(
                                "agent-remote-control-open",
                                IconName::Globe,
                                t!("Open in Web"),
                                cx,
                                move |_, _, cx| cx.open_url(&page),
                            ))
                            .child(icon_button(
                                "agent-remote-control-copy",
                                IconName::Link,
                                t!("Copy Link"),
                                cx,
                                move |this, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(link.clone()));
                                    this.toast(t!("Copied the link."), cx);
                                },
                            ))
                    }))
                    .child(icon_button(
                        "agent-remote-control-off",
                        IconName::Power,
                        t!("Turn Off"),
                        cx,
                        |this, _, cx| {
                            this.session
                                .update(cx, |session, cx| session.turn_off_remote_control(cx))
                        },
                    ));
                // It stays there for as long as it is on, so it takes one line only.
                let title = h_flex()
                    .id("agent-remote-control-title")
                    .flex_none()
                    .gap(px(6.))
                    .child(mark(accent(cx)))
                    .child(t!("Remote Control is on"))
                    .tooltip(Tooltip::text(t!(
                        "Go on with this chat on claude.ai or in the Claude app, signed in to the same account. What is written there runs on this computer, as long as Crab is open."
                    )));
                card(
                    "agent-remote-control",
                    title,
                    t!("What you write in the Claude app runs here"),
                    Some(buttons.into_any_element()),
                    cx,
                )
                .pb(px(8.))
            }
            RemoteControlState::Failed => {
                header(t!("Remote Control is off"), mark(colors.text_muted))
                    .child(card_text(
                        match &now.problem {
                            Some(problem) => SharedString::from(problem.clone()),
                            None => t!("Claude Code could not turn it on."),
                        },
                        cx,
                    ))
                    .child(
                        card_buttons()
                            .child(Self::card_button(
                                "agent-remote-control-again",
                                t!("Try Again"),
                                cx,
                                |this, _, cx| this.run_remote_control("", cx),
                            ))
                            .child(turn_off(t!("Close"))),
                    )
            }
        };
        Some(card.into_any_element())
    }

    pub(super) fn show_memory(&mut self, cx: &mut Context<Self>) {
        let directory = self.session.read(cx).metadata().cwd.clone();
        self.command_card = Some(CommandCard::Memory(memory_files(&directory)));
        cx.notify();
    }

    fn open_memory(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(CommandCard::Memory(files)) = &self.command_card else {
            return;
        };
        let Some(path) = files.get(index).map(|file| file.path.clone()) else {
            return;
        };
        self.command_card = None;
        cx.notify();
        let made = cx.background_spawn({
            let path = path.clone();
            async move {
                if let Some(directory) = path.parent() {
                    std::fs::create_dir_all(directory)?;
                }
                std::fs::OpenOptions::new()
                    .append(true)
                    .create(true)
                    .open(&path)
                    .with_context(|| format!("cannot open {}", path.display()))?;
                anyhow::Ok(())
            }
        });
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |this, cx| {
            let opened = async {
                made.await?;
                workspace
                    .update_in(cx, |workspace, window, cx| {
                        workspace.open_abs_path(path, Default::default(), window, cx)
                    })?
                    .await
            };
            if let Err(error) = opened.await {
                this.update(cx, |this, cx| this.toast(format!("{error:#}"), cx))
                    .log_err();
            }
        })
        .detach();
    }

    pub(super) fn show_rewind(&mut self, cx: &mut Context<Self>) {
        let session = self.session.read(cx);
        if session.is_busy() {
            self.toast(t!("Stop the agent first, then go back."), cx);
        } else if session.rewind_points().is_empty() {
            self.toast(
                t!(
                    "There is no message to go back to. Only those sent since this version of Crab can be taken back."
                ),
                cx,
            );
        } else {
            self.command_card = Some(CommandCard::RewindTo);
            cx.notify();
        }
    }

    pub(super) fn choose_rewind(&mut self, index: usize, text: SharedString, cx: &mut Context<Self>) {
        let asking = self
            .session
            .update(cx, |session, cx| session.rewind_files(index, true, cx));
        let task = cx.spawn(async move |this, cx| {
            let files = asking.await.map_err(|error| format!("{error:#}").into());
            this.update(cx, |this, cx| {
                if let Some(CommandCard::Rewind(rewind)) = &mut this.command_card {
                    rewind.files = Some(files);
                    cx.notify();
                }
            })
            .log_err();
        });
        self.command_card = Some(CommandCard::Rewind(Rewind {
            index,
            text,
            files: None,
            is_going_back: false,
            _task: task,
        }));
        cx.notify();
    }

    #[cfg(test)]
    pub(super) fn knows_files_to_rewind_for_test(&self) -> bool {
        matches!(
            &self.command_card,
            Some(CommandCard::Rewind(Rewind { files: Some(Ok(files)), .. })) if !files.is_empty()
        )
    }

    fn rewind(&mut self, with_files: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(CommandCard::Rewind(rewind)) = &mut self.command_card else {
            return;
        };
        if rewind.is_going_back {
            return;
        }
        // It can have gone to work since the card was opened, and needs its files as they are.
        if self.session.read(cx).is_busy() {
            self.toast(t!("Stop the agent first, then go back."), cx);
            return;
        }
        rewind.is_going_back = true;
        let index = rewind.index;
        let files = if with_files {
            self.session
                .update(cx, |session, cx| session.rewind_files(index, false, cx))
        } else {
            Task::ready(Ok(Vec::new()))
        };
        let task = cx.spawn_in(window, async move |this, cx| {
            let files = files.await;
            this.update_in(cx, |this, window, cx| {
                // Nothing is taken back when the files are not: the two belong together.
                if let Err(error) = files {
                    if let Some(CommandCard::Rewind(rewind)) = &mut this.command_card {
                        rewind.is_going_back = false;
                        rewind.files = Some(Err(format!("{error:#}").into()));
                    }
                    cx.notify();
                    return;
                }
                this.command_card = None;
                let prompt = this
                    .session
                    .update(cx, |session, cx| session.rewind_chat(index, cx));
                match prompt {
                    Some(prompt) => this.restore_prompt(prompt, window, cx),
                    None => this.toast(
                        t!("The agent went to work meanwhile, so the chat stays as it is."),
                        cx,
                    ),
                }
                cx.notify();
            })
            .log_err();
        });
        if let Some(CommandCard::Rewind(rewind)) = &mut self.command_card {
            rewind._task = task;
        }
        cx.notify();
    }

    pub(super) fn render_command_card(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let close = |cx: &Context<Self>| {
            close_button("agent-command-card-close", cx, |this, cx| {
                this.command_card = None;
                cx.notify();
            })
        };
        let row = |key: SharedString| {
            let hover = ink(0.06, cx);
            h_flex()
                .id(key.clone())
                .debug_selector(move || key.to_string())
                .flex_none()
                .w_full()
                .px(px(8.))
                .py(px(6.))
                .gap(px(8.))
                .rounded(px(6.))
                .text_size(ui(13.))
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
        };
        let list = || {
            v_flex()
                .id("agent-command-card-list")
                .max_h(px(LIST_MAX_HEIGHT))
                .overflow_y_scroll()
                .px(px(6.))
                .pt(px(4.))
                .pb(px(8.))
        };
        let muted = cx.theme().colors().text_muted;
        let card = match self.command_card.as_ref()? {
            CommandCard::Memory(files) => card(
                "agent-memory",
                t!("Memory"),
                t!("What Claude reads at the start of every chat"),
                Some(close(cx)),
                cx,
            )
            .child(list().children(files.iter().enumerate().map(|(index, file)| {
                let scope = match file.scope {
                    MemoryScope::User => t!("For all your projects"),
                    MemoryScope::Project => t!("For this project, shared"),
                    MemoryScope::Local => t!("For this project, only yours"),
                    MemoryScope::Notes => t!("Claude's own notes"),
                };
                row(format!("agent-memory-{index}").into())
                    .child(div().flex_none().child(scope))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(muted)
                            .child(file.path.compact().to_string_lossy().into_owned()),
                    )
                    .when(!file.exists, |this| {
                        this.child(div().flex_none().text_color(muted).child(t!("New")))
                    })
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.open_memory(index, window, cx)),
                    )
            }))),
            CommandCard::RewindTo => card(
                "agent-rewind",
                t!("Go Back"),
                t!("Choose the message to go back to before"),
                Some(close(cx)),
                cx,
            )
            .child(list().children(self.session.read(cx).rewind_points().into_iter().map(
                |(index, text)| {
                    row(format!("agent-rewind-{index}").into())
                        .child(div().min_w_0().truncate().child(single_line(&text)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.choose_rewind(index, text.clone(), cx)
                        }))
                },
            ))),
            CommandCard::Rewind(rewind) => card(
                "agent-rewind",
                t!("Go Back"),
                single_line(&rewind.text),
                (!rewind.is_going_back).then(|| close(cx)),
                cx,
            )
            .map(|this| match &rewind.files {
                _ if rewind.is_going_back => this.child(
                    card_text(t!("Going back…"), cx).pb(px(12.)),
                ),
                None => this.child(
                    card_text(
                        h_flex()
                            .gap(px(6.))
                            .child(mini_spinner("agent-rewind-files".into(), cx))
                            .child(t!("Looking for the files Claude edited since…")),
                        cx,
                    )
                    .pb(px(12.)),
                ),
                Some(files) => {
                    let has_files = files.as_ref().is_ok_and(|files| !files.is_empty());
                    this.child(card_text(
                        t!("This message and all after it leave the chat, and Claude forgets them."),
                        cx,
                    ))
                    .child(match files {
                        Ok(files) if files.is_empty() => {
                            card_text(t!("Claude edited no files since."), cx)
                        }
                        Ok(files) => card_text(
                            v_flex()
                                .child(t!(
                                    "These files can go back to how they were, also where you edited them since. What commands changed stays."
                                ))
                                .children(files.iter().take(FILES_SHOWN).map(|file| {
                                    div()
                                        .truncate()
                                        .text_color(cx.theme().colors().text)
                                        .child(
                                            std::path::Path::new(file)
                                                .compact()
                                                .to_string_lossy()
                                                .into_owned(),
                                        )
                                }))
                                .when(files.len() > FILES_SHOWN, |this| {
                                    this.child(t!(
                                        "and {count} more",
                                        count = files.len() - FILES_SHOWN
                                    ))
                                }),
                            cx,
                        ),
                        Err(reason) => card_text(
                            t!("The files can't be put back: {reason}", reason = reason),
                            cx,
                        ),
                    })
                    .child(
                        card_buttons()
                            .when(has_files, |this| {
                                this.child(Self::card_button(
                                    "agent-rewind-both",
                                    t!("Chat and Files"),
                                    cx,
                                    |this, window, cx| this.rewind(true, window, cx),
                                ))
                            })
                            .child(Self::card_button(
                                "agent-rewind-chat",
                                t!("Only the Chat"),
                                cx,
                                |this, window, cx| this.rewind(false, window, cx),
                            )),
                    )
                }
            }),
        };
        Some(card.into_any_element())
    }

    /// Beside the model: that Claude only plans for now, with a way out.
    pub(super) fn render_planning(&self, cx: &Context<Self>) -> Option<AnyElement> {
        if !self.session.read(cx).is_planning() {
            return None;
        }
        let hover = ink(0.06, cx);
        Some(
            h_flex()
                .id("agent-planning")
                .debug_selector(|| "agent-planning".into())
                .flex_none()
                .h(px(24.))
                .px(px(8.))
                .gap(px(4.))
                .rounded(px(12.))
                .border_1()
                .border_color(cx.theme().colors().border)
                .text_size(ui(12.))
                .text_color(accent(cx))
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
                .tooltip(Tooltip::text(t!(
                    "Claude plans and changes nothing until you approve its plan. Click to let it work right away."
                )))
                .child(t!("Planning"))
                .child(icon(IconName::Close, px(10.), accent(cx)))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.session
                        .update(cx, |session, cx| session.set_planning(false, cx))
                }))
                .into_any_element(),
        )
    }
}
