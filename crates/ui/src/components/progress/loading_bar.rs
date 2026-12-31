use std::time::Duration;

use gpui::{Animation, AnimationExt as _, Task};

use crate::prelude::*;

const DELAY: Duration = Duration::from_millis(300);
const DURATION: Duration = Duration::from_secs(4);
const BIT_WIDTH: f32 = 0.02;

/// A thin line that runs along an edge of its parent, which must be positioned, while something
/// loads that cannot say how far it got.
#[derive(IntoElement)]
pub struct LoadingBar {
    id: ElementId,
    delayed: bool,
    at_top: bool,
}

struct Delay {
    is_over: bool,
    _timer: Task<()>,
}

impl LoadingBar {
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            delayed: false,
            at_top: false,
        }
    }

    /// Stays hidden at first, so that what loads quickly does not make it flash.
    pub fn delayed(mut self) -> Self {
        self.delayed = true;
        self
    }

    /// Runs along the top edge instead of the bottom one.
    pub fn at_top(mut self) -> Self {
        self.at_top = true;
        self
    }

    // Not a step of the animation: those are skipped when motion is reduced.
    fn is_held_back(&self, window: &mut Window, cx: &mut App) -> bool {
        if !self.delayed {
            return false;
        }
        let key = ElementId::from((self.id.clone(), "delay"));
        let delay = window.use_keyed_state(key, cx, |_, cx| Delay {
            is_over: false,
            _timer: cx.spawn(async move |this, cx| {
                cx.background_executor().timer(DELAY).await;
                this.update(cx, |delay: &mut Delay, cx| {
                    delay.is_over = true;
                    cx.notify();
                })
                .ok();
            }),
        });
        !delay.read(cx).is_over
    }
}

impl RenderOnce for LoadingBar {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        if self.is_held_back(window, cx) {
            return div().absolute();
        }
        let line = div()
            .absolute()
            .top_0()
            .h_full()
            .bg(cx.theme().colors().text_accent);
        div()
            .debug_selector(|| "loading-bar".into())
            .absolute()
            .left_0()
            .map(|this| {
                if self.at_top {
                    this.top_0()
                } else {
                    this.bottom_0()
                }
            })
            .w_full()
            .h(px(2.))
            .overflow_hidden()
            .map(|this| {
                if cx.reduce_motion() {
                    return this.child(line.left_0().w_full());
                }
                this.child(line.with_animation(
                    self.id,
                    Animation::new(DURATION).repeat(),
                    |line, delta| {
                        let width = BIT_WIDTH * (3. - 2. * (2. * delta - 1.).abs());
                        line.left(relative(delta * (1. - width))).w(relative(width))
                    },
                ))
            })
    }
}
