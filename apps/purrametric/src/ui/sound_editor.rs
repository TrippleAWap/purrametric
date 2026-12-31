//! A panel over the rack for one sound: which part of it plays, how loud, and its keys.

use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicBool, AtomicI32};
use std::time::Instant;

use chain::SoundButton;
use gpui::{prelude::*, *};
use sounds::{Clip, News, Peaks, Player, Speakers};

use crate::shortcuts;
use crate::studio::{ShortcutFor, Studio};
use crate::theme::palette;
use crate::ui::drag::{Drag, DragPhase, DragTarget, track};
use crate::ui::number::{Entered, NumberField, Scale};
use crate::ui::slider::{Slid, Slider};
use crate::ui::text_input::{TextEvent, TextInput};
use crate::ui::widgets::*;

pub const WIDTH: f32 = 560.0;
const WAVE_HEIGHT: f32 = 112.0;
const BAR: f32 = 3.0;
const BAR_GAP: f32 = 1.0;
const LABEL: f32 = 76.0;
/// Shorter clips can't be grabbed apart any more.
const SHORTEST_SECONDS: f64 = 0.05;
/// An end this close to the end of the file plays to its end.
const END_SNAP_SECONDS: f64 = 0.02;
const PREVIEW: &str = "preview";

/// The user is done with the sound.
pub struct Done;

enum Reading {
    Busy,
    Read { peaks: Rc<Peaks>, loudest: f32 },
    Failed(SharedString),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Edge {
    Start,
    End,
}

/// Plays the clip on the speakers, to hear where it starts and ends.
struct Preview {
    player: Player,
    speakers: Speakers,
    /// Sounds that started and haven't ended yet.
    playing: Arc<AtomicI32>,
    from: f64,
    started: Instant,
    speed: f64,
}

impl Preview {
    /// Where in the file it plays now.
    fn at(&self) -> f64 {
        self.from + self.started.elapsed().as_secs_f64() * self.speed
    }
}

pub struct SoundEditor {
    studio: Entity<Studio>,
    sound: String,
    /// Which of how many sounds that were just added this is.
    place: Option<(usize, usize)>,
    reading: Reading,
    stop_reading: Arc<AtomicBool>,
    name: Entity<TextInput>,
    volume: Entity<Slider>,
    start: Entity<NumberField>,
    end: Entity<NumberField>,
    speed: Entity<NumberField>,
    dragging: Option<Edge>,
    preview: Option<Preview>,
    pub focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<Done> for SoundEditor {}

impl Focusable for SoundEditor {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl SoundEditor {
    pub fn new(
        studio: Entity<Studio>,
        sound: &SoundButton,
        place: Option<(usize, usize)>,
        cx: &mut Context<Self>,
    ) -> SoundEditor {
        let name = cx.new(|cx| {
            let mut input = TextInput::new("Name", cx);
            input.set_text(&sound.name, cx);
            input
        });
        let max = SoundButton::MAX_VOLUME;
        let volume = cx.new(|_| Slider::new("Volume of this sound", sound.volume / max, 1.0 / max));
        let seconds = Scale::Even {
            step: 0.01,
            decimals: 2,
        };
        let start = cx.new(|cx| NumberField::new((0.0, 0.0), seconds, "s", cx));
        let end = cx.new(|cx| NumberField::new((0.0, 0.0), seconds, "s", cx));
        let speeds = (SoundButton::MIN_SPEED, SoundButton::MAX_SPEED);
        let times = Scale::Even {
            step: 0.05,
            decimals: 2,
        };
        let speed = cx.new(|cx| NumberField::new(speeds, times, "×", cx));
        let subscriptions = vec![
            cx.observe(&studio, |this: &mut SoundEditor, _, cx| this.show_times(cx)),
            cx.subscribe(
                &name,
                |this: &mut SoundEditor, input, event, cx| match event {
                    TextEvent::Changed => {
                        let text = input.read(cx).text().trim().to_owned();
                        if !text.is_empty() {
                            this.edit(cx, |sound| sound.name = text);
                        }
                    }
                    TextEvent::Accepted | TextEvent::Cancelled => cx.emit(Done),
                },
            ),
            cx.subscribe(&volume, |this: &mut SoundEditor, _, slid: &Slid, cx| {
                let volume = slid.0 * SoundButton::MAX_VOLUME;
                this.edit(cx, |sound| sound.volume = volume);
                let gain = this.sound(cx).map(|sound| sound.gain());
                if let (Some(preview), Some(gain)) = (&mut this.preview, gain) {
                    preview.player.set_gain(PREVIEW, gain);
                }
            }),
            cx.subscribe(
                &start,
                |this: &mut SoundEditor, _, entered: &Entered, cx| {
                    this.set_edge(Edge::Start, f64::from(entered.0), cx);
                },
            ),
            cx.subscribe(&end, |this: &mut SoundEditor, _, entered: &Entered, cx| {
                this.set_edge(Edge::End, f64::from(entered.0), cx);
            }),
            cx.subscribe(
                &speed,
                |this: &mut SoundEditor, _, entered: &Entered, cx| {
                    this.edit(cx, |sound| sound.speed = entered.0);
                    // A sound can't change its speed while it plays.
                    if this.is_previewing() {
                        this.play(cx);
                    }
                },
            ),
        ];
        let mut editor = SoundEditor {
            studio,
            sound: sound.id.clone(),
            place,
            reading: Reading::Busy,
            stop_reading: Arc::default(),
            name,
            volume,
            start,
            end,
            speed,
            dragging: None,
            preview: None,
            focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        };
        editor.read(sound, cx);
        editor
    }

    /// Finds out how long the file is and how it looks, away from the window's thread.
    fn read(&mut self, sound: &SoundButton, cx: &mut Context<Self>) {
        let (path, stop) = (sound.path.clone(), self.stop_reading.clone());
        cx.spawn(async move |this, cx| {
            let reading = cx.background_executor().spawn(async move {
                #[cfg(feature = "demo")]
                return {
                    let _ = (path, stop);
                    Ok::<_, String>(Some(crate::demo::peaks()))
                };
                #[cfg(not(feature = "demo"))]
                {
                    // Windows' decoder needs COM.
                    let _com = devices::Com::start();
                    Peaks::read(&path, &stop)
                }
            });
            let read = reading.await;
            let _ = this.update(cx, |this, cx| {
                this.reading = match read {
                    Ok(Some(peaks)) => {
                        let loudest = peaks.levels.iter().copied().fold(0.0, f32::max);
                        Reading::Read {
                            peaks: Rc::new(peaks),
                            loudest,
                        }
                    }
                    Ok(None) => return,
                    Err(reason) => Reading::Failed(reason.into()),
                };
                this.show_times(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn sound(&self, cx: &App) -> Option<SoundButton> {
        self.studio.read(cx).sound(&self.sound).cloned()
    }

    fn edit(&self, cx: &mut Context<Self>, change: impl FnOnce(&mut SoundButton)) {
        let id = self.sound.clone();
        (self.studio).update(cx, |studio, cx| studio.edit_sound(&id, cx, change));
    }

    fn seconds(&self) -> Option<f64> {
        match &self.reading {
            Reading::Read { peaks, .. } => Some(peaks.seconds),
            _ => None,
        }
    }

    /// Where the clip starts and ends, within the file.
    fn edges(sound: &SoundButton, seconds: f64) -> (f64, f64) {
        let start = sound.start_seconds.clamp(0.0, seconds);
        let end = sound.end_seconds.unwrap_or(seconds).clamp(start, seconds);
        (start, end)
    }

    fn show_times(&mut self, cx: &mut Context<Self>) {
        let (Some(seconds), Some(sound)) = (self.seconds(), self.sound(cx)) else {
            cx.notify();
            return;
        };
        let (start, end) = SoundEditor::edges(&sound, seconds);
        for (field, value) in [(&self.start, start), (&self.end, end)] {
            field.update(cx, |field, cx| {
                field.set_range(0.0, seconds as f32, cx);
                field.show(value as f32, cx);
            });
        }
        let max = SoundButton::MAX_VOLUME;
        (self.volume).update(cx, |slider, cx| slider.show(sound.volume / max, false, cx));
        (self.speed).update(cx, |field, cx| field.show(sound.speed(), cx));
        cx.notify();
    }

    fn set_edge(&mut self, edge: Edge, at: f64, cx: &mut Context<Self>) {
        let (Some(seconds), Some(sound)) = (self.seconds(), self.sound(cx)) else {
            return;
        };
        let (start, end) = SoundEditor::edges(&sound, seconds);
        let (start, end) = match edge {
            Edge::Start => (at.clamp(0.0, (end - SHORTEST_SECONDS).max(0.0)), end),
            Edge::End => (
                start,
                at.clamp((start + SHORTEST_SECONDS).min(seconds), seconds),
            ),
        };
        let millis = |seconds: f64| (seconds * 1000.0).round() / 1000.0;
        self.edit(cx, |sound| {
            sound.start_seconds = millis(start);
            sound.end_seconds = (end < seconds - END_SNAP_SECONDS).then(|| millis(end));
        });
    }

    fn play_whole(&mut self, cx: &mut Context<Self>) {
        self.edit(cx, |sound| {
            sound.start_seconds = 0.0;
            sound.end_seconds = None;
        });
        if self.is_previewing() {
            self.play(cx);
        }
    }

    fn is_previewing(&self) -> bool {
        (self.preview.as_ref()).is_some_and(|preview| preview.playing.load(Relaxed) > 0)
    }

    fn toggle_preview(&mut self, cx: &mut Context<Self>) {
        let is_previewing = self.is_previewing();
        match &mut self.preview {
            Some(preview) if is_previewing => preview.player.stop_all(),
            _ => self.play(cx),
        }
        cx.notify();
    }

    fn play(&mut self, cx: &mut Context<Self>) {
        let studio = self.studio.read(cx);
        let Some(sound) = studio.sound(&self.sound).cloned() else {
            return;
        };
        let board_gain = studio.chain().soundboard.gain();
        let microphone = studio.settings.selected.clone();
        if self.preview.is_none() {
            let speakers = match Speakers::open(microphone.as_deref()) {
                Ok(speakers) => speakers,
                Err(error) => {
                    let problem = format!("The sound can't be played here: {error}");
                    self.studio.update(cx, |studio, _| studio.warn(problem));
                    return;
                }
            };
            let playing = Arc::new(AtomicI32::new(0));
            let counted = playing.clone();
            let player = Player::new(move |news| match news {
                News::Started(_) => _ = counted.fetch_add(1, Relaxed),
                News::Ended(_) => _ = counted.fetch_sub(1, Relaxed),
                News::Failed(..) => {}
            });
            self.preview = Some(Preview {
                player,
                speakers,
                playing,
                from: 0.0,
                started: Instant::now(),
                speed: 1.0,
            });
        }
        let Some(preview) = &mut self.preview else {
            return;
        };
        preview.player.stop_all();
        preview.speakers.feed().set_gain(board_gain);
        preview.speakers.expect_sound();
        let clip = Clip {
            start_seconds: sound.start_seconds,
            end_seconds: sound.end_seconds,
            gain: sound.gain(),
            speed: sound.speed(),
        };
        let feeds = [preview.speakers.feed().clone()];
        preview.player.press(PREVIEW, &sound.path, clip, &feeds);
        preview.from = sound.start_seconds;
        preview.started = Instant::now();
        preview.speed = f64::from(sound.speed());
        cx.notify();
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.studio.read(cx).recording.is_some() {
            return;
        }
        // Other controls in here, such as the name, want their spaces.
        let is_own = self.focus.is_focused(window) && !event.keystroke.modifiers.modified();
        match event.keystroke.key.as_str() {
            "escape" => cx.emit(Done),
            "space" if is_own => self.toggle_preview(cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn waveform(&self, sound: &SoundButton, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let frame = div()
            .h(px(WAVE_HEIGHT))
            .px(px(8.0))
            .rounded(px(8.0))
            .bg(p.raised)
            .flex()
            .items_center()
            .justify_center();
        let (peaks, loudest) = match &self.reading {
            Reading::Busy => {
                return frame.text_color(p.muted).child("Reading the sound…");
            }
            Reading::Failed(reason) => {
                return frame
                    .px(px(16.0))
                    .text_color(p.warning)
                    .child(reason.clone());
            }
            Reading::Read { peaks, loudest } => (peaks.clone(), loudest.max(1e-6)),
        };
        let seconds = peaks.seconds.max(1e-6);
        let (start, end) = SoundEditor::edges(sound, seconds);
        let playhead = (self.preview.as_ref())
            .filter(|_| self.is_previewing())
            .map(Preview::at)
            .filter(|at| *at < end);
        let view = cx.entity();
        let wave = canvas(
            |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
            move |bounds, hitbox, window, _| {
                let width = bounds.size.width.as_f32();
                let x_of = |at: f64| bounds.left() + px((at / seconds) as f32 * width);
                let (top, bottom, middle) = (bounds.top(), bounds.bottom(), bounds.center().y);
                let chosen =
                    Bounds::from_corners(point(x_of(start), top), point(x_of(end), bottom));
                window.paint_quad(fill(chosen, p.soft_accent));
                let bars = ((width + BAR_GAP) / (BAR + BAR_GAP)).floor().max(1.0) as usize;
                let room = bounds.size.height.as_f32() - 20.0;
                for bar in 0..bars {
                    let left = bar as f32 * (BAR + BAR_GAP);
                    let time = |x: f32| f64::from(x / width) * seconds;
                    let (from, to) = (time(left), time(left + BAR));
                    // Quiet parts would vanish next to loud ones without the root.
                    let level = (peaks.loudest(from, to) / loudest).min(1.0).powf(0.6);
                    let half = (level * room / 2.0).max(1.0);
                    let area = Bounds::from_corners(
                        point(bounds.left() + px(left), middle - px(half)),
                        point(bounds.left() + px(left + BAR), middle + px(half)),
                    );
                    let is_chosen = (start..=end).contains(&((from + to) / 2.0));
                    let color = if is_chosen { p.accent } else { p.faint };
                    window.paint_quad(fill(area, color).corner_radii(px(1.5)));
                }
                for at in [start, end] {
                    let x = x_of(at);
                    let line =
                        Bounds::from_corners(point(x - px(1.0), top), point(x + px(1.0), bottom));
                    window.paint_quad(fill(line, p.accent));
                    let grip = Bounds::centered_at(point(x, middle), size(px(10.0), px(30.0)));
                    window.paint_quad(fill(grip, p.accent).corner_radii(px(5.0)));
                    let notch = Bounds::centered_at(point(x, middle), size(px(2.0), px(12.0)));
                    window.paint_quad(fill(notch, p.on_accent).corner_radii(px(1.0)));
                }
                if let Some(at) = playhead {
                    let x = x_of(at);
                    let line =
                        Bounds::from_corners(point(x - px(1.0), top), point(x + px(1.0), bottom));
                    window.paint_quad(fill(line, p.text));
                }
                window.set_cursor_style(CursorStyle::ResizeLeftRight, &hitbox);
                track(&view, &hitbox, window);
            },
        )
        .size_full();
        frame.child(wave)
    }

    fn row(&self, label: &'static str, content: impl IntoElement, cx: &App) -> Div {
        let p = palette(cx);
        div()
            .flex()
            .items_center()
            .gap(px(10.0))
            .min_h(px(32.0))
            .child(
                div()
                    .flex_none()
                    .w(px(LABEL))
                    .text_color(p.muted)
                    .child(label),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .child(content),
            )
    }

    fn times(&self, sound: &SoundButton, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let length = (self.seconds())
            .map(|seconds| format!("Plays {}", clock(sound.played_seconds(seconds))));
        let is_previewing = self.is_previewing();
        let (symbol, text) = if is_previewing {
            ("stop", "Stop")
        } else {
            ("play", "Listen")
        };
        let field = |label: &'static str, field: &Entity<NumberField>| {
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(div().text_color(p.muted).child(label))
                .child(div().w(px(92.0)).child(field.clone()))
        };
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .child(field("Start", &self.start))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .child(
                        button("listen", Look::Raised, cx)
                            .tooltip(tip(
                                "Plays the part between the handles on your speakers. Space",
                            ))
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_preview(cx)))
                            .child(icon(
                                symbol,
                                14.0,
                                if is_previewing { p.accent } else { p.muted },
                            ))
                            .child(text),
                    )
                    .children(length.map(|text| div().text_color(p.faint).child(text))),
            )
            .child(field("End", &self.end))
    }
}

impl DragTarget for SoundEditor {
    fn is_dragging(&self) -> bool {
        self.dragging.is_some()
    }

    fn drag(&mut self, drag: Drag, _: &mut Window, cx: &mut Context<Self>) {
        let (Some(seconds), Some(sound)) = (self.seconds(), self.sound(cx)) else {
            return;
        };
        let along = (drag.position.x - drag.bounds.left()) / drag.bounds.size.width;
        let at = f64::from(along.clamp(0.0, 1.0)) * seconds;
        match drag.phase {
            DragPhase::Start if drag.clicks == 2 => {
                self.dragging = None;
                self.play_whole(cx);
            }
            DragPhase::Start => {
                // The nearer handle comes to the mouse.
                let (start, end) = SoundEditor::edges(&sound, seconds);
                let edge = if (at - start).abs() <= (at - end).abs() && at <= end {
                    Edge::Start
                } else {
                    Edge::End
                };
                self.dragging = Some(edge);
                self.set_edge(edge, at, cx);
            }
            DragPhase::Move => {
                if let Some(edge) = self.dragging {
                    self.set_edge(edge, at, cx);
                }
            }
            DragPhase::End => {
                self.dragging = None;
                if self.is_previewing() {
                    self.play(cx);
                }
            }
        }
        cx.notify();
    }
}

impl Drop for SoundEditor {
    fn drop(&mut self) {
        self.stop_reading.store(true, Relaxed);
    }
}

impl Render for SoundEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let Some(sound) = self.sound(cx) else {
            return div().into_any_element();
        };
        // The playhead moves, and the button turns back when the sound ends.
        if self.is_previewing() {
            window.request_animation_frame();
        }
        let title = if self.place.is_some() {
            "New sound"
        } else {
            "Edit sound"
        };
        let place = (self.place)
            .filter(|(_, of)| *of > 1)
            .map(|(number, of)| div().text_color(p.faint).child(format!("{number} of {of}")));
        let header = div()
            .flex()
            .items_center()
            .gap(px(10.0))
            .child(
                div()
                    .text_size(px(15.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .children(place)
            .child(div().flex_1())
            .child(
                icon_button("close sound", "close", "Close", cx)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(Done))),
            );
        let volume = div()
            .flex()
            .flex_1()
            .items_center()
            .gap(px(12.0))
            .child(div().flex_1().h(px(24.0)).child(self.volume.clone()))
            .child(
                div()
                    .w(px(44.0))
                    .text_color(p.muted)
                    .child(format!("{:.0}%", sound.volume * 100.0)),
            );
        let speed = div()
            .flex()
            .items_center()
            .gap(px(12.0))
            .child(div().w(px(92.0)).child(self.speed.clone()))
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(p.faint)
                    .child("Faster also sounds higher."),
            );
        let target = ShortcutFor::Sound(sound.id.clone());
        let others = self
            .studio
            .read(cx)
            .sounds_with_shortcut(&sound.shortcut, &sound.id);
        let clash = (!others.is_empty()).then(|| {
            let names = others
                .iter()
                .map(|name| format!("“{name}”"))
                .collect::<Vec<_>>();
            div()
                .text_size(px(12.0))
                .text_color(p.warning)
                .child(format!("{} has these keys too.", names.join(", ")))
        });
        let keys = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.0))
            .child(shortcut_button(target, &sound.shortcut, &self.studio, cx))
            .children(clash);
        let foot = div()
            .flex()
            .items_center()
            .justify_end()
            .gap(px(8.0))
            .when(sound.is_trimmed(), |foot| {
                foot.child(
                    button("play whole", Look::Plain, cx)
                        .tooltip(tip("Double-click the waveform does the same"))
                        .on_click(cx.listener(|this, _, _, cx| this.play_whole(cx)))
                        .child("Use the whole sound"),
                )
            })
            .child(
                button("done", Look::Accent, cx)
                    .px(px(18.0))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(Done)))
                    .child("Done"),
            );
        div()
            .id("sound editor")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .occlude()
            .w(px(WIDTH))
            .flex()
            .flex_col()
            .gap(px(14.0))
            .p(px(20.0))
            .bg(p.panel)
            .border_1()
            .border_color(p.strong_line)
            .rounded(px(12.0))
            .shadow_lg()
            .child(header)
            .child(self.row("Name", div().flex_1().child(self.name.clone()), cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .child(self.waveform(&sound, cx))
                    .child(self.times(&sound, cx)),
            )
            .child(self.row("Volume", volume, cx))
            .child(self.row("Speed", speed, cx))
            .child(self.row("Shortcut", keys, cx))
            .child(
                div().text_size(px(12.0)).text_color(p.faint).child(
                    "Drag the handles to choose the part that plays. Changes are kept at once.",
                ),
            )
            .child(foot)
            .into_any_element()
    }
}

/// For example "3.25 s" or "2:05.40".
pub fn clock(seconds: f64) -> String {
    let seconds = seconds.max(0.0);
    if seconds < 60.0 {
        return format!("{seconds:.2} s");
    }
    let minutes = (seconds / 60.0).floor();
    format!("{minutes:.0}:{:05.2}", seconds - minutes * 60.0)
}

/// The keys of a shortcut, as they look on a keyboard.
pub fn keycaps(keys: &[u16], cx: &App) -> Div {
    let p = palette(cx);
    let caps = keys.iter().map(|key| {
        div()
            .flex()
            .items_center()
            .h(px(22.0))
            .px(px(7.0))
            .rounded(px(5.0))
            .border_1()
            .border_b_2()
            .border_color(p.strong_line)
            .bg(p.background)
            .text_size(px(12.0))
            .text_color(p.text)
            .child(shortcuts::key_name(*key))
    });
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(4.0))
        .children(caps)
}

/// Shows a shortcut, and records a new one when clicked. A second click, or Escape, stops that.
pub fn shortcut_button(
    target: ShortcutFor,
    keys: &[u16],
    studio: &Entity<Studio>,
    cx: &App,
) -> Div {
    let p = palette(cx);
    let recording = (studio.read(cx).recording.as_ref())
        .filter(|recording| recording.target == target)
        .map(|recording| recording.keys.clone());
    let is_recording = recording.is_some();
    let id = match &target {
        ShortcutFor::Sound(id) => SharedString::from(format!("shortcut {id}")),
        ShortcutFor::StopAll => "stop shortcut".into(),
    };
    let content = match &recording {
        Some(held) if !held.is_empty() => keycaps(held, cx),
        Some(_) => div()
            .text_color(p.accent)
            .child("Press the keys, then let go"),
        None if keys.is_empty() => div().text_color(p.muted).child("Set keys"),
        None => keycaps(keys, cx),
    };
    let about = if is_recording {
        "Hold any keys together, then let go. Escape stops".to_owned()
    } else if keys.is_empty() {
        "Any keys held together. They work while a game is in front too".to_owned()
    } else {
        format!("{}. Click to change", shortcuts::describe(keys))
    };
    let (record, clear) = (studio.clone(), studio.clone());
    let cleared = target.clone();
    let field = button(id.clone(), Look::Raised, cx)
        .min_h(px(30.0))
        .h_auto()
        .py(px(3.0))
        .px(px(6.0))
        .when(keys.is_empty() && !is_recording, |field| field.px(px(11.0)))
        .border_1()
        .border_color(if is_recording {
            p.accent
        } else {
            transparent_black()
        })
        .when(is_recording, |field| field.bg(p.soft_accent))
        .aria_label(about.clone())
        .tooltip(tip(about))
        .on_click(move |_, _, cx| {
            record.update(cx, |studio, cx| {
                if is_recording {
                    studio.cancel_recording(cx);
                } else {
                    studio.record_shortcut(target.clone(), cx);
                }
            });
        })
        .child(content);
    let remove = (!keys.is_empty() && !is_recording).then(|| {
        icon_button(
            SharedString::from(format!("{id} clear")),
            "close",
            "No shortcut",
            cx,
        )
        .on_click(move |_, _, cx| {
            clear.update(cx, |studio, cx| {
                studio.set_shortcut(&cleared, Vec::new(), cx)
            });
        })
    });
    div()
        .flex()
        .items_center()
        .gap(px(2.0))
        .child(field)
        .children(remove)
}
