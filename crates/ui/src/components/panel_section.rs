use std::rc::Rc;

use gpui::{
    AnyElement, ClickEvent, Div, ElementId, MouseButton, MouseDownEvent, Stateful, deferred,
};
use smallvec::SmallVec;

use crate::prelude::*;
use crate::scaled_px;

pub const SECTION_HEADER_HEIGHT: f32 = 22.;
pub const PANEL_TITLE_HEIGHT: f32 = 35.;
const SASH_THICKNESS: f32 = 4.;

#[derive(IntoElement)]
pub struct PanelTitle {
    title: SharedString,
    actions: SmallVec<[AnyElement; 2]>,
}

impl PanelTitle {
    pub fn new(title: impl Into<SharedString>) -> Self {
        Self {
            title: title.into(),
            actions: SmallVec::new(),
        }
    }

    pub fn action(mut self, action: impl IntoElement) -> Self {
        self.actions.push(action.into_any_element());
        self
    }
}

impl RenderOnce for PanelTitle {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        h_flex()
            .w_full()
            .h(scaled_px(PANEL_TITLE_HEIGHT))
            .flex_none()
            .pl(px(6.))
            .pr_1()
            .gap_2()
            .justify_between()
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .child(Label::new(self.title).single_line().truncate()),
            )
            .child(h_flex().flex_none().children(self.actions))
    }
}

#[derive(Clone)]
pub struct DraggedSection<K: 'static + Clone> {
    pub key: K,
    pub title: SharedString,
}

impl<K: 'static + Clone> Render for DraggedSection<K> {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        h_flex()
            .h(scaled_px(SECTION_HEADER_HEIGHT))
            .px_2()
            .bg(colors.elevated_surface_background)
            .border_1()
            .border_color(colors.border_focused)
            .child(Label::section_header(self.title.clone()))
    }
}

type Decorate = Box<dyn FnOnce(Stateful<Div>, &App) -> Stateful<Div>>;

#[derive(IntoElement)]
pub struct PanelSectionHeader {
    id: ElementId,
    title: SharedString,
    expanded: Option<bool>,
    border_top: bool,
    on_toggle: Option<Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>>,
    after_title: SmallVec<[AnyElement; 2]>,
    actions: SmallVec<[AnyElement; 4]>,
    decorate: Vec<Decorate>,
}

impl PanelSectionHeader {
    pub fn new(id: impl Into<ElementId>, title: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            expanded: None,
            border_top: false,
            on_toggle: None,
            after_title: SmallVec::new(),
            actions: SmallVec::new(),
            decorate: Vec::new(),
        }
    }

    pub fn expanded(mut self, expanded: bool) -> Self {
        self.expanded = Some(expanded);
        self
    }

    pub fn border_top(mut self, border_top: bool) -> Self {
        self.border_top = border_top;
        self
    }

    pub fn on_toggle(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_toggle = Some(Rc::new(handler));
        self
    }

    pub fn after_title(mut self, element: impl IntoElement) -> Self {
        self.after_title.push(element.into_any_element());
        self
    }

    pub fn action(mut self, element: impl IntoElement) -> Self {
        self.actions.push(element.into_any_element());
        self
    }

    pub fn draggable<K: 'static + Clone>(
        mut self,
        key: K,
        on_drop: impl Fn(&K, &mut Window, &mut App) + 'static,
    ) -> Self {
        let title = self.title.clone();
        self.decorate.push(Box::new(move |header, cx| {
            let drop_color = cx.theme().colors().drop_target_background;
            header
                .on_drag(
                    DraggedSection {
                        key: key.clone(),
                        title,
                    },
                    |dragged, _, _, cx| cx.new(|_| dragged.clone()),
                )
                .drag_over::<DraggedSection<K>>(move |style, _, _, _| style.bg(drop_color))
                .on_drop(move |dragged: &DraggedSection<K>, window, cx| {
                    on_drop(&dragged.key, window, cx)
                })
        }));
        self
    }
}

impl RenderOnce for PanelSectionHeader {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let border = cx.theme().colors().border;
        let mut header = h_flex()
            .id(self.id)
            .w_full()
            .h(scaled_px(SECTION_HEADER_HEIGHT))
            .flex_none()
            .px_1()
            .gap_1()
            .when(self.border_top, |this| {
                this.border_t_1().border_color(border)
            })
            .when_some(self.on_toggle, |this, on_toggle| {
                this.cursor_pointer()
                    .on_click(move |event, window, cx| on_toggle(event, window, cx))
            })
            .when_some(self.expanded, |this, expanded| {
                this.child(
                    Icon::new(if expanded {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .size(IconSize::Small)
                    .color(Color::Muted),
                )
            })
            .child(Label::section_header(self.title).truncate())
            .children(self.after_title)
            .child(div().flex_1())
            .children(self.actions);
        for decorate in self.decorate {
            header = decorate(header, cx);
        }
        header
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SashEdge {
    Top,
    Bottom,
}

pub fn section_sash<T: 'static + Clone + Render>(
    id: impl Into<ElementId>,
    edge: SashEdge,
    dragging: bool,
    payload: T,
    on_start: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let sash_color = cx.theme().colors().border_focused;
    let sash = div()
        .id(id)
        .absolute()
        .left_0()
        .right_0()
        .h(px(SASH_THICKNESS))
        .map(|this| match edge {
            SashEdge::Top => this.top_0(),
            SashEdge::Bottom => this.bottom_0(),
        })
        .occlude()
        .cursor_row_resize()
        .hover(move |style| style.bg(sash_color))
        .when(dragging, move |style| style.bg(sash_color))
        .on_drag(payload, |payload, _, _, cx| {
            cx.stop_propagation();
            cx.new(|_| payload.clone())
        })
        .on_mouse_down(MouseButton::Left, move |event, window, cx| {
            cx.stop_propagation();
            on_start(event, window, cx);
        });
    // Below popover menus (priority 1) so the sash never paints over them.
    deferred(sash)
}

pub fn move_section<K: PartialEq + Clone>(order: &mut Vec<K>, dragged: &K, target: &K) -> bool {
    if dragged == target {
        return false;
    }
    let Some(from) = order.iter().position(|key| key == dragged) else {
        return false;
    };
    let Some(to) = order.iter().position(|key| key == target) else {
        return false;
    };
    let item = order.remove(from);
    order.insert(to, item);
    true
}
