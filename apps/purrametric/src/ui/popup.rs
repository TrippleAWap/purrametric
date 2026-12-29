//! The small window at the tray icon: switch devices, presets and the parts of the chain without
//! opening the big one.

use std::rc::Rc;

use chain::Flow;
use futures::channel::mpsc::UnboundedSender;
use gpui::{prelude::*, *};

use crate::actions;
use crate::app::AppEvent;
use crate::monitor::Monitor;
use crate::screen;
use crate::studio::Studio;
use crate::theme::{FONT, palette};
use crate::ui::graph::{Spectrum, thumbnail};
use crate::ui::keyboard::{NextControl, PreviousControl, Walk};
use crate::ui::live::OutputMeter;
use crate::ui::part::{Part, kept, kept_whole};
use crate::ui::pickers;
use crate::ui::slider::{Slid, Slider};
use crate::ui::widgets::*;

const HEAD: f32 = 58.0;
const CURVE: f32 = 124.0;
const PRESET_ROW: f32 = 40.0;
const ROW: f32 = 54.0;
const SIDE: f32 = 18.0;
/// The border at the top and bottom of the window, and around the presets.
const EDGES: f32 = 2.0;
const AROUND_PRESETS: f32 = 13.0;

const SHOWN_PRESETS: f32 = 5.0;
/// With room for everything a microphone has. Other devices get to see more presets instead, so
/// the window never has to change its size.
pub const SIZE: Size<Pixels> = size(
    px(384.0),
    px(EDGES
        + HEAD
        + CURVE
        + 12.0
        + AROUND_PRESETS
        + SHOWN_PRESETS * PRESET_ROW
        + 3.0 * ROW
        + HEAD),
);

pub struct Popup {
    studio: Entity<Studio>,
    spectrum: Entity<Spectrum>,
    output_meter: Entity<OutputMeter>,
    strength: Entity<Slider>,
    head: Entity<Part<Popup>>,
    curve: Entity<Part<Popup>>,
    lower: Entity<Part<Popup>>,
    foot: Entity<Part<Popup>>,
    events: UnboundedSender<AppEvent>,
    is_picking_device: bool,
    device_walk: Rc<Walk>,
    preset_walk: Walk,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl Popup {
    pub fn new(
        studio: Entity<Studio>,
        monitor: Entity<Monitor>,
        events: UnboundedSender<AppEvent>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Popup {
        screen::round_corners(window);
        let strength = cx.new(|_| Slider::new("Strength of the noise suppression", 0.8, 0.8));
        let spectrum = cx.new(|cx| Spectrum::new(monitor.clone(), false, cx));
        let output_meter = cx.new(|cx| OutputMeter::new(monitor.clone(), cx));
        monitor.update(cx, |monitor, cx| monitor.run(window, cx));
        let subscriptions = vec![
            cx.on_focus_lost(window, |this: &mut Popup, window, cx| {
                window.focus(&this.focus, cx);
            }),
            cx.observe(&studio, |this: &mut Popup, _, cx| this.refresh(cx)),
            cx.subscribe(&strength, |this: &mut Popup, _, slid: &Slid, cx| {
                this.studio.update(cx, |studio, cx| {
                    studio.edit(cx, |chain| chain.noise.strength = slid.0);
                });
            }),
            cx.observe_window_activation(window, |this, window, _| {
                #[cfg(feature = "demo")]
                if crate::demo::has("popup") {
                    return;
                }
                if !window.is_window_active() {
                    this.send(AppEvent::ClosePopup);
                }
            }),
        ];
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let mut popup = Popup {
            head: Part::new(cx, Popup::head),
            curve: Part::new(cx, Popup::curve),
            lower: Part::new(cx, Popup::lower),
            foot: Part::new(cx, Popup::foot),
            studio,
            spectrum,
            output_meter,
            strength,
            events,
            is_picking_device: false,
            device_walk: Rc::new(Walk::new(cx)),
            preset_walk: Walk::new(cx),
            focus,
            _subscriptions: subscriptions,
        };
        popup.refresh(cx);
        popup
    }

    fn send(&self, event: AppEvent) {
        let _ = self.events.unbounded_send(event);
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let studio = self.studio.read(cx);
        let chain = studio.chain();
        let is_off = !(studio.is_selected(Studio::is_on) && chain.noise.enabled);
        self.strength.update(cx, |slider, cx| {
            slider.show(chain.noise.strength, is_off, cx);
        });
        cx.notify();
    }

    fn close_devices(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.is_picking_device = false;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "escape" if self.is_picking_device => self.close_devices(window, cx),
            "escape" => self.send(AppEvent::ClosePopup),
            _ if self.is_picking_device || !self.preset_walk.key(event, window, cx) => return,
            _ => {}
        }
        cx.stop_propagation();
    }

    fn head(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        let studio = self.studio.read(cx);
        let is_on = studio.is_selected(Studio::is_on);
        let (name, kind) = match studio.selected() {
            Some(device) => (device.name.clone(), pickers::device_icon(device.kind)),
            None => (String::new(), "speakers"),
        };
        let has_device = studio.selected().is_some();
        let menu = self.is_picking_device.then(|| {
            let this = cx.weak_entity();
            let pick: pickers::Pick<String> = Rc::new(move |id, window, cx| {
                let _ = this.update(cx, |this: &mut Popup, cx| {
                    this.studio.update(cx, |studio, cx| studio.select(&id, cx));
                    this.close_devices(window, cx);
                });
            });
            let list = pickers::device_list(studio, &self.device_walk, pick, window, cx);
            let this = cx.weak_entity();
            let close = move |window: &mut Window, cx: &mut App| {
                let _ = this.update(cx, |this, cx| this.close_devices(window, cx));
            };
            popover(Hang::Left, list, &self.device_walk, window, cx, close).into_any_element()
        });
        div()
            .flex()
            .size_full()
            .items_center()
            .gap(px(10.0))
            .px(px(SIDE))
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        button("device", Look::Plain, cx)
                            .ml(px(-10.0))
                            .px(px(10.0))
                            .flex_shrink_1()
                            .min_w_0()
                            .text_color(p.text)
                            .aria_label(format!("Device: {name}"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.is_picking_device = true;
                                this.device_walk = Rc::new(Walk::new(cx));
                                window.focus(&this.device_walk.panel, cx);
                                cx.notify();
                            }))
                            .child(icon(kind, 18.0, p.text))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(14.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(name),
                            )
                            .child(chevron(cx)),
                    )
                    .children(menu),
            )
            .when(has_device, |head| {
                head.child(toggle(
                    "device on",
                    "Process this device's sound",
                    is_on,
                    cx,
                    cx.processor(|this, is_on, _, cx| {
                        actions::turn_device(&this.studio, is_on, cx);
                    }),
                ))
            })
            .into_any_element()
    }

    fn curve(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        let studio = self.studio.read(cx);
        let eq = studio.eq();
        let color = if eq.enabled && studio.is_selected(Studio::is_working) {
            p.accent
        } else {
            p.faint
        };
        div()
            .size_full()
            .child(thumbnail(&eq.bands, color, 2.4))
            .into_any_element()
    }

    fn presets(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let studio = self.studio.read(cx);
        let current = studio.current_preset().map(|(name, _)| name);
        self.preset_walk.begin(1);
        let rows = (studio.presets().enumerate())
            .map(|(index, (preset, _))| {
                let is_current = current == Some(preset.name.as_str());
                let name = preset.name.clone();
                let color = if is_current { p.accent } else { p.faint };
                let row = div()
                    .id(index)
                    .role(Role::RadioButton)
                    .aria_label(name.clone())
                    .aria_selected(is_current)
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(12.0))
                    .h(px(PRESET_ROW))
                    .px(px(SIDE))
                    .cursor_pointer()
                    .when(is_current, |row| {
                        row.bg(p.soft_accent).font_weight(FontWeight::SEMIBOLD)
                    })
                    .when(!is_current, |row| {
                        row.text_color(p.muted).hover(|row| row.bg(p.raised))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.studio
                            .update(cx, |studio, cx| studio.apply_preset(&name, cx));
                    }))
                    .child(
                        div()
                            .flex_none()
                            .w(px(16.0))
                            .when(is_current, |mark| mark.child(icon("check", 16.0, p.accent))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(preset.name.clone()),
                    )
                    .child(div().flex_none().w(px(64.0)).h(px(24.0)).child(thumbnail(
                        &preset.eq.bands,
                        color,
                        1.6,
                    )));
                self.preset_walk.row(index, is_current, row, window, cx)
            })
            .collect::<Vec<_>>();
        div()
            .id("presets")
            .flex_1()
            .min_h_0()
            .border_t_1()
            .border_color(p.line)
            .py(px(6.0))
            .overflow_y_scroll()
            .track_scroll(&self.preset_walk.scroll)
            .children(rows)
    }

    /// The parts of the chain, each to turn on and off.
    fn parts(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let studio = self.studio.read(cx);
        let (chain, is_live) = (studio.chain(), studio.is_selected(Studio::is_working));
        let shown = studio.settings.shown;
        let has_plugins = shown.plugins && !chain.plugins.is_empty();
        if !shown.eq && !has_plugins {
            return None;
        }
        let p = palette(cx);
        let chip = |id: SharedString, name: SharedString, is_on: bool| {
            button(id, Look::Plain, cx)
                .role(Role::Switch)
                .aria_label(name.clone())
                .aria_toggled(is_on.into())
                .h(px(28.0))
                .max_w(px(170.0))
                .border_1()
                .border_color(p.strong_line)
                .when(is_on, |chip| chip.text_color(p.text))
                .when(is_on && is_live, |chip| {
                    chip.bg(p.soft_accent).border_color(p.accent)
                })
                .when(is_on && !is_live, |chip| chip.bg(p.raised))
                .child(div().min_w_0().truncate().child(name))
        };
        let equalizer = chip("equalizer".into(), "Equalizer".into(), chain.eq.enabled).on_click(
            cx.listener(|this, _, _, cx| {
                this.studio.update(cx, |studio, cx| {
                    studio.edit(cx, |chain| chain.eq.enabled = !chain.eq.enabled);
                });
            }),
        );
        let plugins = (chain.plugins.iter())
            .filter(|_| shown.plugins)
            .map(|plugin| {
                let id = plugin.id.clone();
                let name = plugin.name.clone().into();
                chip(id.clone().into(), name, plugin.enabled).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.studio
                            .update(cx, |studio, cx| studio.switch_plugin(&id, cx));
                    },
                ))
            });
        let parts = div()
            .id("parts")
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.0))
            .h(px(ROW))
            .px(px(SIDE))
            .border_t_1()
            .border_color(p.line)
            .overflow_x_scroll()
            .when(shown.eq, |parts| parts.child(equalizer))
            .children(plugins);
        Some(parts)
    }

    fn row(&self, cx: &App) -> Div {
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(12.0))
            .h(px(ROW))
            .px(px(SIDE))
            .border_t_1()
            .border_color(palette(cx).line)
    }

    fn virtual_mic(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let studio = self.studio.read(cx);
        let hint = actions::virtual_mic_name(studio);
        let hint = hint.unwrap_or_else(|| "Needs a virtual cable".to_owned());
        let is_on = studio.chain().route.to_virtual_mic;
        self.row(cx)
            .child(div().flex_none().child("Virtual mic"))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_align(TextAlign::Right)
                    .text_size(px(12.0))
                    .text_color(palette(cx).faint)
                    .child(hint),
            )
            .child(toggle(
                "virtual mic",
                "Virtual microphone",
                is_on,
                cx,
                cx.processor(|this, is_on, _, cx| {
                    if !actions::use_virtual_mic(&this.studio, is_on, cx) {
                        this.send(AppEvent::ExplainVirtualMic);
                    }
                }),
            ))
    }

    fn lower(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let studio = self.studio.read(cx);
        let noise = studio.chain().noise;
        let is_noise_shown = studio.settings.shown.noise;
        let is_microphone = studio
            .selected()
            .is_some_and(|device| device.flow == Flow::Recording);
        let noise = self
            .row(cx)
            .child(div().w(px(118.0)).child("Noise suppression"))
            .child(div().flex_1().h(px(24.0)).child(self.strength.clone()))
            .child(toggle(
                "noise on",
                "Noise suppression",
                noise.enabled,
                cx,
                cx.processor(|this, is_on, _, cx| {
                    this.studio.update(cx, |studio, cx| {
                        studio.edit(cx, |chain| chain.noise.enabled = is_on);
                    });
                }),
            ));
        div()
            .flex()
            .flex_col()
            .size_full()
            .child(self.presets(window, cx))
            .when(is_noise_shown, |rows| rows.child(noise))
            .children(self.parts(cx))
            .when(is_microphone, |rows| rows.child(self.virtual_mic(cx)))
            .into_any_element()
    }

    fn foot(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        let has_problem = !self.studio.read(cx).problems.is_empty();
        self.row(cx)
            .size_full()
            .child(
                button("open editor", Look::Accent, cx)
                    .on_click(cx.listener(|this, _, _, _| this.send(AppEvent::ShowWindow)))
                    .child("Open editor"),
            )
            .child(div().flex_1())
            .when(has_problem, |foot| {
                foot.child(
                    icon_button("problem", "warning", "Something needs a look", cx)
                        .on_click(cx.listener(|this, _, _, _| this.send(AppEvent::ShowWindow))),
                )
            })
            .child(
                icon_button("settings", "gear", "Settings", cx)
                    .mr(px(-7.0))
                    .on_click(cx.listener(|this, _, _, _| this.send(AppEvent::ShowSettings))),
            )
            .text_color(p.muted)
            .into_any_element()
    }
}

impl Render for Popup {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let layer = || div().absolute().inset_0();
        let studio = self.studio.read(cx);
        let page = div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .on_action(|_: &NextControl, window, cx| window.focus_next(cx))
            .on_action(|_: &PreviousControl, window, cx| window.focus_prev(cx))
            .size_full()
            .flex()
            .flex_col()
            .font_family(FONT)
            .text_size(px(13.0))
            .line_height(relative(1.35))
            .text_color(p.text)
            .bg(p.background)
            .border_1()
            .border_color(p.strong_line)
            .rounded(px(8.0));
        let curve = div()
            .relative()
            .flex_none()
            .h(px(CURVE))
            .mx(px(SIDE))
            .mb(px(12.0))
            .overflow_hidden()
            .child(layer().child(self.spectrum.clone()))
            .child(layer().child(kept_whole(&self.curve)));
        if studio.knows_devices && studio.selected().is_none() {
            return page
                .items_center()
                .justify_center()
                .gap(px(8.0))
                .p(px(32.0))
                .text_align(TextAlign::Center)
                .child(icon("headphones", 34.0, p.faint))
                .child(
                    (div().pt(px(6.0)).font_weight(FontWeight::SEMIBOLD))
                        .child("Nothing to hear yet"),
                )
                .child(
                    div()
                        .text_color(p.muted)
                        .child("Plug in a microphone or speakers and they show up here."),
                );
        }
        let foot = div()
            .relative()
            .flex_none()
            .child(kept(&self.foot, HEAD))
            .child(
                div()
                    .absolute()
                    .top_0()
                    .h(px(HEAD))
                    .left(px(136.0))
                    .w(px(130.0))
                    .flex()
                    .items_center()
                    .child(self.output_meter.clone()),
            );
        let is_eq_shown = studio.settings.shown.eq;
        page.child(kept(&self.head, HEAD))
            .when(is_eq_shown, |page| page.child(curve))
            .child(div().flex_1().min_h_0().child(kept_whole(&self.lower)))
            .child(foot)
    }
}
