//! What other programs play, put into the microphone, as streaming apps do.

use chain::{AppAudio, AppSource};
use devices::RunningApp;
use gpui::{prelude::*, *};

use super::{Menu, Rack};
use crate::theme::palette;
use crate::ui::pickers::{self, Choice};
use crate::ui::slider::{Slid, Slider};
use crate::ui::widgets::*;
use crate::ui::wire::Wire;

const HEAD: f32 = 56.0;
const ROW: f32 = 34.0;
const FOOT: f32 = 6.0;
const MENU_WIDTH: f32 = 300.0;

/// Kept pieces have to know how high they are.
pub(super) fn height(apps: usize) -> f32 {
    if apps == 0 {
        return HEAD;
    }
    HEAD + apps as f32 * ROW + FOOT
}

impl Rack {
    pub(super) fn app_audio_module(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = palette(cx);
        let app_audio = self.studio.read(cx).chain().app_audio;
        let is_empty = app_audio.apps.is_empty();
        let is_full = app_audio.apps.len() >= AppAudio::MOST;
        let menu = self.popover_of(Menu::Apps, Hang::Right, window, cx, |this, window, cx| {
            this.app_menu(window, cx)
        });
        let add = div().relative().child(
            button("add app", Look::Plain, cx)
                .when(is_full, |button| {
                    button.tooltip(tip(format!("At most {} apps", AppAudio::MOST)))
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    if !is_full {
                        this.look_for_apps(window, cx);
                    }
                }))
                .child(icon("plus", 15.0, p.muted))
                .child("Add app"),
        );
        let header = self
            .header()
            .child(self.title("App audio"))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(p.faint)
                    .when(is_empty, |text| {
                        text.child("Puts what other apps play into your microphone")
                    }),
            )
            .child(add.children(menu))
            .when(!is_empty, |header| {
                header.child(toggle(
                    "app audio on",
                    "App audio",
                    app_audio.enabled,
                    cx,
                    cx.processor(|this, is_on, _, cx| {
                        this.edit(cx, |chain| chain.app_audio.enabled = is_on);
                    }),
                ))
            });
        let rows = (app_audio.apps.iter().enumerate())
            .map(|(index, app)| self.app_row(app, index, app_audio.enabled, cx))
            .collect::<Vec<_>>();
        let content = div()
            .child(div().h(px(HEAD - 12.0)).child(header))
            .children(rows);
        let path = Wire {
            is_through: app_audio.is_on(),
            is_first: false,
            is_last: false,
            is_live: self.is_live(cx),
        };
        self.module("app audio module", path, content, cx)
            .into_any_element()
    }

    fn app_row(
        &self,
        app: &AppSource,
        index: usize,
        is_on: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = palette(cx);
        let exe = app.exe.clone();
        let slider = self.app_volumes.get(index).map(|(slider, _)| {
            div()
                .flex_1()
                .max_w(px(180.0))
                .h(px(24.0))
                .child(slider.clone())
        });
        div()
            .flex()
            .items_center()
            .gap(px(10.0))
            .h(px(ROW))
            .when(!is_on, |row| row.text_color(p.muted))
            .child(
                div()
                    .id(SharedString::from(format!("app {}", app.exe)))
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .tooltip(tip(format!("{} ({})", app.name, app.exe)))
                    .child(app.name.clone()),
            )
            .children(slider)
            .child(
                div()
                    .w(px(40.0))
                    .text_color(p.muted)
                    .child(format!("{:.0}%", app.volume * 100.0)),
            )
            .child(
                icon_button(
                    SharedString::from(format!("remove {}", app.exe)),
                    "trash",
                    "Remove",
                    cx,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.edit(cx, |chain| {
                        chain.app_audio.apps.retain(|app| app.exe != exe)
                    });
                })),
            )
            .into_any_element()
    }

    /// Opens the menu of apps, and fills it once they are known.
    fn look_for_apps(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.running_apps = None;
        self.open(Menu::Apps, window, cx);
        let looking = cx.background_spawn(async {
            #[cfg(feature = "demo")]
            return crate::demo::running_apps();
            #[cfg(not(feature = "demo"))]
            {
                // Windows tells which programs play only through COM.
                let _com = devices::Com::start();
                devices::running_apps()
            }
        });
        cx.spawn(async move |this, cx| {
            let apps = looking.await;
            let _ = this.update(cx, |this, cx| {
                this.running_apps = Some(apps);
                cx.notify();
            });
        })
        .detach();
    }

    fn app_menu(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        let note = |text: &'static str| {
            div()
                .w(px(MENU_WIDTH))
                .px(px(16.0))
                .py(px(12.0))
                .text_color(p.faint)
                .child(text)
                .into_any_element()
        };
        let Some(running) = &self.running_apps else {
            return note("Looking for apps…");
        };
        let added = self.studio.read(cx).chain().app_audio.apps;
        let is_added = |app: &RunningApp| added.iter().any(|it| it.exe == app.exe);
        let options = (running.iter().enumerate())
            .filter(|(_, app)| !is_added(app))
            .map(|(index, app)| Choice {
                value: index,
                name: app.name.clone().into(),
                icon: Some(if app.is_playing { "speakers" } else { "window" }),
                is_chosen: false,
            })
            .collect::<Vec<_>>();
        if options.is_empty() {
            return note("No other app is open. Start the one you want to add, then try again.");
        }
        let pick = self.pick(cx, |this, index: usize, window, cx| {
            this.close_menu(window, cx);
            let Some(app) = this.running_apps.as_ref().and_then(|apps| apps.get(index)) else {
                return;
            };
            let source = AppSource::new(app.exe.clone(), app.name.clone());
            this.edit(cx, |chain| {
                let app_audio = &mut chain.app_audio;
                if app_audio.apps.len() < AppAudio::MOST {
                    app_audio.enabled |= app_audio.apps.is_empty();
                    app_audio.apps.push(source);
                }
            });
        });
        let list = pickers::choices(MENU_WIDTH, options, &self.walk, pick, window, cx);
        div()
            .id("running apps")
            .max_h(px(320.0))
            .overflow_y_scroll()
            .track_scroll(&self.walk.scroll)
            .child(list)
            .into_any_element()
    }

    /// One slider for each app, in line with its volume.
    pub(super) fn show_app_volumes(&mut self, cx: &mut Context<Self>) {
        let chain = self.studio.read(cx).chain();
        let apps = &chain.app_audio.apps;
        for index in self.app_volumes.len()..apps.len() {
            let usual = 1.0 / AppSource::MAX_VOLUME;
            let slider = cx.new(|_| Slider::new("Volume of this app", usual, usual));
            let slid = cx.subscribe(&slider, move |this: &mut Rack, _, slid: &Slid, cx| {
                let volume = slid.0 * AppSource::MAX_VOLUME;
                this.edit(cx, |chain| {
                    if let Some(app) = chain.app_audio.apps.get_mut(index) {
                        app.volume = volume;
                    }
                });
            });
            self.app_volumes.push((slider, slid));
        }
        self.app_volumes.truncate(apps.len());
        let is_off = !(self.is_live(cx) && chain.app_audio.enabled);
        for ((slider, _), app) in self.app_volumes.iter().zip(apps) {
            let value = app.volume / AppSource::MAX_VOLUME;
            slider.update(cx, |slider, cx| slider.show(value, is_off, cx));
        }
    }
}
