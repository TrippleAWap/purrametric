use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW,
};
use windows::core::w;

/// Windows lets this thread go first, as it does for everything that must keep up with sound.
pub struct AudioPriority(Option<HANDLE>);

impl AudioPriority {
    pub fn take() -> AudioPriority {
        let mut task = 0;
        // SAFETY: a constant name, and a place for the number.
        AudioPriority(unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task) }.ok())
    }
}

impl Drop for AudioPriority {
    fn drop(&mut self) {
        if let Some(handle) = self.0 {
            // SAFETY: the handle is from this thread.
            let _ = unsafe { AvRevertMmThreadCharacteristics(handle) };
        }
    }
}
