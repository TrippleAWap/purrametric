//! Reads the files that Windows itself can decode, such as M4A, and the sound of videos.

use std::ffi::c_void;
use std::path::Path;
use std::ptr::null_mut;
use std::sync::OnceLock;

use devices::Com;
use windows::Win32::Media::MediaFoundation::{
    IMFMediaType, IMFSourceReader, MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_NUM_CHANNELS,
    MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_SOURCE_READER_ALL_STREAMS,
    MF_SOURCE_READER_FIRST_AUDIO_STREAM, MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED,
    MF_SOURCE_READERF_ENDOFSTREAM, MF_VERSION, MFAudioFormat_PCM, MFMediaType_Audio,
    MFSTARTUP_LITE,
};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::core::{HRESULT, HSTRING, Interface, PCWSTR, Result, s, w};

const AUDIO: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
const ALL: u32 = MF_SOURCE_READER_ALL_STREAMS.0 as u32;
/// Every decoder of Windows can give this.
const BITS: u32 = 16;

type Startup = unsafe extern "system" fn(u32, u32) -> HRESULT;
type CreateMediaType = unsafe extern "system" fn(*mut *mut c_void) -> HRESULT;
type CreateReader = unsafe extern "system" fn(PCWSTR, *mut c_void, *mut *mut c_void) -> HRESULT;

#[derive(Clone, Copy)]
struct MediaFoundation {
    create_media_type: CreateMediaType,
    create_reader: CreateReader,
}

impl MediaFoundation {
    /// Looked up while running, because Windows N comes without it and wouldn't start a program
    /// that is linked to it. Stays loaded until the program ends.
    fn get() -> Option<MediaFoundation> {
        static LOADED: OnceLock<Option<MediaFoundation>> = OnceLock::new();
        *LOADED.get_or_init(|| {
            // SAFETY: these DLLs are part of Windows, are never unloaded, and their functions have
            // the types that Windows documents.
            unsafe {
                let load = |name| LoadLibraryExW(name, None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok();
                let platform = load(w!("mfplat.dll"))?;
                let readers = load(w!("mfreadwrite.dll"))?;
                let startup = GetProcAddress(platform, s!("MFStartup"))?;
                let create_media_type = GetProcAddress(platform, s!("MFCreateMediaType"))?;
                let create_reader = GetProcAddress(readers, s!("MFCreateSourceReaderFromURL"))?;
                let startup: Startup = std::mem::transmute(startup);
                let create_media_type: CreateMediaType = std::mem::transmute(create_media_type);
                let create_reader: CreateReader = std::mem::transmute(create_reader);
                startup(MF_VERSION, MFSTARTUP_LITE).ok().ok()?;
                Some(MediaFoundation {
                    create_media_type,
                    create_reader,
                })
            }
        })
    }
}

pub struct WindowsFile {
    reader: IMFSourceReader,
    pub sample_rate: u32,
    pub channels: usize,
    /// Read ahead, because some files only tell their real rate with the first piece.
    first: Vec<f32>,
    /// Has to go last.
    _com: Com,
}

impl WindowsFile {
    /// `None` when Windows can't play it, or there is no sound inside.
    pub fn open(path: &Path) -> Option<WindowsFile> {
        let com = Com::start();
        let reader = open_reader(MediaFoundation::get()?, path).ok()?;
        let mut first = Vec::new();
        while first.is_empty() {
            read_piece(&reader, &mut first).ok()??;
        }
        let (sample_rate, channels) = shape(&reader).ok()?;
        Some(WindowsFile {
            reader,
            sample_rate,
            channels,
            first,
            _com: com,
        })
    }

    /// Adds the next piece of sound. False at the end, and where it can't be read on.
    pub fn decode(&mut self, to: &mut Vec<f32>) -> bool {
        if !self.first.is_empty() {
            to.append(&mut self.first);
            return true;
        }
        let Ok(Some(flags)) = read_piece(&self.reader, to) else {
            return false;
        };
        let has_changed = flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0;
        !has_changed
            || shape(&self.reader).is_ok_and(|shape| shape == (self.sample_rate, self.channels))
    }
}

fn open_reader(windows: MediaFoundation, path: &Path) -> Result<IMFSourceReader> {
    // SAFETY: the functions were looked up by name. Each gives an object that is ours to release
    // when it succeeds, and all pointers are valid for the calls.
    unsafe {
        let mut reader = null_mut();
        let path = HSTRING::from(path);
        (windows.create_reader)(PCWSTR(path.as_ptr()), null_mut(), &mut reader).ok()?;
        let reader = IMFSourceReader::from_raw(reader);
        // Pictures are never decoded.
        reader.SetStreamSelection(ALL, false)?;
        reader.SetStreamSelection(AUDIO, true)?;

        let mut wanted = null_mut();
        (windows.create_media_type)(&mut wanted).ok()?;
        let wanted = IMFMediaType::from_raw(wanted);
        wanted.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        wanted.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
        wanted.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, BITS)?;
        reader.SetCurrentMediaType(AUDIO, None, &wanted)?;
        Ok(reader)
    }
}

/// The sample rate and the number of channels.
fn shape(reader: &IMFSourceReader) -> Result<(u32, usize)> {
    // SAFETY: plain calls.
    unsafe {
        let current = reader.GetCurrentMediaType(AUDIO)?;
        let rate = current.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)?;
        let channels = current.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)?;
        Ok((rate, channels as usize))
    }
}

/// Adds the next piece, which may be empty, and gives its flags. `None` at the end.
fn read_piece(reader: &IMFSourceReader, to: &mut Vec<f32>) -> Result<Option<u32>> {
    let (mut flags, mut sample) = (0, None);
    // SAFETY: the places for the answers are valid for the call.
    unsafe { reader.ReadSample(AUDIO, 0, None, Some(&mut flags), None, Some(&mut sample))? };
    if let Some(sample) = sample {
        // SAFETY: the bytes are there from `Lock` until `Unlock`, and only read in between.
        unsafe {
            let buffer = sample.ConvertToContiguousBuffer()?;
            let (mut bytes, mut length) = (null_mut(), 0);
            buffer.Lock(&mut bytes, None, Some(&mut length))?;
            if length > 0 {
                let bytes = std::slice::from_raw_parts(bytes, length as usize);
                let samples = bytes.as_chunks().0.iter().copied();
                to.extend(samples.map(|it| f32::from(i16::from_le_bytes(it)) / 32_768.0));
            }
            buffer.Unlock()?;
        }
    }
    let has_ended = flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0;
    Ok((!has_ended || !to.is_empty()).then_some(flags))
}
