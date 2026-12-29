//! The PC's audio devices: which there are, when that changes, and sound from and to them.

mod adapter;
mod app_capture;
mod apps;
mod cables;
mod com;
mod list;
mod listen;
mod priority;
mod sessions;
pub mod stream;
mod watch;

pub use app_capture::AppCapture;
pub use apps::{RunningApp, process_ids_of, running_apps};
pub use cables::{Cable, cables};
pub use com::Com;
pub use list::{Device, Kind, default_device, flow_of, is_active, is_default_output, list};
pub use listen::Listen;
pub use priority::AudioPriority;
pub use sessions::{Users, is_used_by_others};
pub use watch::Watch;
