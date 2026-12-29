//! The main window: a device's sound runs down a wire, through one module after the other.

mod app_audio;
mod device;
mod equalizer;
mod output;
mod plugins;
mod soundboard;

use std::collections::VecDeque;
use std::rc::Rc;
use std::time::Duration;

use chain::filter::{MAX_FREQ, MAX_GAIN, MAX_Q, MIN_FREQ, MIN_Q};
use chain::{Band, Chain, Pitch, Soundboard};
use devices::RunningApp;
use gpui::{prelude::*, *};

use crate::actions;
use crate::library::Library;
use crate::monitor::Monitor;
use crate::studio::Studio;
use crate::theme::{FONT, palette};
use crate::ui::faders::Faders;
use crate::ui::graph::{Graph, GraphEvent, Spectrum};
use crate::ui::keyboard::{NextControl, PreviousControl, Walk};
use crate::ui::live::{OutputMeter, Waves};
use crate::ui::number::{Entered, NumberField, Scale};
use crate::ui::part::{Part, kept};
use crate::ui::pickers::Pick;
use crate::ui::settings::SettingsPage;
use crate::ui::slider::{Slid, Slider};
use crate::ui::sound_editor::SoundEditor;
use crate::ui::text_input::{TextEvent, TextInput};
use crate::ui::title_bar::{Title, title_bar};
use crate::ui::widgets::*;
use crate::ui::wire::{GUTTER, Wire, wire};
use crate::updates::Updates;

pub const SIZE: Size<Pixels> = size(px(604.0), px(742.0));
pub const SMALLEST: Size<Pixels> = size(px(560.0), px(480.0));

/// The space at the right edge.
const SIDE: f32 = 18.0;
const DEVICE: f32 = 56.0;
const PLUGIN: f32 = 56.0;
const ADD_PLUGIN: f32 = 43.0;

/// How long a remark stays. One with a way back gets more time.
const REMARK_TIME: Duration = Duration::from_secs(5);
const UNDO_TIME: Duration = Duration::from_secs(9);

/// What is open on top of the window.
#[derive(Clone, Copy, PartialEq)]
enum Menu {
    Devices,
    Presets,
    Bands,
    Kinds,
    Slopes,
    Band(Point<Pixels>),
    Plugins,
    Plugin(Point<Pixels>, usize),
    Sound(Point<Pixels>, usize),
    Apps,
    VirtualMic,
}

/// What stays the same while the meters move.
struct Parts {
    device: Entity<Part<Rack>>,
    noise: Entity<Part<Rack>>,
    pitch: Entity<Part<Rack>>,
    eq_head: Entity<Part<Rack>>,
    band_row: Entity<Part<Rack>>,
    plugins: Vec<Entity<Part<Rack>>>,
    add_plugin: Entity<Part<Rack>>,
    soundboard: Entity<Part<Rack>>,
    app_audio: Entity<Part<Rack>>,
    output: Entity<Part<Rack>>,
}

impl Parts {
    fn new(cx: &mut Context<Rack>) -> Parts {
        Parts {
            device: Part::new(cx, Rack::device_module),
            noise: Part::new(cx, Rack::noise_module),
            pitch: Part::new(cx, Rack::pitch_module),
            eq_head: Part::new(cx, Rack::eq_head),
            band_row: Part::new(cx, Rack::band_row),
            plugins: Vec::new(),
            add_plugin: Part::new(cx, Rack::add_plugin_module),
            soundboard: Part::new(cx, Rack::soundboard_module),
            app_audio: Part::new(cx, Rack::app_audio_module),
            output: Part::new(cx, Rack::output_module),
        }
    }
}

/// What the preset menu shows.
#[derive(Clone, Copy, Default, PartialEq)]
enum PresetPage {
    #[default]
    Presets,
    Naming,
    Import,
    Export,
}

pub struct Rack {
    parts: Parts,
    studio: Entity<Studio>,
    library: Entity<Library>,
    settings: Entity<SettingsPage>,
    graph: Entity<Graph>,
    spectrum: Entity<Spectrum>,
    faders: Entity<Faders>,
    waves: Entity<Waves>,
    output_meter: Entity<OutputMeter>,
    strength: Entity<Slider>,
    semitones: Entity<NumberField>,
    freq: Entity<NumberField>,
    gain: Entity<NumberField>,
    q: Entity<NumberField>,
    volume: Entity<NumberField>,
    sound_volume: Entity<Slider>,
    /// In the menu of a right-clicked sound.
    menu_sound_volume: Entity<Slider>,
    editor: Option<(Entity<SoundEditor>, Subscription)>,
    /// Sounds that were added together and still wait for the editor.
    to_edit: VecDeque<String>,
    added_together: usize,
    /// Those the app menu offers, `None` while they are looked for.
    running_apps: Option<Vec<RunningApp>>,
    app_volumes: Vec<(Entity<Slider>, Subscription)>,
    preset_name: Entity<TextInput>,
    plugin_search: Entity<TextInput>,
    menu: Option<Menu>,
    walk: Rc<Walk>,
    /// Where the keyboard was before a menu opened.
    focus_before: Option<FocusHandle>,
    forgetting_remark: Option<Task<()>>,
    preset_page: PresetPage,
    is_in_settings: bool,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl Rack {
    pub fn new(
        studio: Entity<Studio>,
        library: Entity<Library>,
        monitor: Entity<Monitor>,
        settings: Entity<SettingsPage>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Rack {
        let graph = cx.new(|cx| Graph::new(studio.clone(), cx));
        let spectrum = cx.new(|cx| Spectrum::new(monitor.clone(), true, cx));
        let faders = cx.new(|cx| Faders::new(studio.clone(), graph.clone(), cx));
        let strength = cx.new(|_| Slider::new("Strength of the noise suppression", 0.8, 0.8));
        let hz = Scale::Ratio { decimals: 0 };
        let db = Scale::Even {
            step: 0.1,
            decimals: 1,
        };
        let freq = cx.new(|cx| NumberField::new((MIN_FREQ, MAX_FREQ), hz, "Hz", cx));
        let gain = cx.new(|cx| NumberField::new((-MAX_GAIN, MAX_GAIN), db, "dB", cx).signed());
        let width = Scale::Ratio { decimals: 2 };
        let q = cx.new(|cx| NumberField::new((MIN_Q, MAX_Q), width, "Q", cx));
        let volume = cx.new(|cx| NumberField::new((-MAX_GAIN, MAX_GAIN), db, "dB", cx).signed());
        let half_steps = Scale::Even {
            step: 0.5,
            decimals: 1,
        };
        let most = Pitch::MAX_SEMITONES;
        let semitones = cx.new(|cx| NumberField::new((-most, most), half_steps, "st", cx).signed());
        let usual = Soundboard::USUAL_VOLUME;
        let sound_volume = cx.new(|_| Slider::new("Volume of the sounds", usual, usual));
        let half = 1.0 / chain::SoundButton::MAX_VOLUME;
        let menu_sound_volume = cx.new(|_| Slider::new("Volume of this sound", half, half));
        let preset_name = cx.new(|cx| TextInput::new("Name", cx));
        let plugin_search = cx.new(|cx| TextInput::new("Search plugins", cx));
        monitor.update(cx, |monitor, cx| monitor.run(window, cx));

        let subscriptions = vec![
            // Without a focus, no shortcut works. It is lost when what has it gets removed.
            cx.on_focus_lost(window, |this: &mut Rack, window, cx| {
                let focus = match (&this.menu, &this.editor) {
                    (Some(_), _) => this.walk.panel.clone(),
                    (None, Some((editor, _))) => editor.read(cx).focus.clone(),
                    (None, None) => this.focus.clone(),
                };
                window.focus(&focus, cx);
            }),
            cx.observe_in(&studio, window, |this: &mut Rack, _, window, cx| {
                this.forget_remark_later(cx);
                this.refresh(cx);
                this.edit_new_sounds(window, cx);
            }),
            cx.observe(&library, |_, _, cx| cx.notify()),
            cx.observe(&Updates::of(cx), |_, _, cx| cx.notify()),
            cx.subscribe_in(
                &graph,
                window,
                |this: &mut Rack, _, event: &GraphEvent, window, cx| {
                    if let GraphEvent::Menu(position) = event {
                        this.open(Menu::Band(*position), window, cx);
                    }
                    this.refresh(cx);
                },
            ),
            cx.subscribe(&strength, |this: &mut Rack, _, slid: &Slid, cx| {
                this.edit(cx, |chain| chain.noise.strength = slid.0);
            }),
            cx.subscribe(&sound_volume, |this: &mut Rack, _, slid: &Slid, cx| {
                this.edit(cx, |chain| chain.soundboard.volume = slid.0);
            }),
            cx.subscribe(&menu_sound_volume, |this: &mut Rack, _, slid: &Slid, cx| {
                this.menu_volume_slid(slid.0, cx);
            }),
            cx.subscribe(&semitones, |this: &mut Rack, _, entered: &Entered, cx| {
                this.edit(cx, |chain| chain.pitch.semitones = entered.0);
            }),
            cx.subscribe(&freq, |this: &mut Rack, _, entered: &Entered, cx| {
                this.edit_band(cx, |band| band.freq = entered.0);
            }),
            cx.subscribe(&gain, |this: &mut Rack, _, entered: &Entered, cx| {
                this.edit_band(cx, |band| band.gain = entered.0);
            }),
            cx.subscribe(&q, |this: &mut Rack, _, entered: &Entered, cx| {
                this.edit_band(cx, |band| band.q = entered.0);
            }),
            cx.subscribe(&volume, |this: &mut Rack, _, entered: &Entered, cx| {
                this.edit(cx, |chain| {
                    chain.eq.auto_preamp = false;
                    chain.eq.preamp = entered.0;
                });
            }),
            cx.subscribe_in(
                &preset_name,
                window,
                |this: &mut Rack, _, event: &TextEvent, window, cx| match event {
                    TextEvent::Accepted => this.save_preset(window, cx),
                    TextEvent::Cancelled => this.show_presets(window, cx),
                    TextEvent::Changed => {}
                },
            ),
            cx.subscribe_in(
                &plugin_search,
                window,
                |this: &mut Rack, _, event: &TextEvent, window, cx| {
                    match event {
                        TextEvent::Accepted => this.add_only_match(window, cx),
                        TextEvent::Cancelled => this.close_menu(window, cx),
                        TextEvent::Changed => {}
                    }
                    cx.notify();
                },
            ),
        ];
        let waves = cx.new(|cx| Waves::new(studio.clone(), monitor.clone(), cx));
        let output_meter = cx.new(|cx| OutputMeter::new(monitor, cx));
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let mut rack = Rack {
            parts: Parts::new(cx),
            studio,
            library,
            settings,
            graph,
            spectrum,
            faders,
            waves,
            output_meter,
            strength,
            semitones,
            freq,
            gain,
            q,
            volume,
            sound_volume,
            menu_sound_volume,
            editor: None,
            to_edit: VecDeque::new(),
            added_together: 0,
            running_apps: None,
            app_volumes: Vec::new(),
            preset_name,
            plugin_search,
            menu: None,
            walk: Rc::new(Walk::new(cx)),
            focus_before: None,
            forgetting_remark: None,
            preset_page: PresetPage::default(),
            is_in_settings: false,
            focus,
            _subscriptions: subscriptions,
        };
        rack.refresh(cx);
        rack.edit_new_sounds(window, cx);
        rack
    }

    fn edit(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Chain)) {
        self.studio.update(cx, |studio, cx| studio.edit(cx, change));
    }

    fn edit_band(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Band)) {
        (self.graph).update(cx, |graph, cx| graph.edit_selected(cx, change));
    }

    /// Brings the fields and sliders in line with the chain.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        let chain = self.studio.read(cx).chain();
        let is_noise_off = !(self.is_live(cx) && chain.noise.enabled);
        self.strength.update(cx, |slider, cx| {
            slider.show(chain.noise.strength, is_noise_off, cx);
        });
        let is_board_off = !(self.is_live(cx) && chain.soundboard.enabled);
        self.sound_volume.update(cx, |slider, cx| {
            slider.show(chain.soundboard.volume, is_board_off, cx);
        });
        (self.semitones).update(cx, |field, cx| field.show(chain.pitch.semitones, cx));
        if let Some(band) = self.graph.read(cx).selected_band(cx) {
            self.freq.update(cx, |field, cx| field.show(band.freq, cx));
            self.gain.update(cx, |field, cx| field.show(band.gain, cx));
            self.q.update(cx, |field, cx| field.show(band.q, cx));
        }
        let volume = chain.eq.effective_preamp(48_000.0);
        (self.volume).update(cx, |field, cx| field.show(volume, cx));
        self.show_app_volumes(cx);
        cx.notify();
    }

    fn open(&mut self, menu: Menu, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = Some(menu);
        self.walk = Rc::new(Walk::new(cx));
        self.focus_before = window.focused(cx);
        window.focus(&self.walk.panel, cx);
        cx.notify();
    }

    fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu.take().is_none() {
            return;
        }
        self.preset_page = PresetPage::default();
        let focus = self.focus_before.take();
        window.focus(focus.as_ref().unwrap_or(&self.focus), cx);
        cx.notify();
    }

    fn focus_graph(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.graph.focus_handle(cx), cx);
    }

    fn forget_remark_later(&mut self, cx: &mut Context<Self>) {
        let Some(remark) = &self.studio.read(cx).remark else {
            self.forgetting_remark = None;
            return;
        };
        let time = match remark.undo {
            Some(_) => UNDO_TIME,
            None => REMARK_TIME,
        };
        let rest = time.saturating_sub(remark.said_at.elapsed());
        self.forgetting_remark = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(rest).await;
            let _ = this.update(cx, |this, cx| {
                this.studio.update(cx, |studio, cx| {
                    studio.remark = None;
                    cx.notify();
                });
            });
        }));
    }

    /// Whether the selected device's sound really goes through all of this.
    fn is_live(&self, cx: &App) -> bool {
        self.studio.read(cx).is_selected(Studio::is_working)
    }

    fn pick<T: 'static>(
        &self,
        cx: &Context<Self>,
        picked: impl Fn(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
    ) -> Pick<T> {
        let this = cx.weak_entity();
        Rc::new(move |value, window, cx| {
            let _ = this.update(cx, |this, cx| {
                picked(this, value, window, cx);
                cx.notify();
            });
        })
    }

    /// The popover of `menu`, if it is the open one.
    fn popover_of(
        &self,
        menu: Menu,
        hang: Hang,
        window: &Window,
        cx: &mut Context<Self>,
        content: impl FnOnce(&Self, &Window, &mut Context<Self>) -> AnyElement,
    ) -> Option<AnyElement> {
        if self.menu != Some(menu) {
            return None;
        }
        let content = content(self, window, cx);
        let close = self.closer(cx);
        Some(popover(hang, content, &self.walk, window, cx, close).into_any_element())
    }

    /// A menu at a place in the window, for right-clicks.
    fn menu_at(
        &self,
        at: Point<Pixels>,
        content: impl IntoElement,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let close = self.closer(cx);
        popover_at(at, content, &self.walk, window, cx, close).into_any_element()
    }

    fn closer(&self, cx: &Context<Self>) -> impl Fn(&mut Window, &mut App) + 'static {
        let this = cx.weak_entity();
        move |window, cx| {
            let _ = this.update(cx, |this, cx| this.close_menu(window, cx));
        }
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        match keystroke.key.as_str() {
            "escape" if self.menu.is_some() => self.close_menu(window, cx),
            "escape" if self.is_in_settings => self.show_settings(false, window, cx),
            "," if keystroke.modifiers.control => self.show_settings(true, window, cx),
            "z" if keystroke.modifiers.control && keystroke.modifiers.shift => {
                self.studio.update(cx, |studio, cx| studio.redo(cx));
            }
            "z" if keystroke.modifiers.control => {
                self.studio.update(cx, |studio, cx| studio.undo(cx));
            }
            "y" if keystroke.modifiers.control => {
                self.studio.update(cx, |studio, cx| studio.redo(cx));
            }
            _ if self.is_in_settings || self.menu.is_some() => return,
            _ if self.focus.is_focused(window)
                || self.graph.focus_handle(cx).is_focused(window) =>
            {
                if !self.graph.update(cx, |graph, cx| graph.key(event, cx)) {
                    return;
                }
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    pub fn explain_virtual_mic(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_settings(false, window, cx);
        self.open(Menu::VirtualMic, window, cx);
    }

    pub fn show_settings(&mut self, is_shown: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.close_menu(window, cx);
        self.is_in_settings = is_shown;
        if is_shown {
            self.settings.update(cx, |settings, cx| settings.look(cx));
        }
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn module(
        &self,
        name: &'static str,
        path: Wire,
        content: impl IntoElement,
        cx: &App,
    ) -> Stateful<Div> {
        div()
            .id(name)
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .border_t_1()
            .border_color(palette(cx).line)
            .pl(px(GUTTER))
            .pr(px(SIDE))
            .pt(px(12.0))
            .child(wire(path, cx))
            .child(content)
    }

    fn header(&self) -> Div {
        div()
            .flex()
            .items_center()
            .gap(px(10.0))
            .h(px(32.0))
            .text_size(px(13.0))
    }

    fn title(&self, text: impl Into<SharedString>) -> Div {
        div()
            .text_size(px(14.0))
            .font_weight(FontWeight::SEMIBOLD)
            .child(text.into())
    }
}

impl Focusable for Rack {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Rack {
    fn title_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let is_in_settings = self.is_in_settings;
        let show_settings = |is_shown: bool| {
            cx.listener(move |this: &mut Rack, _: &ClickEvent, window, cx| {
                this.show_settings(is_shown, window, cx);
            })
        };
        let title = if is_in_settings {
            Title::Page {
                name: "Settings",
                back: Box::new(show_settings(false)),
            }
        } else {
            Title::App
        };
        let gear = (!is_in_settings)
            .then(|| icon_button("settings", "gear", "Settings", cx).on_click(show_settings(true)));
        let extra = div()
            .flex()
            .items_center()
            .gap(px(4.0))
            .pr(px(6.0))
            .children(actions::update_button(cx))
            .children(gear);
        title_bar(title, extra, window, cx).into_any_element()
    }

    fn modules(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let studio = self.studio.read(cx);
        let chain = studio.chain();
        let shown = studio.settings.shown;
        let device = studio.selected().cloned();
        let Some(device) = device else {
            return div()
                .flex()
                .flex_col()
                .flex_1()
                .when(self.studio.read(cx).knows_devices, |page| {
                    page.child(self.no_devices(cx))
                })
                .into_any_element();
        };
        for index in self.parts.plugins.len()..chain.plugins.len() {
            let part = Part::new(cx, move |rack: &mut Rack, window, cx| {
                rack.plugin_module(index, window, cx)
            });
            self.parts.plugins.push(part);
        }
        let plugins = (self.parts.plugins[..chain.plugins.len()].iter())
            .map(|part| kept(part, PLUGIN).into_any_element())
            .collect::<Vec<_>>();
        let is_microphone = self.has_soundboard(cx);
        let modules = div()
            .flex()
            .flex_col()
            .min_h_full()
            .child(kept(&self.parts.device, DEVICE))
            .children(self.advice_module(&device, &chain, cx))
            .when(shown.noise, |modules| modules.child(self.noise()))
            .when(shown.pitch, |modules| {
                modules.child(kept(&self.parts.pitch, equalizer::PITCH))
            })
            .when(shown.eq, |modules| {
                modules.child(self.equalizer(&chain, cx))
            })
            .when(shown.plugins, |modules| {
                (modules.children(plugins)).child(kept(&self.parts.add_plugin, ADD_PLUGIN))
            })
            .when(is_microphone && shown.soundboard, |modules| {
                let height = soundboard::height(chain.soundboard.sounds.len());
                modules.child(kept(&self.parts.soundboard, height))
            })
            .when(is_microphone && shown.app_audio, |modules| {
                let height = app_audio::height(chain.app_audio.apps.len());
                modules.child(kept(&self.parts.app_audio, height))
            })
            // Something has to fill the room the equalizer would take.
            .when(!shown.eq, |modules| modules.child(div().flex_1()));
        let modules = div()
            .id("modules")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(modules);
        div()
            .id("rack")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(modules)
            .child(self.output(cx))
            .into_any_element()
    }
}

impl Render for Rack {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let body = if self.is_in_settings {
            div()
                .id("settings page")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .border_t_1()
                .border_color(p.line)
                .child(self.settings.clone())
                .into_any_element()
        } else {
            self.modules(cx)
        };
        let body = div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(body)
            .children(self.sound_editor(cx));
        let is_recording = self.studio.read(cx).recording.is_some();
        div()
            .track_focus(&self.focus)
            // The keys of a shortcut being recorded are only for the recording.
            .when(is_recording, |rack| {
                rack.capture_key_down(|_, _, cx| cx.stop_propagation())
            })
            .on_key_down(cx.listener(Self::key))
            .on_action(|_: &NextControl, window, cx| window.focus_next(cx))
            .on_action(|_: &PreviousControl, window, cx| window.focus_prev(cx))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .font_family(FONT)
            .text_size(px(13.0))
            .line_height(relative(1.35))
            .text_color(p.text)
            .bg(p.background)
            // Not kept: GPUI forgets the window control areas of views it doesn't draw again.
            .child(self.title_bar(window, cx))
            .child(self.problems(cx))
            .child(body)
            .children(self.remark(cx))
    }
}
