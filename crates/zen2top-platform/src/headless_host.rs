//! Host process lookup and output path validation for the headless CLI.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use anyhow::Context;

/// Finds a running process by numeric PID or executable name.
#[cfg(not(windows))]
pub fn find_target(_target: &str) -> anyhow::Result<Option<(String, u32)>> {
    anyhow::bail!("Process lookup requires Windows.")
}

#[cfg(windows)]
pub use windows::{attach_target, find_target, wait_for_target_exit, TargetProcess};

#[cfg(not(windows))]
pub struct TargetProcess {
    pub name: String,
    pub pid: u32,
}

#[cfg(not(windows))]
impl TargetProcess {
    pub fn wait_for_exit(&self, _duration: std::time::Duration) -> anyhow::Result<bool> {
        anyhow::bail!("Process monitoring requires Windows.")
    }
}

#[cfg(not(windows))]
pub fn attach_target(_target: &str) -> anyhow::Result<Option<TargetProcess>> {
    anyhow::bail!("Process lookup requires Windows.")
}

#[cfg(not(windows))]
pub fn wait_for_target_exit(_pid: u32, _duration: std::time::Duration) -> anyhow::Result<bool> {
    anyhow::bail!("Process monitoring requires Windows.")
}

/// Checks whether two output paths name the same file without creating either.
pub fn outputs_alias(first: &Path, second: &Path) -> anyhow::Result<bool> {
    let first = output_identity(first).with_context(|| format!("inspect {}", first.display()))?;
    let second =
        output_identity(second).with_context(|| format!("inspect {}", second.display()))?;
    match (first, second) {
        (OutputIdentity::Existing(first), OutputIdentity::Existing(second)) => Ok(first == second),
        (OutputIdentity::Missing(first), OutputIdentity::Missing(second)) => {
            same_missing_path(&first, &second)
        }
        _ => Ok(false),
    }
}

enum OutputIdentity {
    Existing(FileIdentity),
    Missing(PathBuf),
}

fn output_identity(path: &Path) -> io::Result<OutputIdentity> {
    match file_identity(path) {
        Ok(id) => Ok(OutputIdentity::Existing(id)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(OutputIdentity::Missing(
            resolve_output_path(&std::path::absolute(path)?)?,
        )),
        Err(error) => Err(error),
    }
}

fn resolve_output_path(path: &Path) -> io::Result<PathBuf> {
    match fs::canonicalize(path) {
        Ok(path) => Ok(path),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            match fs::symlink_metadata(path) {
                // An existing entry with an unresolved destination cannot be compared safely.
                Ok(_) => return Err(error),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
            let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
                return Err(error);
            };
            Ok(resolve_output_path(parent)?.join(name))
        }
        Err(error) => Err(error),
    }
}

#[cfg(unix)]
type FileIdentity = (u64, u64);

#[cfg(unix)]
fn file_identity(path: &Path) -> io::Result<FileIdentity> {
    use std::os::unix::fs::MetadataExt;

    let metadata = fs::metadata(path)?;
    Ok((metadata.dev(), metadata.ino()))
}

#[cfg(not(any(unix, windows)))]
type FileIdentity = PathBuf;

#[cfg(not(any(unix, windows)))]
fn file_identity(path: &Path) -> io::Result<FileIdentity> {
    fs::canonicalize(path)
}

#[cfg(not(windows))]
fn same_missing_path(first: &Path, second: &Path) -> anyhow::Result<bool> {
    Ok(first == second)
}

#[cfg(windows)]
use windows::{file_identity, same_missing_path, FileIdentity};

#[cfg(windows)]
mod windows {
    use std::{
        ffi::c_void,
        fs::OpenOptions,
        io,
        mem::size_of,
        os::windows::{
            ffi::OsStrExt,
            fs::OpenOptionsExt,
            io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle},
        },
        path::Path,
    };

    const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    const ERROR_NO_MORE_FILES: i32 = 18;
    const FILE_READ_ATTRIBUTES: u32 = 0x80;
    const FILE_ID_INFO_CLASS: i32 = 18;
    const CSTR_EQUAL: i32 = 2;
    const SYNCHRONIZE: u32 = 0x0010_0000;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const ERROR_INVALID_PARAMETER: i32 = 87;
    const WAIT_OBJECT_0: u32 = 0;
    const WAIT_TIMEOUT: u32 = 258;

    // SAFETY: These kernel32 declarations match the Windows ABI and SDK layouts below.
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateToolhelp32Snapshot(flags: u32, process_id: u32) -> RawHandle;
        fn Process32FirstW(snapshot: RawHandle, entry: *mut ProcessEntry) -> i32;
        fn Process32NextW(snapshot: RawHandle, entry: *mut ProcessEntry) -> i32;
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> RawHandle;
        fn QueryFullProcessImageNameW(
            process: RawHandle,
            flags: u32,
            name: *mut u16,
            size: *mut u32,
        ) -> i32;
        fn WaitForSingleObject(handle: RawHandle, milliseconds: u32) -> u32;
        fn GetFileInformationByHandleEx(
            file: RawHandle,
            info_class: i32,
            info: *mut c_void,
            size: u32,
        ) -> i32;
        fn CompareStringOrdinal(
            first: *const u16,
            first_len: i32,
            second: *const u16,
            second_len: i32,
            ignore_case: i32,
        ) -> i32;
    }

    #[repr(C)]
    struct ProcessEntry {
        size: u32,
        usage: u32,
        pid: u32,
        default_heap: usize,
        module_id: u32,
        threads: u32,
        parent_pid: u32,
        priority: i32,
        flags: u32,
        exe_file: [u16; 260],
    }

    impl ProcessEntry {
        fn new() -> Self {
            Self {
                size: size_of::<Self>() as u32,
                usage: 0,
                pid: 0,
                default_heap: 0,
                module_id: 0,
                threads: 0,
                parent_pid: 0,
                priority: 0,
                flags: 0,
                exe_file: [0; 260],
            }
        }
    }

    /// Identity and a live handle to the same process, retained for the capture window.
    pub struct TargetProcess {
        pub name: String,
        pub pid: u32,
        process: OwnedHandle,
    }

    impl TargetProcess {
        pub fn wait_for_exit(&self, duration: std::time::Duration) -> anyhow::Result<bool> {
            wait_for_exit(&self.process, duration)
        }
    }

    /// Acquires the handle and verifies the executable identity on that handle.
    pub fn attach_target(target: &str) -> anyhow::Result<Option<TargetProcess>> {
        use anyhow::Context;

        lookup_process(target).with_context(|| format!("look up Windows process {target}"))
    }

    /// Finds a process name and PID. For capture, use attach_target to retain its identity.
    pub fn find_target(target: &str) -> anyhow::Result<Option<(String, u32)>> {
        Ok(attach_target(target)?.map(|process| (process.name, process.pid)))
    }

    pub fn wait_for_target_exit(pid: u32, duration: std::time::Duration) -> anyhow::Result<bool> {
        match open_target(pid)? {
            Some(process) => process.wait_for_exit(duration),
            None => Ok(true),
        }
    }

    fn open_target(pid: u32) -> io::Result<Option<TargetProcess>> {
        // SAFETY: These rights permit observation and waiting, without modifying the process.
        let raw = unsafe { OpenProcess(SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if raw.is_null() {
            let error = io::Error::last_os_error();
            return if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER) {
                Ok(None)
            } else {
                Err(error)
            };
        }
        // SAFETY: OpenProcess returned an owned non-null handle.
        let process = unsafe { OwnedHandle::from_raw_handle(raw) };
        if exited(&process)? {
            return Ok(None);
        }
        let mut image = vec![0u16; 32768];
        let mut length = image.len() as u32;
        // SAFETY: The handle is live; length describes the writable UTF-16 buffer.
        if unsafe {
            QueryFullProcessImageNameW(process.as_raw_handle(), 0, image.as_mut_ptr(), &mut length)
        } == 0
        {
            let error = io::Error::last_os_error();
            return if exited(&process)? {
                Ok(None)
            } else {
                Err(error)
            };
        }
        let full_name = &image[..length as usize];
        let name = full_name
            .rsplit(|&unit| unit == b'\\' as u16 || unit == b'/' as u16)
            .next()
            .unwrap_or(full_name);
        if exited(&process)? {
            return Ok(None);
        }
        Ok(Some(TargetProcess {
            name: String::from_utf16_lossy(name),
            pid,
            process,
        }))
    }

    fn exited(process: &OwnedHandle) -> io::Result<bool> {
        // SAFETY: The live process handle has SYNCHRONIZE access.
        match unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            _ => Err(io::Error::last_os_error()),
        }
    }

    fn wait_for_exit(process: &OwnedHandle, duration: std::time::Duration) -> anyhow::Result<bool> {
        use anyhow::Context;
        let started = std::time::Instant::now();
        loop {
            let remaining = duration.saturating_sub(started.elapsed());
            let milliseconds = remaining.as_millis().min(u128::from(u32::MAX - 1)) as u32;
            // SAFETY: The process handle is live and has SYNCHRONIZE access.
            match unsafe { WaitForSingleObject(process.as_raw_handle(), milliseconds) } {
                WAIT_OBJECT_0 => return Ok(true),
                WAIT_TIMEOUT
                    if remaining <= std::time::Duration::from_millis(u64::from(milliseconds)) =>
                {
                    return Ok(false)
                }
                WAIT_TIMEOUT => {
                    if started.elapsed() >= duration {
                        return Ok(false);
                    }
                }
                _ => return Err(io::Error::last_os_error()).context("wait for target exit"),
            }
        }
    }

    fn lookup_process(target: &str) -> io::Result<Option<TargetProcess>> {
        if let Ok(pid) = target.parse::<u32>() {
            return open_target(pid);
        }
        let target_name: Vec<_> = target.encode_utf16().collect();
        // SAFETY: TH32CS_SNAPPROCESS requests a read-only process snapshot and ignores the PID.
        let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if raw as isize == -1 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: The successful call returned a new handle that must be closed once.
        let snapshot = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut entry = ProcessEntry::new();
        // SAFETY: The snapshot is live and entry has the required size and writable layout.
        let mut found = unsafe { Process32FirstW(snapshot.as_raw_handle(), &mut entry) };
        while found != 0 {
            let end = entry
                .exe_file
                .iter()
                .position(|&unit| unit == 0)
                .unwrap_or(entry.exe_file.len());
            let name = &entry.exe_file[..end];
            if eq_windows_name(name, &target_name)? {
                // Snapshot entries can outlive the process or PID. Verify the name
                // against the handle we will actually wait on before accepting it.
                if let Some(process) = open_target(entry.pid)? {
                    let opened_name: Vec<_> = process.name.encode_utf16().collect();
                    if eq_windows_name(&opened_name, &target_name)? {
                        return Ok(Some(process));
                    }
                }
            }
            // SAFETY: The live snapshot and initialized entry are reused for the next result.
            found = unsafe { Process32NextW(snapshot.as_raw_handle(), &mut entry) };
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_NO_MORE_FILES) {
            Ok(None)
        } else {
            Err(error)
        }
    }

    #[repr(C)]
    #[derive(PartialEq, Eq)]
    pub(super) struct FileIdentity {
        volume_serial: u64,
        file_id: [u8; 16],
    }

    pub(super) fn file_identity(path: &Path) -> io::Result<FileIdentity> {
        let file = OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .open(path)?;
        let mut info = FileIdentity {
            volume_serial: 0,
            file_id: [0; 16],
        };
        // SAFETY: The handle is borrowed from a live file and info is a writable FILE_ID_INFO.
        let found = unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FILE_ID_INFO_CLASS,
                (&mut info as *mut FileIdentity).cast(),
                size_of::<FileIdentity>() as u32,
            )
        };
        if found == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(info)
    }

    pub(super) fn same_missing_path(first: &Path, second: &Path) -> anyhow::Result<bool> {
        let first: Vec<_> = first.as_os_str().encode_wide().collect();
        let second: Vec<_> = second.as_os_str().encode_wide().collect();
        Ok(eq_windows_name(&first, &second)?)
    }

    fn eq_windows_name(first: &[u16], second: &[u16]) -> io::Result<bool> {
        if first.len() != second.len() || first.is_empty() {
            return Ok(first == second);
        }
        let len = i32::try_from(first.len()).map_err(io::Error::other)?;
        // SAFETY: Both slices contain len readable UTF-16 code units.
        let result = unsafe { CompareStringOrdinal(first.as_ptr(), len, second.as_ptr(), len, 1) };
        if result == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(result == CSTR_EQUAL)
    }
}
