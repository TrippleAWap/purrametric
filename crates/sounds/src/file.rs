//! Reads sound files piece by piece.

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use opus_pure::{MAX_PACKET_SAMPLES, OggOpusReader, OggPacket, OpusDecoder, Trim};

use crate::windows_file::WindowsFile;

/// What files that can be played end with. Windows decodes those of the second line, and of videos
/// only the sound is played.
pub const EXTENSIONS: [&str; 24] = [
    "mp3", "wav", "ogg", "oga", "opus", "flac", //
    "m4a", "m4b", "aac", "adts", "wma", "ac3", "mp2", "amr", "mka", "mp4", "m4v", "mov", "3gp",
    "wmv", "asf", "avi", "mkv", "webm",
];

const UNPLAYABLE: &str =
    "The file is damaged, has no sound, or is of an unusual kind. Converting it to MP3 may help.";
const EMPTY: &str = "There is no sound in this file.";

/// About a fortieth of a second at the usual rates.
const FRAMES_AT_ONCE: usize = 1152;
/// Opus has no rate of its own. This is the best one it can be decoded at.
const OPUS_RATE: u32 = 48_000;
const SANE_RATES: std::ops::RangeInclusive<u32> = 4_000..=384_000;

type Source = BufReader<File>;

enum Decoder {
    Wav(hound::WavReader<Source>),
    Flac(claxon::FlacReader<Source>, Vec<i32>),
    Ogg(Box<lewton::inside_ogg::OggStreamReader<Source>>),
    Opus(Box<Opus>),
    Mp3(Box<nanomp3::Reader<Source, f32>>),
    Windows(WindowsFile),
}

struct Opus {
    reader: OggOpusReader<Source>,
    packet: OggPacket,
    decoder: OpusDecoder,
    /// Leaves out what the encoder added at the start and the end.
    trim: Trim,
}

/// A sound file being read from its start to its end.
pub struct SoundFile {
    decoder: Decoder,
    sample_rate: u32,
    channels: usize,
    /// Interleaved, with all channels the file has.
    decoded: Vec<f32>,
}

/// Whether a file looks like one that can be played, going by its name.
pub fn is_supported(path: &Path) -> bool {
    let extension = path.extension().unwrap_or_default().to_string_lossy();
    (EXTENSIONS.iter()).any(|known| extension.eq_ignore_ascii_case(known))
}

impl SoundFile {
    /// Goes by what is in the file, since many are named wrong. The error is for people to read.
    pub fn open(path: &Path) -> Result<SoundFile, String> {
        let unreadable = |error: std::io::Error| match error.kind() {
            std::io::ErrorKind::NotFound => "The file isn't there any more.".to_owned(),
            _ => format!("The file couldn't be read: {error}"),
        };
        let mut source = BufReader::new(File::open(path).map_err(unreadable)?);
        let mut start = Vec::new();
        (source.by_ref().take(64).read_to_end(&mut start)).map_err(unreadable)?;
        source.seek(SeekFrom::Start(0)).map_err(unreadable)?;

        if start.is_empty() {
            return Err(EMPTY.into());
        }
        let by_windows = || {
            let file = WindowsFile::open(path)?;
            let (rate, channels) = (file.sample_rate, file.channels);
            Some((Decoder::Windows(file), rate, channels))
        };
        let opened = open_as(&start, source, path).or_else(by_windows);
        let (decoder, sample_rate, channels) = opened.ok_or(UNPLAYABLE)?;
        if channels == 0 || !SANE_RATES.contains(&sample_rate) {
            return Err(UNPLAYABLE.into());
        }
        Ok(SoundFile {
            decoder,
            sample_rate,
            channels,
            decoded: Vec::new(),
        })
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Replaces `frames` with the next few of the file, in stereo. False at its end.
    pub fn read(&mut self, frames: &mut Vec<[f32; 2]>) -> bool {
        frames.clear();
        while frames.is_empty() {
            self.decoded.clear();
            if !self.decoder.decode(self.channels, &mut self.decoded) {
                return false;
            }
            let decoded = self.decoded.chunks_exact(self.channels);
            frames.extend(decoded.map(|frame| {
                let stereo = match *frame {
                    [only] => [only; 2],
                    [left, right] => [left, right],
                    // Each kind of file has its surround channels in another order, and voices are
                    // in the middle one, so all of them go to both sides.
                    _ => [(frame.iter().sum::<f32>() * 0.5).clamp(-1.0, 1.0); 2],
                };
                stereo.map(|it| if it.is_finite() { it } else { 0.0 })
            }));
        }
        true
    }
}

/// `None` for files that only Windows may know.
fn open_as(start: &[u8], source: Source, path: &Path) -> Option<(Decoder, u32, usize)> {
    if start.starts_with(b"RIFF") {
        let reader = hound::WavReader::new(source).ok()?;
        let spec = reader.spec();
        if spec.sample_format == hound::SampleFormat::Float && spec.bits_per_sample != 32 {
            return None;
        }
        let channels = spec.channels.into();
        return Some((Decoder::Wav(reader), spec.sample_rate, channels));
    }
    if start.starts_with(b"fLaC") {
        let reader = claxon::FlacReader::new(source).ok()?;
        let info = reader.streaminfo();
        let decoder = Decoder::Flac(reader, Vec::new());
        return Some((decoder, info.sample_rate, info.channels as usize));
    }
    if start.starts_with(b"OggS") {
        if start.windows(8).any(|bytes| bytes == b"OpusHead") {
            let reader = OggOpusReader::new(source).ok()?;
            let head = reader.head();
            let channels = head.channel_count.into();
            let opus = Opus {
                decoder: head.decoder(OPUS_RATE as i32).ok()?,
                trim: Trim::new(head, OPUS_RATE as i32, channels).ok()?,
                packet: OggPacket::default(),
                reader,
            };
            return Some((Decoder::Opus(Box::new(opus)), OPUS_RATE, channels));
        }
        let reader = lewton::inside_ogg::OggStreamReader::new(source).ok()?;
        let head = &reader.ident_hdr;
        let (rate, channels) = (head.audio_sample_rate, head.audio_channels.into());
        return Some((Decoder::Ogg(Box::new(reader)), rate, channels));
    }
    // An MP3 has no beginning of its own, and its decoder finds something like sound in anything.
    let is_mp3 = start.starts_with(b"ID3")
        // AAC files begin nearly the same, but with zeros for the layer.
        || matches!(start, [0xff, second, ..] if second & 0xe0 == 0xe0 && second & 0x06 != 0)
        || (path.extension()).is_some_and(|extension| extension.eq_ignore_ascii_case("mp3"));
    if !is_mp3 || start.get(4..8) == Some(b"ftyp") {
        return None;
    }
    // Finding out how long it is would mean reading all of it first.
    let options = nanomp3::Options::default().skip_scan(true);
    let reader = nanomp3::Reader::with_options(source, options).ok()?;
    let channels = reader.channels()? as usize;
    let rate = reader.sample_rate();
    Some((Decoder::Mp3(Box::new(reader)), rate, channels))
}

impl Decoder {
    /// Adds the next piece of sound. False at the end, and where a damaged file can't be read on.
    fn decode(&mut self, channels: usize, to: &mut Vec<f32>) -> bool {
        match self {
            Decoder::Wav(reader) => {
                let most = FRAMES_AT_ONCE * channels;
                let spec = reader.spec();
                if spec.sample_format == hound::SampleFormat::Float {
                    let samples = reader.samples::<f32>().take(most);
                    to.extend(samples.map_while(Result::ok));
                } else {
                    let scale = full_scale(spec.bits_per_sample.into());
                    let samples = reader.samples::<i32>().take(most);
                    let samples = samples.map_while(Result::ok);
                    to.extend(samples.map(|sample| sample as f32 * scale));
                }
                !to.is_empty()
            }
            Decoder::Flac(reader, buffer) => {
                let scale = full_scale(reader.streaminfo().bits_per_sample);
                let buffer = std::mem::take(buffer);
                let Ok(Some(block)) = reader.blocks().read_next_or_eof(buffer) else {
                    return false;
                };
                if block.channels() as usize != channels {
                    return false;
                }
                for at in 0..block.duration() {
                    let frame = (0..block.channels()).map(|channel| block.sample(channel, at));
                    to.extend(frame.map(|sample| sample as f32 * scale));
                }
                let Decoder::Flac(_, buffer) = self else {
                    unreachable!("it was one a moment ago");
                };
                *buffer = block.into_buffer();
                true
            }
            Decoder::Ogg(reader) => {
                type Planes = Vec<Vec<f32>>;
                let Ok(Some(planes)) = reader.read_dec_packet_generic::<Planes>() else {
                    return false;
                };
                if planes.len() != channels {
                    return false;
                }
                let frames = planes.iter().map(Vec::len).min().unwrap_or(0);
                to.extend((0..frames).flat_map(|at| planes.iter().map(move |plane| plane[at])));
                true
            }
            Decoder::Opus(opus) => {
                let Ok(true) = opus.reader.read_packet_into(&mut opus.packet) else {
                    return false;
                };
                to.resize(MAX_PACKET_SAMPLES * channels, 0.0);
                let data = &opus.packet.data;
                let Ok(count) = opus.decoder.decode(data, MAX_PACKET_SAMPLES, to) else {
                    to.clear();
                    return false;
                };
                let kept = opus.trim.keep_range(&opus.packet, count * channels);
                to.truncate(kept.end);
                to.drain(..kept.start);
                true
            }
            Decoder::Mp3(reader) => {
                to.resize(FRAMES_AT_ONCE * channels, 0.0);
                let count = reader.read(to).unwrap_or(0);
                to.truncate(count);
                count > 0
            }
            Decoder::Windows(file) => file.decode(to),
        }
    }
}

/// What turns whole numbers with this many bits into -1 to 1.
fn full_scale(bits: u32) -> f32 {
    1.0 / 2f32.powi(bits as i32 - 1)
}
