//! A color picker: a square for saturation (across) and brightness (up), a hue slider, an alpha
//! slider, a preview, the fields `Hex`, `R`, `G`, `B` and `A`, and a few preset swatches. It is a
//! view of its own ([`ColorPicker`]); whoever shows it listens to [`ColorPickerEvent`] and puts
//! the color where it belongs (see [`crate::appearance`], which opens it under a swatch).
//!
//! The square and the sliders are painted with gradients and follow the pointer from the press
//! on, also when it leaves them (the position is clamped to their edge). The color is kept as
//! hue, saturation, brightness and alpha, not as the rgb that shows, so that a black or gray
//! color keeps the hue and the saturation the pointer chose. A field applies each valid text at
//! once and leaves the color alone for an invalid one; `Enter` or leaving the field writes the
//! color's own text back into it.
//!
//! The alpha controls (the slider and the `A` field) are an option, off by default (see
//! [`ColorPicker::with_alpha`]): without them the picker always gives an opaque color, also when
//! the color it was given has an alpha.

use crate::style::{CONTROL_SEPARATOR_WIDTH, INSPECTOR_PADDING, Palette, SWATCH_SIZE};
use editor::{Editor, EditorEvent};
use gpui::{
    Bounds, Context, DispatchPhase, Entity, EventEmitter, Focusable as _, Hsla, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, PathBuilder, Pixels, Point, Rgba, Subscription,
    Window, canvas, fill, linear_color_stop, linear_gradient, point, px, quad, size,
};
use i18n::t;
use std::{cell::Cell, rc::Rc};
use ui::{Tooltip, prelude::*};

/// Width of the picker, in screen pixels.
pub(crate) const PICKER_WIDTH: f32 = 240.;
const SQUARE_HEIGHT: f32 = 150.;
const SLIDER_HEIGHT: f32 = 12.;
const THUMB_SIZE: f32 = 14.;
const RING_SIZE: f32 = 12.;
const PREVIEW_SIZE: f32 = 28.;
const CHECKER_CELL: f32 = 6.;
const PRESETS_PER_ROW: usize = 8;

/// The colors offered besides the ones the caller gives: black, white and grays.
pub(crate) const NEUTRAL_PRESETS: [&str; 6] = [
    "#000000", "#1f2937", "#4b5563", "#9ca3af", "#d1d5db", "#ffffff",
];

// ---------------------------------------------------------------------------------------------
// Conversions

/// Red, green and blue in 0..=1 as hue (0..360), saturation and value (0..=1).
pub(crate) fn rgb_to_hsv(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let delta = max - min;
    let hue = if delta == 0. {
        0.
    } else if max == r {
        60. * (((g - b) / delta).rem_euclid(6.))
    } else if max == g {
        60. * ((b - r) / delta + 2.)
    } else {
        60. * ((r - g) / delta + 4.)
    };
    let saturation = if max == 0. { 0. } else { delta / max };
    (hue, saturation, max)
}

/// Hue (any angle, wrapped into 0..360), saturation and value (0..=1) as red, green and blue in
/// 0..=1.
pub(crate) fn hsv_to_rgb(h: f32, s: f32, v: f32) -> (f32, f32, f32) {
    let s = s.clamp(0., 1.);
    let v = v.clamp(0., 1.);
    let sector = h.rem_euclid(360.) / 60.;
    let chroma = v * s;
    let x = chroma * (1. - (sector % 2. - 1.).abs());
    let (r, g, b) = match sector as u32 {
        0 => (chroma, x, 0.),
        1 => (x, chroma, 0.),
        2 => (0., chroma, x),
        3 => (0., x, chroma),
        4 => (x, 0., chroma),
        _ => (chroma, 0., x),
    };
    let m = v - chroma;
    (r + m, g + m, b + m)
}

/// `#rgb`, `#rrggbb` or `#rrggbbaa`, with or without the `#`, as red, green, blue and alpha.
/// `None` for anything else. A color without alpha is opaque.
pub(crate) fn parse_hex(text: &str) -> Option<[u8; 4]> {
    let text = text.trim();
    let digits = text.strip_prefix('#').unwrap_or(text);
    if !digits.chars().all(|digit| digit.is_ascii_hexdigit()) {
        return None;
    }
    let pair = |index: usize| u8::from_str_radix(&digits[index * 2..index * 2 + 2], 16).ok();
    let single = |index: usize| {
        u8::from_str_radix(&digits[index..=index], 16)
            .ok()
            .map(|digit| digit * 17)
    };
    match digits.len() {
        3 => Some([single(0)?, single(1)?, single(2)?, 255]),
        6 => Some([pair(0)?, pair(1)?, pair(2)?, 255]),
        8 => Some([pair(0)?, pair(1)?, pair(2)?, pair(3)?]),
        _ => None,
    }
}

/// `#rrggbb`, or `#rrggbbaa` when the color is not opaque: the form a diagram saves.
pub(crate) fn format_hex([r, g, b, a]: [u8; 4]) -> String {
    if a == 255 {
        format!("#{r:02x}{g:02x}{b:02x}")
    } else {
        format!("#{r:02x}{g:02x}{b:02x}{a:02x}")
    }
}

fn to_byte(unit: f32) -> u8 {
    (unit.clamp(0., 1.) * 255.).round() as u8
}

/// A color as a diagram saves it: `#rrggbb`, or `#rrggbbaa` with an alpha.
pub(crate) fn hex_of(color: Rgba) -> String {
    format_hex([
        to_byte(color.r),
        to_byte(color.g),
        to_byte(color.b),
        to_byte(color.a),
    ])
}

fn to_unit(byte: u8) -> f32 {
    f32::from(byte) / 255.
}

/// Where `position` falls between `origin` and `origin + extent`, clamped to 0..=1.
pub(crate) fn fraction(position: f32, origin: f32, extent: f32) -> f32 {
    if extent <= 0. {
        return 0.;
    }
    ((position - origin) / extent).clamp(0., 1.)
}

fn hsla_of(r: f32, g: f32, b: f32, a: f32) -> Hsla {
    Rgba { r, g, b, a }.into()
}

// ---------------------------------------------------------------------------------------------
// The picker

/// What a [`ColorPicker`] tells its owner.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ColorPickerEvent {
    /// The color changed: on every move of the pointer while it is dragged, and on every valid
    /// edit of a field.
    Changed(Rgba),
    /// The reset swatch, first among the presets, was pressed.
    Reset,
    /// `Escape` was pressed in the picker.
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Control {
    Square,
    Hue,
    Alpha,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Field {
    Hex,
    Red,
    Green,
    Blue,
    Alpha,
}

const FIELDS: [(Field, &str, f32); 5] = [
    (Field::Hex, "hex", 84.),
    (Field::Red, "r", 30.),
    (Field::Green, "g", 30.),
    (Field::Blue, "b", 30.),
    (Field::Alpha, "a", 30.),
];

pub(crate) struct ColorPicker {
    hue: f32,
    saturation: f32,
    value: f32,
    /// What the color was given or the controls set; only used while `alpha_enabled`.
    alpha: f32,
    alpha_enabled: bool,
    /// Whether the reset button is live: the owner's color is not the default.
    resettable: bool,
    presets: Vec<Rgba>,
    fields: [Entity<Editor>; 5],
    drag: Option<Control>,
    square: Rc<Cell<Bounds<Pixels>>>,
    hue_strip: Rc<Cell<Bounds<Pixels>>>,
    alpha_strip: Rc<Cell<Bounds<Pixels>>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ColorPickerEvent> for ColorPicker {}

impl ColorPicker {
    /// A picker showing `initial` (white when there is none) and offering `presets`. Its reset
    /// button is live when there is an `initial` color (see [`Self::resettable`]).
    pub(crate) fn new(
        initial: Option<Rgba>,
        presets: Vec<Rgba>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let resettable = initial.is_some();
        let initial = initial.unwrap_or(Rgba {
            r: 1.,
            g: 1.,
            b: 1.,
            a: 1.,
        });
        let (hue, saturation, value) = rgb_to_hsv(initial.r, initial.g, initial.b);
        let fields = FIELDS.map(|_| {
            cx.new(|cx| Editor::single_line(window, cx))
        });
        let mut subscriptions = Vec::new();
        for (index, (field, _, _)) in FIELDS.iter().enumerate() {
            let field = *field;
            subscriptions.push(cx.subscribe_in(
                &fields[index],
                window,
                move |this, _, event: &EditorEvent, window, cx| match event {
                    EditorEvent::BufferEdited => this.field_edited(field, window, cx),
                    _ => {}
                },
            ));
            // Leaving a field writes the color's own text back into it.
            let handle = fields[index].focus_handle(cx);
            subscriptions.push(cx.on_focus_out(&handle, window, |this, _, window, cx| {
                this.write_fields(None, window, cx)
            }));
        }
        let mut picker = Self {
            hue,
            saturation,
            value,
            alpha: initial.a,
            alpha_enabled: false,
            resettable,
            presets,
            fields,
            drag: None,
            square: Rc::default(),
            hue_strip: Rc::default(),
            alpha_strip: Rc::default(),
            _subscriptions: subscriptions,
        };
        picker.write_fields(None, window, cx);
        picker
    }

    /// Turns the alpha controls on or off (they are off after [`ColorPicker::new`]). Off, the
    /// slider and the `A` field are not shown and the color is always opaque, whatever alpha the
    /// picker was given.
    // The pickers of the backgrounds turn it on; the ones of borders and icons leave it off.
    pub(crate) fn with_alpha(
        mut self,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        self.alpha_enabled = enabled;
        self.write_fields(None, window, cx);
        self
    }

    /// Whether the reset button is live from the start: the owner's color is set, not the
    /// default. Any change made in the picker sets it, so the button turns live then too.
    pub(crate) fn resettable(mut self, resettable: bool) -> Self {
        self.resettable = resettable;
        self
    }

    /// The alpha that counts: the picker's own, or 1 while the alpha controls are off.
    fn alpha(&self) -> f32 {
        if self.alpha_enabled { self.alpha } else { 1. }
    }

    /// The color as red, green, blue and alpha bytes.
    pub(crate) fn bytes(&self) -> [u8; 4] {
        let (r, g, b) = hsv_to_rgb(self.hue, self.saturation, self.value);
        [to_byte(r), to_byte(g), to_byte(b), to_byte(self.alpha())]
    }

    pub(crate) fn color(&self) -> Rgba {
        let (r, g, b) = hsv_to_rgb(self.hue, self.saturation, self.value);
        Rgba {
            r,
            g,
            b,
            a: self.alpha(),
        }
    }

    /// Hue (0..360), saturation, value and alpha (0..=1).
    #[cfg(test)]
    pub(crate) fn hsva(&self) -> (f32, f32, f32, f32) {
        (self.hue, self.saturation, self.value, self.alpha())
    }

    /// Takes the color from bytes. The hue stays when the color has none (black, white, gray).
    fn set_bytes(&mut self, [r, g, b, a]: [u8; 4]) {
        let (hue, saturation, value) = rgb_to_hsv(to_unit(r), to_unit(g), to_unit(b));
        if saturation > 0. && value > 0. {
            self.hue = hue;
        }
        self.saturation = saturation;
        self.value = value;
        self.alpha = if self.alpha_enabled { to_unit(a) } else { 1. };
    }

    /// Redraws, tells the owner, and writes the color into every field but `edited`.
    fn changed(&mut self, edited: Option<Field>, window: &mut Window, cx: &mut Context<Self>) {
        self.write_fields(edited, window, cx);
        self.resettable = true;
        cx.emit(ColorPickerEvent::Changed(self.color()));
        cx.notify();
    }

    fn field_text(&self, field: Field) -> String {
        let [r, g, b, a] = self.bytes();
        match field {
            Field::Hex => format_hex([r, g, b, a]),
            Field::Red => r.to_string(),
            Field::Green => g.to_string(),
            Field::Blue => b.to_string(),
            Field::Alpha => a.to_string(),
        }
    }

    /// Writes the color's own text into every field but `except` (the one being typed in).
    fn write_fields(&mut self, except: Option<Field>, window: &mut Window, cx: &mut Context<Self>) {
        for (index, (field, _, _)) in FIELDS.iter().enumerate() {
            if Some(*field) == except {
                continue;
            }
            let text = self.field_text(*field);
            let editor = &self.fields[index];
            if editor.read(cx).text(cx) != text {
                editor.update(cx, |editor, cx| editor.set_text(text, window, cx));
            }
        }
    }

    fn field_edited(&mut self, field: Field, window: &mut Window, cx: &mut Context<Self>) {
        let index = FIELDS
            .iter()
            .position(|(other, _, _)| *other == field)
            .unwrap_or_default();
        let text = self.fields[index].read(cx).text(cx);
        let current = self.bytes();
        let parsed = match field {
            Field::Hex => parse_hex(&text),
            _ => text.trim().parse::<u8>().ok().map(|byte| {
                let mut bytes = current;
                bytes[index - 1] = byte;
                bytes
            }),
        };
        // An invalid text leaves the color alone; so does one that says what it already is,
        // which is what a field shows after the color was written into it.
        let parsed = parsed.map(|mut bytes| {
            if !self.alpha_enabled {
                bytes[3] = 255;
            }
            bytes
        });
        let Some(bytes) = parsed.filter(|bytes| *bytes != current) else {
            return;
        };
        self.set_bytes(bytes);
        self.changed(Some(field), window, cx);
    }

    fn press(
        &mut self,
        control: Control,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.drag = Some(control);
        self.drag_to(position, window, cx);
    }

    fn drag_to(&mut self, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(control) = self.drag else {
            return;
        };
        let along = |bounds: Bounds<Pixels>| {
            fraction(
                f32::from(position.x),
                f32::from(bounds.origin.x),
                f32::from(bounds.size.width),
            )
        };
        match control {
            Control::Square => {
                let bounds = self.square.get();
                self.saturation = along(bounds);
                self.value = 1.
                    - fraction(
                        f32::from(position.y),
                        f32::from(bounds.origin.y),
                        f32::from(bounds.size.height),
                    );
            }
            Control::Hue => self.hue = along(self.hue_strip.get()) * 360.,
            Control::Alpha if self.alpha_enabled => self.alpha = along(self.alpha_strip.get()),
            Control::Alpha => {}
        }
        self.changed(None, window, cx);
    }

    fn release(&mut self) {
        self.drag = None;
    }

    fn choose(&mut self, color: Rgba, window: &mut Window, cx: &mut Context<Self>) {
        self.set_bytes([
            to_byte(color.r),
            to_byte(color.g),
            to_byte(color.b),
            to_byte(color.a),
        ]);
        self.changed(None, window, cx);
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        if keystroke.modifiers.modified() {
            return;
        }
        match keystroke.key.as_str() {
            "escape" => cx.emit(ColorPickerEvent::Close),
            "enter" => self.write_fields(None, window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }
}

// ---------------------------------------------------------------------------------------------
// Painting

/// The two grays of a transparency checkerboard under a color with alpha.
pub(crate) fn paint_checker(bounds: Bounds<Pixels>, window: &mut Window) {
    let light: Hsla = gpui::rgb(0xffffff).into();
    let dark: Hsla = gpui::rgb(0xc8c8c8).into();
    window.paint_quad(fill(bounds, light));
    let cell = px(CHECKER_CELL);
    let columns = (f32::from(bounds.size.width) / CHECKER_CELL).ceil() as usize;
    let rows = (f32::from(bounds.size.height) / CHECKER_CELL).ceil() as usize;
    for row in 0..rows {
        for column in 0..columns {
            if (row + column) % 2 == 0 {
                continue;
            }
            let origin = bounds.origin + point(cell * column as f32, cell * row as f32);
            let cell_bounds = Bounds {
                origin,
                size: size(cell, cell),
            }
            .intersect(&bounds);
            window.paint_quad(fill(cell_bounds, dark));
        }
    }
}

/// A round handle centered on `center`.
fn paint_ring(center: Point<Pixels>, diameter: f32, window: &mut Window) {
    let half = px(diameter / 2.);
    let bounds = Bounds {
        origin: center - point(half, half),
        size: size(px(diameter), px(diameter)),
    };
    let black: Hsla = gpui::rgba(0x00000066).into();
    let white: Hsla = gpui::rgb(0xffffff).into();
    let outer = bounds.dilate(px(1.));
    window.paint_quad(quad(
        outer,
        px(diameter / 2. + 1.),
        gpui::transparent_black(),
        px(1.),
        black,
        gpui::BorderStyle::default(),
    ));
    window.paint_quad(quad(
        bounds,
        px(diameter / 2.),
        gpui::transparent_black(),
        px(2.),
        white,
        gpui::BorderStyle::default(),
    ));
}

fn paint_square(bounds: Bounds<Pixels>, hue: f32, s: f32, v: f32, window: &mut Window) {
    let (r, g, b) = hsv_to_rgb(hue, 1., 1.);
    let white = hsla_of(1., 1., 1., 1.);
    let pure = hsla_of(r, g, b, 1.);
    let clear = hsla_of(0., 0., 0., 0.);
    let black = hsla_of(0., 0., 0., 1.);
    let radius = px(4.);
    window.paint_quad(
        fill(
            bounds,
            linear_gradient(90., linear_color_stop(white, 0.), linear_color_stop(pure, 1.)),
        )
        .corner_radii(radius),
    );
    window.paint_quad(
        fill(
            bounds,
            linear_gradient(180., linear_color_stop(clear, 0.), linear_color_stop(black, 1.)),
        )
        .corner_radii(radius),
    );
    let center = point(
        bounds.origin.x + bounds.size.width * s,
        bounds.origin.y + bounds.size.height * (1. - v),
    );
    paint_ring(center, RING_SIZE, window);
}

fn paint_hue_strip(bounds: Bounds<Pixels>, hue: f32, window: &mut Window) {
    const SEGMENTS: usize = 6;
    let width = bounds.size.width / SEGMENTS as f32;
    for segment in 0..SEGMENTS {
        let color = |step: usize| {
            let (r, g, b) = hsv_to_rgb(step as f32 * 60., 1., 1.);
            hsla_of(r, g, b, 1.)
        };
        let part = Bounds {
            origin: bounds.origin + point(width * segment as f32, px(0.)),
            size: size(width, bounds.size.height),
        };
        window.paint_quad(fill(
            part,
            linear_gradient(
                90.,
                linear_color_stop(color(segment), 0.),
                linear_color_stop(color(segment + 1), 1.),
            ),
        ));
    }
    let (r, g, b) = hsv_to_rgb(hue, 1., 1.);
    paint_thumb(bounds, hue / 360., hsla_of(r, g, b, 1.), window);
}

fn paint_alpha_strip(bounds: Bounds<Pixels>, color: Rgba, window: &mut Window) {
    paint_checker(bounds, window);
    window.paint_quad(fill(
        bounds,
        linear_gradient(
            90.,
            linear_color_stop(hsla_of(color.r, color.g, color.b, 0.), 0.),
            linear_color_stop(hsla_of(color.r, color.g, color.b, 1.), 1.),
        ),
    ));
    paint_thumb(bounds, color.a, color.into(), window);
}

/// The handle of a slider at `at` (0..=1 along it), filled with the color it stands on.
fn paint_thumb(bounds: Bounds<Pixels>, at: f32, color: Hsla, window: &mut Window) {
    let center = point(
        bounds.origin.x + bounds.size.width * at,
        bounds.origin.y + bounds.size.height / 2.,
    );
    let half = px(THUMB_SIZE / 2.);
    let thumb = Bounds {
        origin: center - point(half, half),
        size: size(px(THUMB_SIZE), px(THUMB_SIZE)),
    };
    window.paint_quad(quad(
        thumb,
        half,
        color,
        px(2.),
        gpui::rgb(0xffffff),
        gpui::BorderStyle::default(),
    ));
    window.paint_quad(quad(
        thumb.dilate(px(1.)),
        half + px(1.),
        gpui::transparent_black(),
        px(1.),
        gpui::rgba(0x00000066),
        gpui::BorderStyle::default(),
    ));
}

fn paint_reset_slash(bounds: Bounds<Pixels>, window: &mut Window) {
    let mut slash = PathBuilder::stroke(px(1.5));
    slash.move_to(bounds.bottom_left());
    slash.line_to(bounds.top_right());
    if let Ok(slash) = slash.build() {
        window.paint_path(slash, gpui::red());
    }
}

/// A swatch of `color` over a transparency checkerboard; the checkerboard alone when `None`.
pub(crate) fn color_face(color: Option<Rgba>, rounded: f32) -> Div {
    div()
        .relative()
        .size_full()
        .rounded(px(rounded))
        .overflow_hidden()
        .child(canvas(|_, _, _| {}, |bounds, _, window, _| paint_checker(bounds, window))
            .absolute()
            .size_full())
        .children(color.map(|color| div().absolute().size_full().bg(Hsla::from(color))))
}

// ---------------------------------------------------------------------------------------------
// Rendering

impl Render for ColorPicker {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::from_theme(cx);
        let (hue, saturation, value) = (self.hue, self.saturation, self.value);
        let color = self.color();
        let gap = px(INSPECTOR_PADDING);

        let square_bounds = self.square.clone();
        let square = div()
            .debug_selector(|| "color-picker-square".into())
            .relative()
            .w_full()
            .h(px(SQUARE_HEIGHT))
            .cursor_crosshair()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    this.press(Control::Square, event.position, window, cx)
                }),
            )
            .child(
                canvas(
                    move |bounds, _, _| square_bounds.set(bounds),
                    move |bounds, _, window, _| {
                        paint_square(bounds, hue, saturation, value, window)
                    },
                )
                .absolute()
                .size_full(),
            );

        let hue_bounds = self.hue_strip.clone();
        let hue_slider = div()
            .debug_selector(|| "color-picker-hue".into())
            .relative()
            .w_full()
            .h(px(SLIDER_HEIGHT))
            .cursor_crosshair()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    this.press(Control::Hue, event.position, window, cx)
                }),
            )
            .child(
                canvas(
                    move |bounds, _, _| hue_bounds.set(bounds),
                    move |bounds, _, window, _| paint_hue_strip(bounds, hue, window),
                )
                .absolute()
                .size_full(),
            );

        let alpha_bounds = self.alpha_strip.clone();
        let alpha_slider = div()
            .debug_selector(|| "color-picker-alpha".into())
            .relative()
            .w_full()
            .h(px(SLIDER_HEIGHT))
            .cursor_crosshair()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    this.press(Control::Alpha, event.position, window, cx)
                }),
            )
            .child(
                canvas(
                    move |bounds, _, _| alpha_bounds.set(bounds),
                    move |bounds, _, window, _| paint_alpha_strip(bounds, color, window),
                )
                .absolute()
                .size_full(),
            );

        let preview = div()
            .debug_selector(|| "color-picker-preview".into())
            .size(px(PREVIEW_SIZE))
            .flex_none()
            .border(px(CONTROL_SEPARATOR_WIDTH))
            .border_color(palette.controls_separator)
            .rounded_sm()
            .child(color_face(Some(color), 3.));

        let alpha_enabled = self.alpha_enabled;
        let shown = FIELDS
            .iter()
            .enumerate()
            .filter(move |(_, (field, _, _))| alpha_enabled || *field != Field::Alpha);
        let fields = shown.map(|(index, (_, name, width))| {
            v_flex()
                .debug_selector(move || format!("color-picker-{name}"))
                .w(px(*width))
                .gap(px(2.))
                .child(
                    div()
                        .px(px(3.))
                        .py(px(2.))
                        .rounded_sm()
                        .border(px(CONTROL_SEPARATOR_WIDTH))
                        .border_color(palette.field_border)
                        .bg(palette.field_background)
                        .cursor_text()
                        .child(self.fields[index].clone()),
                )
                .child(
                    Label::new(name.to_uppercase())
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                )
        });

        let resettable = self.resettable;
        let reset = div()
            .id("color-picker-default")
            .debug_selector(|| "color-picker-default".into())
            .relative()
            .size(px(SWATCH_SIZE))
            .flex_none()
            .rounded_sm()
            .overflow_hidden()
            .border(px(CONTROL_SEPARATOR_WIDTH))
            .border_color(gpui::black())
            .tooltip(Tooltip::text(t!("Reset to default")))
            // A pointer like the preset swatches beside it, whether or not there is anything to
            // reset; the faded face says when a click does nothing.
            .cursor_pointer()
            .child(
                canvas(|_, _, _| {}, |bounds, _, window, _| paint_reset_slash(bounds, window))
                    .absolute()
                    .size_full(),
            )
            .map(|this| {
                if resettable {
                    this.on_click(cx.listener(|_, _, _, cx| cx.emit(ColorPickerEvent::Reset)))
                } else {
                    this.opacity(0.4)
                }
            });

        let bytes = self.bytes();
        let mut swatches: Vec<AnyElement> = std::iter::once(reset.into_any_element())
            .chain(self.presets.iter().copied().enumerate().map(|(index, preset)| {
                let chosen = [
                    to_byte(preset.r),
                    to_byte(preset.g),
                    to_byte(preset.b),
                    to_byte(preset.a),
                ] == bytes;
                let selector = format!("color-picker-preset-{index}");
                div()
                    .id(SharedString::from(selector.clone()))
                    .debug_selector(move || selector.clone())
                    .size(px(SWATCH_SIZE))
                    .rounded_sm()
                    .cursor_pointer()
                    .border(px(if chosen { 2. } else { CONTROL_SEPARATOR_WIDTH }))
                    .border_color(if chosen {
                        palette.edge_selected
                    } else {
                        palette.controls_separator
                    })
                    .child(color_face(Some(preset), 2.))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.choose(preset, window, cx)
                    }))
                    .into_any_element()
            }))
            .collect();
        let mut presets = Vec::new();
        while !swatches.is_empty() {
            let rest = swatches.split_off(swatches.len().min(PRESETS_PER_ROW));
            presets.push(h_flex().gap(px(INSPECTOR_PADDING / 2.)).children(swatches));
            swatches = rest;
        }

        let dragging = cx.entity().downgrade();
        let tracking = canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                // A drag follows the pointer outside the picker too and ends on release.
                let moving = dragging.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble {
                        return;
                    }
                    moving
                        .update(cx, |picker, cx| {
                            if event.pressed_button == Some(MouseButton::Left) {
                                picker.drag_to(event.position, window, cx)
                            } else {
                                picker.release()
                            }
                        })
                        .ok();
                });
                let releasing = dragging.clone();
                window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble && event.button == MouseButton::Left {
                        releasing.update(cx, |picker, _| picker.release()).ok();
                    }
                });
            },
        )
        .absolute()
        .size_full();

        v_flex()
            .debug_selector(|| "color-picker".into())
            .relative()
            .occlude()
            .w(px(PICKER_WIDTH))
            .p(gap)
            .gap(gap)
            .bg(palette.controls_background)
            .border(px(CONTROL_SEPARATOR_WIDTH))
            .border_color(palette.controls_separator)
            .on_key_down(cx.listener(Self::key_down))
            .child(tracking)
            .child(square)
            .child(
                h_flex()
                    .gap(gap)
                    .child(preview)
                    .child(v_flex().flex_1().gap(px(6.)).child(hue_slider).children(alpha_enabled.then_some(alpha_slider))),
            )
            .child(h_flex().gap(px(3.)).children(fields))
            .child(v_flex().gap(px(INSPECTOR_PADDING / 2.)).children(presets))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::tests::init;
    use gpui::{Modifiers, TestAppContext, VisualTestContext};

    fn close(left: f32, right: f32) -> bool {
        (left - right).abs() < 1e-4
    }

    #[test]
    fn hsv_and_rgb_round_trip_over_every_byte_color_sampled() {
        for r in (0..=255).step_by(15) {
            for g in (0..=255).step_by(17) {
                for b in (0..=255).step_by(5) {
                    let (h, s, v) = rgb_to_hsv(to_unit(r), to_unit(g), to_unit(b));
                    let (r2, g2, b2) = hsv_to_rgb(h, s, v);
                    assert_eq!(
                        [to_byte(r2), to_byte(g2), to_byte(b2)],
                        [r, g, b],
                        "{r} {g} {b}"
                    );
                }
            }
        }
    }

    #[test]
    fn known_colors_convert() {
        let (h, s, v) = rgb_to_hsv(1., 0., 0.);
        assert_eq!((h, s, v), (0., 1., 1.));
        let (h, s, v) = rgb_to_hsv(0., 1., 0.);
        assert_eq!((h, s, v), (120., 1., 1.));
        let (h, s, v) = rgb_to_hsv(0., 0., 1.);
        assert_eq!((h, s, v), (240., 1., 1.));
        let (h, s, v) = rgb_to_hsv(0.5, 0.5, 0.5);
        assert_eq!((h, s), (0., 0.));
        assert!(close(v, 0.5));
        assert_eq!(rgb_to_hsv(0., 0., 0.), (0., 0., 0.));
        let (r, g, b) = hsv_to_rgb(60., 1., 1.);
        assert_eq!((r, g, b), (1., 1., 0.));
        // Angles wrap; saturation and value clamp.
        assert_eq!(hsv_to_rgb(360., 1., 1.), hsv_to_rgb(0., 1., 1.));
        assert_eq!(hsv_to_rgb(-120., 1., 1.), hsv_to_rgb(240., 1., 1.));
        assert_eq!(hsv_to_rgb(0., 2., 3.), (1., 0., 0.));
        assert_eq!(hsv_to_rgb(0., -1., -1.), (0., 0., 0.));
    }

    #[test]
    fn hex_parses_with_or_without_the_hash_in_three_six_and_eight_digits() {
        assert_eq!(parse_hex("#ff0072"), Some([255, 0, 114, 255]));
        assert_eq!(parse_hex("ff0072"), Some([255, 0, 114, 255]));
        assert_eq!(parse_hex("#FF0072"), Some([255, 0, 114, 255]));
        assert_eq!(parse_hex("#f07"), Some([255, 0, 119, 255]));
        assert_eq!(parse_hex("f07"), Some([255, 0, 119, 255]));
        assert_eq!(parse_hex("#ff007280"), Some([255, 0, 114, 128]));
        assert_eq!(parse_hex("  #ff0072  "), Some([255, 0, 114, 255]));
        for bad in [
            "", "#", "#f", "#ff", "#ffff", "#fffff", "#fffffff", "#fffffffff", "#gg0072", "red",
            "#ff 0072", "##ff0072",
        ] {
            assert_eq!(parse_hex(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn hex_is_written_with_alpha_only_when_there_is_some() {
        assert_eq!(format_hex([255, 0, 114, 255]), "#ff0072");
        assert_eq!(format_hex([255, 0, 114, 128]), "#ff007280");
        assert_eq!(format_hex([0, 0, 0, 0]), "#00000000");
        assert_eq!(parse_hex(&format_hex([1, 2, 3, 4])), Some([1, 2, 3, 4]));
    }

    #[test]
    fn a_position_clamps_to_the_control() {
        assert_eq!(fraction(5., 10., 100.), 0.);
        assert_eq!(fraction(10., 10., 100.), 0.);
        assert!(close(fraction(60., 10., 100.), 0.5));
        assert_eq!(fraction(500., 10., 100.), 1.);
        assert_eq!(fraction(50., 10., 0.), 0.);
    }

    /// A picker with the alpha controls on.
    fn open(
        initial: Option<Rgba>,
        presets: Vec<Rgba>,
        cx: &mut TestAppContext,
    ) -> (
        Entity<ColorPicker>,
        Rc<std::cell::RefCell<Vec<ColorPickerEvent>>>,
        &mut VisualTestContext,
    ) {
        open_with(initial, presets, true, cx)
    }

    fn open_with(
        initial: Option<Rgba>,
        presets: Vec<Rgba>,
        alpha: bool,
        cx: &mut TestAppContext,
    ) -> (
        Entity<ColorPicker>,
        Rc<std::cell::RefCell<Vec<ColorPickerEvent>>>,
        &mut VisualTestContext,
    ) {
        init(cx);
        let (picker, cx) = cx.add_window_view(|window, cx| {
            ColorPicker::new(initial, presets, window, cx).with_alpha(alpha, window, cx)
        });
        let events = Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen = events.clone();
        cx.update(|_, cx| {
            cx.subscribe(&picker, move |_, event: &ColorPickerEvent, _| {
                seen.borrow_mut().push(*event)
            })
            .detach();
        });
        cx.run_until_parked();
        (picker, events, cx)
    }

    fn red() -> Rgba {
        gpui::rgb(0xff0000)
    }

    fn bounds_of(cx: &mut VisualTestContext, selector: &'static str) -> Bounds<Pixels> {
        cx.debug_bounds(selector).expect(selector)
    }

    fn text_of(picker: &Entity<ColorPicker>, cx: &mut VisualTestContext, index: usize) -> String {
        let editor = picker.read_with(cx, |picker, _| picker.fields[index].clone());
        editor.read_with(cx, |editor, cx| editor.text(cx))
    }

    #[gpui::test]
    async fn dragging_in_the_square_changes_saturation_and_value_only(cx: &mut TestAppContext) {
        let (picker, events, cx) = open(Some(gpui::rgb(0x3b82f6)), vec![], cx);
        let (hue, _, _, alpha) = picker.read_with(cx, |picker, _| picker.hsva());
        let square = bounds_of(cx, "color-picker-square");
        let none = Modifiers::none();

        // Pressed at the left edge, top: no saturation, full value. Then to the bottom right
        // corner, then far outside it: clamped to the corner.
        cx.simulate_mouse_down(square.origin + point(px(0.), px(0.)), MouseButton::Left, none);
        let (_, s, v, _) = picker.read_with(cx, |picker, _| picker.hsva());
        assert!(close(s, 0.) && close(v, 1.), "{s} {v}");
        cx.simulate_mouse_move(
            square.origin + point(square.size.width / 2., square.size.height / 2.),
            MouseButton::Left,
            none,
        );
        let (_, s, v, _) = picker.read_with(cx, |picker, _| picker.hsva());
        assert!(close(s, 0.5) && close(v, 0.5), "{s} {v}");
        let outside = square.bottom_right() + point(px(300.), px(300.));
        cx.simulate_mouse_move(outside, MouseButton::Left, none);
        let (h, s, v, a) = picker.read_with(cx, |picker, _| picker.hsva());
        assert!(close(s, 1.) && close(v, 0.), "clamped: {s} {v}");
        assert_eq!((h, a), (hue, alpha), "hue and alpha untouched");
        cx.simulate_mouse_up(outside, MouseButton::Left, none);

        // After the release the pointer no longer drags.
        let count = events.borrow().len();
        cx.simulate_mouse_move(square.origin, None, none);
        assert_eq!(events.borrow().len(), count);
        assert!(count >= 3, "a change per move: {count}");
        assert!(matches!(
            events.borrow().last(),
            Some(ColorPickerEvent::Changed(color)) if color.r == 0. && color.g == 0. && color.b == 0.
        ));
        // The fields follow.
        assert_eq!(text_of(&picker, cx, 0), "#000000");
        assert_eq!(text_of(&picker, cx, 1), "0");
    }

    #[gpui::test]
    async fn the_hue_slider_keeps_saturation_and_value(cx: &mut TestAppContext) {
        let (picker, _, cx) = open(Some(gpui::rgb(0x3b82f6)), vec![], cx);
        let (_, s, v, a) = picker.read_with(cx, |picker, _| picker.hsva());
        let strip = bounds_of(cx, "color-picker-hue");
        let none = Modifiers::none();
        cx.simulate_mouse_down(
            strip.origin + point(strip.size.width / 3., strip.size.height / 2.),
            MouseButton::Left,
            none,
        );
        cx.simulate_mouse_up(strip.origin, MouseButton::Left, none);
        let (h, s2, v2, a2) = picker.read_with(cx, |picker, _| picker.hsva());
        assert!(close(h, 120.), "{h}");
        assert_eq!((s, v, a), (s2, v2, a2));
        // A third of the way is pure green once saturation and value are full.
        cx.simulate_mouse_down(strip.origin, MouseButton::Left, none);
        cx.simulate_mouse_move(
            strip.top_right() + point(px(80.), px(40.)),
            MouseButton::Left,
            none,
        );
        cx.simulate_mouse_up(strip.top_right(), MouseButton::Left, none);
        let (h, ..) = picker.read_with(cx, |picker, _| picker.hsva());
        assert!(close(h, 360.), "clamped at the end: {h}");
        assert_eq!(
            picker.read_with(cx, |picker, _| picker.bytes())[3],
            255,
            "alpha untouched"
        );
    }

    #[gpui::test]
    async fn the_alpha_slider_sets_only_the_alpha(cx: &mut TestAppContext) {
        let (picker, events, cx) = open(Some(red()), vec![], cx);
        let strip = bounds_of(cx, "color-picker-alpha");
        let none = Modifiers::none();
        cx.simulate_mouse_down(
            strip.origin + point(strip.size.width / 2., strip.size.height / 2.),
            MouseButton::Left,
            none,
        );
        cx.simulate_mouse_up(strip.origin, MouseButton::Left, none);
        let [r, g, b, a] = picker.read_with(cx, |picker, _| picker.bytes());
        assert_eq!([r, g, b], [255, 0, 0]);
        assert_eq!(a, 128);
        assert_eq!(text_of(&picker, cx, 0), "#ff000080");
        assert_eq!(text_of(&picker, cx, 4), "128");
        assert!(matches!(
            events.borrow().last(),
            Some(ColorPickerEvent::Changed(color)) if (color.a - 0.5).abs() < 0.01
        ));
        // Dragged off the left end: transparent.
        cx.simulate_mouse_down(strip.origin, MouseButton::Left, none);
        cx.simulate_mouse_move(
            strip.origin - point(px(100.), px(0.)),
            MouseButton::Left,
            none,
        );
        cx.simulate_mouse_up(strip.origin, MouseButton::Left, none);
        assert_eq!(picker.read_with(cx, |picker, _| picker.bytes())[3], 0);
        assert_eq!(text_of(&picker, cx, 0), "#ff000000");
    }

    #[gpui::test]
    async fn without_alpha_the_slider_and_field_are_hidden_and_the_color_is_opaque(
        cx: &mut TestAppContext,
    ) {
        // A stored color with an alpha is shown, and edited, as opaque.
        let (picker, events, cx) = open_with(Some(gpui::rgba(0xff000040)), vec![], false, cx);
        assert!(cx.debug_bounds("color-picker-alpha").is_none(), "no slider");
        assert!(cx.debug_bounds("color-picker-a").is_none(), "no field");
        for shown in ["color-picker-hex", "color-picker-r", "color-picker-g", "color-picker-b"] {
            assert!(cx.debug_bounds(shown).is_some(), "{shown}");
        }
        assert_eq!(picker.read_with(cx, |picker, _| picker.bytes()), [255, 0, 0, 255]);
        assert_eq!(text_of(&picker, cx, 0), "#ff0000");

        // The square emits an opaque color.
        let square = bounds_of(cx, "color-picker-square");
        let none = Modifiers::none();
        cx.simulate_mouse_down(square.origin + point(px(10.), px(10.)), MouseButton::Left, none);
        cx.simulate_mouse_up(square.origin, MouseButton::Left, none);
        assert!(matches!(
            events.borrow().last(),
            Some(ColorPickerEvent::Changed(color)) if color.a == 1.
        ));
        assert_eq!(picker.read_with(cx, |picker, _| picker.bytes())[3], 255);

        // So does a typed hex with an alpha, and a preset.
        let hex = picker.read_with(cx, |picker, _| picker.fields[0].clone());
        hex.update_in(cx, |editor, window, cx| editor.set_text("#00ff0080", window, cx));
        cx.run_until_parked();
        assert_eq!(picker.read_with(cx, |picker, _| picker.bytes()), [0, 255, 0, 255]);
        assert!(matches!(
            events.borrow().last(),
            Some(ColorPickerEvent::Changed(color)) if color.a == 1.
        ));
        picker.update_in(cx, |picker, window, cx| {
            picker.choose(gpui::rgba(0x3b82f633), window, cx)
        });
        assert_eq!(picker.read_with(cx, |picker, _| picker.bytes()), [0x3b, 0x82, 0xf6, 255]);
        assert!(matches!(
            events.borrow().last(),
            Some(ColorPickerEvent::Changed(color)) if color.a == 1.
        ));
    }

    #[gpui::test]
    async fn with_alpha_the_slider_and_field_show_and_an_alpha_is_kept(cx: &mut TestAppContext) {
        let (picker, _, cx) = open_with(Some(gpui::rgba(0xff000040)), vec![], true, cx);
        assert!(cx.debug_bounds("color-picker-alpha").is_some());
        assert!(cx.debug_bounds("color-picker-a").is_some());
        assert_eq!(picker.read_with(cx, |picker, _| picker.bytes()), [255, 0, 0, 0x40]);
        assert_eq!(text_of(&picker, cx, 0), "#ff000040");
    }

    #[gpui::test]
    async fn editing_a_field_applies_each_valid_text_and_ignores_the_rest(
        cx: &mut TestAppContext,
    ) {
        let (picker, events, cx) = open(Some(red()), vec![], cx);
        let hex = picker.read_with(cx, |picker, _| picker.fields[0].clone());
        let green = picker.read_with(cx, |picker, _| picker.fields[2].clone());
        let alpha = picker.read_with(cx, |picker, _| picker.fields[4].clone());
        assert_eq!(text_of(&picker, cx, 0), "#ff0000");

        hex.update_in(cx, |editor, window, cx| editor.set_text("#00ff00", window, cx));
        cx.run_until_parked();
        assert_eq!(picker.read_with(cx, |picker, _| picker.bytes()), [0, 255, 0, 255]);
        assert_eq!(text_of(&picker, cx, 1), "0");
        assert_eq!(text_of(&picker, cx, 2), "255");

        // Not valid yet: the color stays, and so does what was typed.
        let count = events.borrow().len();
        hex.update_in(cx, |editor, window, cx| editor.set_text("#00ff0", window, cx));
        cx.run_until_parked();
        assert_eq!(picker.read_with(cx, |picker, _| picker.bytes()), [0, 255, 0, 255]);
        assert_eq!(text_of(&picker, cx, 0), "#00ff0");
        assert_eq!(events.borrow().len(), count, "nothing was emitted");
        hex.update_in(cx, |editor, window, cx| editor.set_text("#00ff0g", window, cx));
        cx.run_until_parked();
        assert_eq!(picker.read_with(cx, |picker, _| picker.bytes()), [0, 255, 0, 255]);

        // A channel field changes that channel and rewrites the others, not itself.
        green.update_in(cx, |editor, window, cx| editor.set_text("10", window, cx));
        cx.run_until_parked();
        assert_eq!(picker.read_with(cx, |picker, _| picker.bytes()), [0, 10, 0, 255]);
        assert_eq!(text_of(&picker, cx, 0), "#000a00");
        green.update_in(cx, |editor, window, cx| editor.set_text("300", window, cx));
        cx.run_until_parked();
        assert_eq!(picker.read_with(cx, |picker, _| picker.bytes()), [0, 10, 0, 255]);
        assert_eq!(text_of(&picker, cx, 2), "300", "left as typed");
        alpha.update_in(cx, |editor, window, cx| editor.set_text("64", window, cx));
        cx.run_until_parked();
        assert_eq!(picker.read_with(cx, |picker, _| picker.bytes()), [0, 10, 0, 64]);
        assert_eq!(text_of(&picker, cx, 0), "#000a0040");

        // Enter writes the color's own text back into the fields.
        cx.update(|window, cx| window.focus(&green.focus_handle(cx), cx));
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(text_of(&picker, cx, 2), "10");

        // Hex with three digits or without the hash.
        hex.update_in(cx, |editor, window, cx| editor.set_text("f00", window, cx));
        cx.run_until_parked();
        assert_eq!(picker.read_with(cx, |picker, _| picker.bytes()), [255, 0, 0, 255]);
    }

    #[gpui::test]
    async fn leaving_a_field_normalizes_its_text(cx: &mut TestAppContext) {
        let (picker, _, cx) = open(Some(red()), vec![], cx);
        let hex = picker.read_with(cx, |picker, _| picker.fields[0].clone());
        let red_field = picker.read_with(cx, |picker, _| picker.fields[1].clone());
        // Focus listeners only run in an active window.
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        cx.update(|window, cx| window.focus(&hex.focus_handle(cx), cx));
        cx.simulate_mouse_move(point(px(1.), px(1.)), None, Modifiers::none());
        cx.run_until_parked();
        assert!(cx.update(|window, cx| hex.focus_handle(cx).is_focused(window)));
        hex.update_in(cx, |editor, window, cx| editor.set_text("#12", window, cx));
        cx.run_until_parked();
        assert_eq!(text_of(&picker, cx, 0), "#12");
        cx.update(|window, cx| window.focus(&red_field.focus_handle(cx), cx));
        // The focus listeners run when the window is next drawn.
        cx.simulate_mouse_move(
            point(px(1.), px(1.)),
            None,
            Modifiers::none(),
        );
        cx.run_until_parked();
        assert_eq!(text_of(&picker, cx, 0), "#ff0000");
    }

    #[gpui::test]
    async fn a_preset_sets_the_color_and_the_default_button_asks_for_a_reset(
        cx: &mut TestAppContext,
    ) {
        let presets = vec![gpui::rgb(0xff0072), gpui::rgb(0x2fb176)];
        let (picker, events, cx) = open(Some(red()), presets, cx);
        let second = bounds_of(cx, "color-picker-preset-1");
        cx.simulate_click(second.center(), Modifiers::none());
        assert_eq!(
            picker.read_with(cx, |picker, _| picker.bytes()),
            [0x2f, 0xb1, 0x76, 255]
        );
        assert_eq!(text_of(&picker, cx, 0), "#2fb176");
        assert!(matches!(
            events.borrow().last(),
            Some(ColorPickerEvent::Changed(_))
        ));
        let default = bounds_of(cx, "color-picker-default");
        cx.simulate_click(default.center(), Modifiers::none());
        assert_eq!(events.borrow().last(), Some(&ColorPickerEvent::Reset));
        assert_eq!(
            picker.read_with(cx, |picker, _| picker.bytes()),
            [0x2f, 0xb1, 0x76, 255],
            "the picker itself keeps its color: the owner decides"
        );
    }

    #[gpui::test]
    async fn the_reset_button_is_inert_until_there_is_a_color_to_reset(cx: &mut TestAppContext) {
        let (_, events, cx) = open(None, vec![gpui::rgb(0xff0072)], cx);
        let reset = bounds_of(cx, "color-picker-default");
        cx.simulate_click(reset.center(), Modifiers::none());
        assert!(events.borrow().is_empty(), "at the default already");

        let preset = bounds_of(cx, "color-picker-preset-0");
        assert_eq!(reset.origin.y, preset.origin.y, "the reset swatch heads the presets");
        assert!(reset.origin.x < preset.origin.x, "the reset swatch heads the presets");
        cx.simulate_click(preset.center(), Modifiers::none());
        cx.run_until_parked();
        cx.simulate_click(reset.center(), Modifiers::none());
        assert_eq!(events.borrow().last(), Some(&ColorPickerEvent::Reset));
    }

    #[gpui::test]
    async fn black_keeps_the_hue_the_pointer_chose(cx: &mut TestAppContext) {
        let (picker, _, cx) = open(Some(gpui::rgb(0x00ff00)), vec![], cx);
        let hex = picker.read_with(cx, |picker, _| picker.fields[0].clone());
        hex.update_in(cx, |editor, window, cx| editor.set_text("#000000", window, cx));
        cx.run_until_parked();
        let (h, ..) = picker.read_with(cx, |picker, _| picker.hsva());
        assert!(close(h, 120.), "{h}");
    }

    #[gpui::test]
    async fn escape_in_the_picker_asks_to_close(cx: &mut TestAppContext) {
        let (picker, events, cx) = open(Some(red()), vec![], cx);
        let hex = picker.read_with(cx, |picker, _| picker.fields[0].clone());
        cx.update(|window, cx| window.focus(&hex.focus_handle(cx), cx));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!(events.borrow().last(), Some(&ColorPickerEvent::Close));
    }
}
