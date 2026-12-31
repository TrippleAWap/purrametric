//! Records what one program plays, together with the programs it started, as OBS does. No device
//! is opened for it: Windows hands over the program's sound before it is mixed with the others.

use std::mem::ManuallyDrop;
use std::sync::Arc;
use std::time::Duration;

use link::{Event, Wait};
use windows::Win32::Foundation::E_ABORT;
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, AUDIOCLIENT_ACTIVATION_PARAMS,
    AUDIOCLIENT_ACTIVATION_PARAMS_0, AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
    AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS, ActivateAudioInterfaceAsync,
    IActivateAudioInterfaceAsyncOperation, IActivateAudioInterfaceCompletionHandler,
    IActivateAudioInterfaceCompletionHandler_Impl, IAudioCaptureClient, IAudioClient,
    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
    WAVEFORMATEX,
};
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
};
use windows::Win32::System::Com::{BLOB, IAgileObject, IAgileObject_Impl};
use windows::Win32::System::Variant::VT_BLOB;
use windows::core::{Error, HRESULT, IUnknown, Interface, Ref, Result, implement};

use crate::stream::{CHANNELS, stereo_float};

/// Windows answers within milliseconds. Longer means it never will.
const ACTIVATION_PATIENCE: Duration = Duration::from_secs(5);
/// How late the reader may be before sound gets lost, in units of 100 ns.
const BUFFER_HNS: i64 = 2_000_000;

pub struct AppCapture {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    ready: Event,
    silence: Vec<f32>,
}

// SAFETY: see `Capture`.
unsafe impl Send for AppCapture {}

impl AppCapture {
    /// Needs Windows 10 2004 or later. The stream has the rate and channels of
    /// [`crate::stream::SAMPLE_RATE`] and [`CHANNELS`].
    pub fn open(process_id: u32) -> Result<AppCapture> {
        let client = activate(process_id)?;
        let format = stereo_float();
        let flags = AUDCLNT_STREAMFLAGS_LOOPBACK
            | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
            | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
            | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        let ready = Event::new().map_err(Error::from)?;
        // SAFETY: the format lives through the call and says how long it is. The event is closed
        // after the client, being a later field.
        unsafe {
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                flags,
                BUFFER_HNS,
                0,
                (&raw const format).cast::<WAVEFORMATEX>(),
                None,
            )?;
            client.SetEventHandle(ready.raw())?;
            Ok(AppCapture {
                capture: client.GetService()?,
                client,
                ready,
                silence: Vec::new(),
            })
        }
    }

    pub fn start(&self) -> Result<()> {
        // SAFETY: the client is initialized and has its event.
        unsafe { self.client.Start() }
    }

    /// Set whenever there is something to [`AppCapture::read`].
    pub fn ready(&self) -> &Event {
        &self.ready
    }

    /// Hands over everything recorded since the last call, as interleaved stereo. A program that
    /// plays nothing sends nothing, not silence.
    pub fn read(&mut self, mut each: impl FnMut(&[f32])) -> Result<()> {
        // SAFETY: each buffer holds `frames` frames of the format asked for in `open`, and is
        // used only until it is released.
        unsafe {
            while self.capture.GetNextPacketSize()? > 0 {
                let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0, 0);
                self.capture
                    .GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                let samples = frames as usize * CHANNELS;
                let is_silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
                if is_silent || data.is_null() {
                    self.silence.resize(samples.max(self.silence.len()), 0.0);
                    each(&self.silence[..samples]);
                } else {
                    each(std::slice::from_raw_parts(data.cast(), samples));
                }
                self.capture.ReleaseBuffer(frames)?;
            }
        }
        Ok(())
    }
}

impl Drop for AppCapture {
    fn drop(&mut self) {
        // SAFETY: stopping is allowed in every state.
        let _ = unsafe { self.client.Stop() };
    }
}

/// Windows only opens this kind of stream by calling back.
fn activate(process_id: u32) -> Result<IAudioClient> {
    let params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: process_id,
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
            },
        },
    };
    // Dropping it would free the blob, which lives on the stack.
    let blob = ManuallyDrop::new(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_BLOB,
                Anonymous: PROPVARIANT_0_0_0 {
                    blob: BLOB {
                        cbSize: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                        pBlobData: (&raw const params).cast_mut().cast(),
                    },
                },
                ..Default::default()
            }),
        },
    });
    let done = Arc::new(Event::new().map_err(Error::from)?);
    let handler: IActivateAudioInterfaceCompletionHandler = Activated(done.clone()).into();
    // SAFETY: the parameters live until Windows has answered or this has given up, and Windows
    // copies them during the call anyway.
    let operation = unsafe {
        ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&raw const *blob),
            &handler,
        )?
    };
    let patience = ACTIVATION_PATIENCE.as_millis() as u32;
    if Event::wait_any(&[&*done], Some(patience)).map_err(Error::from)? != Wait::Set(0) {
        return Err(Error::from(E_ABORT));
    }
    result(&operation)
}

fn result(operation: &IActivateAudioInterfaceAsyncOperation) -> Result<IAudioClient> {
    let mut outcome = HRESULT(0);
    let mut client: Option<IUnknown> = None;
    // SAFETY: valid places to write to, after Windows said it is done.
    unsafe { operation.GetActivateResult(&mut outcome, &mut client)? };
    outcome.ok()?;
    client.ok_or_else(|| Error::from(E_ABORT))?.cast()
}

/// Windows calls it from a thread of its own, so it has to be agile.
#[implement(IActivateAudioInterfaceCompletionHandler, IAgileObject)]
struct Activated(Arc<Event>);

impl IActivateAudioInterfaceCompletionHandler_Impl for Activated_Impl {
    fn ActivateCompleted(&self, _: Ref<IActivateAudioInterfaceAsyncOperation>) -> Result<()> {
        self.0.set();
        Ok(())
    }
}

impl IAgileObject_Impl for Activated_Impl {}

#[cfg(test)]
mod tests {
    use std::f32::consts::TAU;
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    use std::thread;
    use std::time::Instant;

    use super::*;
    use crate::Com;
    use crate::stream::{Playback, SAMPLE_RATE};

    /// Plays into Steam's speakers, so it only runs when asked for:
    /// `cargo test -p devices -- --ignored app_capture`
    #[test]
    #[ignore = "plays into a virtual device"]
    fn hears_what_this_program_plays() {
        let _com = Com::start();
        let speakers = (crate::list().unwrap().into_iter())
            .find(|it| it.name.contains("Steam Streaming Speakers"))
            .expect("Steam's speakers are installed");
        let is_free = !speakers.is_default
            && !crate::is_default_output(&speakers.id)
            && !crate::is_used_by_others(&speakers.id).unwrap();
        assert!(is_free, "Steam's speakers are in use");

        let stop = Arc::new(AtomicBool::new(false));
        let player = thread::spawn({
            let stop = stop.clone();
            move || {
                let _com = Com::start();
                let mut playback = Playback::open(&speakers.id).unwrap();
                playback.start().unwrap();
                let mut at = 0usize;
                while !stop.load(Relaxed) {
                    let block: Vec<f32> = (at..at + 480)
                        .flat_map(|frame| {
                            let sample =
                                0.25 * (frame as f32 / SAMPLE_RATE as f32 * 440.0 * TAU).sin();
                            [sample, sample]
                        })
                        .collect();
                    at += playback.write(&block).unwrap();
                    thread::sleep(Duration::from_millis(5));
                }
            }
        });

        let mut capture = AppCapture::open(std::process::id()).unwrap();
        capture.start().unwrap();
        let (mut loudest, mut frames) = (0.0f32, 0);
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(2) {
            let _ = Event::wait_any(&[capture.ready()], Some(100));
            capture
                .read(|sound| {
                    frames += sound.len() / CHANNELS;
                    loudest = sound.iter().fold(loudest, |most, it| most.max(it.abs()));
                })
                .unwrap();
        }
        stop.store(true, Relaxed);
        player.join().unwrap();
        assert!(frames > SAMPLE_RATE as usize, "only {frames} frames");
        assert!((loudest - 0.25).abs() < 0.02, "the tone was {loudest}");
    }
}
