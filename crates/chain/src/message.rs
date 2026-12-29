//! What the window and the plugin host tell each other: one JSON object per line, requests on the
//! host's standard input and reports on its standard output.

use std::io::{self, BufRead, Write};
use std::path::PathBuf;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::model::{Flow, Plugin, PluginFormat, Route};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case")]
pub enum Request {
    /// What to run from now on. Always the first request, and sent again after every change.
    Run {
        device: String,
        flow: Flow,
        plugins: Vec<Plugin>,
        route: Route,
        /// Also plays the result on the default output, so people can hear themselves.
        monitor: bool,
        /// Off when `None`.
        #[serde(default)]
        soundboard: Option<SoundboardSettings>,
        /// What other programs play, to put into the microphone. Off when empty.
        #[serde(default)]
        apps: Vec<AppSettings>,
    },
    /// Starts a sound, or stops it if it plays.
    PressSound {
        sound: String,
        path: PathBuf,
        #[serde(default)]
        start_seconds: f64,
        /// To the end of the file when `None`.
        #[serde(default)]
        end_seconds: Option<f64>,
        /// What it is multiplied with, on top of the soundboard's gain.
        gain: f32,
        /// How much faster than recorded it plays.
        #[serde(default = "usual_speed")]
        speed: f32,
    },
    /// Also changes a sound that plays.
    SoundGain {
        sound: String,
        gain: f32,
    },
    StopSounds,
    OpenEditor {
        plugin: String,
    },
    CloseEditor {
        plugin: String,
    },
    /// The file with a plugin's settings was changed from outside.
    ReloadState {
        plugin: String,
    },
}

fn usual_speed() -> f32 {
    1.0
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AppSettings {
    /// See [`crate::AppSource::exe`].
    pub exe: String,
    pub gain: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SoundboardSettings {
    /// What the sounds are multiplied with.
    pub gain: f32,
    /// Also plays them on the default output.
    pub listen: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "is", rename_all = "snake_case")]
pub enum Report {
    /// About to call into a plugin that hasn't proven itself yet. If the host dies before the
    /// next report about it, this plugin is why.
    PluginLoading {
        plugin: String,
    },
    PluginReady {
        plugin: String,
        latency_frames: u32,
        has_editor: bool,
    },
    PluginFailed {
        plugin: String,
        reason: String,
    },
    /// The last words of a host that a plugin took down.
    PluginCrashed {
        plugin: String,
    },
    EditorClosed {
        plugin: String,
    },
    Routing(Routing),
    /// A sound that is started again may start before its last end is told, so count them.
    SoundStarted {
        sound: String,
    },
    SoundEnded {
        sound: String,
    },
    /// Comes before the end of the sound.
    SoundFailed {
        sound: String,
        reason: String,
    },
}

/// How the way from a microphone to a virtual one is doing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "routing", rename_all = "snake_case")]
pub enum Routing {
    /// No app records from the virtual microphone, so the real one is left alone.
    Waiting,
    Running,
    Failed {
        reason: String,
    },
}

/// A plugin that was found on this PC.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoundPlugin {
    pub name: String,
    pub vendor: String,
    pub format: PluginFormat,
    pub path: PathBuf,
    pub class_id: String,
}

/// A report of the plugin search.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "is", rename_all = "snake_case")]
pub enum ScanReport {
    Found(FoundPlugin),
    Skipped { path: PathBuf, reason: String },
}

pub fn write_line(mut to: impl Write, message: &impl Serialize) -> io::Result<()> {
    let mut line = serde_json::to_vec(message)?;
    line.push(b'\n');
    to.write_all(&line)?;
    to.flush()
}

/// The next message, or `None` once the other side is gone. Lines that aren't messages are
/// skipped: plugins like to print to the same output.
pub fn read_line<T: DeserializeOwned>(from: &mut impl BufRead) -> Option<T> {
    let mut line = Vec::new();
    loop {
        line.clear();
        match from.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => return None,
            Ok(_) => {
                if let Ok(message) = serde_json::from_slice(&line) {
                    return Some(message);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_survive_the_pipe_and_noise_between_them() {
        let reports = [
            Report::PluginReady {
                plugin: "a1".into(),
                latency_frames: 64,
                has_editor: true,
            },
            Report::Routing(Routing::Failed {
                reason: "gone\nfor good".into(),
            }),
        ];
        let mut pipe = Vec::new();
        for report in &reports {
            pipe.extend_from_slice(b"some plugin says hi\n\xff\xfe\n");
            write_line(&mut pipe, report).unwrap();
        }
        let mut from = io::Cursor::new(pipe);
        for report in &reports {
            assert_eq!(read_line::<Report>(&mut from).as_ref(), Some(report));
        }
        assert_eq!(read_line::<Report>(&mut from), None);
    }
}
