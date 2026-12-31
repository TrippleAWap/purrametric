//! Opens and closes the windows, and hands out what happens outside of them.

use std::time::{Duration, Instant};

use anyhow::Result;
use chain::message::Report;
use chain::{Flow, Settings};
use devices::{Com, Watch};
use futures::StreamExt;
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use gpui::{prelude::*, *};
use link::Scope;
use tray_icon::TrayIcon;

use crate::hosts::Hosts;
use crate::library::Library;
use crate::monitor::{Monitor, OtherVersionRuns, Source};
#[cfg(not(feature = "demo"))]
use crate::neighbours;
use crate::screen::{self, Area};
use crate::studio::{Hardware, Studio};
use crate::ui::popup::{self, Popup};
use crate::ui::rack::{self, Rack};
use crate::ui::settings::SettingsPage;
use crate::ui::{keyboard, text_input};
use crate::updates::Updates;
use crate::win::{OnlyInstance, bring_to_front};
use crate::{tray, win};

/// A click on the tray icon first takes the focus from the popup, which closes it. Without this
/// the same click would open it again.
const SAME_CLICK: Duration = Duration::from_millis(250);

/// Everything that can happen outside of a window.
#[derive(Debug)]
pub enum AppEvent {
    ShowWindow,
    CloseWindow,
    ShowSettings,
    /// Shows what the virtual microphone needs.
    ExplainVirtualMic,
    /// Where the tray icon is.
    TogglePopup(Area),
    ClosePopup,
    DevicesChanged,
    AudioRestarted,
    /// The keys of a shortcut for sounds that were pressed.
    Shortcut(Vec<u16>),
    /// While a shortcut is recorded: all keys that are down, after another went down.
    KeysHeld(Vec<u16>),
    /// While a shortcut is recorded: the last key went up.
    KeysReleased,
    HostReport {
        device: String,
        generation: u64,
        report: Report,
    },
    HostEnded {
        device: String,
        generation: u64,
    },
    Quit,
}

/// What lives as long as the app.
struct Kept {
    _instance: OnlyInstance,
    _tray: TrayIcon,
    _watch: Option<Watch>,
    _com: Com,
}

impl Global for Kept {}

pub struct Start {
    /// Only shows the tray icon, as when starting with Windows.
    pub in_tray: bool,
    /// Why Setup couldn't install a new version and started the old one again.
    pub update_problem: Option<String>,
}

struct Desk {
    studio: Entity<Studio>,
    library: Entity<Library>,
    monitor: Entity<Monitor>,
    settings: Entity<SettingsPage>,
    events: UnboundedSender<AppEvent>,
    window: Option<WindowHandle<Rack>>,
    popup: Option<WindowHandle<Popup>>,
    popup_closed_at: Option<Instant>,
    /// Where the window was when it was closed.
    last_place: Option<(WindowBounds, Option<DisplayId>)>,
}

pub fn start(start: Start, instance: win::OnlyInstance, cx: &mut App) -> Result<()> {
    text_input::bind_keys(cx);
    keyboard::bind_keys(cx);
    let (events, inbox) = unbounded();
    instance.watch(events.clone())?;
    let com = Com::start();
    let watch = Watch::start({
        let events = events.clone();
        move || {
            let _ = events.unbounded_send(AppEvent::DevicesChanged);
        }
    });
    let tray = tray::create(events.clone())?;
    cx.set_global(Kept {
        _instance: instance,
        _tray: tray,
        _watch: watch.ok(),
        _com: com,
    });

    let hosts = Hosts::new(events.clone())?;
    let studio = cx.new(|cx| Studio::new(hosts, events.clone(), cx));
    if let Some(problem) = start.update_problem {
        studio.update(cx, |studio, _| {
            studio.warn(format!("The update didn't work. {problem}"));
        });
    }
    let library = cx.new(|_| Library::new(studio.clone()));
    let updates = Updates::start(studio.clone(), events.clone(), cx);
    let settings =
        cx.new(|cx| SettingsPage::new(studio.clone(), library.clone(), updates.clone(), cx));
    let monitor = cx.new(|_| Monitor::new());
    cx.observe(&studio, {
        let monitor = monitor.clone();
        move |studio, cx| {
            let source = source_of(studio.read(cx));
            monitor.update(cx, |monitor, _| monitor.watch(source));
        }
    })
    .detach();
    cx.subscribe(&monitor, {
        let studio = studio.clone();
        move |_, OtherVersionRuns(runs), cx| {
            if studio.read(cx).other_version_runs != *runs {
                studio.update(cx, |studio, cx| {
                    studio.other_version_runs = *runs;
                    cx.notify();
                });
            }
        }
    })
    .detach();
    #[cfg(feature = "demo")]
    crate::demo::speak();
    #[cfg(feature = "demo")]
    studio.update(cx, |studio, _| {
        studio.other_version_runs = crate::demo::has("outdated");
    });
    let _ = events.unbounded_send(AppEvent::DevicesChanged);
    #[cfg(feature = "demo")]
    let start = Start {
        in_tray: start.in_tray || crate::demo::has("popup"),
        update_problem: None,
    };
    #[cfg(feature = "demo")]
    if crate::demo::has("popup") {
        let icon = crate::demo::tray_icon();
        let _ = events.unbounded_send(AppEvent::TogglePopup(icon));
    }
    if !start.in_tray {
        let _ = events.unbounded_send(AppEvent::ShowWindow);
    }
    #[cfg(feature = "demo")]
    if crate::demo::has("settings") {
        let _ = events.unbounded_send(AppEvent::ShowSettings);
    }
    let mut app = Desk {
        studio,
        library,
        monitor,
        settings,
        events,
        window: None,
        popup: None,
        popup_closed_at: None,
        last_place: None,
    };
    cx.spawn(async move |cx| {
        if start.in_tray {
            let _ = app.rest(cx).await;
        }
        app.run(inbox, cx).await;
        cx.update(|cx| cx.quit());
    })
    .detach();
    Ok(())
}

impl Desk {
    async fn run(mut self, mut inbox: UnboundedReceiver<AppEvent>, cx: &mut AsyncApp) {
        while let Some(event) = inbox.next().await {
            if matches!(event, AppEvent::Quit) {
                break;
            }
            if let Err(problem) = self.handle(event, cx).await {
                eprintln!("Something went wrong: {problem:#}");
                self.studio.update(cx, |studio, cx| {
                    studio.warn(format!("Something went wrong: {problem}"));
                    cx.notify();
                });
            }
        }
        self.studio.update(cx, |studio, _| {
            studio.save_now();
            studio.hosts.stop_all();
        });
    }

    async fn handle(&mut self, event: AppEvent, cx: &mut AsyncApp) -> Result<()> {
        match event {
            AppEvent::ShowWindow => {
                self.show_window(cx).await?;
            }
            AppEvent::ShowSettings => {
                let window = self.show_window(cx).await?;
                window.update(cx, |rack, window, cx| rack.show_settings(true, window, cx))?;
            }
            AppEvent::ExplainVirtualMic => {
                let window = self.show_window(cx).await?;
                window.update(cx, |rack, window, cx| rack.explain_virtual_mic(window, cx))?;
            }
            AppEvent::CloseWindow => {
                if let Some(window) = self.window.take() {
                    self.last_place = window
                        .update(cx, |_, window, cx| {
                            let display = window.display(cx).map(|display| display.id());
                            let place = window.window_bounds();
                            window.remove_window();
                            (place, display)
                        })
                        .ok();
                }
                self.rest(cx).await?;
            }
            AppEvent::TogglePopup(icon) => {
                let is_same_click =
                    (self.popup_closed_at).is_some_and(|at| at.elapsed() < SAME_CLICK);
                if self.popup.is_some() {
                    self.close_popup(cx);
                    self.rest(cx).await?;
                } else if !is_same_click {
                    self.popup = Some(self.open_popup(icon, cx).await?);
                }
            }
            AppEvent::ClosePopup => {
                self.close_popup(cx);
                self.rest(cx).await?;
            }
            AppEvent::DevicesChanged => {
                let search = cx.background_executor().spawn(async { find_hardware() });
                let hardware = search.await?;
                (self.studio).update(cx, |studio, cx| studio.set_hardware(hardware, cx));
            }
            AppEvent::AudioRestarted => {
                self.monitor.update(cx, |monitor, _| monitor.stop());
            }
            AppEvent::Shortcut(keys) => {
                (self.studio).update(cx, |studio, cx| studio.shortcut_pressed(&keys, cx));
            }
            AppEvent::KeysHeld(keys) => {
                (self.studio).update(cx, |studio, cx| studio.keys_held(keys, cx));
            }
            AppEvent::KeysReleased => {
                (self.studio).update(cx, |studio, cx| studio.keys_released(cx));
            }
            AppEvent::HostReport {
                device,
                generation,
                report,
            } => self.studio.update(cx, |studio, cx| {
                studio.host_reported(&device, generation, report, cx);
            }),
            AppEvent::HostEnded { device, generation } => {
                self.studio.update(cx, |studio, cx| {
                    studio.host_ended(&device, generation, cx);
                });
            }
            AppEvent::Quit => {}
        }
        Ok(())
    }

    async fn show_window(&mut self, cx: &mut AsyncApp) -> Result<WindowHandle<Rack>> {
        self.close_popup(cx);
        if let Some(window) = self.window {
            window.update(cx, |_, window, _| bring_to_front(window))?;
            return Ok(window);
        }
        let window = self.open_window(cx).await?;
        self.window = Some(window);
        Ok(window)
    }

    fn close_popup(&mut self, cx: &mut AsyncApp) {
        if let Some(popup) = self.popup.take() {
            let _ = popup.update(cx, |_, window, _| window.remove_window());
            self.popup_closed_at = Some(Instant::now());
        }
    }

    /// Without a window there is no reason to hold on to the graphics card.
    async fn rest(&mut self, cx: &mut AsyncApp) -> Result<()> {
        if self.window.is_some() || self.popup.is_some() {
            return Ok(());
        }
        self.monitor.update(cx, |monitor, _| monitor.stop());
        if cx.update(|cx| can_show_windows(cx)) {
            cx.update(|cx| cx.request_windowing(WindowingRequest::Headless))
                .await?;
        }
        Ok(())
    }

    async fn wake(&self, cx: &mut AsyncApp) -> Result<()> {
        if !cx.update(|cx| can_show_windows(cx)) {
            let desktop = WindowingRequest::Windowed(GraphicalEnvironment::detect());
            cx.update(|cx| cx.request_windowing(desktop)).await?;
        }
        Ok(())
    }

    async fn open_window(&self, cx: &mut AsyncApp) -> Result<WindowHandle<Rack>> {
        self.wake(cx).await?;
        let (studio, library) = (self.studio.clone(), self.library.clone());
        let (monitor, settings) = (self.monitor.clone(), self.settings.clone());
        let events = self.events.clone();
        let (place, display_id) = self.last_place.unwrap_or_else(|| {
            let place = cx.update(|cx| first_place(cx));
            (WindowBounds::Windowed(place), None)
        });
        cx.update(|cx| {
            let options = WindowOptions {
                window_bounds: Some(place),
                display_id,
                #[cfg(feature = "demo")]
                focus: !crate::demo::has("quiet"),
                window_min_size: Some(rack::SMALLEST),
                titlebar: Some(TitlebarOptions {
                    title: Some("Purrametric".into()),
                    appears_transparent: true,
                    ..Default::default()
                }),
                ..Default::default()
            };
            cx.open_window(options, move |window, cx| {
                #[cfg(feature = "demo")]
                crate::demo::scale(window);
                window.on_window_should_close(cx, move |_, _| {
                    let _ = events.unbounded_send(AppEvent::CloseWindow);
                    false
                });
                cx.new(|cx| Rack::new(studio, library, monitor, settings, window, cx))
            })
        })
        .await
    }

    async fn open_popup(&self, icon: Area, cx: &mut AsyncApp) -> Result<WindowHandle<Popup>> {
        self.wake(cx).await?;
        let (studio, monitor) = (self.studio.clone(), self.monitor.clone());
        let events = self.events.clone();
        cx.update(|cx| {
            let place = screen::place_popup(icon, popup::SIZE);
            let options = WindowOptions {
                window_bounds: place.map(|(_, bounds)| WindowBounds::Windowed(bounds)),
                display_id: place.map(|(display, _)| display),
                titlebar: None,
                kind: WindowKind::PopUp,
                is_movable: false,
                is_resizable: false,
                is_minimizable: false,
                ..Default::default()
            };
            cx.open_window(options, move |window, cx| {
                #[cfg(feature = "demo")]
                crate::demo::scale(window);
                #[cfg(feature = "demo")]
                if crate::demo::has("quiet") {
                    return cx.new(|cx| Popup::new(studio, monitor, events, window, cx));
                }
                window.activate_window();
                cx.new(|cx| Popup::new(studio, monitor, events, window, cx))
            })
        })
        .await
    }
}

/// In the middle of the screen, as large as the window likes to be or as the screen allows.
fn first_place(cx: &App) -> Bounds<Pixels> {
    const MARGIN: Pixels = px(12.0);
    let Some(display) = cx.primary_display() else {
        return Bounds::new(Point::default(), rack::SIZE);
    };
    let free = display.visible_bounds();
    let height = rack::SIZE.height.min(free.size.height - MARGIN * 2.0);
    let size = size(rack::SIZE.width, height.max(rack::SMALLEST.height));
    Bounds::centered_at(free.center(), size)
}

#[cfg(not(feature = "demo"))]
fn find_hardware() -> Result<Hardware> {
    let _com = Com::start();
    let devices = devices::list()?;
    let attached = devices.iter().map(|device| {
        let id = device.id.clone();
        let state = setup::state(&id);
        (id, state)
    });
    let neighbours = devices.iter().filter_map(|device| {
        let id = device.id.clone();
        neighbours::on_device(&id).map(|name| (id, name))
    });
    Ok(Hardware {
        attached: attached.collect(),
        neighbours: neighbours.collect(),
        cables: devices::cables()?,
        devices,
    })
}

#[cfg(feature = "demo")]
fn find_hardware() -> Result<Hardware> {
    Ok(crate::demo::hardware())
}

fn can_show_windows(cx: &App) -> bool {
    cx.graphical_environment().is_some()
}

/// Where the sound of the selected device can be looked at.
pub fn source_of(studio: &Studio) -> Option<Source> {
    let device = studio.selected()?;
    let Settings { devices, .. } = &studio.settings;
    let chain = &devices.get(&device.id)?.chain;
    if !studio.is_working(&device.id) {
        return None;
    }
    if cfg!(feature = "demo") {
        return Some(Source {
            scope: Scope::Session,
            device: device.id.clone(),
            listen_to: None,
        });
    }
    if device.flow == Flow::Playback {
        return Some(Source {
            scope: Scope::System,
            device: device.id.clone(),
            listen_to: None,
        });
    }
    if !chain.route.to_virtual_mic {
        return Some(Source {
            scope: Scope::System,
            device: device.id.clone(),
            listen_to: Some(device.id.clone()),
        });
    }
    // The host only opens the real microphone while something records from the virtual one.
    let cable = studio.cable_for(&device.id);
    Some(Source {
        scope: Scope::Session,
        device: device.id.clone(),
        listen_to: cable.map(|cable| cable.recording.clone()),
    })
}
