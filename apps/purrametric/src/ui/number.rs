use gpui::{prelude::*, *};

use crate::theme::palette;
use crate::ui::drag::{Drag, DragPhase, DragTarget, track};
use crate::ui::keyboard::Reachable;

/// The value changed by hand.
pub struct Entered(pub f32);

/// How a value moves and looks.
#[derive(Clone, Copy)]
pub enum Scale {
    /// Equal steps, such as dB.
    Even { step: f32, decimals: usize },
    /// Equal ratios, such as Hz and Q.
    Ratio { decimals: usize },
}

/// A number to type, drag up and down, or scroll.
pub struct NumberField {
    value: f32,
    low: f32,
    high: f32,
    scale: Scale,
    unit: &'static str,
    has_sign: bool,
    /// What was typed so far, while typing.
    typed: Option<String>,
    is_fresh: bool,
    dragged_from: Option<(Point<Pixels>, f32)>,
    did_move: bool,
    focus: FocusHandle,
    _blur: Option<Subscription>,
}

impl EventEmitter<Entered> for NumberField {}

impl NumberField {
    pub fn new(
        range: (f32, f32),
        scale: Scale,
        unit: &'static str,
        cx: &mut Context<Self>,
    ) -> NumberField {
        NumberField {
            value: range.0,
            low: range.0,
            high: range.1,
            scale,
            unit,
            has_sign: false,
            typed: None,
            is_fresh: false,
            dragged_from: None,
            did_move: false,
            focus: cx.focus_handle().tab_stop(true),
            _blur: None,
        }
    }

    /// Shows a plus in front of positive values.
    pub fn signed(mut self) -> NumberField {
        self.has_sign = true;
        self
    }

    pub fn set_range(&mut self, low: f32, high: f32, cx: &mut Context<Self>) {
        if (self.low, self.high) != (low, high) {
            (self.low, self.high) = (low, high);
            cx.notify();
        }
    }

    pub fn show(&mut self, value: f32, cx: &mut Context<Self>) {
        if self.value != value {
            self.value = value;
            cx.notify();
        }
    }

    fn change(&mut self, value: f32, cx: &mut Context<Self>) {
        let value = value.clamp(self.low, self.high);
        if value != self.value {
            self.value = value;
            cx.emit(Entered(value));
        }
        cx.notify();
    }

    fn stepped(&self, from: f32, steps: f32) -> f32 {
        match self.scale {
            Scale::Even { step, .. } => ((from + steps * step) / step).round() * step,
            Scale::Ratio { .. } => from * 1.02f32.powf(steps),
        }
    }

    fn text(&self) -> String {
        let decimals = match self.scale {
            Scale::Even { decimals, .. } => decimals,
            Scale::Ratio { decimals } => decimals,
        };
        let number = format!("{:.decimals$}", self.value.abs());
        let is_zero = number.chars().all(|c| matches!(c, '0' | '.'));
        let sign = match () {
            () if is_zero => "",
            () if self.value < 0.0 => "\u{2212}",
            () if self.has_sign => "+",
            () => "",
        };
        format!("{sign}{number}")
    }

    fn start_typing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.typed = Some(self.text());
        self.is_fresh = true;
        window.focus(&self.focus, cx);
        self._blur = Some(cx.on_blur(&self.focus, window, |this, _, cx| this.finish(cx)));
        cx.notify();
    }

    fn finish(&mut self, cx: &mut Context<Self>) {
        if let Some(typed) = self.typed.take() {
            if let Some(value) = parse(&typed) {
                self.change(value, cx);
            }
            cx.notify();
        }
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        match (key, &mut self.typed) {
            ("enter", None) => self.start_typing(window, cx),
            ("enter", Some(_)) => self.finish(cx),
            ("escape", Some(_)) => self.typed = None,
            ("up", _) => self.nudge(1.0, cx),
            ("down", _) => self.nudge(-1.0, cx),
            ("backspace", Some(typed)) => {
                if std::mem::take(&mut self.is_fresh) {
                    typed.clear();
                }
                typed.pop();
            }
            (_, typed) => {
                let text = event.keystroke.key_char.as_deref().unwrap_or_default();
                let is_number =
                    |c: char| c.is_ascii_digit() || matches!(c, '.' | ',' | '-' | '+' | 'k' | 'K');
                if text.is_empty() || !text.chars().all(is_number) {
                    return;
                }
                if typed.is_none() {
                    self.start_typing(window, cx);
                }
                let typed = self.typed.get_or_insert_default();
                if std::mem::take(&mut self.is_fresh) {
                    typed.clear();
                }
                typed.push_str(text);
            }
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn nudge(&mut self, steps: f32, cx: &mut Context<Self>) {
        let value = self.stepped(self.value, steps);
        self.change(value, cx);
        if self.typed.is_some() {
            self.typed = Some(self.text());
            self.is_fresh = true;
        }
    }
}

/// Reads "2900", "2.9k", "2,9 k" and "-4,5".
fn parse(text: &str) -> Option<f32> {
    let text = text
        .trim()
        .replace('\u{2212}', "-")
        .replace(',', ".")
        .to_lowercase();
    let (number, factor) = match text.strip_suffix('k') {
        Some(number) => (number.trim_end(), 1000.0),
        None => (text.as_str(), 1.0),
    };
    let value = number.parse::<f32>().ok()? * factor;
    value.is_finite().then_some(value)
}

impl DragTarget for NumberField {
    fn is_dragging(&self) -> bool {
        self.dragged_from.is_some()
    }

    fn drag(&mut self, drag: Drag, window: &mut Window, cx: &mut Context<Self>) {
        const PIXELS_PER_STEP: f32 = 4.0;
        const DEAD_ZONE: f32 = 3.0;
        match (drag.phase, self.dragged_from) {
            (DragPhase::Start, _) if self.typed.is_none() => {
                self.dragged_from = Some((drag.position, self.value));
                self.did_move = false;
            }
            (DragPhase::Move, Some((from, value))) => {
                let up = (from.y - drag.position.y).as_f32() + (drag.position.x - from.x).as_f32();
                self.did_move |= up.abs() > DEAD_ZONE;
                if self.did_move {
                    let fine = if drag.modifiers.shift { 0.2 } else { 1.0 };
                    let value = self.stepped(value, up / PIXELS_PER_STEP * fine);
                    self.change(value, cx);
                }
            }
            (DragPhase::End, Some(_)) => {
                self.dragged_from = None;
                if !self.did_move {
                    self.start_typing(window, cx);
                }
            }
            _ => {}
        }
    }
}

impl Render for NumberField {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let view = cx.entity();
        let is_typing = self.typed.is_some();
        let text = self.typed.clone().unwrap_or_else(|| self.text());
        div()
            .id("number")
            .role(Role::SpinButton)
            .aria_label(self.unit)
            .aria_numeric_value(f64::from(self.value))
            .relative()
            .track_focus(&self.focus)
            .reachable(cx)
            .on_key_down(cx.listener(Self::key))
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                let lines = event.delta.pixel_delta(px(20.0)).y.as_f32() / 20.0;
                if lines != 0.0 {
                    this.nudge(lines.signum(), cx);
                    cx.stop_propagation();
                }
            }))
            .flex()
            .items_center()
            .justify_between()
            .gap_1()
            .h(px(30.0))
            .px(px(10.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(if is_typing {
                p.accent
            } else {
                transparent_black()
            })
            .bg(p.raised)
            .hover(|field| field.bg(p.hover))
            .child(
                div()
                    .when(is_typing && self.is_fresh, |text| {
                        text.bg(p.soft_accent).rounded(px(3.0))
                    })
                    .child(text),
            )
            .child(div().text_color(p.faint).child(self.unit))
            .child(
                canvas(
                    |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
                    move |_, hitbox, window, _| {
                        let cursor = if is_typing {
                            CursorStyle::IBeam
                        } else {
                            CursorStyle::ResizeUpDown
                        };
                        window.set_cursor_style(cursor, &hitbox);
                        track(&view, &hitbox, window);
                    },
                )
                .absolute()
                .inset_0(),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::parse;

    #[test]
    fn numbers_are_read_the_way_people_write_them() {
        assert_eq!(parse("2900"), Some(2900.0));
        assert_eq!(parse(" 2,9k "), Some(2900.0));
        assert_eq!(parse("\u{2212}4.5"), Some(-4.5));
        assert_eq!(parse("+3"), Some(3.0));
        assert_eq!(parse("k"), None);
        assert_eq!(parse(""), None);
    }
}
