use futures::channel::oneshot::Canceled;
use gpui::{App, AppContext as _, PromptButton, PromptLevel, SharedString, Task, Window};
use i18n::t;

pub fn confirm_prompt(
    level: PromptLevel,
    message: &str,
    detail: Option<&str>,
    confirm_label: impl Into<SharedString>,
    window: &mut Window,
    cx: &mut App,
) -> Task<Result<bool, Canceled>> {
    let receiver = window.prompt(
        level,
        message,
        detail,
        &[
            PromptButton::new(confirm_label),
            PromptButton::cancel(t!("Cancel")),
        ],
        cx,
    );
    cx.background_spawn(async move { Ok(receiver.await? == 0) })
}
