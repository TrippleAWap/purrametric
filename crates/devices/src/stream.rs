//! Recording from and playing to a device while other apps use it too.

use std::sync::LazyLock;

use chain::Flow;
use link::Event;
use windows::Win32::Foundation::{E_ACCESSDENIED, E_POINTER, ERROR_NOT_FOUND};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR, AUDCLNT_E_DEVICE_IN_USE,
    AUDCLNT_E_DEVICE_INVALIDATED, AUDCLNT_E_EXCLUSIVE_MODE_ONLY, AUDCLNT_E_RESOURCES_INVALIDATED,
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK, AUDCLNT_STREAMFLAGS_NOPERSIST,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, IAudioCaptureClient, IAudioClient, IAudioClock,
    IAudioRenderClient, IAudioSessionControl, IAudioSessionControl2, WAVEFORMATEX,
    WAVEFORMATEXTENSIBLE, WAVEFORMATEXTENSIBLE_0,
};
use windows::Win32::Media::KernelStreaming::{
    SPEAKER_FRONT_LEFT, SPEAKER_FRONT_RIGHT, WAVE_FORMAT_EXTENSIBLE,
};
use windows::Win32::Media::Multimedia::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
use windows::Win32::System::Com::{CLSCTX_ALL, CoTaskMemFree};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::core::{Error, Interface, Result, w};

use crate::list::{find, flow_of};

/// Streams are always this; Windows converts from and to whatever the device uses.
pub const SAMPLE_RATE: u32 = 48_000;
pub const CHANNELS: usize = 2;

const HNS_PER_SECOND: i64 = 10_000_000;
/// How late a reader or writer may be before sound gets lost. It adds no delay: what is recorded
/// is there right away, and writers choose how much they keep waiting.
const BUFFER_HNS: i64 = HNS_PER_SECOND / 10;

/// Why a stream couldn't be opened or ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trouble {
    /// Unplugged, turned off, or its format was changed. Opening it again tells which.
    Gone,
    /// Another app uses it exclusively.
    Taken,
    /// Windows' privacy settings keep apps away from microphones.
    Forbidden,
    /// Anything else, with Windows' number for it.
    Unknown(i32),
}

impl From<&Error> for Trouble {
    fn from(error: &Error) -> Trouble {
        match error.code() {
            AUDCLNT_E_DEVICE_IN_USE | AUDCLNT_E_EXCLUSIVE_MODE_ONLY => Trouble::Taken,
            E_ACCESSDENIED => Trouble::Forbidden,
            AUDCLNT_E_DEVICE_INVALIDATED | AUDCLNT_E_RESOURCES_INVALIDATED => Trouble::Gone,
            code if code == ERROR_NOT_FOUND.to_hresult() => Trouble::Gone,
            code => Trouble::Unknown(code.0),
        }
    }
}

/// The clock all sound is timed with, in seconds.
pub fn now() -> f64 {
    static SECONDS_PER_COUNT: LazyLock<f64> = LazyLock::new(|| {
        let mut per_second = 1;
        // SAFETY: a valid place to write to. Can't fail since Windows XP.
        let _ = unsafe { QueryPerformanceFrequency(&mut per_second) };
        1.0 / per_second as f64
    });
    let mut count = 0;
    // SAFETY: as above.
    let _ = unsafe { QueryPerformanceCounter(&mut count) };
    count as f64 * *SECONDS_PER_COUNT
}

fn seconds(hns: u64) -> f64 {
    hns as f64 / HNS_PER_SECOND as f64
}

/// How long ago something was, by the clock of [`now`]. `None` when that can't be: some drivers
/// don't fill in times, and what waited while the PC slept is hours old.
fn age(at: u64) -> Option<f64> {
    let age = now() - seconds(at);
    (-0.001..1.0).contains(&age).then_some(age)
}

/// Sound that was just recorded.
pub struct Packet<'a> {
    /// Interleaved stereo.
    pub sound: &'a [f32],
    /// When its first frame was recorded, by the clock of [`now`].
    pub recorded_at: f64,
}

pub struct Capture {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    ready: Event,
    silence: Vec<f32>,
    is_mono: bool,
}

// SAFETY: WASAPI's objects may be used from every thread that has COM running without a window,
// which all users of this crate's streams have.
unsafe impl Send for Capture {}

impl Capture {
    /// Hears what other apps would: the device's own processing stays on. From a playback device
    /// it records what is played.
    pub fn open(device_id: &str) -> Result<Capture> {
        let loopback = match flow_of(device_id)? {
            Flow::Recording => 0,
            Flow::Playback => AUDCLNT_STREAMFLAGS_LOOPBACK,
        };
        let client = open(device_id, AUDCLNT_STREAMFLAGS_EVENTCALLBACK | loopback)?;
        let ready = Event::new().map_err(Error::from)?;
        // SAFETY: the client is initialized; the format is allocated for us and freed once. The
        // event is closed after the client, being the later field.
        unsafe {
            client.SetEventHandle(ready.raw())?;
            let format = client.GetMixFormat()?;
            let is_mono = (*format).nChannels == 1;
            CoTaskMemFree(Some(format.cast()));
            Ok(Capture {
                capture: client.GetService()?,
                silence: vec![0.0; client.GetBufferSize()? as usize * CHANNELS],
                client,
                ready,
                is_mono,
            })
        }
    }

    pub fn start(&self) -> Result<()> {
        // SAFETY: the client is initialized and has its event.
        unsafe { self.client.Start() }
    }

    /// Set whenever there is something to [`Capture::read`].
    pub fn ready(&self) -> &Event {
        &self.ready
    }

    /// Whether both channels are always the same.
    pub fn is_mono(&self) -> bool {
        self.is_mono
    }

    /// Hands over everything recorded since the last call.
    pub fn read(&mut self, mut each: impl FnMut(Packet)) -> Result<()> {
        // SAFETY: each buffer holds `frames` frames of the format asked for in `open`, and is
        // used only until it is released.
        unsafe {
            while self.capture.GetNextPacketSize()? > 0 {
                let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0, 0);
                let mut at = 0;
                (self.capture).GetBuffer(
                    &mut data,
                    &mut frames,
                    &mut flags,
                    None,
                    Some(&mut at),
                )?;
                let samples = frames as usize * CHANNELS;
                let is_silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
                let sound = if is_silent || data.is_null() {
                    &self.silence[..samples.min(self.silence.len())]
                } else {
                    std::slice::from_raw_parts(data.cast(), samples)
                };
                let is_time_known = flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 == 0;
                let age = age(at).filter(|_| is_time_known);
                let least_age = f64::from(frames) / f64::from(SAMPLE_RATE);
                each(Packet {
                    sound,
                    recorded_at: now() - age.unwrap_or(least_age),
                });
                self.capture.ReleaseBuffer(frames)?;
            }
        }
        Ok(())
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        // SAFETY: stopping is allowed in every state.
        let _ = unsafe { self.client.Stop() };
    }
}

/// How much of what was written is still to be heard, in frames.
#[derive(Clone, Copy, Debug)]
pub struct Queued {
    /// What Windows hasn't fetched yet. Shrinks in steps, and nothing is heard once it is empty.
    pub in_buffer: u32,
    /// What the device hasn't played yet, by its own steady clock. `None` until that runs.
    pub unheard: Option<f64>,
}

/// Plays to a device. Keeps what it plays out of Windows' habit of turning other sounds down
/// during calls.
pub struct Playback {
    client: IAudioClient,
    render: IAudioRenderClient,
    clock: IAudioClock,
    clock_frequency: f64,
    fetched: Event,
    buffer_frames: u32,
    written: u64,
}

// SAFETY: see `Capture`.
unsafe impl Send for Playback {}

impl Playback {
    pub fn open(device_id: &str) -> Result<Playback> {
        let client = open(device_id, AUDCLNT_STREAMFLAGS_EVENTCALLBACK)?;
        let fetched = Event::new().map_err(Error::from)?;
        // SAFETY: the client is initialized. Ducking has to be turned off before it starts. The
        // event is closed after the client, being the later field.
        unsafe {
            client.SetEventHandle(fetched.raw())?;
            let session: IAudioSessionControl = client.GetService()?;
            let session: IAudioSessionControl2 = session.cast()?;
            session.SetDuckingPreference(true)?;
            session.SetDisplayName(w!("Purrametric"), std::ptr::null())?;
            let clock: IAudioClock = client.GetService()?;
            Ok(Playback {
                render: client.GetService()?,
                clock_frequency: clock.GetFrequency()? as f64,
                clock,
                buffer_frames: client.GetBufferSize()?,
                client,
                fetched,
                written: 0,
            })
        }
    }

    /// What was written before is played first.
    pub fn start(&self) -> Result<()> {
        // SAFETY: the client is initialized and has its event.
        unsafe { self.client.Start() }
    }

    /// Set whenever Windows has just fetched some of what was written.
    pub fn fetched(&self) -> &Event {
        &self.fetched
    }

    /// How many frames Windows fetches at once.
    pub fn period_frames(&self) -> Result<u32> {
        let mut period = 0;
        // SAFETY: a COM call on a live interface, with a valid place to write to.
        unsafe { self.client.GetDevicePeriod(Some(&mut period), None)? };
        Ok((seconds(period as u64) * f64::from(SAMPLE_RATE)).ceil() as u32)
    }

    pub fn queued(&self) -> Result<Queued> {
        let (mut position, mut at) = (0, 0);
        // SAFETY: COM calls on live interfaces, with valid places to write to.
        let in_buffer = unsafe {
            self.clock.GetPosition(&mut position, Some(&mut at))?;
            self.client.GetCurrentPadding()?
        };
        let rate = f64::from(SAMPLE_RATE);
        let played = (position as f64 / self.clock_frequency + age(at).unwrap_or(0.0)) * rate;
        Ok(Queued {
            in_buffer,
            unheard: (position > 0).then_some(self.written as f64 - played),
        })
    }

    /// Adds interleaved stereo behind what is already waiting. Returns how many frames had room.
    pub fn write(&mut self, sound: &[f32]) -> Result<usize> {
        // SAFETY: the buffer holds `frames` frames of the format asked for in `open`, and is used
        // only until it is released.
        unsafe {
            let free = self.buffer_frames - self.client.GetCurrentPadding()?;
            let frames = free.min((sound.len() / CHANNELS) as u32);
            if frames == 0 {
                return Ok(0);
            }
            let data = self.render.GetBuffer(frames)?;
            if data.is_null() {
                return Err(Error::from(E_POINTER));
            }
            let samples = frames as usize * CHANNELS;
            std::slice::from_raw_parts_mut(data.cast(), samples).copy_from_slice(&sound[..samples]);
            self.render.ReleaseBuffer(frames, 0)?;
            self.written += u64::from(frames);
            Ok(frames as usize)
        }
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        // SAFETY: stopping is allowed in every state.
        let _ = unsafe { self.client.Stop() };
    }
}

fn open(device_id: &str, extra_flags: u32) -> Result<IAudioClient> {
    let format = stereo_float();
    let flags = AUDCLNT_STREAMFLAGS_NOPERSIST
        | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
        | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY
        | extra_flags;
    // SAFETY: the format lives through the call, starts with a WAVEFORMATEX and says how long it
    // is.
    unsafe {
        let client: IAudioClient = find(device_id)?.Activate(CLSCTX_ALL, None)?;
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            flags,
            BUFFER_HNS,
            0,
            (&raw const format).cast::<WAVEFORMATEX>(),
            None,
        )?;
        Ok(client)
    }
}

pub(crate) fn stereo_float() -> WAVEFORMATEXTENSIBLE {
    let bytes_per_frame = (CHANNELS * size_of::<f32>()) as u16;
    WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_EXTENSIBLE as u16,
            nChannels: CHANNELS as u16,
            nSamplesPerSec: SAMPLE_RATE,
            nAvgBytesPerSec: SAMPLE_RATE * u32::from(bytes_per_frame),
            nBlockAlign: bytes_per_frame,
            wBitsPerSample: 32,
            cbSize: (size_of::<WAVEFORMATEXTENSIBLE>() - size_of::<WAVEFORMATEX>()) as u16,
        },
        Samples: WAVEFORMATEXTENSIBLE_0 {
            wValidBitsPerSample: 32,
        },
        dwChannelMask: SPEAKER_FRONT_LEFT | SPEAKER_FRONT_RIGHT,
        SubFormat: KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_that_cannot_be_are_not_believed() {
        let ago = |seconds: f64| ((now() - seconds) * HNS_PER_SECOND as f64) as u64;
        assert!((age(ago(0.02)).unwrap() - 0.02).abs() < 0.005);
        assert_eq!(age(ago(5.0)), None);
        assert_eq!(age(ago(-5.0)), None);
    }
}
