use std::fs::{self, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use std::sync::atomic::{AtomicU32, fence};

use chain::filter::MAX_BANDS;
use chain::{Band, FilterKind, NoiseMethod, Pitch, Side, Slope};
use dsp::Sound;
use windows::Win32::Storage::FileSystem::{FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE};

use crate::memory::{Mapping, Shared};

/// Changes with the meaning of any field below. Files of another version are ignored.
pub(crate) const VERSION: u32 = 2;

const NOISE: u32 = 1;
const GATE: u32 = 1 << 1;
const PLUGINS: u32 = 1 << 2;
/// DLLs from before there was a choice don't look at this and always use the light method.
const LIGHT: u32 = 1 << 3;
const PITCH: u32 = 1 << 4;
/// DLLs from before there was a soundboard don't look at this. They get its sounds too, but not
/// while the microphone brings no sound at all.
const SOUNDBOARD: u32 = 1 << 5;

const HEAD: usize = 5;
const BAND: usize = 7;
const WORDS: usize = HEAD + MAX_BANDS * BAND;

#[repr(C)]
struct Layout {
    version: AtomicU32,
    /// Odd while somebody writes, and different after every change.
    sequence: AtomicU32,
    words: [AtomicU32; WORDS],
}

// SAFETY: only atomics, which are valid with any bits.
unsafe impl Shared for Layout {}

/// What to do with a device's sound, as the audio engine reads it.
pub struct SettingsFile {
    memory: Mapping<Layout>,
}

impl SettingsFile {
    pub fn folder() -> PathBuf {
        chain::store::shared_folder().join("devices")
    }

    pub fn path(device_key: &str) -> PathBuf {
        SettingsFile::folder().join(format!("{device_key}.sound"))
    }

    /// For the audio engine: reads what is there.
    pub fn open(device_key: &str) -> io::Result<SettingsFile> {
        let file = OpenOptions::new()
            .read(true)
            .share_mode(everything_shared())
            .open(SettingsFile::path(device_key))?;
        let memory = Mapping::of_file(&file, false)?;
        Ok(SettingsFile { memory })
    }

    /// For the app: creates the file when needed.
    pub fn open_or_create(device_key: &str) -> io::Result<SettingsFile> {
        fs::create_dir_all(SettingsFile::folder())?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(everything_shared())
            .open(SettingsFile::path(device_key))?;
        let size = size_of::<Layout>() as u64;
        if file.metadata()?.len() < size {
            file.set_len(size)?;
        }
        let memory: Mapping<Layout> = Mapping::of_file(&file, true)?;
        Ok(SettingsFile { memory })
    }

    /// Only one process may write at a time. The app makes sure of that by running once.
    pub fn write(&self, sound: &Sound) {
        let layout = &*self.memory;
        let writing = layout.sequence.load(Relaxed) | 1;
        layout.sequence.store(writing, Relaxed);
        fence(Release);
        for (word, value) in layout.words.iter().zip(encode(sound)) {
            word.store(value, Relaxed);
        }
        layout.version.store(VERSION, Relaxed);
        layout.sequence.store(writing.wrapping_add(1), Release);
    }

    /// Makes sure the last change survives a power cut.
    pub fn save(&self) -> io::Result<()> {
        self.memory.save()
    }

    /// Changes with every write, so a reader can skip [`SettingsFile::read`] while it stays.
    pub fn sequence(&self) -> u32 {
        self.memory.sequence.load(Acquire)
    }

    /// `None` while it is being written; the next try will do.
    pub fn read(&self) -> Option<Sound> {
        let layout = &*self.memory;
        let before = layout.sequence.load(Acquire);
        if before % 2 == 1 || layout.version.load(Relaxed) != VERSION {
            return None;
        }
        let words = std::array::from_fn(|i| layout.words[i].load(Relaxed));
        fence(Acquire);
        (layout.sequence.load(Relaxed) == before).then(|| decode(&words))
    }
}

fn everything_shared() -> u32 {
    (FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE).0
}

fn encode(sound: &Sound) -> [u32; WORDS] {
    let mut words = [0; WORDS];
    let flag = |is_set: bool, bit: u32| if is_set { bit } else { 0 };
    words[0] = flag(sound.noise.is_some(), NOISE)
        | flag(sound.gate, GATE)
        | flag(sound.plugins, PLUGINS)
        | flag(sound.method == NoiseMethod::Light, LIGHT)
        | flag(sound.pitch.is_some(), PITCH)
        | flag(sound.soundboard, SOUNDBOARD);
    words[1] = sound.bands().len() as u32;
    words[2] = sound.preamp.to_bits();
    words[3] = sound.noise.unwrap_or_default().to_bits();
    words[4] = sound.pitch.unwrap_or_default().to_bits();
    let (places, _) = words[HEAD..].as_chunks_mut::<BAND>();
    for (place, band) in places.iter_mut().zip(sound.bands()) {
        *place = [
            band.kind as u32,
            band.slope as u32,
            band.side as u32,
            u32::from(band.enabled),
            band.freq.to_bits(),
            band.gain.to_bits(),
            band.q.to_bits(),
        ];
    }
    words
}

/// Any user of this PC can write to the file, so whatever makes no sense becomes harmless here.
fn decode(words: &[u32; WORDS]) -> Sound {
    let number = |bits: u32, low: f32, high: f32| {
        let value = f32::from_bits(bits);
        if value.is_finite() {
            value.clamp(low, high)
        } else {
            0.0
        }
    };
    let mut bands = [Band::default(); MAX_BANDS];
    let count = (words[1] as usize).min(MAX_BANDS);
    let (places, _) = words[HEAD..].as_chunks::<BAND>();
    for (band, from) in bands[..count].iter_mut().zip(places) {
        let kind = FilterKind::from_index(from[0]);
        *band = Band {
            kind: kind.unwrap_or(FilterKind::Bell),
            slope: Slope::from_index(from[1]).unwrap_or_default(),
            side: Side::from_index(from[2]).unwrap_or_default(),
            enabled: from[3] == 1 && kind.is_some(),
            freq: f32::from_bits(from[4]),
            gain: f32::from_bits(from[5]),
            q: f32::from_bits(from[6]),
        }
        .sanitized();
    }
    let has = |bit: u32| words[0] & bit != 0;
    Sound::new(
        has(NOISE).then(|| number(words[3], 0.0, 1.0)),
        has(GATE),
        number(words[2], -96.0, 30.0),
        has(PLUGINS),
        &bands[..count],
    )
    .with_method(if has(LIGHT) {
        NoiseMethod::Light
    } else {
        NoiseMethod::Clear
    })
    .with_pitch(has(PITCH).then(|| number(words[4], -Pitch::MAX_SEMITONES, Pitch::MAX_SEMITONES)))
    .with_soundboard(has(SOUNDBOARD))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_come_back_as_written() {
        let bands: Vec<Band> = FilterKind::ALL
            .iter()
            .enumerate()
            .map(|(i, kind)| {
                Band::new(*kind, 100.0 * (i + 1) as f32, -3.5, 0.9)
                    .with_slope(Slope::ALL[i % Slope::ALL.len()])
            })
            .collect();
        for method in NoiseMethod::ALL {
            let sound = Sound::new(Some(0.75), true, -4.5, true, &bands).with_method(method);
            assert_eq!(decode(&encode(&sound)), sound);
            let shifted = sound.with_pitch(Some(-3.5));
            assert_eq!(decode(&encode(&shifted)), shifted);
            let with_sounds = Sound::new(None, false, 0.0, false, &bands).with_soundboard(true);
            assert_eq!(decode(&encode(&with_sounds)), with_sounds);
        }
    }

    #[test]
    fn garbage_decodes_to_something_harmless() {
        for fill in [u32::MAX, 0x7fc0_0000, 12_345] {
            let sound = decode(&[fill; WORDS]);
            assert!(sound.preamp.is_finite());
            assert!(
                sound
                    .pitch
                    .is_none_or(|semitones| semitones.abs() <= Pitch::MAX_SEMITONES)
            );
            assert!(sound.bands().iter().all(|b| *b == b.sanitized()));
        }
    }
}
