//! Sounds that play into the microphone when their button is pressed.

use chain::{Flow, SoundButton};
use gpui::{prelude::*, *};

use super::{Menu, Rack};
use crate::actions;
use crate::shortcuts;
use crate::studio::ShortcutFor;
use crate::theme::palette;
use crate::ui::pickers::{self, Choice};
use crate::ui::sound_editor::{self, Done, SoundEditor, shortcut_button};
use crate::ui::widgets::*;
use crate::ui::wire::Wire;

const HEAD: f32 = 56.0;
const COLUMNS: usize = 3;
const BUTTON: f32 = 32.0;
const BUTTON_PADDING: f32 = 11.0;
const GAP: f32 = 6.0;
const FOOT: f32 = 46.0;
const MENU_WIDTH: f32 = 230.0;

/// Kept pieces have to know how high they are.
pub(super) fn height(sounds: usize) -> f32 {
    if sounds == 0 {
        return HEAD;
    }
    let rows = sounds.div_ceil(COLUMNS) as f32;
    HEAD + rows * (BUTTON + GAP) + FOOT
}

impl Rack {
    pub(super) fn soundboard_module(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = palette(cx);
        let studio = self.studio.read(cx);
        let board = studio.chain().soundboard;
        let is_playing = board
            .sounds
            .iter()
            .any(|it| studio.is_sound_playing(&it.id));
        let is_empty = board.sounds.is_empty();
        let menu = match self.menu {
            Some(Menu::Sound(at, index)) => (board.sounds.get(index))
                .map(|sound| self.sound_menu(sound, index, board.sounds.len(), at, window, cx)),
            _ => None,
        };
        let header = self
            .header()
            .child(self.title("Soundboard"))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(p.faint)
                    .when(is_empty, |text| {
                        text.child("Plays sounds into your microphone")
                    }),
            )
            .when(is_playing, |header| {
                header.child(
                    button("stop sounds", Look::Plain, cx)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.studio.update(cx, |studio, _| studio.stop_sounds());
                        }))
                        .child(icon("stop", 15.0, p.muted))
                        .child("Stop"),
                )
            })
            .child(
                button("add sounds", Look::Plain, cx)
                    .tooltip(tip(
                        "MP3, M4A, WAV, OGG, MP4 and more. You can also drop files here",
                    ))
                    .on_click(cx.listener(|this, _, _, cx| actions::add_sounds(&this.studio, cx)))
                    .child(icon("plus", 15.0, p.muted))
                    .child("Add sounds"),
            )
            .when(!is_empty, |header| {
                header.child(toggle(
                    "soundboard on",
                    "Soundboard",
                    board.enabled,
                    cx,
                    cx.processor(|this, is_on, _, cx| {
                        this.edit(cx, |chain| chain.soundboard.enabled = is_on);
                    }),
                ))
            });
        let rows = (board.sounds.chunks(COLUMNS).enumerate()).map(|(row, sounds)| {
            let buttons = (sounds.iter().enumerate()).map(|(column, sound)| {
                self.sound_button(sound, row * COLUMNS + column, board.enabled, cx)
            });
            // The last row keeps the places of the buttons it lacks, with the same padding, or the
            // others would get more room than those above.
            let missing = (sounds.len()..COLUMNS)
                .map(|_| div().flex_1().px(px(BUTTON_PADDING)).into_any_element());
            div()
                .flex()
                .gap(px(GAP))
                .h(px(BUTTON))
                .mb(px(GAP))
                .children(buttons)
                .children(missing)
        });
        let rows = rows.collect::<Vec<_>>();
        let content = div()
            .child(div().h(px(HEAD - 12.0)).child(header))
            .children(rows)
            .when(!is_empty, |content| {
                content.child(self.soundboard_foot(
                    board.volume,
                    board.listen,
                    &board.stop_shortcut,
                    cx,
                ))
            });
        let path = Wire {
            is_through: board.is_on(),
            is_first: false,
            is_last: false,
            is_live: self.is_live(cx),
        };
        self.module("soundboard module", path, content, cx)
            .drag_over::<ExternalPaths>(move |module, _, _, _| module.bg(p.soft_accent))
            .on_drop(cx.listener(|this, files: &ExternalPaths, _, cx| {
                (this.studio).update(cx, |studio, cx| studio.add_sounds(files.paths(), cx));
            }))
            .children(menu)
            .into_any_element()
    }

    fn sound_button(
        &self,
        sound: &SoundButton,
        index: usize,
        is_on: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = palette(cx);
        let studio = self.studio.read(cx);
        let is_playing = studio.is_sound_playing(&sound.id);
        let name = SharedString::from(sound.name.clone());
        let key = (!sound.shortcut.is_empty()).then(|| shortcuts::describe(&sound.shortcut));
        let about = match &key {
            Some(key) => format!("{name} ({key}). Right-click for more"),
            None => format!("{name}. Right-click for its volume, part and keys"),
        };
        let symbol = if is_playing { "stop" } else { "play" };
        let color = if is_playing { p.accent } else { p.muted };
        let (pressed, removed) = (sound.id.clone(), sound.id.clone());
        button(SharedString::from(sound.id.clone()), Look::Raised, cx)
            .aria_label(about.clone())
            .aria_toggled(is_playing.into())
            .flex_1()
            .min_w_0()
            .h(px(BUTTON))
            .px(px(BUTTON_PADDING))
            .when(!is_on, |button| button.text_color(p.muted))
            .when(is_playing, |button| button.bg(p.soft_accent))
            .when(self.menu.is_none(), |button| button.tooltip(tip(about)))
            .on_click(cx.listener(move |this, _, _, cx| {
                (this.studio).update(cx, |studio, cx| studio.press_sound(&pressed, cx));
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.show_menu_volume(index, cx);
                    this.open(Menu::Sound(event.position, index), window, cx);
                }),
            )
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "delete" {
                    (this.studio).update(cx, |studio, cx| studio.remove_sound(&removed, cx));
                    cx.stop_propagation();
                }
            }))
            .child(icon(symbol, 13.0, color))
            .child(div().flex_1().min_w_0().truncate().child(name))
            .children(key.map(|key| {
                div()
                    .flex_shrink(1.0)
                    .min_w(px(18.0))
                    .max_w(px(96.0))
                    .truncate()
                    .text_size(px(11.0))
                    .text_color(p.faint)
                    .child(key)
            }))
            .into_any_element()
    }

    fn soundboard_foot(
        &self,
        volume: f32,
        listen: bool,
        stop_shortcut: &[u16],
        cx: &mut Context<Self>,
    ) -> Div {
        let p = palette(cx);
        let switch = |text: &'static str, about: &'static str, switch: Stateful<Div>| {
            div()
                .id(text)
                .flex()
                .flex_none()
                .items_center()
                .gap(px(8.0))
                .tooltip(tip(about))
                .child(text)
                .child(switch)
        };
        div()
            .flex()
            .items_center()
            .gap(px(10.0))
            .h(px(30.0))
            .text_color(p.muted)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(10.0))
                    .child("Volume")
                    .child(
                        div()
                            .flex_1()
                            .max_w(px(150.0))
                            .h(px(24.0))
                            .child(self.sound_volume.clone()),
                    )
                    .child(div().w(px(36.0)).child(format!("{:.0}%", volume * 100.0))),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(8.0))
                    .child("Stop all")
                    .child(shortcut_button(
                        ShortcutFor::StopAll,
                        stop_shortcut,
                        &self.studio,
                        cx,
                    )),
            )
            .child(switch(
                "Hear sounds",
                "Also plays the sounds on your speakers or headphones",
                toggle(
                    "hear sounds",
                    "Hear sounds",
                    listen,
                    cx,
                    cx.processor(|this, is_on, _, cx| {
                        this.edit(cx, |chain| chain.soundboard.listen = is_on);
                    }),
                ),
            ))
    }

    /// The menu of a right-clicked sound, with its volume on top.
    fn sound_menu(
        &self,
        sound: &SoundButton,
        index: usize,
        count: usize,
        at: Point<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        #[derive(Clone, Copy)]
        enum Do {
            Edit,
            MoveTo(usize),
            Remove,
        }
        let p = palette(cx);
        let id = sound.id.clone();
        let pick = self.pick(cx, move |this, what, window, cx| {
            this.close_menu(window, cx);
            match what {
                Do::Edit => _ = this.open_sound_editor(&id, None, window, cx),
                Do::MoveTo(place) => {
                    (this.studio).update(cx, |studio, cx| studio.move_sound(&id, place, cx));
                }
                Do::Remove => this
                    .studio
                    .update(cx, |studio, cx| studio.remove_sound(&id, cx)),
            }
        });
        let mut options = vec![Choice {
            icon: Some("sliders"),
            ..Choice::plain(Do::Edit, "Trim, rename, keys…")
        }];
        if index > 0 {
            options.push(Choice {
                icon: Some("left"),
                ..Choice::plain(Do::MoveTo(index - 1), "Move back")
            });
        }
        if index + 1 < count {
            options.push(Choice {
                icon: Some("right"),
                ..Choice::plain(Do::MoveTo(index + 1), "Move forward")
            });
        }
        options.push(Choice {
            icon: Some("trash"),
            ..Choice::plain(Do::Remove, "Remove")
        });
        let list = pickers::choices(MENU_WIDTH, options, &self.walk, pick, window, cx);
        let volume = div()
            .w(px(MENU_WIDTH))
            .px(px(14.0))
            .pt(px(12.0))
            .pb(px(8.0))
            .border_b_1()
            .border_color(p.line)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().text_color(p.muted).child("Volume"))
                    .child(
                        div()
                            .text_color(p.text)
                            .child(format!("{:.0}%", sound.volume * 100.0)),
                    ),
            )
            .child(div().h(px(28.0)).child(self.menu_sound_volume.clone()));
        let content = div().child(volume).child(list);
        self.menu_at(at, content, window, cx)
    }

    /// Keeps the slider in the menu in line with the sound it opened for.
    pub(super) fn menu_volume_slid(&mut self, value: f32, cx: &mut Context<Self>) {
        let Some(Menu::Sound(_, index)) = self.menu else {
            return;
        };
        let sounds = self.studio.read(cx).chain().soundboard.sounds;
        if let Some(sound) = sounds.get(index) {
            let volume = value * SoundButton::MAX_VOLUME;
            (self.studio).update(cx, |studio, cx| {
                studio.edit_sound(&sound.id, cx, |sound| sound.volume = volume);
            });
        }
    }

    pub(super) fn show_menu_volume(&mut self, index: usize, cx: &mut Context<Self>) {
        let sounds = self.studio.read(cx).chain().soundboard.sounds;
        if let Some(sound) = sounds.get(index) {
            let value = sound.volume / SoundButton::MAX_VOLUME;
            (self.menu_sound_volume).update(cx, |slider, cx| slider.show(value, false, cx));
        }
    }

    /// Opens the editor for sounds that were just added, one after the other.
    pub(super) fn edit_new_sounds(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let added = self
            .studio
            .update(cx, |studio, _| std::mem::take(&mut studio.to_edit));
        if added.is_empty() {
            return;
        }
        if self.to_edit.is_empty() && self.editor.is_none() {
            self.added_together = 0;
        }
        self.added_together += added.len();
        self.to_edit.extend(added);
        if self.editor.is_none() {
            self.edit_next_sound(window, cx);
        }
    }

    fn edit_next_sound(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        while let Some(id) = self.to_edit.pop_front() {
            let number = self.added_together - self.to_edit.len();
            if self.open_sound_editor(&id, Some((number, self.added_together)), window, cx) {
                return;
            }
        }
    }

    /// False when there is no such sound any more.
    pub(super) fn open_sound_editor(
        &mut self,
        id: &str,
        place: Option<(usize, usize)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(sound) = self.studio.read(cx).sound(id).cloned() else {
            return false;
        };
        self.close_menu(window, cx);
        let studio = self.studio.clone();
        let editor = cx.new(|cx| SoundEditor::new(studio, &sound, place, cx));
        let done = cx.subscribe_in(
            &editor,
            window,
            |this: &mut Rack, editor, _: &Done, window, cx| {
                if this.editor.as_ref().is_some_and(|(open, _)| open == editor) {
                    this.close_sound_editor(window, cx);
                }
            },
        );
        window.focus(&editor.read(cx).focus.clone(), cx);
        self.editor = Some((editor, done));
        cx.notify();
        true
    }

    fn close_sound_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.studio
            .update(cx, |studio, cx| studio.cancel_recording(cx));
        self.editor = None;
        window.focus(&self.focus, cx);
        self.edit_next_sound(window, cx);
        cx.notify();
    }

    /// The editor over the modules, with the rest darkened.
    pub(super) fn sound_editor(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (editor, _) = self.editor.as_ref()?;
        let backdrop = div()
            .id("sound editor backdrop")
            .absolute()
            .inset_0()
            .overflow_y_scroll()
            .bg(hsla(0.0, 0.0, 0.0, 0.45))
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| this.close_sound_editor(window, cx)),
            )
            .child(
                div()
                    .min_h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .p(px(16.0))
                    .child(
                        div()
                            .w(px(sound_editor::WIDTH))
                            .max_w_full()
                            .child(editor.clone()),
                    ),
            );
        Some(backdrop.into_any_element())
    }

    /// Only a microphone has somebody at the other end.
    pub(super) fn has_soundboard(&self, cx: &App) -> bool {
        (self.studio.read(cx).selected()).is_some_and(|device| device.flow == Flow::Recording)
    }
}
