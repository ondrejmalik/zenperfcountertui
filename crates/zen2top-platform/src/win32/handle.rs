//! Ownership of ordinary, closeable Win32 handles.

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};

/// A uniquely owned Win32 handle. The underlying `OwnedHandle` calls
/// `CloseHandle` on drop, including during unwinding.
#[derive(Debug)]
pub struct SafeHandle(OwnedHandle);

impl SafeHandle {
    /// Takes ownership of a handle returned by a Win32 API.
    /// Null and `INVALID_HANDLE_VALUE` are rejected without closing them.
    ///
    /// # Safety
    /// A non-sentinel handle must be uniquely owned by the caller, live, and
    /// closeable with `CloseHandle`. Do not pass pseudo or borrowed handles,
    /// or handles requiring another closing API (such as registry keys).
    // SAFETY: The caller must uphold the ownership contract above.
    pub unsafe fn from_raw_owned(raw: RawHandle) -> Option<Self> {
        if raw.is_null() || raw as isize == -1 {
            return None;
        }
        // SAFETY: The caller guarantees unique ownership and CloseHandle compatibility.
        Some(Self(unsafe { OwnedHandle::from_raw_handle(raw) }))
    }
}

impl AsRawHandle for SafeHandle {
    fn as_raw_handle(&self) -> RawHandle {
        self.0.as_raw_handle()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        ffi::c_void,
        io, ptr,
        time::{SystemTime, UNIX_EPOCH},
    };

    // SAFETY: These signatures match the kernel32 event APIs.
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateEventW(
            attributes: *const c_void,
            manual_reset: i32,
            initial_state: i32,
            name: *const u16,
        ) -> RawHandle;
        fn OpenEventW(access: u32, inherit: i32, name: *const u16) -> RawHandle;
    }

    #[test]
    fn rejects_invalid_handles() {
        // SAFETY: Both values are explicitly rejected without ownership or closing.
        unsafe {
            assert!(SafeHandle::from_raw_owned(ptr::null_mut()).is_none());
            assert!(SafeHandle::from_raw_owned(-1isize as RawHandle).is_none());
        }
    }

    #[test]
    fn drop_releases_event_object() {
        let name: Vec<u16> = format!(
            "Local\\zen2top-handle-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        )
        .encode_utf16()
        .chain([0])
        .collect();
        // SAFETY: The name is NUL-terminated; null attributes request defaults.
        let raw = unsafe { CreateEventW(ptr::null(), 0, 0, name.as_ptr()) };
        // SAFETY: CreateEventW returns an owned CloseHandle-compatible handle or null.
        let event = unsafe { SafeHandle::from_raw_owned(raw) }.expect("create event");
        // SAFETY: The name is NUL-terminated and SYNCHRONIZE is a valid event access right.
        let raw = unsafe { OpenEventW(0x0010_0000, 0, name.as_ptr()) };
        // SAFETY: OpenEventW returns a separately owned handle or null.
        let second = unsafe { SafeHandle::from_raw_owned(raw) }.expect("open live event");
        drop(second);
        drop(event);
        // SAFETY: The name remains valid. No handles to the event should remain.
        let raw = unsafe { OpenEventW(0x0010_0000, 0, name.as_ptr()) };
        let error = io::Error::last_os_error();
        // SAFETY: If unexpectedly successful, still close the new owned handle.
        assert!(unsafe { SafeHandle::from_raw_owned(raw) }.is_none());
        assert_eq!(error.raw_os_error(), Some(2)); // ERROR_FILE_NOT_FOUND
    }
}
