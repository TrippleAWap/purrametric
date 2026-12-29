//! The soundboard of one device: plays files into the microphone's sound, and to the user.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering::{Acquire, Release};

use chain::message::{Report, SoundboardSettings};
use devices::stream::SAMPLE_RATE;
use sounds::{Clip, Feed, Mixer, News, Player, Speakers};

use crate::pipe;
use crate::rack::RackAudio;

/// The soundboard as the thread that has the requests sees it.
pub struct Board {
    player: Player,
    audio: BoardAudio,
    ears: Option<Speakers>,
    /// Has the event that wakes whoever has the microphone's sound.
    plugins: RackAudio,
}

impl Board {
    pub fn new(plugins: RackAudio) -> Board {
        Board {
            player: Player::new(|news| {
                let _ = pipe::send(&match news {
                    News::Started(sound) => Report::SoundStarted { sound },
                    News::Ended(sound) => Report::SoundEnded { sound },
                    News::Failed(sound, reason) => Report::SoundFailed { sound, reason },
                });
            }),
            audio: BoardAudio::default(),
            ears: None,
            plugins,
        }
    }

    pub fn audio(&self) -> BoardAudio {
        self.audio.clone()
    }

    /// Turns it off when `settings` is `None`.
    pub fn set(&mut self, microphone: &str, settings: Option<SoundboardSettings>) {
        let is_listening = settings.is_some_and(|settings| settings.listen);
        if !is_listening {
            self.ears = None;
        } else if self.ears.is_none() {
            self.ears = Speakers::open(Some(microphone))
                .inspect_err(|error| eprintln!("The sounds can't be played here: {error}"))
                .ok();
        }
        match settings {
            Some(settings) => {
                self.audio.feed.set_gain(settings.gain);
                if let Some(ears) = &self.ears {
                    ears.feed().set_gain(settings.gain);
                }
            }
            None => self.player.stop_all(),
        }
        if self.audio.is_on.swap(settings.is_some(), Release) != settings.is_some() {
            self.plugins.changed().set();
        }
    }

    pub fn press(&mut self, sound: &str, path: &Path, clip: Clip) {
        if !self.audio.is_on() {
            return;
        }
        let mut feeds = vec![self.audio.feed.clone()];
        if let Some(ears) = &self.ears {
            ears.expect_sound();
            feeds.push(ears.feed().clone());
        }
        self.player.press(sound, path, clip, &feeds);
    }

    /// Also changes it while it plays.
    pub fn set_sound_gain(&mut self, sound: &str, gain: f32) {
        self.player.set_gain(sound, gain);
    }

    pub fn stop_all(&mut self) {
        self.player.stop_all();
    }
}

/// The soundboard as the thread with the microphone's sound sees it.
pub struct BoardAudio {
    feed: Arc<Feed>,
    is_on: Arc<AtomicBool>,
    mixer: Mixer,
}

impl Default for BoardAudio {
    fn default() -> Self {
        BoardAudio::of(Arc::new(Feed::new(SAMPLE_RATE)), Arc::default())
    }
}

impl Clone for BoardAudio {
    fn clone(&self) -> Self {
        BoardAudio::of(self.feed.clone(), self.is_on.clone())
    }
}

impl BoardAudio {
    fn of(feed: Arc<Feed>, is_on: Arc<AtomicBool>) -> BoardAudio {
        BoardAudio {
            mixer: Mixer::new(feed.clone()),
            feed,
            is_on,
        }
    }

    pub fn is_on(&self) -> bool {
        self.is_on.load(Acquire)
    }

    /// Adds the sounds that play. Never waits. With `is_mono` only one side counts, so both sides
    /// of the sounds go there.
    pub fn mix(&mut self, left: &mut [f32], right: &mut [f32], sample_rate: u32, is_mono: bool) {
        // Not only while it is on, so that the last sounds fade out.
        self.mixer.mix(left, right, sample_rate, is_mono);
    }
}
