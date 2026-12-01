//! Read-only verification of the process token's lock-memory privilege.

use super::handle::SafeHandle;
use std::{
    ffi::c_void,
    io,
    mem::size_of,
    os::windows::io::{AsRawHandle, RawHandle},
    ptr,
};

const TOKEN_QUERY: u32 = 0x0008;
const TOKEN_PRIVILEGES: i32 = 3;
const ERROR_INSUFFICIENT_BUFFER: i32 = 122;
const SE_PRIVILEGE_ENABLED: u32 = 0x0000_0002;
const SE_PRIVILEGE_REMOVED: u32 = 0x0000_0004;

// The Win32 LUID and LUID_AND_ATTRIBUTES layouts consist of 32-bit words,
// aligned to four bytes, with no pointer-sized fields or padding.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Luid {
    low: u32,
    high: i32,
}

// SAFETY: These signatures match the advapi32 ABI and Win32 LUID layout.
#[link(name = "advapi32")]
unsafe extern "system" {
    fn OpenProcessToken(process: RawHandle, access: u32, token: *mut RawHandle) -> i32;
    fn GetTokenInformation(
        token: RawHandle,
        class: i32,
        information: *mut c_void,
        length: u32,
        returned: *mut u32,
    ) -> i32;
    fn LookupPrivilegeValueW(system: *const u16, name: *const u16, luid: *mut Luid) -> i32;
}

/// Presence and current enabled state in the process's primary token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrivilegeState {
    Enabled,
    Disabled,
    Absent,
}

/// Verify SeLockMemoryPrivilege in an existing process's primary token.
/// The process handle must permit PROCESS_QUERY_LIMITED_INFORMATION.
/// Opens the token with TOKEN_QUERY only; never adjusts or enables privileges.
/// Access denial and other query failures are returned as OS errors, distinct
/// from a successfully verified absent or disabled privilege.
pub fn lock_memory_privilege(process: &SafeHandle) -> io::Result<PrivilegeState> {
    let mut raw = ptr::null_mut();
    // SAFETY: The process handle remains live and raw is writable. TOKEN_QUERY
    // requests read-only access to the primary token.
    if unsafe { OpenProcessToken(process.as_raw_handle(), TOKEN_QUERY, &mut raw) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: A successful OpenProcessToken returns an owned, closeable handle.
    let token = unsafe { SafeHandle::from_raw_owned(raw) }
        .ok_or_else(|| io::Error::other("OpenProcessToken returned an invalid handle"))?;

    let name: Vec<u16> = "SeLockMemoryPrivilege".encode_utf16().chain([0]).collect();
    let mut luid = Luid { low: 0, high: 0 };
    // SAFETY: The name is NUL-terminated, null selects the local system,
    // and luid is writable with the correct ABI layout.
    if unsafe { LookupPrivilegeValueW(ptr::null(), name.as_ptr(), &mut luid) } == 0 {
        return Err(io::Error::last_os_error());
    }
    token_privilege(&token, luid)
}

fn token_privilege(token: &SafeHandle, luid: Luid) -> io::Result<PrivilegeState> {
    let mut needed = 0;
    // SAFETY: A null buffer of length zero is the documented size query.
    // The token is live and needed is writable.
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TOKEN_PRIVILEGES,
            ptr::null_mut(),
            0,
            &mut needed,
        )
    } != 0
    {
        return Err(io::Error::other("unexpected successful token size query"));
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER) {
        return Err(error);
    }

    // Privileges may change between calls. Bound retries rather than looping
    // indefinitely on a concurrent token adjustment.
    for _ in 0..3 {
        if needed < size_of::<u32>() as u32 {
            return Err(invalid_token_data());
        }
        let words = (needed as usize).div_ceil(size_of::<u32>());
        let mut buffer = Vec::<u32>::new();
        buffer.try_reserve_exact(words).map_err(io::Error::other)?;
        buffer.resize(words, 0);
        let mut returned = 0;
        // SAFETY: u32 storage is aligned for TOKEN_PRIVILEGES and has at least
        // needed writable bytes. The borrowed token and returned are valid.
        if unsafe {
            GetTokenInformation(
                token.as_raw_handle(),
                TOKEN_PRIVILEGES,
                buffer.as_mut_ptr().cast(),
                needed,
                &mut returned,
            )
        } != 0
        {
            if returned > needed || returned as usize % size_of::<u32>() != 0 {
                return Err(invalid_token_data());
            }
            return parse_privileges(&buffer[..returned as usize / size_of::<u32>()], luid);
        }

        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER) || returned <= needed {
            return Err(error);
        }
        needed = returned;
    }
    Err(io::Error::from_raw_os_error(ERROR_INSUFFICIENT_BUFFER))
}

fn invalid_token_data() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid TOKEN_PRIVILEGES length",
    )
}

fn parse_privileges(words: &[u32], luid: Luid) -> io::Result<PrivilegeState> {
    // TOKEN_PRIVILEGES: DWORD count followed by count LUID_AND_ATTRIBUTES
    // entries, each containing low, high, and attribute DWORDs.
    let (&count, entries) = words.split_first().ok_or_else(invalid_token_data)?;
    if count as usize > entries.len() / 3 {
        return Err(invalid_token_data());
    }
    for entry in entries.chunks_exact(3).take(count as usize) {
        if entry[0] == luid.low && entry[1] == luid.high as u32 {
            return Ok(if entry[2] & SE_PRIVILEGE_REMOVED != 0 {
                PrivilegeState::Absent
            } else if entry[2] & SE_PRIVILEGE_ENABLED != 0 {
                PrivilegeState::Enabled
            } else {
                PrivilegeState::Disabled
            });
        }
    }
    Ok(PrivilegeState::Absent)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win32::process::{open_process, ProcessAccess, ProcessOpen};

    const TARGET: Luid = Luid { low: 4, high: 0 };

    // SAFETY: This declaration matches the kernel32 OpenProcess ABI.
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> RawHandle;
    }

    #[test]
    fn distinguishes_privilege_states_and_matches_full_luid() {
        assert_eq!(
            parse_privileges(&[2, 4, 1, 2, 4, 0, 3], TARGET).unwrap(),
            PrivilegeState::Enabled
        );
        assert_eq!(
            parse_privileges(&[1, 4, 0, 1], TARGET).unwrap(),
            PrivilegeState::Disabled
        );
        assert_eq!(
            parse_privileges(&[1, 4, 0, 0], TARGET).unwrap(),
            PrivilegeState::Disabled
        );
        assert_eq!(
            parse_privileges(&[1, 4, 0, 4], TARGET).unwrap(),
            PrivilegeState::Absent
        );
        assert_eq!(
            parse_privileges(&[1, 4, 1, 2], TARGET).unwrap(),
            PrivilegeState::Absent
        );
        assert_eq!(
            parse_privileges(&[0], TARGET).unwrap(),
            PrivilegeState::Absent
        );
    }

    #[test]
    fn rejects_truncated_or_overstated_privilege_data() {
        for words in [&[][..], &[1, 4, 0], &[2, 4, 0, 2], &[u32::MAX]] {
            assert_eq!(
                parse_privileges(words, TARGET).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
    }

    #[test]
    fn queries_current_process_token_without_adjusting_privileges() {
        let ProcessOpen::Opened(process) =
            open_process(std::process::id(), ProcessAccess::Query).unwrap()
        else {
            panic!("cannot open current process");
        };
        // Any of the three states is valid depending on the test account's
        // policy. The query itself must succeed with query-only access.
        let _state = lock_memory_privilege(&process).unwrap();
    }

    #[test]
    fn access_denial_is_not_reported_as_absent() {
        const SYNCHRONIZE: u32 = 0x0010_0000;
        // SAFETY: The PID is current and the access mask omits query rights.
        let raw = unsafe { OpenProcess(SYNCHRONIZE, 0, std::process::id()) };
        // SAFETY: OpenProcess returns an owned process handle or null.
        let process = unsafe { SafeHandle::from_raw_owned(raw) }.expect("synchronize-only handle");
        assert_eq!(
            lock_memory_privilege(&process).unwrap_err().raw_os_error(),
            Some(5) // ERROR_ACCESS_DENIED
        );
    }
}
