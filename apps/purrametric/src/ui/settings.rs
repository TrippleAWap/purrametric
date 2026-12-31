use std::path::PathBuf;

use chain::{Shown, Theme, store};
use gpui::{prelude::*, *};
use setup::{Problem, State, Task as SetupTask};

use crate::actions;
use crate::autostart;
use crate::library::Library;
use crate::studio::Studio;
use crate::theme::{Palette, palette};
use crate::ui::keyboard::Reachable;
use crate::ui::widgets::*;
use crate::updates::{UpdateState, Updates, VERSION};

const PROJECT_SITE: &str = "https://github.com/TrippleAWap/purrametric";

pub struct SettingsPage {
    studio: Entity<Studio>,
    library: Entity<Library>,
    updates: Entity<Updates>,
    /// While something is done to the audio part.
    is_busy: bool,
    starts_with_windows: bool,
    /// Presets of other programs on this PC.
    found_presets: Vec<PathBuf>,
    _subscriptions: [Subscription; 2],
}

impl SettingsPage {
    pub fn new(
        studio: Entity<Studio>,
        library: Entity<Library>,
        updates: Entity<Updates>,
        cx: &mut Context<Self>,
    ) -> SettingsPage {
        SettingsPage {
            _subscriptions: [
                cx.observe(&studio, |_, _, cx| cx.notify()),
                cx.observe(&updates, |_, _, cx| cx.notify()),
            ],
            studio,
            library,
            updates,
            is_busy: false,
            starts_with_windows: false,
            found_presets: Vec::new(),
        }
    }

    /// Looks up what may have changed outside. Call it whenever the page opens.
    pub fn look(&mut self, cx: &mut Context<Self>) {
        self.starts_with_windows = autostart::is_on();
        #[cfg(not(feature = "demo"))]
        cx.spawn(async move |this, cx| {
            let search = cx
                .background_executor()
                .spawn(async { import::installed_presets() });
            let found = search.await;
            let _ = this.update(cx, |this, cx| {
                this.found_presets = found;
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn set_up(&mut self, task: SetupTask, done: &'static str, cx: &mut Context<Self>) {
        if self.is_busy {
            return;
        }
        self.is_busy = true;
        cx.notify();
        let this = cx.weak_entity();
        actions::run_setup(&self.studio, task, cx, move |_, result, cx| {
            let _ = this.update(cx, |this, cx| {
                this.is_busy = false;
                this.studio.update(cx, |studio, cx| {
                    match result {
                        Ok(()) => studio.tell(done),
                        Err(Problem::Refused) => {
                            studio.tell("Windows didn't get your permission, so nothing changed.");
                        }
                        Err(Problem::Failed(reason)) => studio.warn(reason),
                    }
                    cx.notify();
                });
                cx.notify();
            });
        });
    }

    fn looks(&self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.studio.read(cx).settings.theme;
        let tiles = Theme::ALL.map(|theme| {
            let (background, accent) = Palette::preview(theme);
            let is_current = theme == current;
            div()
                .id(theme.name())
                .role(Role::RadioButton)
                .aria_label(theme.name())
                .aria_selected(is_current)
                .reachable(cx)
                .rounded(px(9.0))
                .flex()
                .flex_1()
                .flex_col()
                .gap(px(7.0))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.studio
                        .update(cx, |studio, cx| studio.set_theme(theme, cx));
                }))
                .child(
                    div()
                        .h(px(62.0))
                        .rounded(px(9.0))
                        .bg(background)
                        .border_2()
                        .border_color(if is_current { p.accent } else { p.line })
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(icon("logo", 28.0, accent)),
                )
                .child(
                    div()
                        .text_color(if is_current { p.text } else { p.muted })
                        .child(theme.name()),
                )
        });
        section("Colours", p).child(div().flex().gap(px(12.0)).pt(px(4.0)).children(tiles))
    }

    fn general(&self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let settings = &self.studio.read(cx).settings;
        let starts = setting(
            "Start with Windows",
            "Plugins and the virtual microphone need Purrametric running. The EQ and noise \
             suppression work without it.",
            p,
        )
        .child(toggle(
            "start with windows",
            "Start with Windows",
            self.starts_with_windows,
            cx,
            cx.processor(|this, is_on, _, cx| {
                if let Err(problem) = autostart::set(is_on) {
                    this.studio.update(cx, |studio, cx| {
                        studio.warn(format!("Windows didn't accept that: {problem}"));
                        cx.notify();
                    });
                }
                this.starts_with_windows = autostart::is_on();
                cx.notify();
            }),
        ));
        let looks_for_updates = setting(
            "Look for updates",
            "Asks GitHub twice a day. Nothing is installed until you say so.",
            p,
        )
        .child(toggle(
            "look for updates",
            "Look for updates",
            settings.check_for_updates,
            cx,
            cx.processor(|this, is_on, _, cx| {
                this.studio.update(cx, |studio, cx| {
                    studio.change_settings(cx, |settings| settings.check_for_updates = is_on);
                });
            }),
        ));
        section("General", p).child(starts).child(looks_for_updates)
    }

    fn rack(&self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let shown = self.studio.read(cx).settings.shown;
        type Field = fn(&mut Shown) -> &mut bool;
        let parts: [(&'static str, &'static str, Field); 6] = [
            ("Noise suppression", "Takes out fans, keys and hum", |it| {
                &mut it.noise
            }),
            ("Pitch", "Makes a voice higher or lower", |it| &mut it.pitch),
            ("Equalizer", "Shapes the sound with bands", |it| &mut it.eq),
            ("Plugins", "VST effects", |it| &mut it.plugins),
            ("Soundboard", "Plays sounds into a microphone", |it| {
                &mut it.soundboard
            }),
            (
                "App audio",
                "Puts other apps' sound into a microphone",
                |it| &mut it.app_audio,
            ),
        ];
        let rows = parts.into_iter().map(|(name, hint, field)| {
            let mut copy = shown;
            let is_shown = *field(&mut copy);
            setting(name, hint, p).child(toggle(
                SharedString::from(format!("show {name}")),
                format!("Show {name}"),
                is_shown,
                cx,
                cx.processor(move |this, is_on, _, cx| {
                    let mut shown = this.studio.read(cx).settings.shown;
                    *field(&mut shown) = is_on;
                    this.studio
                        .update(cx, |studio, cx| studio.set_shown(shown, cx));
                }),
            ))
        });
        section("Rack", p)
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(p.muted)
                    .child("Hide the parts you don't use. A hidden part is off too."),
            )
            .children(rows)
    }

    fn presets(&self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let installed = &self.found_presets;
        let import_row = setting(
            "Import",
            "Reads files from Purrametric, Equalizer APO, Peace, AutoEq and Room EQ Wizard.",
            p,
        )
        .when(!installed.is_empty(), |row| {
            let (count, installed) = (installed.len(), installed.clone());
            row.child(
                button("import all", Look::Raised, cx)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let files = installed.clone();
                        this.studio.update(cx, |studio, cx| {
                            actions::import_files(studio, &files, cx);
                        });
                    }))
                    .child(format!("Import {count} from Peace")),
            )
        })
        .child(
            button("import file", Look::Raised, cx)
                .on_click(cx.listener(|this, _, _, cx| actions::import_presets(&this.studio, cx)))
                .child("Choose files"),
        );
        let folder_row = setting("Your presets", "Plain files you can share or back up.", p).child(
            button("open presets", Look::Raised, cx)
                .on_click(|_, _, cx| cx.open_with_system(&store::user_folder()))
                .child("Open folder"),
        );
        section("Presets", p).child(import_row).child(folder_row)
    }

    fn plugins(&self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let folders = self.studio.read(cx).settings.plugin_folders.clone();
        let rows = folders.into_iter().enumerate().map(|(index, folder)| {
            div()
                .id(index)
                .flex()
                .items_center()
                .gap(px(8.0))
                .h(px(34.0))
                .child(icon("folder", 15.0, p.faint))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(folder.display().to_string()),
                )
                .child(
                    icon_button("remove folder", "trash", "Remove", cx).on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.studio.update(cx, |studio, cx| {
                                studio.change_settings(cx, |settings| {
                                    settings.plugin_folders.remove(index);
                                });
                            });
                            this.library
                                .update(cx, |library, cx| library.refresh(true, cx));
                        },
                    )),
                )
        });
        section("Plugins", p)
            .child(
                setting(
                    "Folders",
                    "The usual VST2 and VST3 folders are always searched.",
                    p,
                )
                .child(
                    button("add folder", Look::Raised, cx)
                        .on_click(cx.listener(|this, _, _, cx| {
                            actions::add_plugin_folder(&this.studio, &this.library, cx);
                        }))
                        .child("Add a folder"),
                ),
            )
            .children(rows)
    }

    fn audio_part(&self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let studio = self.studio.read(cx);
        let states: Vec<(String, String, State)> = (studio.devices.iter())
            .map(|device| {
                let state = studio.setup_state(&device.id);
                (device.id.clone(), device.name.clone(), state)
            })
            .filter(|(_, _, state)| *state != State::Detached)
            .collect();
        let is_damaged = states.iter().any(|(_, _, state)| *state == State::Damaged);
        let is_empty = states.is_empty();
        let rows = states.into_iter().map(|(id, name, state)| {
            let (text, color) = match state {
                State::Damaged => ("Needs repair", p.warning),
                _ => ("", p.good),
            };
            div()
                .id(SharedString::from(id.clone()))
                .flex()
                .items_center()
                .gap(px(10.0))
                .h(px(34.0))
                .child(div().size(px(7.0)).rounded_full().bg(color))
                .child(div().flex_1().min_w_0().truncate().child(name))
                .child(div().text_color(p.faint).child(text))
                .child(
                    button("detach", Look::Plain, cx)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let task = SetupTask::Detach(vec![id.clone()]);
                            this.set_up(task, "Removed. Its sound is as it was before.", cx);
                        }))
                        .child("Remove"),
                )
        });
        let hint = match () {
            () if self.is_busy => "Working on it. Windows may ask for permission.",
            () if is_empty => "None yet. Turn a device on and it shows up here.",
            () if is_damaged => {
                "Windows or another program undid part of it. A repair needs your permission and \
                 stops the sound for a moment."
            }
            () => {
                "Purrametric is part of the sound of these. Removing it needs your \
                               permission and stops the sound for a moment."
            }
        };
        section("Devices", p)
            .child(
                setting("Set up on this PC", hint, p).when(is_damaged, |row| {
                    row.child(
                        button("repair", Look::Accent, cx)
                            .on_click(cx.listener(|this, _, _, cx| {
                                let done = "Repaired. The sound goes through Purrametric again.";
                                this.set_up(SetupTask::Repair, done, cx);
                            }))
                            .child("Repair"),
                    )
                }),
            )
            .children(rows)
    }

    fn about(&self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let hint = match &self.updates.read(cx).state {
            UpdateState::Current => "The newest version, as far as we know.".to_owned(),
            UpdateState::Checking => "Asking GitHub…".to_owned(),
            UpdateState::Available(release) => format!("{} is out.", release.version),
            UpdateState::Downloading(part) => format!("Downloading, {:.0}%", part * 100.0),
            UpdateState::Ready(_) => "Installing…".to_owned(),
            UpdateState::Failed(problem) => problem.clone(),
        };
        let name = SharedString::from(format!("Purrametric {VERSION}"));
        section("About", p).child(
            setting(name, hint, p)
                .child(
                    button("project", Look::Plain, cx)
                        .on_click(|_, _, cx| cx.open_url(PROJECT_SITE))
                        .child("Website"),
                )
                .child(
                    button("check now", Look::Raised, cx)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.updates
                                .update(cx, |updates, cx| updates.check(true, cx));
                        }))
                        .child("Check now"),
                ),
        )
    }
}

fn section(title: &'static str, p: &Palette) -> Div {
    div().flex().flex_col().gap(px(4.0)).pb(px(22.0)).child(
        div()
            .pb(px(4.0))
            .text_size(px(12.0))
            .text_color(p.faint)
            .child(title),
    )
}

/// A name with an explanation. What changes it goes to the right.
fn setting(name: impl Into<SharedString>, hint: impl Into<SharedString>, p: &Palette) -> Div {
    div().flex().items_center().gap(px(10.0)).py(px(6.0)).child(
        div()
            .flex_1()
            .min_w_0()
            .child(div().child(name.into()))
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(p.muted)
                    .child(hint.into()),
            ),
    )
}

impl Render for SettingsPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        div()
            .px(px(24.0))
            .pt(px(20.0))
            .child(self.looks(&p, cx))
            .child(self.general(&p, cx))
            .child(self.rack(&p, cx))
            .child(self.audio_part(&p, cx))
            .child(self.presets(&p, cx))
            .child(self.plugins(&p, cx))
            .child(self.about(&p, cx))
    }
}
