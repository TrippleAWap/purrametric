//! The way of the sounds from the threads that decode them to the one that plays them.

use std::sync::Arc;
use std::sync::atomic::Ordering::{AcqRel, Acquire, Relaxed, Release};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64};
use std::time::{Duration, Instant};

/// More than [`crate::player::MOST_AT_ONCE`], so sounds that fade out don't keep new ones waiting.
const SEATS: usize = 10;
/// Two thirds of a second at 48 kHz, which even a very busy PC takes to fill again.
pub(crate) const RING: usize = 32_768;
/// Without a block for this long nobody listens. Much shorter than the ring lasts, or a listener
/// that went away would hold up the others.
const AWAKE: Duration = Duration::from_millis(150);
const FADE_SECONDS: f32 = 0.005;

const FREE: u64 = 0;
/// More is coming.
const PLAYING: u64 = 1;
/// Everything has come, and the rest of it still has to be heard.
const ENDING: u64 = 2;
/// Fades out, and what is left is thrown away.
const CUT: u64 = 3;
const PHASE: u64 = 3;

/// The place of one sound.
struct Seat {
    /// One of the above. The other bits count who had this seat, so a sound that is through with it
    /// can't change anything for the next one.
    state: AtomicU64,
    /// Frames ever put in and taken out. The first is only changed by the thread that decodes, the
    /// second only by the one that plays.
    written: AtomicU64,
    read: AtomicU64,
}

/// What a sound shows to get back to its seat.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Ticket {
    seat: usize,
    visit: u64,
}

/// Where sounds go to: a microphone, or somebody's ears.
pub struct Feed {
    seats: [Seat; SEATS],
    /// One ring after the other. A frame is the bits of its left and right sample, so it can't be
    /// seen half written.
    frames: Box<[AtomicU64]>,
    sample_rate: AtomicU32,
    /// The bits of an `f32`.
    gain: AtomicU32,
    started: Instant,
    /// Until when somebody surely listens, in milliseconds since `started`.
    awake_until: AtomicU64,
    has_mixer: AtomicBool,
}

impl Feed {
    /// `sample_rate` counts until a [`Mixer`] says otherwise.
    pub fn new(sample_rate: u32) -> Feed {
        let frames = Box::<[AtomicU64]>::new_zeroed_slice(SEATS * RING);
        Feed {
            seats: std::array::from_fn(|_| Seat {
                state: AtomicU64::new(FREE),
                written: AtomicU64::new(0),
                read: AtomicU64::new(0),
            }),
            // SAFETY: zeros are valid for these. Windows only finds memory for the parts that get
            // used, and writing the zeros here would use them all.
            frames: unsafe { frames.assume_init() },
            sample_rate: AtomicU32::new(sample_rate),
            gain: AtomicU32::new(1.0f32.to_bits()),
            started: Instant::now(),
            awake_until: AtomicU64::new(0),
            has_mixer: AtomicBool::new(false),
        }
    }

    pub fn set_gain(&self, gain: f32) {
        self.gain.store(gain.to_bits(), Relaxed);
    }

    /// Lets sounds wait for a listener that is about to start.
    pub fn expect_listener(&self, within: Duration) {
        self.awake_until.fetch_max(self.now_ms(within), Relaxed);
    }

    /// The listener is gone, so nothing has to wait for it.
    pub fn give_up(&self) {
        self.awake_until.store(0, Relaxed);
    }

    /// Whether anything still has to be heard here.
    pub fn is_idle(&self) -> bool {
        (self.seats.iter()).all(|seat| seat.state.load(Acquire) & PHASE == FREE)
    }

    pub(crate) fn is_awake(&self) -> bool {
        self.now_ms(Duration::ZERO) < self.awake_until.load(Relaxed)
    }

    pub(crate) fn sample_rate(&self) -> u32 {
        self.sample_rate.load(Relaxed)
    }

    fn now_ms(&self, later: Duration) -> u64 {
        (self.started.elapsed() + later).as_millis() as u64
    }

    pub(crate) fn sit_down(&self) -> Option<Ticket> {
        self.seats.iter().enumerate().find_map(|(index, seat)| {
            let state = seat.state.load(Acquire);
            let visit = (state | PHASE).wrapping_add(1);
            let is_ours = state & PHASE == FREE
                && (seat.state)
                    .compare_exchange(state, visit | PLAYING, AcqRel, Relaxed)
                    .is_ok();
            is_ours.then_some(Ticket { seat: index, visit })
        })
    }

    /// Puts in as many frames as there is room for, and says how many that were.
    pub(crate) fn write(&self, ticket: Ticket, frames: &[[f32; 2]]) -> usize {
        let seat = &self.seats[ticket.seat];
        let written = seat.written.load(Relaxed);
        let waiting = written.wrapping_sub(seat.read.load(Acquire)) as usize;
        let count = frames.len().min(RING - waiting);
        let ring = self.ring(ticket.seat);
        for (i, [left, right]) in frames[..count].iter().enumerate() {
            let bits = u64::from(left.to_bits()) << 32 | u64::from(right.to_bits());
            ring[(written as usize).wrapping_add(i) % RING].store(bits, Relaxed);
        }
        (seat.written).store(written.wrapping_add(count as u64), Release);
        count
    }

    /// Frames that were put in and not yet heard.
    pub(crate) fn waiting(&self, ticket: Ticket) -> usize {
        let seat = &self.seats[ticket.seat];
        let read = seat.read.load(Acquire);
        seat.written.load(Relaxed).wrapping_sub(read) as usize
    }

    /// Nothing more comes. What is there is still played.
    pub(crate) fn end(&self, ticket: Ticket) {
        self.change(ticket, PLAYING, ENDING);
    }

    pub(crate) fn cut(&self, ticket: Ticket) {
        self.change(ticket, PLAYING, CUT);
        self.change(ticket, ENDING, CUT);
    }

    fn change(&self, ticket: Ticket, from: u64, to: u64) {
        let (from, to) = (ticket.visit | from, ticket.visit | to);
        let state = &self.seats[ticket.seat].state;
        let _ = state.compare_exchange(from, to, AcqRel, Relaxed);
    }

    /// Whether all of it was heard.
    pub(crate) fn is_through(&self, ticket: Ticket) -> bool {
        let state = self.seats[ticket.seat].state.load(Acquire);
        state & !PHASE != ticket.visit || state & PHASE == FREE
    }

    fn ring(&self, seat: usize) -> &[AtomicU64] {
        &self.frames[seat * RING..][..RING]
    }
}

/// The end of a [`Feed`] for the thread with the sound.
pub struct Mixer {
    feed: Arc<Feed>,
    gain: f32,
    /// How loud each sound still is, while it fades out.
    fades: [f32; SEATS],
}

impl Mixer {
    pub fn new(feed: Arc<Feed>) -> Mixer {
        Mixer {
            gain: f32::from_bits(feed.gain.load(Relaxed)),
            feed,
            fades: [1.0; SEATS],
        }
    }

    /// Adds what plays at the moment. With `is_mono` both sides get the same, for microphones of
    /// which only one counts. While another thread still does this, nothing is added.
    pub fn mix(&mut self, left: &mut [f32], right: &mut [f32], sample_rate: u32, is_mono: bool) {
        let feed = &*self.feed;
        if feed.has_mixer.swap(true, Acquire) {
            return;
        }
        let was_asleep = !feed.is_awake();
        let is_new_rate = feed.sample_rate.swap(sample_rate, Relaxed) != sample_rate;
        if was_asleep || is_new_rate {
            feed.skip_waiting();
        }
        feed.expect_listener(AWAKE);

        let frames = left.len().min(right.len());
        let (left, right) = (&mut left[..frames], &mut right[..frames]);
        let step = 1.0 / (FADE_SECONDS * sample_rate as f32);
        let goal = f32::from_bits(feed.gain.load(Relaxed));
        let gain_at = |i: usize| {
            let most = step * (i + 1) as f32;
            self.gain + (goal - self.gain).clamp(-most, most)
        };
        let mut has_sound = false;
        for (index, seat) in feed.seats.iter().enumerate() {
            let state = seat.state.load(Acquire);
            let phase = state & PHASE;
            if phase == FREE {
                continue;
            }
            let read = seat.read.load(Relaxed);
            let waiting = seat.written.load(Acquire).wrapping_sub(read);
            let count = waiting.min(frames as u64) as usize;
            let ring = feed.ring(index);
            let fade = &mut self.fades[index];
            for i in 0..count {
                if phase == CUT {
                    *fade -= step;
                    if *fade <= 0.0 {
                        break;
                    }
                }
                let bits = ring[(read as usize).wrapping_add(i) % RING].load(Relaxed);
                let gain = gain_at(i) * *fade;
                let mut l = f32::from_bits((bits >> 32) as u32) * gain;
                let mut r = f32::from_bits(bits as u32) * gain;
                if is_mono {
                    l = (l + r) * 0.5;
                    r = l;
                }
                left[i] += l;
                right[i] += r;
            }
            has_sound |= count > 0;
            let is_over = match phase {
                CUT => *fade <= 0.0 || count as u64 == waiting,
                ENDING => count as u64 == waiting,
                _ => false,
            };
            let taken = if is_over { waiting } else { count as u64 };
            seat.read.store(read.wrapping_add(taken), Release);
            if is_over {
                *fade = 1.0;
                feed.free(seat, state);
            }
        }
        self.gain = gain_at(frames.saturating_sub(1));
        if has_sound {
            for sample in left.iter_mut().chain(right) {
                *sample = sample.clamp(-1.0, 1.0);
            }
        }
        feed.has_mixer.store(false, Release);
    }
}

impl Feed {
    /// Throws away what is too old to be heard, or was made for another sample rate. Only for the
    /// one thread that is the mixer at the moment.
    fn skip_waiting(&self) {
        for seat in &self.seats {
            let state = seat.state.load(Acquire);
            seat.read.store(seat.written.load(Acquire), Release);
            if matches!(state & PHASE, ENDING | CUT) {
                self.free(seat, state);
            }
        }
    }

    /// Fails when the sound was cut in this very moment, and then the next block does it.
    fn free(&self, seat: &Seat, state: u64) {
        let _ = (seat.state).compare_exchange(state, state & !PHASE, AcqRel, Relaxed);
    }
}
