//! Sound that keeps coming, such as what another program plays.

use std::sync::Arc;
use std::time::Duration;

use crate::feed::Feed;
use crate::player::Way;

/// Taken from the listener's clock when a sound starts, and again whenever it runs dry. Covers
/// blocks that come a little late without a gap.
const CUSHION: Duration = Duration::from_millis(20);
/// Two clocks never run quite alike. When more than this waits the newest block is dropped, so the
/// sound never falls further behind.
const MOST_BEHIND: Duration = Duration::from_millis(60);

/// Puts sound into a feed as it comes, and never waits for room. Fades out when dropped.
pub struct Live {
    way: Way,
    gain: f32,
    /// Where the last block ended, so a new gain comes in without a click.
    heard_gain: f32,
}

impl Live {
    /// `sample_rate` is the rate of the frames that will be pushed.
    pub fn new(feed: Arc<Feed>, sample_rate: u32) -> Live {
        Live {
            way: Way::new(feed, sample_rate),
            gain: 1.0,
            heard_gain: 1.0,
        }
    }

    /// What the sound is multiplied with.
    pub fn set_gain(&mut self, gain: f32) {
        self.gain = gain;
    }

    pub fn push(&mut self, frames: &[[f32; 2]]) {
        self.way.prepare(frames);
        if self.way.ready.is_empty() {
            return;
        }
        let rate = self.way.feed.sample_rate();
        let frames_in = |time: Duration| (time.as_secs_f64() * f64::from(rate)) as usize;
        let waiting = (self.way.ticket).map_or(0, |ticket| self.way.feed.waiting(ticket));
        if waiting + self.way.ready.len() > frames_in(MOST_BEHIND) {
            return;
        }
        self.apply_gain();
        if waiting == 0 {
            let silence = std::iter::repeat_n([0.0; 2], frames_in(CUSHION));
            self.way.ready.splice(..0, silence);
        }
        // Whatever finds no room is dropped with the next block.
        self.way.pass_on();
    }

    fn apply_gain(&mut self) {
        let ready = &mut self.way.ready;
        let step = (self.gain - self.heard_gain) / ready.len() as f32;
        for (index, frame) in ready.iter_mut().enumerate() {
            let gain = self.heard_gain + step * (index + 1) as f32;
            *frame = frame.map(|sample| sample * gain);
        }
        self.heard_gain = self.gain;
    }
}
