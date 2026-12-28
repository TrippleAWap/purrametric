//! Finds out whether Windows really starts our audio part for a device.

use std::thread::sleep;
use std::time::{Duration, Instant};

use devices::stream::{CHANNELS, Capture, Playback};
use link::{Live, Scope, device_key};
use windows::Win32::Foundation::E_ACCESSDENIED;
use windows::Win32::Media::Audio::AUDCLNT_E_DEVICE_IN_USE;
use windows::core::Result;

use crate::endpoint::DeviceId;
use crate::slots::Flow;

/// How long a device may take to be ready for a stream.
const PATIENCE: Duration = Duration::from_secs(6);
/// Windows starts the effects together with the stream, so they are there soon or never.
const PATIENCE_WITH_STREAM: Duration = Duration::from_millis(1500);

/// Counts how often the audio part was started for a device.
pub struct Watch {
    id: DeviceId,
    key: String,
    /// Held on to, because the count starts over when nobody does.
    live: Option<Live>,
    before: Option<u32>,
}

impl Watch {
    pub fn start(id: &DeviceId) -> Watch {
        let key = device_key(&id.full());
        let live = Live::open(Scope::System, &key).ok();
        Watch {
            id: id.clone(),
            before: live.as_ref().map(Live::arrivals),
            key,
            live,
        }
    }

    /// Opens a silent stream and waits for the audio part to show up behind it. True as well when
    /// Windows gives us no stream because of another app or the privacy settings, since nobody can
    /// tell then.
    pub fn has_started(mut self) -> bool {
        let _com = devices::Com::start();
        let mut deadline = Instant::now() + PATIENCE;
        let mut stream = None;
        while Instant::now() < deadline {
            if stream.is_none() {
                stream = match Stream::start(&self.id) {
                    Ok(stream) => {
                        deadline = Instant::now() + PATIENCE_WITH_STREAM;
                        Some(stream)
                    }
                    Err(problem) if is_out_of_reach(problem.code()) => return true,
                    // Right after a restart the device may not be ready yet.
                    Err(_) => None,
                };
            }
            if self.live.is_none() {
                self.live = Live::open(Scope::System, &self.key).ok();
            }
            // Windows may go on with the DLL from before an update, which counts elsewhere.
            if self.live.as_ref().map(Live::arrivals) != self.before
                || Live::is_other_version_there(Scope::System, &self.key)
            {
                return true;
            }
            sleep(Duration::from_millis(50));
        }
        false
    }
}

fn is_out_of_reach(code: windows::core::HRESULT) -> bool {
    [AUDCLNT_E_DEVICE_IN_USE, E_ACCESSDENIED].contains(&code)
}

/// Enough to fill several of the engine's periods.
const BEGINNING_FRAMES: usize = 1440;

/// Only has to exist.
#[expect(dead_code, reason = "the streams end when they are dropped")]
enum Stream {
    Playback(Playback),
    Recording(Capture),
}

impl Stream {
    fn start(id: &DeviceId) -> Result<Stream> {
        Ok(match id.flow {
            Flow::Playback => {
                let mut playback = Playback::open(&id.full())?;
                playback.write(&[0.0; BEGINNING_FRAMES * CHANNELS])?;
                playback.start()?;
                Stream::Playback(playback)
            }
            Flow::Recording => {
                let capture = Capture::open(&id.full())?;
                capture.start()?;
                Stream::Recording(capture)
            }
        })
    }
}
