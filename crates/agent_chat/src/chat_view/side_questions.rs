//! The questions asked beside a chat with `/btw`, and their answers, over the message box.

use super::{
    ChatView,
    command_cards::{card, close_button},
    ui,
};
use crate::{agent_panel::mini_spinner, session::SideAnswer};
use gpui::{AnyElement, Context, IntoElement, ParentElement, Styled, Window, div, px};
use i18n::t;
use markdown::MarkdownElement;
use ui::{WithScrollbar as _, prelude::*};

const MAX_HEIGHT: f32 = 320.;
/// Keeps the scrollbar beside the text instead of over it.
const TEXT_RIGHT_PADDING: f32 = 18.;

impl ChatView {
    pub(super) fn ask_beside(
        &mut self,
        question: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if question.is_empty() {
            self.toast(t!("Write your question after /btw."), cx);
            return;
        }
        self.composer
            .update(cx, |editor, cx| editor.clear(window, cx));
        self.session
            .update(cx, |session, cx| session.ask_beside(question, cx));
        self.side_questions_scroll.scroll_to_bottom();
    }

    pub(super) fn render_side_questions(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let asked = self.session.read(cx).side_questions();
        if asked.is_empty() {
            return None;
        }
        let colors = cx.theme().colors();
        let mut style = Self::message_style(window, cx);
        // Meant for a message of the chat; here it would pull the next question up to the answer.
        style.container_style.margin.bottom = None;
        let rows: Vec<AnyElement> = asked
            .iter()
            .map(|asked| {
                // Far from the indexes of the chat's own messages, which share these keys.
                let key = usize::MAX - asked.id;
                let answer = match &asked.answer {
                    SideAnswer::Awaited => h_flex()
                        .gap(px(6.))
                        .text_size(ui(13.))
                        .text_color(colors.text_muted)
                        .child(mini_spinner(
                            format!("agent-side-question-{}", asked.id).into(),
                            cx,
                        ))
                        .child(t!("Answering…"))
                        .into_any_element(),
                    SideAnswer::Failed(reason) => div()
                        .text_size(ui(13.))
                        .text_color(cx.theme().status().error)
                        .child(reason.clone())
                        .into_any_element(),
                    SideAnswer::Given(markdown) => {
                        let view = cx.weak_entity();
                        MarkdownElement::new(markdown.clone(), style.clone())
                            .code_block_renderer(self.code_block_renderer(key, cx))
                            .table_actions(self.table_actions(key, cx))
                            .on_url_click(move |url, window, cx| {
                                view.update(cx, |this, cx| this.open_link(url, window, cx))
                                    .ok();
                            })
                            .into_any_element()
                    }
                };
                v_flex()
                    .flex_none()
                    .w_full()
                    .min_w_0()
                    .gap(px(4.))
                    .child(
                        div()
                            .text_size(ui(13.))
                            .text_color(colors.text_muted)
                            .child(asked.question.clone()),
                    )
                    .child(answer)
                    .into_any_element()
            })
            .collect();
        let close = close_button("agent-side-questions-close", cx, |this, cx| {
            this.session
                .update(cx, |session, cx| session.close_side_questions(cx))
        });
        Some(
            card(
                "agent-side-questions",
                t!("Side question"),
                t!("Not added to the chat"),
                Some(close),
                cx,
            )
                .child(
                    div()
                        .relative()
                        .child(
                            v_flex()
                                .id("agent-side-questions-list")
                                .max_h(px(MAX_HEIGHT))
                                .overflow_y_scroll()
                                .track_scroll(&self.side_questions_scroll)
                                .pl(px(14.))
                                .pr(px(TEXT_RIGHT_PADDING))
                                .pt(px(4.))
                                .pb(px(12.))
                                .gap(px(14.))
                                .children(rows),
                        )
                        .vertical_scrollbar_for(&self.side_questions_scroll, window, cx),
                )
                .into_any_element(),
        )
    }
}
