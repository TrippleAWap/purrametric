//! Everything the windows show and change: devices, their chains, presets and the state of the
//! parts that make the sound.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chain::message::{Report, Request};
use chain::{
    Chain, DeviceSettings, Eq, Flow, Plugin, Preset, Settings, Shown, SoundButton, Theme, presets,
    store,
};
use devices::{Cable, Device};
use dsp::Sound;
use futures::channel::mpsc::UnboundedSender;
use gpui::{prelude::*, *};
use link::SettingsFile;
use setup::State;

use crate::actions::new_id;
use crate::app::AppEvent;
use crate::hosts::{Hosts, PluginState};
use crate::shortcuts::{self, Shortcuts, Watched};
use crate::theme;

/// What a recorded shortcut is for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShortcutFor {
    Sound(String),
    StopAll,
}

pub struct Recording {
    pub target: ShortcutFor,
    /// In the order of [`shortcuts::in_order`].
    pub keys: Vec<u16>,
}

const SAVE_AFTER: Duration = Duration::from_millis(400);
/// Changes closer together than this are one step to undo, such as a whole drag.
const SAME_GESTURE: Duration = Duration::from_millis(700);
const MAX_UNDO: usize = 100;
const MAX_PROBLEMS: usize = 3;

/// A word about what just happened, which goes away by itself.
#[derive(Clone)]
pub struct Remark {
    pub text: SharedString,
    pub undo: Option<Undo>,
    pub said_at: Instant,
}

#[derive(Clone)]
pub enum Undo {
    LastEdit,
    /// Deleting or replacing this one.
    Preset(Preset),
}

/// What is being done to a device with administrator rights.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetupWork {
    Attach,
    Repair,
    RestartAudio,
}

struct Step {
    device: String,
    chain: Chain,
    preset: Option<String>,
}

/// What this PC has, which takes a moment to find out.
#[derive(Default)]
pub struct Hardware {
    pub devices: Vec<Device>,
    pub cables: Vec<Cable>,
    /// The devices whose sound goes through the audio engine's part of Purrametric.
    pub attached: HashMap<String, State>,
    /// Programs whose effects are set up on a device too, by device.
    pub neighbours: HashMap<String, &'static str>,
}

pub struct Studio {
    pub settings: Settings,
    pub own_presets: Vec<Preset>,
    pub built_in_presets: Vec<Preset>,
    pub devices: Vec<Device>,
    /// False for the first moment, while `devices` is only empty because nobody has looked.
    pub knows_devices: bool,
    pub cables: Vec<Cable>,
    attached: HashMap<String, State>,
    neighbours: HashMap<String, &'static str>,
    accepted_neighbours: HashSet<String>,
    pub being_set_up: Option<(String, SetupWork)>,
    /// Windows' audio engine runs the audio part of another version, which ignores our settings.
    pub other_version_runs: bool,
    pub has_restarted_audio: bool,
    /// What didn't work, until somebody has read it.
    pub problems: Vec<SharedString>,
    pub remark: Option<Remark>,
    pub hosts: Hosts,
    shortcuts: Option<Shortcuts>,
    watched_keys: Arc<Mutex<Watched>>,
    /// A shortcut being recorded, with the keys held so far.
    pub recording: Option<Recording>,
    /// Sounds that were just added, for the window to show them for trimming.
    pub to_edit: Vec<String>,
    events: UnboundedSender<AppEvent>,
    files: HashMap<String, SettingsFile>,
    undo: Vec<Step>,
    redo: Vec<Step>,
    last_edit: Option<Instant>,
    saving: Option<Task<()>>,
}

impl Studio {
    pub fn new(hosts: Hosts, events: UnboundedSender<AppEvent>, cx: &mut Context<Self>) -> Studio {
        let (settings, problem) = store::load_settings();
        #[cfg(feature = "demo")]
        let settings = crate::demo::settings();
        #[cfg(feature = "demo")]
        crate::demo::save_presets();
        theme::set(settings.theme, cx);
        let mut studio = Studio {
            settings,
            own_presets: store::load_presets(),
            built_in_presets: presets::built_in(),
            devices: Vec::new(),
            knows_devices: false,
            cables: Vec::new(),
            attached: HashMap::new(),
            neighbours: HashMap::new(),
            accepted_neighbours: HashSet::new(),
            being_set_up: None,
            other_version_runs: false,
            has_restarted_audio: false,
            problems: Vec::new(),
            remark: None,
            hosts,
            shortcuts: None,
            watched_keys: Arc::default(),
            recording: None,
            to_edit: Vec::new(),
            events,
            files: HashMap::new(),
            undo: Vec::new(),
            redo: Vec::new(),
            last_edit: None,
            saving: None,
        };
        #[cfg(feature = "demo")]
        if crate::demo::has("editor") {
            studio.to_edit.push("sound 1".into());
        }
        #[cfg(feature = "demo")]
        {
            studio.problems = (crate::demo::problems().into_iter())
                .map(Into::into)
                .collect();
        }
        if let Some(problem) = problem {
            studio.warn(format!(
                "Your settings couldn't be read, so this starts fresh. {problem}"
            ));
        }
        studio
    }

    pub fn warn(&mut self, text: impl Into<SharedString>) {
        let text = text.into();
        self.problems.retain(|problem| *problem != text);
        self.problems.push(text);
        let extra = self.problems.len().saturating_sub(MAX_PROBLEMS);
        self.problems.drain(..extra);
    }

    pub fn tell(&mut self, text: impl Into<SharedString>) {
        self.remark(text, None);
    }

    fn remark(&mut self, text: impl Into<SharedString>, undo: Option<Undo>) {
        self.remark = Some(Remark {
            text: text.into(),
            undo,
            said_at: Instant::now(),
        });
    }

    pub fn dismiss(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.problems.len() {
            self.problems.remove(index);
            cx.notify();
        }
    }

    pub fn undo_remarked(&mut self, cx: &mut Context<Self>) {
        match self.remark.take().and_then(|remark| remark.undo) {
            Some(Undo::LastEdit) => self.undo(cx),
            Some(Undo::Preset(preset)) => self.add_preset(preset, cx),
            None => {}
        }
        cx.notify();
    }

    // Devices

    /// Looks at the devices again, after changing something about them.
    pub fn look_again(&self) {
        let _ = self.events.unbounded_send(AppEvent::DevicesChanged);
    }

    /// All streams have ended, the monitor's too.
    pub fn audio_restarted(&mut self) {
        self.other_version_runs = false;
        self.has_restarted_audio = true;
        let _ = self.events.unbounded_send(AppEvent::AudioRestarted);
    }

    pub fn show_window(&self) {
        let _ = self.events.unbounded_send(AppEvent::ShowWindow);
    }

    pub fn set_hardware(&mut self, hardware: Hardware, cx: &mut Context<Self>) {
        let is_first_time = self.devices.is_empty();
        self.devices = hardware.devices;
        self.knows_devices = true;
        self.cables = hardware.cables;
        self.attached = hardware.attached;
        self.neighbours = hardware.neighbours;
        let is_known = |id: &String| self.devices.iter().any(|device| device.id == *id);
        if !self.settings.selected.as_ref().is_some_and(is_known) {
            let choice = self.first_choice();
            self.settings.selected = choice;
        }
        for device in &self.devices {
            if let Some(settings) = self.settings.devices.get_mut(&device.id) {
                settings.name.clone_from(&device.name);
            }
        }
        if is_first_time {
            for id in self.settings.devices.keys().cloned().collect::<Vec<_>>() {
                self.publish(&id);
            }
        } else {
            self.sync_hosts();
        }
        cx.notify();
    }

    /// A device that already has settings, else the default microphone, else whatever there is.
    fn first_choice(&self) -> Option<String> {
        let is_set_up = |device: &&Device| {
            (self.settings.devices.get(&device.id)).is_some_and(|it| it.chain.enabled)
        };
        let is_default_of =
            |flow: Flow| move |device: &&Device| device.flow == flow && device.is_default;
        (self.devices.iter().find(is_set_up))
            .or_else(|| self.devices.iter().find(is_default_of(Flow::Recording)))
            .or_else(|| self.devices.iter().find(is_default_of(Flow::Playback)))
            .or(self.devices.first())
            .map(|device| device.id.clone())
    }

    pub fn setup_state(&self, device: &str) -> State {
        self.attached
            .get(device)
            .copied()
            .unwrap_or(State::Detached)
    }

    /// Whether the sound gets processed without going through the audio engine's part.
    fn is_routed(&self, device: &str) -> bool {
        (self.settings.devices.get(device))
            .is_some_and(|it| it.flow == Flow::Recording && it.chain.route.to_virtual_mic)
    }

    /// Whether a device is turned on. Its sound may still pass unchanged if the setup is damaged.
    pub fn is_on(&self, device: &str) -> bool {
        let is_set_up = self.is_routed(device) || self.setup_state(device) != State::Detached;
        is_set_up && (self.chain_of(device)).is_some_and(|chain| chain.enabled)
    }

    /// Whether a device's sound really gets processed.
    pub fn is_working(&self, device: &str) -> bool {
        self.is_on(device)
            && (self.is_routed(device) || self.setup_state(device) == State::Attached)
    }

    pub fn is_selected(&self, what: impl Fn(&Self, &str) -> bool) -> bool {
        (self.selected()).is_some_and(|device| what(self, &device.id))
    }

    /// Another program that changes the sound of this device on top of ours.
    pub fn neighbour(&self, device: &str) -> Option<&'static str> {
        (self.neighbours.get(device).copied())
            .filter(|_| !self.accepted_neighbours.contains(device))
    }

    /// Stops pointing out the other program for now.
    pub fn accept_neighbour(&mut self, device: &str, cx: &mut Context<Self>) {
        self.accepted_neighbours.insert(device.to_owned());
        cx.notify();
    }

    /// Turns a device's processing on, and the first time also what a microphone most likely
    /// needs, because an EQ without bands does nothing anybody could hear.
    pub fn turn_on(&mut self, device: &Device, cx: &mut Context<Self>) {
        let is_first_time = self
            .chain_of(&device.id)
            .is_none_or(|chain| *chain == Chain::default());
        let wants_quiet = is_first_time && device.flow == Flow::Recording;
        self.edit_device(&device.id, &device.name, device.flow, cx, |chain| {
            chain.enabled = true;
            chain.noise.enabled |= wants_quiet;
        });
        if is_first_time {
            self.tell(if wants_quiet {
                "Noise suppression is on. Pick a preset or add a band to go on."
            } else {
                "It's on. Pick a preset or add a band to hear a difference."
            });
        }
        cx.notify();
    }

    /// The virtual cable a microphone's sound goes into, or would go into.
    pub fn cable_for(&self, device: &str) -> Option<&Cable> {
        let wanted = self.chain_of(device).and_then(|it| it.route.cable.as_ref());
        // A cable's own microphone can't feed it: the sound would go round and round.
        let mut usable = (self.cables.iter()).filter(|cable| cable.recording != device);
        match wanted {
            Some(id) => usable.find(|cable| cable.playback == *id),
            None => usable.next(),
        }
    }

    pub fn selected(&self) -> Option<&Device> {
        let id = self.settings.selected.as_ref()?;
        self.devices.iter().find(|device| device.id == *id)
    }

    pub fn select(&mut self, id: &str, cx: &mut Context<Self>) {
        self.settings.selected = Some(id.to_owned());
        self.save_soon(cx);
        cx.notify();
    }

    // The selected device's chain

    pub fn chain_of(&self, device: &str) -> Option<&Chain> {
        Some(&self.settings.devices.get(device)?.chain)
    }

    pub fn chain(&self) -> Chain {
        let selected = self.settings.selected.as_deref();
        (selected.and_then(|id| self.chain_of(id)))
            .cloned()
            .unwrap_or_default()
    }

    /// Changes the selected device's chain and makes it heard at once.
    pub fn edit(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Chain)) {
        if let Some(device) = self.selected() {
            let (id, name, flow) = (device.id.clone(), device.name.clone(), device.flow);
            self.edit_device(&id, &name, flow, cx, change);
        }
    }

    fn edit_device(
        &mut self,
        id: &str,
        name: &str,
        flow: Flow,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Chain),
    ) {
        let settings =
            (self.settings.devices.entry(id.to_owned())).or_insert_with(|| DeviceSettings {
                name: name.to_owned(),
                flow,
                chain: Chain::default(),
                preset: None,
            });
        let before = settings.chain.clone();
        change(&mut settings.chain);
        if settings.chain == before {
            return;
        }
        let is_same_gesture = self.last_edit.is_some_and(|at| at.elapsed() < SAME_GESTURE)
            && self.undo.last().is_some_and(|step| step.device == id);
        if !is_same_gesture {
            self.undo.push(Step {
                device: id.to_owned(),
                chain: before,
                preset: settings.preset.clone(),
            });
            let extra = self.undo.len().saturating_sub(MAX_UNDO);
            self.undo.drain(..extra);
        }
        self.redo.clear();
        self.forget_last_edit();
        self.last_edit = Some(Instant::now());
        self.publish(id);
        self.save_soon(cx);
        cx.notify();
    }

    /// Changes the chain in a step of its own, however soon it comes after another one.
    pub fn edit_once(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Chain)) {
        self.last_edit = None;
        self.edit(cx, change);
        self.last_edit = None;
    }

    pub fn undo(&mut self, cx: &mut Context<Self>) {
        if let Some(step) = self.undo.pop() {
            let undone = self.restore(step, cx);
            self.redo.extend(undone);
        }
    }

    pub fn redo(&mut self, cx: &mut Context<Self>) {
        if let Some(step) = self.redo.pop() {
            let redone = self.restore(step, cx);
            self.undo.extend(redone);
        }
    }

    /// Puts a chain back and returns the step that reverts that.
    fn restore(&mut self, step: Step, cx: &mut Context<Self>) -> Option<Step> {
        let settings = self.settings.devices.get_mut(&step.device)?;
        let replaced = Step {
            chain: std::mem::replace(&mut settings.chain, step.chain),
            preset: std::mem::replace(&mut settings.preset, step.preset),
            device: step.device.clone(),
        };
        self.settings.selected = Some(step.device.clone());
        self.last_edit = None;
        self.forget_last_edit();
        self.publish(&step.device);
        self.save_soon(cx);
        cx.notify();
        Some(replaced)
    }

    /// Takes back the offer to undo something once that isn't the last thing that happened.
    fn forget_last_edit(&mut self) {
        (self.remark).take_if(|remark| matches!(remark.undo, Some(Undo::LastEdit)));
    }

    // Presets

    pub fn presets(&self) -> impl Iterator<Item = (&Preset, bool)> {
        let own = self.own_presets.iter().map(|preset| (preset, true));
        let hidden = |preset: &&Preset| !self.own_presets.iter().any(|own| own.name == preset.name);
        let built_in = self.built_in_presets.iter().filter(hidden);
        own.chain(built_in.map(|preset| (preset, false)))
    }

    /// The name of the preset in use, and whether it was changed since it was picked.
    pub fn current_preset(&self) -> Option<(&str, bool)> {
        let device = (self.settings.devices).get(self.settings.selected.as_ref()?)?;
        let name = device.preset.as_deref()?;
        let (preset, _) = self.presets().find(|(preset, _)| preset.name == name)?;
        let is_changed = preset.eq != device.chain.eq
            || (preset.noise).is_some_and(|noise| noise != device.chain.noise)
            || (preset.pitch).is_some_and(|pitch| pitch != device.chain.pitch);
        Some((name, is_changed))
    }

    pub fn apply_preset(&mut self, name: &str, cx: &mut Context<Self>) {
        let Some(preset) = (self.presets())
            .find(|(preset, _)| preset.name == name)
            .map(|(preset, _)| preset.clone())
        else {
            return;
        };
        self.edit_once(cx, |chain| {
            chain.eq = preset.eq.clone();
            chain.noise = preset.noise.unwrap_or(chain.noise);
            chain.pitch = preset.pitch.unwrap_or(chain.pitch);
        });
        self.remember_preset(Some(preset.name));
        self.save_soon(cx);
        cx.notify();
    }

    fn remember_preset(&mut self, name: Option<String>) {
        let selected = self.settings.selected.as_ref();
        if let Some(device) = selected.and_then(|id| self.settings.devices.get_mut(id)) {
            device.preset = name;
        }
    }

    /// The selected device's EQ and pitch, under the name of the preset it came from.
    pub fn sound_as_preset(&self) -> Preset {
        let name = self.current_preset().map_or("My sound", |(name, _)| name);
        let chain = self.chain();
        Preset {
            name: name.to_owned(),
            eq: chain.eq,
            noise: None,
            pitch: Some(chain.pitch),
        }
    }

    /// A name for an imported preset that doesn't replace another sound of the user.
    pub fn free_name(&self, preset: &Preset) -> String {
        let is_same = |own: &Preset| own.eq == preset.eq && own.pitch == preset.pitch;
        let is_free = |name: &str| self.own_preset(name).is_none_or(is_same);
        let numbered = (2..).map(|number| format!("{} {number}", preset.name));
        std::iter::once(preset.name.clone())
            .chain(numbered)
            .find(|name| is_free(name))
            .expect("there are more numbers than presets")
    }

    /// Saves the selected device's EQ and pitch as a preset. An own preset with this name is replaced.
    pub fn save_as_preset(&mut self, name: &str, cx: &mut Context<Self>) {
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        let preset = Preset {
            name: name.to_owned(),
            ..self.sound_as_preset()
        };
        let replaced = self.own_preset(name).cloned();
        self.add_preset(preset, cx);
        self.edit(cx, |_| ());
        let text = match &replaced {
            Some(_) => format!("Saved over “{name}”."),
            None => format!("Saved “{name}”."),
        };
        self.remark(text, replaced.map(Undo::Preset));
        self.remember_preset(Some(name.to_owned()));
        self.save_soon(cx);
    }

    pub fn own_preset(&self, name: &str) -> Option<&Preset> {
        self.own_presets.iter().find(|own| own.name == name)
    }

    pub fn add_preset(&mut self, preset: Preset, cx: &mut Context<Self>) {
        if let Err(error) = store::save_preset(&preset) {
            self.warn(format!("“{}” couldn't be saved: {error}", preset.name));
        }
        self.own_presets.retain(|own| own.name != preset.name);
        let place = (self.own_presets)
            .partition_point(|own| own.name.to_lowercase() < preset.name.to_lowercase());
        self.own_presets.insert(place, preset);
        cx.notify();
    }

    pub fn delete_preset(&mut self, name: &str, cx: &mut Context<Self>) {
        let Some(preset) = self.own_preset(name).cloned() else {
            return;
        };
        let deleted = store::delete_preset(name);
        let is_gone = |error: &io::Error| error.kind() == io::ErrorKind::NotFound;
        match deleted.err().filter(|error| !is_gone(error)) {
            None => {
                self.own_presets.retain(|own| own.name != name);
                self.remark(format!("Deleted “{name}”."), Some(Undo::Preset(preset)));
            }
            Some(error) => self.warn(format!("“{name}” couldn't be deleted. {error}")),
        }
        cx.notify();
    }

    // Plugins

    pub fn plugin_state(&self, plugin: &str) -> Option<&PluginState> {
        #[cfg(feature = "demo")]
        return Some(crate::demo::plugin_state(plugin));
        #[cfg(not(feature = "demo"))]
        self.hosts
            .plugin_state(self.settings.selected.as_ref()?, plugin)
    }

    pub fn add_plugin(&mut self, plugin: Plugin, cx: &mut Context<Self>) {
        self.edit_once(cx, |chain| chain.plugins.push(plugin));
    }

    pub fn remove_plugin(&mut self, id: &str, cx: &mut Context<Self>) {
        let plugins = self.chain().plugins;
        if let Some(plugin) = plugins.iter().find(|plugin| plugin.id == id) {
            self.edit_once(cx, |chain| chain.plugins.retain(|plugin| plugin.id != id));
            self.remark(format!("Removed {}.", plugin.name), Some(Undo::LastEdit));
            cx.notify();
        }
    }

    pub fn switch_plugin(&mut self, id: &str, cx: &mut Context<Self>) {
        self.edit(cx, |chain| {
            for plugin in chain.plugins.iter_mut().filter(|plugin| plugin.id == id) {
                plugin.enabled = !plugin.enabled;
            }
        });
    }

    pub fn remove_band(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.eq().bands.len() {
            self.edit_once(cx, |chain| {
                chain.eq.bands.remove(index);
            });
            self.remark(format!("Removed band {}.", index + 1), Some(Undo::LastEdit));
            cx.notify();
        }
    }

    /// Moves a plugin so it ends up at `to`.
    pub fn move_plugin(&mut self, id: &str, to: usize, cx: &mut Context<Self>) {
        self.edit_once(cx, |chain| {
            if let Some(from) = chain.plugins.iter().position(|plugin| plugin.id == id) {
                let plugin = chain.plugins.remove(from);
                let to = to.min(chain.plugins.len());
                chain.plugins.insert(to, plugin);
            }
        });
    }

    // Soundboard

    pub fn is_sound_playing(&self, sound: &str) -> bool {
        #[cfg(feature = "demo")]
        return crate::demo::is_sound_playing(sound);
        #[cfg(not(feature = "demo"))]
        (self.settings.selected.as_ref())
            .is_some_and(|device| self.hosts.is_sound_playing(device, sound))
    }

    /// Makes buttons for files. The first ones also turn the soundboard on.
    pub fn add_sounds(&mut self, files: &[PathBuf], cx: &mut Context<Self>) {
        let (files, others): (Vec<_>, Vec<_>) =
            (files.iter()).partition(|file| sounds::is_supported(file));
        if let Some(other) = others.first() {
            let shown = other.file_name().unwrap_or_default().to_string_lossy();
            self.warn(format!(
                "“{shown}” can't be added. It doesn't look like a sound or a video."
            ));
        }
        let new = files.into_iter().map(|file| {
            let name = file.file_stem().unwrap_or_default().to_string_lossy();
            SoundButton::new(new_id(), name.into_owned(), file.clone())
        });
        let new = new.collect::<Vec<_>>();
        self.to_edit
            .extend(new.iter().map(|sound| sound.id.clone()));
        self.edit_once(cx, |chain| {
            let board = &mut chain.soundboard;
            board.enabled |= board.sounds.is_empty() && !new.is_empty();
            board.sounds.extend(new);
        });
        cx.notify();
    }

    /// A sound of the selected device.
    pub fn sound(&self, id: &str) -> Option<&SoundButton> {
        let chain = self.chain_of(self.settings.selected.as_deref()?)?;
        chain.soundboard.sounds.iter().find(|sound| sound.id == id)
    }

    /// Changes a sound of the selected device. Changes that come quickly one after the other, as
    /// while dragging, are undone together.
    pub fn edit_sound(
        &mut self,
        id: &str,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut SoundButton),
    ) {
        let gain_before = self.sound(id).map(|sound| sound.gain());
        self.edit(cx, |chain| {
            let sounds = &mut chain.soundboard.sounds;
            if let Some(sound) = sounds.iter_mut().find(|sound| sound.id == id) {
                change(sound);
            }
        });
        let gain = self.sound(id).map(|sound| sound.gain());
        if gain != gain_before
            && let (Some(gain), Some(device)) = (gain, self.settings.selected.clone())
        {
            let request = Request::SoundGain {
                sound: id.to_owned(),
                gain,
            };
            self.hosts.send(&device, &request);
        }
    }

    pub fn remove_sound(&mut self, id: &str, cx: &mut Context<Self>) {
        let sounds = self.chain().soundboard.sounds;
        if let Some(sound) = sounds.iter().find(|sound| sound.id == id) {
            if self.is_sound_playing(id)
                && let Some(device) = self.settings.selected.clone()
            {
                self.press_on(&device, sound);
            }
            self.edit_once(cx, |chain| {
                chain.soundboard.sounds.retain(|sound| sound.id != id);
            });
            self.remark(format!("Removed “{}”.", sound.name), Some(Undo::LastEdit));
            cx.notify();
        }
    }

    /// Moves a sound so it ends up at `to`.
    pub fn move_sound(&mut self, id: &str, to: usize, cx: &mut Context<Self>) {
        self.edit_once(cx, |chain| {
            let sounds = &mut chain.soundboard.sounds;
            if let Some(from) = sounds.iter().position(|sound| sound.id == id) {
                let sound = sounds.remove(from);
                sounds.insert(to.min(sounds.len()), sound);
            }
        });
    }

    /// Plays a sound of the selected device, or stops it if it plays.
    pub fn press_sound(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(device) = self.settings.selected.clone() else {
            return;
        };
        let board = self.chain().soundboard;
        if !self.is_on(&device) {
            self.tell("Turn the microphone on first, at the top.");
        } else if !board.enabled {
            self.tell("Turn the soundboard on first.");
        } else if let Some(sound) = board.sounds.iter().find(|sound| sound.id == id) {
            self.press_on(&device, sound);
        }
        cx.notify();
    }

    fn press_on(&mut self, device: &str, sound: &SoundButton) {
        let request = Request::PressSound {
            sound: sound.id.clone(),
            path: sound.path.clone(),
            start_seconds: sound.start_seconds,
            end_seconds: sound.end_seconds,
            gain: sound.gain(),
            speed: sound.speed(),
        };
        self.hosts.send(device, &request);
    }

    pub fn stop_sounds(&mut self) {
        if let Some(device) = &self.settings.selected {
            self.hosts.send(device, &Request::StopSounds);
        }
    }

    fn has_sounds_on(&self, device: &str) -> bool {
        self.is_on(device)
            && self.settings.shown.soundboard
            && (self.settings.devices.get(device))
                .is_some_and(|it| it.flow == Flow::Recording && it.chain.soundboard.is_on())
    }

    /// Plays every sound with these keys, on every microphone whose soundboard is on.
    pub fn shortcut_pressed(&mut self, keys: &[u16], cx: &mut Context<Self>) {
        if self.recording.is_some() {
            return;
        }
        let devices = (self.devices.iter())
            .filter(|device| self.has_sounds_on(&device.id))
            .map(|device| device.id.clone())
            .collect::<Vec<_>>();
        for device in devices {
            let Some(board) = self.chain_of(&device).map(|chain| chain.soundboard.clone()) else {
                continue;
            };
            if board.stop_shortcut == keys {
                self.hosts.send(&device, &Request::StopSounds);
            }
            for sound in board.sounds.iter().filter(|sound| sound.shortcut == keys) {
                self.press_on(&device, sound);
            }
        }
        cx.notify();
    }

    /// The other sounds of the selected device that have these keys.
    pub fn sounds_with_shortcut(&self, keys: &[u16], except: &str) -> Vec<String> {
        let board = self.chain().soundboard;
        let mut names = (board.sounds.iter())
            .filter(|sound| sound.id != except && !keys.is_empty() && sound.shortcut == keys)
            .map(|sound| sound.name.clone())
            .collect::<Vec<_>>();
        if !keys.is_empty() && board.stop_shortcut == keys {
            names.push("Stop all".into());
        }
        names
    }

    /// Listens to the keyboard until all keys are up again. Escape alone stops it.
    pub fn record_shortcut(&mut self, target: ShortcutFor, cx: &mut Context<Self>) {
        self.recording = Some(Recording {
            target,
            keys: Vec::new(),
        });
        self.sync_shortcuts();
        cx.notify();
    }

    pub fn cancel_recording(&mut self, cx: &mut Context<Self>) {
        if self.recording.take().is_some() {
            self.sync_shortcuts();
            cx.notify();
        }
    }

    pub fn keys_held(&mut self, keys: Vec<u16>, cx: &mut Context<Self>) {
        if let Some(recording) = &mut self.recording {
            recording.keys = keys;
            cx.notify();
        }
    }

    pub fn keys_released(&mut self, cx: &mut Context<Self>) {
        // Keys that were down before the recording started, such as the Space that started it,
        // don't end it.
        let Some(recording) = self.recording.take_if(|it| !it.keys.is_empty()) else {
            return;
        };
        if !recording.keys.is_empty() && !shortcuts::is_cancel(&recording.keys) {
            self.set_shortcut(&recording.target, recording.keys, cx);
        }
        self.sync_shortcuts();
        cx.notify();
    }

    pub fn set_shortcut(&mut self, target: &ShortcutFor, keys: Vec<u16>, cx: &mut Context<Self>) {
        self.edit_once(cx, |chain| {
            let board = &mut chain.soundboard;
            match target {
                ShortcutFor::StopAll => board.stop_shortcut = keys,
                ShortcutFor::Sound(id) => {
                    if let Some(sound) = board.sounds.iter_mut().find(|sound| sound.id == *id) {
                        sound.shortcut = keys;
                    }
                }
            }
        });
        self.sync_shortcuts();
    }

    /// Only watches the keyboard while a shortcut can play something, or one is recorded.
    fn sync_shortcuts(&mut self) {
        let mut watched = Watched {
            shortcuts: Vec::new(),
            is_recording: self.recording.is_some(),
        };
        let on = (self.devices.iter()).filter(|device| self.has_sounds_on(&device.id));
        for device in on {
            let Some(board) = self.chain_of(&device.id).map(|chain| &chain.soundboard) else {
                continue;
            };
            let keys = (board.sounds.iter()).map(|sound| &sound.shortcut);
            let keys = keys.chain([&board.stop_shortcut]);
            watched
                .shortcuts
                .extend(keys.filter(|keys| !keys.is_empty()).cloned());
        }
        let is_wanted =
            watched.is_recording || !cfg!(feature = "demo") && !watched.shortcuts.is_empty();
        if let Ok(mut shared) = self.watched_keys.lock() {
            *shared = watched;
        }
        if is_wanted == self.shortcuts.is_some() {
            return;
        }
        self.shortcuts = None;
        if !is_wanted {
            return;
        }
        match Shortcuts::start(self.events.clone(), self.watched_keys.clone()) {
            Ok(shortcuts) => self.shortcuts = Some(shortcuts),
            Err(error) => self.warn(format!("The shortcuts for sounds don't work: {error}")),
        }
    }

    pub fn open_editor(&mut self, plugin: &str) {
        if let Some(device) = &self.settings.selected {
            let plugin = plugin.to_owned();
            self.hosts.send(device, &Request::OpenEditor { plugin });
        }
    }

    pub fn host_reported(
        &mut self,
        device: &str,
        generation: u64,
        report: Report,
        cx: &mut Context<Self>,
    ) {
        if let Report::SoundFailed { sound, reason } = &report {
            let sounds = self.chain_of(device).map(|chain| &chain.soundboard.sounds);
            let sound = sounds.and_then(|sounds| sounds.iter().find(|it| it.id == *sound));
            let name = sound.map_or("A sound", |sound| &sound.name);
            self.warn(format!("“{name}” couldn't be played. {reason}"));
        }
        self.hosts.reported(device, generation, report);
        cx.notify();
    }

    pub fn host_ended(&mut self, device: &str, generation: u64, cx: &mut Context<Self>) {
        let Some(culprit) = self.hosts.ended(device, generation) else {
            return;
        };
        match culprit {
            Some(plugin) => {
                let name = self.turn_off_plugin(device, &plugin);
                self.warn(format!(
                    "{name} crashed, so it was turned off. The rest of the sound goes on."
                ));
                self.save_soon(cx);
            }
            None if self.hosts.may_restart(device) => {}
            None => {
                self.warn("Plugins keep crashing, so they stay off until you change one.");
                cx.notify();
                return;
            }
        }
        self.sync_hosts();
        cx.notify();
    }

    fn turn_off_plugin(&mut self, device: &str, id: &str) -> String {
        let chain = self.settings.devices.get_mut(device).map(|d| &mut d.chain);
        let plugins = chain.into_iter().flat_map(|chain| &mut chain.plugins);
        let mut name = String::from("A plugin");
        for plugin in plugins.filter(|plugin| plugin.id == id) {
            plugin.enabled = false;
            name.clone_from(&plugin.name);
        }
        name
    }

    // Making it heard, and keeping it

    /// Hands a device's chain to whoever processes its sound.
    fn publish(&mut self, id: &str) {
        let Some(device) = self.settings.devices.get(id) else {
            return;
        };
        let sound = Sound::of(&device.chain.shown_only(&self.settings.shown));
        // With a virtual microphone the host does it all, and the real one stays as it is.
        let written = if device.chain.route.to_virtual_mic && device.flow == Flow::Recording {
            self.write_sound(link::device_key(id), &Sound::default())
                .and_then(|()| self.write_sound(link::virtual_key(id), &sound))
        } else {
            self.write_sound(link::device_key(id), &sound)
        };
        if let Err(error) = written {
            self.warn(format!(
                "The sound settings couldn't be handed over: {error}"
            ));
        }
        self.sync_hosts();
    }

    /// A stream looks for its settings only once, when it starts. They have to be there before a
    /// device is attached, or it wouldn't notice being turned on.
    pub fn prepare_device(&mut self, id: &str) {
        if self.settings.devices.contains_key(id) {
            self.publish(id);
        } else if let Err(error) = self.write_sound(link::device_key(id), &Sound::default()) {
            self.warn(format!(
                "The sound settings couldn't be handed over: {error}"
            ));
        }
    }

    fn write_sound(&mut self, key: String, sound: &Sound) -> io::Result<()> {
        let file = match self.files.entry(key) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let file = SettingsFile::open_or_create(entry.key())?;
                entry.insert(file)
            }
        };
        file.write(sound);
        Ok(())
    }

    fn sync_hosts(&mut self) {
        let is_there = |id: &str| self.devices.iter().any(|device| device.id == id);
        let wanted = (self.settings.devices.iter()).filter(|(id, _)| is_there(id));
        if let Err(error) = self.hosts.sync(wanted, &self.settings.shown) {
            self.warn(format!("The plugin host couldn't start: {error}"));
        }
        self.sync_shortcuts();
    }

    pub fn set_monitoring(&mut self, is_on: bool, cx: &mut Context<Self>) {
        // Hosts only run for devices that have settings.
        self.edit(cx, |_| ());
        if let Some(device) = self.settings.selected.clone() {
            self.hosts.set_monitored(is_on.then_some(device));
            self.sync_hosts();
            cx.notify();
        }
    }

    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        self.change_settings(cx, |settings| settings.theme = theme);
        theme::set(theme, cx);
    }

    pub fn change_settings(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Settings)) {
        change(&mut self.settings);
        self.save_soon(cx);
        cx.notify();
    }

    /// Hidden parts of the rack are off too.
    pub fn set_shown(&mut self, shown: Shown, cx: &mut Context<Self>) {
        self.change_settings(cx, |settings| settings.shown = shown);
        let ids = self.settings.devices.keys().cloned().collect::<Vec<_>>();
        for id in ids {
            self.publish(&id);
        }
    }

    fn save_soon(&mut self, cx: &mut Context<Self>) {
        self.saving = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_AFTER).await;
            let _ = this.update(cx, |this, cx| {
                this.save_now();
                cx.notify();
            });
        }));
    }

    pub fn save_now(&mut self) {
        self.saving = None;
        if let Err(error) = store::save_settings(&self.settings) {
            self.warn(format!("Your settings couldn't be saved: {error}"));
        }
        for file in self.files.values() {
            let _ = file.save();
        }
    }

    pub fn eq(&self) -> Eq {
        self.chain().eq
    }
}
