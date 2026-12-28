use std::sync::Arc;
use std::thread::JoinHandle;

use link::{Event, Wait};

use crate::com::Com;
use crate::stream::Capture;

/// Records from a device without keeping anything. Windows only runs a microphone while some app
/// records from it, so this is what makes its level and spectrum show while nobody else does.
pub struct Listen {
    stop: Arc<Event>,
    thread: Option<JoinHandle<()>>,
}

impl Listen {
    pub fn start(device_id: String) -> std::io::Result<Listen> {
        let stop = Arc::new(Event::new()?);
        let stopped = stop.clone();
        let thread = std::thread::Builder::new()
            .name("listen".into())
            .spawn(move || {
                let _com = Com::start();
                let Ok(mut capture) = Capture::open(&device_id) else {
                    return;
                };
                if capture.start().is_err() {
                    return;
                }
                loop {
                    match Event::wait_any(&[&stopped, capture.ready()], None) {
                        Ok(Wait::Set(1)) if capture.read(|_| {}).is_ok() => {}
                        _ => return,
                    }
                }
            })?;
        Ok(Listen {
            stop,
            thread: Some(thread),
        })
    }

    /// Whether the device gave no sound, or stopped giving any.
    pub fn has_ended(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }
}

impl Drop for Listen {
    fn drop(&mut self) {
        self.stop.set();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
