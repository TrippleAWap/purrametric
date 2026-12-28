//! The few Windows calls behind shared memory and events.

use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::os::windows::io::AsRawHandle;
use std::ptr::NonNull;

use windows::Win32::Foundation::{
    CloseHandle, E_ACCESSDENIED, HANDLE, HLOCAL, INVALID_HANDLE_VALUE, LocalFree, WAIT_OBJECT_0,
    WAIT_TIMEOUT,
};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP, FILE_MAP_READ, FILE_MAP_WRITE, FlushViewOfFile,
    MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, OpenFileMappingW, PAGE_READONLY, PAGE_READWRITE,
    UnmapViewOfFile,
};
use windows::Win32::System::SystemServices::MAXIMUM_WAIT_OBJECTS;
use windows::Win32::System::Threading::{
    CREATE_EVENT, CreateEventExW, CreateEventW, EVENT_MODIFY_STATE, INFINITE,
    SYNCHRONIZATION_SYNCHRONIZE, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
};
use windows::core::{HSTRING, w};

/// Full access for the system, administrators and the account the audio engine runs as; reading
/// and writing for whoever is signed in at this PC. The label lets ordinary processes write to
/// what the audio engine made.
const SHARED_WITH_USER: windows::core::PCWSTR =
    w!("D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;LS)(A;;GRGWGX;;;IU)S:(ML;;NW;;;ME)");

pub(crate) struct Handle(HANDLE);

// SAFETY: kernel handles can be used from any thread.
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle is owned and closed once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

struct Security {
    attributes: SECURITY_ATTRIBUTES,
}

impl Security {
    fn shared_with_user() -> windows::core::Result<Security> {
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        // SAFETY: the text is a valid null-terminated string and the descriptor is freed on drop.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                SHARED_WITH_USER,
                SDDL_REVISION_1,
                &mut descriptor,
                None,
            )?;
        }
        Ok(Security {
            attributes: SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: descriptor.0,
                bInheritHandle: false.into(),
            },
        })
    }
}

impl Drop for Security {
    fn drop(&mut self) {
        // SAFETY: ConvertStringSecurityDescriptor... allocates with LocalAlloc.
        unsafe { LocalFree(Some(HLOCAL(self.attributes.lpSecurityDescriptor))) };
    }
}

/// Types that are fine to find in memory another process writes to.
///
/// # Safety
/// Every bit pattern, including zeros, must be valid, and all of it must be atomics.
pub(crate) unsafe trait Shared {}

/// Shared memory seen as a `T`.
pub(crate) struct Mapping<T: Shared> {
    view: NonNull<T>,
    _section: Handle,
}

// SAFETY: `T` is made of atomics only, see `Shared`.
unsafe impl<T: Shared> Send for Mapping<T> {}
unsafe impl<T: Shared> Sync for Mapping<T> {}

impl<T: Shared> Mapping<T> {
    /// The memory with this name, made if nobody has yet.
    pub fn create(name: &str) -> io::Result<Mapping<T>> {
        let security = Security::shared_with_user()?;
        let size = size_of::<T>() as u64;
        // SAFETY: plain call with valid pointers; the section is backed by the page file.
        let section = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                Some(&security.attributes),
                PAGE_READWRITE,
                (size >> 32) as u32,
                size as u32,
                &HSTRING::from(name),
            )
        };
        match section {
            Ok(section) => Mapping::map(Handle(section), FILE_MAP_READ | FILE_MAP_WRITE),
            // Creating asks for every right, which only the system gets on what is there already.
            Err(error) if error.code() == E_ACCESSDENIED => Mapping::open(name),
            Err(error) => Err(error.into()),
        }
    }

    pub fn open(name: &str) -> io::Result<Mapping<T>> {
        let access = FILE_MAP_READ | FILE_MAP_WRITE;
        // SAFETY: plain call with a valid name.
        let section = unsafe { OpenFileMappingW(access.0, false, &HSTRING::from(name))? };
        Mapping::map(Handle(section), access)
    }

    /// Whether any process holds memory with this name.
    pub fn exists(name: &str) -> bool {
        // SAFETY: plain call with a valid name.
        let section = unsafe { OpenFileMappingW(FILE_MAP_READ.0, false, &HSTRING::from(name)) };
        section.map(Handle).is_ok()
    }

    /// Maps a file that is at least as long as `T`.
    pub fn of_file(file: &File, writable: bool) -> io::Result<Mapping<T>> {
        if file.metadata()?.len() < size_of::<T>() as u64 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let (protection, access) = if writable {
            (PAGE_READWRITE, FILE_MAP_READ | FILE_MAP_WRITE)
        } else {
            (PAGE_READONLY, FILE_MAP_READ)
        };
        // SAFETY: the file handle is valid for the call, and the section keeps the file open.
        let section = unsafe {
            CreateFileMappingW(HANDLE(file.as_raw_handle()), None, protection, 0, 0, None)?
        };
        Mapping::map(Handle(section), access)
    }

    fn map(section: Handle, access: FILE_MAP) -> io::Result<Mapping<T>> {
        // SAFETY: Windows refuses a view longer than the section, so all of `T` is backed.
        let view = unsafe { MapViewOfFile(section.0, access, 0, 0, size_of::<T>()) };
        let view = NonNull::new(view.Value.cast()).ok_or_else(io::Error::last_os_error)?;
        Ok(Mapping {
            view,
            _section: section,
        })
    }

    pub fn save(&self) -> io::Result<()> {
        // SAFETY: the view is mapped for as long as `self` lives.
        unsafe { FlushViewOfFile(self.view.as_ptr() as *const c_void, size_of::<T>()) }
            .map_err(io::Error::from)
    }
}

impl<T: Shared> std::ops::Deref for Mapping<T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: page-aligned, long enough (see `map`), and valid for any content (see `Shared`).
        unsafe { self.view.as_ref() }
    }
}

impl<T: Shared> Drop for Mapping<T> {
    fn drop(&mut self) {
        let address = MEMORY_MAPPED_VIEW_ADDRESS {
            Value: self.view.as_ptr().cast(),
        };
        // SAFETY: this view was mapped by `map` and nothing borrows it any more.
        let _ = unsafe { UnmapViewOfFile(address) };
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait {
    /// The event at this position was set.
    Set(usize),
    TimedOut,
}

/// Wakes one waiting thread, in this or another process.
pub struct Event(Handle);

impl Event {
    /// An event only this process knows.
    pub fn new() -> io::Result<Event> {
        // SAFETY: plain call without pointers.
        Ok(Event(Handle(unsafe {
            CreateEventW(None, false, false, None)?
        })))
    }

    /// The event with this name, made if nobody has yet.
    pub fn named(name: &str) -> io::Result<Event> {
        let security = Security::shared_with_user()?;
        // SAFETY: plain call with valid pointers.
        Ok(Event(Handle(unsafe {
            CreateEventExW(
                Some(&security.attributes),
                &HSTRING::from(name),
                CREATE_EVENT(0),
                (EVENT_MODIFY_STATE | SYNCHRONIZATION_SYNCHRONIZE).0,
            )?
        })))
    }

    pub fn set(&self) {
        // SAFETY: the handle is valid; this can't fail for an event opened for writing.
        let _ = unsafe { SetEvent(self.0.0) };
    }

    pub fn wait(&self, timeout_ms: u32) -> bool {
        // SAFETY: the handle is valid.
        unsafe { WaitForSingleObject(self.0.0, timeout_ms) == WAIT_OBJECT_0 }
    }

    /// Waits until one of up to 64 events is set, or for ever without a timeout. Audio threads do
    /// this all the time, so it doesn't allocate.
    pub fn wait_any(events: &[&Event], timeout_ms: Option<u32>) -> io::Result<Wait> {
        let mut handles = [HANDLE::default(); MAXIMUM_WAIT_OBJECTS as usize];
        let handles = &mut handles[..events.len()];
        for (handle, event) in handles.iter_mut().zip(events) {
            *handle = event.0.0;
        }
        // SAFETY: all handles are valid for the call.
        let result =
            unsafe { WaitForMultipleObjects(handles, false, timeout_ms.unwrap_or(INFINITE)) };
        if result == WAIT_TIMEOUT {
            return Ok(Wait::TimedOut);
        }
        let index = result.0.wrapping_sub(WAIT_OBJECT_0.0) as usize;
        if index < handles.len() {
            Ok(Wait::Set(index))
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub fn raw(&self) -> HANDLE {
        self.0.0
    }
}
