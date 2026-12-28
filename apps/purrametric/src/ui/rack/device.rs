//! The top of the rack: which device, which preset, and what stands in the way of hearing it.

use chain::Chain;
use devices::Device;
use gpui::{prelude::*, *};
use import::export::Format;
use setup::State;

use super::{Menu, PresetPage, Rack};
use crate::actions;
use crate::studio::SetupWork;
use crate::theme::palette;
use crate::ui::pickers;
use crate::ui::widgets::*;
use crate::ui::wire::{GUTTER, Wire, bar};

/// Something about the device that needs a word, and what to do about it.
struct Advice {
    text: String,
    more: String,
    is_problem: bool,
    action: Option<(&'static str, Action)>,
}

#[derive(Clone, Copy, PartialEq)]
enum Action {
    SetUp,
    RestartAudio,
    AcceptNeighbour,
}

impl Rack {
    pub(super) fn device_module(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = palette(cx);
        let studio = self.studio.read(cx);
        let Some(device) = studio.selected() else {
            return Empty.into_any_element();
        };
        let (name, kind_icon) = (device.name.clone(), pickers::device_icon(device.kind));
        let is_on = studio.is_selected(crate::studio::Studio::is_on);
        let is_live = studio.is_selected(crate::studio::Studio::is_working);
        let preset = match studio.current_preset() {
            Some((name, true)) => format!("{name}, edited"),
            Some((name, false)) => name.to_owned(),
            None if studio.eq().bands.is_empty() => "Presets".to_owned(),
            None => "Own sound".to_owned(),
        };
        let device_menu = self.popover_of(Menu::Devices, Hang::Left, window, cx, |this, _, cx| {
            let pick = this.pick(cx, |this, id: String, window, cx| {
                this.studio.update(cx, |studio, cx| studio.select(&id, cx));
                this.close_menu(window, cx);
            });
            pickers::device_list(this.studio.read(cx), &this.walk, pick, window, cx)
                .into_any_element()
        });
        let preset_menu = self.popover_of(Menu::Presets, Hang::Right, window, cx, |this, _, cx| {
            this.preset_menu(window, cx).into_any_element()
        });
        let content = self
            .header()
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        button("device", Look::Plain, cx)
                            .flex_shrink_1()
                            .min_w_0()
                            .ml(px(-10.0))
                            .px(px(10.0))
                            .text_color(p.text)
                            .aria_label(format!("Device: {name}"))
                            .when(self.menu.is_none() && is_cut_off(&name, 32), |button| {
                                button.tooltip(tip(name.clone()))
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open(Menu::Devices, window, cx);
                            }))
                            .child(icon(kind_icon, 17.0, p.text))
                            .child(self.title(name).min_w_0().truncate())
                            .child(chevron(cx)),
                    )
                    .children(device_menu),
            )
            .child(
                div()
                    .relative()
                    .flex_none()
                    .child(
                        button("preset", Look::Raised, cx)
                            .aria_label(format!("Preset: {preset}"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open(Menu::Presets, window, cx);
                            }))
                            .child(div().max_w(px(170.0)).truncate().child(preset))
                            .child(chevron(cx)),
                    )
                    .children(preset_menu),
            )
            .child(toggle(
                "device on",
                "Process this device's sound",
                is_on,
                cx,
                cx.processor(|this, is_on, _, cx| {
                    actions::turn_device(&this.studio, is_on, cx);
                }),
            ));
        let path = Wire {
            is_through: true,
            is_first: true,
            is_last: false,
            is_live,
        };
        self.module("device module", path, content, cx)
            .into_any_element()
    }

    fn advice(&self, device: &Device, chain: &Chain, cx: &App) -> Option<Advice> {
        let studio = self.studio.read(cx);
        let is_this = |(id, _): &&(String, SetupWork)| *id == device.id;
        if let Some((_, work)) = studio.being_set_up.as_ref().filter(is_this) {
            let text = match work {
                SetupWork::Attach => "Setting it up…",
                SetupWork::Repair => "Repairing it…",
                SetupWork::RestartAudio => "Restarting Windows' sound…",
            };
            return Some(Advice {
                text: text.into(),
                more: "Windows asks whether Purrametric may make changes. After that, sound \
                       stops for a moment."
                    .into(),
                is_problem: false,
                action: None,
            });
        }
        let is_routed = studio.is_on(&device.id) && chain.route.to_virtual_mic;
        match studio.setup_state(&device.id) {
            _ if is_routed => {}
            State::Damaged => {
                return Some(Advice {
                    text: "This device needs a repair".into(),
                    more: "Windows or another program undid its setup, so its sound passes \
                           unchanged."
                        .into(),
                    is_problem: true,
                    action: Some(("Repair", Action::SetUp)),
                });
            }
            State::Detached => {
                return Some(Advice {
                    text: "Purrametric isn't on for this device yet".into(),
                    more: "Windows asks for your permission once, and sound stops for a moment."
                        .into(),
                    is_problem: false,
                    action: Some(("Turn on", Action::SetUp)),
                });
            }
            State::Attached if studio.other_version_runs => {
                return Some(Advice {
                    text: "Your changes aren't heard yet".into(),
                    more: if studio.has_restarted_audio {
                        "Windows still runs another version of Purrametric's audio part. Run \
                         Purrametric's installer again."
                    } else {
                        "Windows still runs another version of Purrametric's audio part. Fixing \
                         it needs your permission and stops all sound for a few seconds."
                    }
                    .into(),
                    is_problem: true,
                    action: (!studio.has_restarted_audio)
                        .then_some(("Fix it", Action::RestartAudio)),
                });
            }
            State::Attached => {}
        }
        let neighbour = studio.neighbour(&device.id)?;
        Some(Advice {
            text: format!("{neighbour} changes this device too"),
            more: format!(
                "You hear both on top of each other. If you don't want that, take this device \
                 out of {neighbour}."
            ),
            is_problem: true,
            action: Some(("Keep both", Action::AcceptNeighbour)),
        })
    }

    /// What to do next, right under the device it is about.
    pub(super) fn advice_module(
        &self,
        device: &Device,
        chain: &Chain,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let advice = self.advice(device, chain, cx)?;
        let p = palette(cx);
        let is_live = self.studio.read(cx).is_working(&device.id);
        let device = device.clone();
        let button = advice.action.map(|(name, action)| {
            let look = match action {
                Action::SetUp | Action::RestartAudio => Look::Accent,
                Action::AcceptNeighbour => Look::Raised,
            };
            button("advice", look, cx)
                .on_click(cx.listener(move |this, _, _, cx| match action {
                    Action::SetUp => actions::set_up_device(&this.studio, device.clone(), cx),
                    Action::RestartAudio => {
                        actions::restart_audio(&this.studio, device.clone(), cx);
                    }
                    Action::AcceptNeighbour => this.studio.update(cx, |studio, cx| {
                        studio.accept_neighbour(&device.id, cx);
                    }),
                }))
                .when(action == Action::AcceptNeighbour, |button| {
                    button.bg(p.hover)
                })
                .child(name)
        });
        let content = div()
            .flex()
            .items_center()
            .gap(px(12.0))
            .p(px(12.0))
            .rounded(px(9.0))
            .bg(p.raised)
            .when(advice.is_problem, |card| {
                card.child(icon("warning", 18.0, p.warning))
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(advice.text))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(p.muted)
                            .child(advice.more),
                    ),
            )
            .children(button);
        Some(
            div()
                .relative()
                .flex_none()
                .pl(px(GUTTER - 10.0))
                .pr(px(18.0))
                .pb(px(12.0))
                .child(bar(is_live, cx))
                .child(content),
        )
    }

    pub(super) fn no_devices(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        div()
            .flex()
            .flex_col()
            .flex_1()
            .items_center()
            .justify_center()
            .gap(px(8.0))
            .p(px(32.0))
            .text_align(TextAlign::Center)
            .child(icon("headphones", 34.0, p.faint))
            .child(self.title("Nothing to hear yet").pt(px(6.0)))
            .child(div().max_w(px(320.0)).text_color(p.muted).child(
                "Windows doesn't know any microphone or speakers right now. Plug some in and \
                 they show up here.",
            ))
            .child(
                button("sound settings", Look::Raised, cx)
                    .mt(px(10.0))
                    .on_click(|_, _, cx| cx.open_url("ms-settings:sound"))
                    .child("Open Windows' sound settings"),
            )
    }

    fn preset_menu(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let apply = self.pick(cx, |this, name: String, window, cx| {
            this.studio
                .update(cx, |studio, cx| studio.apply_preset(&name, cx));
            this.close_menu(window, cx);
        });
        let delete = self.pick(cx, |this, name: String, _, cx| {
            this.studio
                .update(cx, |studio, cx| studio.delete_preset(&name, cx));
        });
        let p = palette(cx);
        let page = div()
            .w(px(440.0))
            .p(px(14.0))
            .flex()
            .flex_col()
            .gap(px(12.0));
        let head = div().flex().items_center().gap(px(8.0)).h(px(30.0));
        let back = button("back to presets", Look::Plain, cx)
            .on_click(cx.listener(|this, _, window, cx| this.show_presets(window, cx)))
            .child("Cancel");
        let head = match self.preset_page {
            PresetPage::Import => {
                let head = head
                    .child(self.title("Import presets").flex_1())
                    .child(back);
                return page.child(head).child(self.import_page(cx));
            }
            PresetPage::Export => {
                let head = head
                    .child(self.title("Export this sound").flex_1())
                    .child(back);
                return page.child(head).child(self.export_page(cx));
            }
            PresetPage::Naming => head
                .child(self.preset_name.clone())
                .child(
                    button("save preset", Look::Accent, cx)
                        .on_click(cx.listener(|this, _, window, cx| this.save_preset(window, cx)))
                        .child("Save"),
                )
                .child(back),
            PresetPage::Presets => {
                let turn_to = |id, text, symbol, to| {
                    button(id, Look::Plain, cx)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.preset_page = to;
                            cx.notify();
                        }))
                        .child(icon(symbol, 15.0, p.muted))
                        .child(text)
                };
                head.child(self.title("Presets").flex_1())
                    .child(turn_to(
                        "import presets",
                        "Import",
                        "folder",
                        PresetPage::Import,
                    ))
                    .child(turn_to(
                        "export preset",
                        "Export",
                        "download",
                        PresetPage::Export,
                    ))
                    .child(
                        button("name preset", Look::Raised, cx)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.name_preset(window, cx)),
                            )
                            .child(icon("plus", 15.0, p.muted))
                            .child("Save current"),
                    )
            }
        };
        let tiles =
            pickers::preset_tiles(self.studio.read(cx), &self.walk, apply, delete, window, cx);
        page.child(head).child(tiles)
    }

    fn import_page(&self, cx: &mut Context<Self>) -> Div {
        const READABLE: [(&str, &str); 5] = [
            ("Purrametric", "Files that end in .purrametric"),
            ("Equalizer APO", "config.txt and other files with filters"),
            ("Peace", "Files that end in .peace"),
            (
                "AutoEq",
                "ParametricEQ.txt, FixedBandEQ.txt and GraphicEQ.txt",
            ),
            ("Room EQ Wizard", "Filters saved as text"),
        ];
        let p = palette(cx);
        let rows = READABLE.map(|(program, files)| {
            div()
                .flex()
                .gap(px(10.0))
                .child(div().flex_none().w(px(120.0)).child(program))
                .child(div().flex_1().min_w_0().text_color(p.muted).child(files))
        });
        let choose = button("choose files", Look::Accent, cx)
            .on_click(cx.listener(|this, _, window, cx| {
                this.close_menu(window, cx);
                actions::import_presets(&this.studio, cx);
            }))
            .child("Choose files");
        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .children(rows)
            .child(div().flex().pt(px(6.0)).child(choose))
    }

    fn export_page(&self, cx: &mut Context<Self>) -> Div {
        let formats = [
            (
                "For Purrametric",
                "Keeps everything. Friends open it with Import.",
                Format::Purrametric,
            ),
            (
                "For Equalizer APO",
                "A text file that Peace and many other equalizers read too.",
                Format::EqualizerApo,
            ),
        ];
        let p = palette(cx);
        let rows = formats.map(|(name, about, format)| {
            button(name, Look::Raised, cx)
                .h(px(52.0))
                .aria_label(format!("{name}. {about}"))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.close_menu(window, cx);
                    actions::export_preset(&this.studio, format, cx);
                }))
                .child(icon("download", 16.0, p.muted))
                .child(
                    div()
                        .child(name)
                        .child(div().text_size(px(12.0)).text_color(p.muted).child(about)),
                )
        });
        let note = "The equalizer and pitch go into the file, not plugins or noise suppression.";
        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .children(rows)
            .child(div().text_size(px(12.0)).text_color(p.muted).child(note))
    }

    fn name_preset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let studio = self.studio.read(cx);
        let own = studio.current_preset().map(|(name, _)| name.to_owned());
        let name = own
            .filter(|name| studio.own_preset(name).is_some())
            .unwrap_or_else(|| "My sound".into());
        self.preset_page = PresetPage::Naming;
        (self.preset_name).update(cx, |input, cx| input.set_text(&name, cx));
        window.focus(&self.preset_name.focus_handle(cx), cx);
        cx.notify();
    }

    pub(super) fn save_preset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.preset_name.read(cx).text().to_owned();
        if !name.trim().is_empty() {
            (self.studio).update(cx, |studio, cx| studio.save_as_preset(&name, cx));
            self.show_presets(window, cx);
        }
    }

    pub(super) fn show_presets(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.preset_page = PresetPage::Presets;
        window.focus(&self.walk.panel, cx);
        cx.notify();
    }
}
