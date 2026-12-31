//! Plays sound files into sound that is already running, such as a microphone's.
//!
//! Each file is decoded by a thread of its own while it plays, a moment ahead of where it is heard.
//! So it starts at once, and a long one takes no more memory than a short one. The thread with the
//! sound only adds up what is ready: it never waits, allocates or reads files.

mod feed;
mod file;
mod live;
mod peaks;
mod player;
mod speakers;
mod windows_file;

pub use feed::{Feed, Mixer};
pub use file::{EXTENSIONS, SoundFile, is_supported};
pub use live::Live;
pub use peaks::Peaks;
pub use player::{Clip, News, Player};
pub use speakers::Speakers;
