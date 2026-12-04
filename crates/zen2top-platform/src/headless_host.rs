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
pub use windows::{
    attach_target, find_target, resolve_launch_path, spawn_child, wait_for_target_exit,
    TargetProcess,
};

/// Launch a child; affinity is supported only by the Windows host.
#[cfg(not(windows))]
pub fn spawn_child(
    command: &mut std::process::Command,
    affinity: Option<u64>,
) -> anyhow::Result<std::process::Child> {
    anyhow::ensure!(affinity.is_none(), "--affinity requires Windows");
    Ok(command.spawn()?)
}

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

    pub fn is_alive(&self) -> anyhow::Result<bool> {
        self.wait_for_exit(std::time::Duration::ZERO)
            .map(|exited| !exited)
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

/// Resolves the launch input for file identity checks before spawning.
#[cfg(not(windows))]
pub fn resolve_launch_path(program: &Path) -> anyhow::Result<PathBuf> {
    if program.as_os_str().as_encoded_bytes().contains(&b'/') {
        return Ok(program.to_owned());
    }
    let paths = std::env::var_os("PATH").context("resolve launch executable: PATH is unset")?;
    for directory in std::env::split_paths(&paths) {
        let candidate = directory.join(program);
        if let Ok(metadata) = fs::metadata(&candidate) {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if metadata.permissions().mode() & 0o111 == 0 {
                    continue;
                }
            }
            if metadata.is_file() {
                return Ok(candidate);
            }
        }
    }
    anyhow::bail!("launch executable {} not found", program.display())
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
        env,
        ffi::{c_void, OsString},
        fs::{self, OpenOptions},
        io,
        mem::size_of,
        os::windows::{
            ffi::{OsStrExt, OsStringExt},
            fs::OpenOptionsExt,
            io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle},
            process::CommandExt,
        },
        path::{Path, PathBuf},
        process::{Child, Command},
    };

    use anyhow::Context;

    const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    const TH32CS_SNAPTHREAD: u32 = 0x0000_0004;
    const CREATE_SUSPENDED: u32 = 0x0000_0004;
    const THREAD_SUSPEND_RESUME: u32 = 0x0002;
    const THREAD_QUERY_LIMITED_INFORMATION: u32 = 0x0800;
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
        fn GetSystemDirectoryW(buffer: *mut u16, size: u32) -> u32;
        fn GetWindowsDirectoryW(buffer: *mut u16, size: u32) -> u32;
        fn GetCurrentProcess() -> RawHandle;
        fn GetActiveProcessorGroupCount() -> u16;
        fn GetProcessAffinityMask(
            process: RawHandle,
            process_mask: *mut usize,
            system_mask: *mut usize,
        ) -> i32;
        fn SetProcessAffinityMask(process: RawHandle, mask: usize) -> i32;
        fn Thread32First(snapshot: RawHandle, entry: *mut ThreadEntry) -> i32;
        fn Thread32Next(snapshot: RawHandle, entry: *mut ThreadEntry) -> i32;
        fn OpenThread(access: u32, inherit: i32, tid: u32) -> RawHandle;
        fn GetProcessIdOfThread(thread: RawHandle) -> u32;
        fn ResumeThread(thread: RawHandle) -> u32;
    }

    /// Launch with the requested affinity already in effect when the initial
    /// thread executes. Use Command for argument quoting, lookup and stdio.
    pub fn spawn_child(command: &mut Command, affinity: Option<u64>) -> anyhow::Result<Child> {
        let Some(mask) = affinity else {
            return Ok(command.spawn()?);
        };
        let mask = usize::try_from(mask).context("affinity mask exceeds host pointer width")?;
        anyhow::ensure!(mask != 0, "affinity mask must be nonzero");
        // SAFETY: Both functions take no arguments; the process pseudo-handle is
        // borrowed and must not be closed.
        let (groups, current) = unsafe { (GetActiveProcessorGroupCount(), GetCurrentProcess()) };
        anyhow::ensure!(
            groups == 1,
            "--affinity requires a single Windows processor group"
        );
        validate_affinity(current, mask)?;

        let mut child = command.creation_flags(CREATE_SUSPENDED).spawn()?;
        if let Err(error) = apply_and_resume(&child, mask) {
            // A failed setup must never leave a suspended process behind.
            if let Err(kill_error) = child.kill() {
                if !matches!(child.try_wait(), Ok(Some(_))) {
                    return Err(error.context(format!("terminate failed launch: {kill_error}")));
                }
            }
            child.wait().context("reap failed launch")?;
            return Err(error);
        }
        Ok(child)
    }

    fn validate_affinity(process: RawHandle, mask: usize) -> anyhow::Result<()> {
        let mut process_mask = 0;
        let mut system_mask = 0;
        // SAFETY: Caller supplies a live process handle; both outputs are writable.
        if unsafe { GetProcessAffinityMask(process, &mut process_mask, &mut system_mask) } == 0 {
            return Err(io::Error::last_os_error()).context("query processor affinity");
        }
        anyhow::ensure!(
            mask & !system_mask == 0,
            "affinity mask {mask:#x} selects unavailable processors (system mask {system_mask:#x})"
        );
        Ok(())
    }

    fn apply_and_resume(child: &Child, mask: usize) -> anyhow::Result<()> {
        let process = child.as_raw_handle();
        validate_affinity(process, mask)?;
        // SAFETY: The newly spawned child handle has PROCESS_SET_INFORMATION;
        // the nonzero mask is restricted to the single active processor group.
        if unsafe { SetProcessAffinityMask(process, mask) } == 0 {
            return Err(io::Error::last_os_error()).context("set launched child affinity");
        }
        let thread = initial_thread(child.id())?;
        // SAFETY: The handle is owned, identifies the new child's sole thread,
        // and was opened with THREAD_SUSPEND_RESUME.
        let count = unsafe { ResumeThread(thread.as_raw_handle()) };
        if count == u32::MAX {
            return Err(io::Error::last_os_error()).context("resume launched child");
        }
        anyhow::ensure!(
            count == 1,
            "unexpected initial thread suspend count {count}"
        );
        Ok(())
    }

    #[repr(C)]
    struct ThreadEntry {
        size: u32,
        usage: u32,
        tid: u32,
        owner_pid: u32,
        base_priority: i32,
        delta_priority: i32,
        flags: u32,
    }

    fn initial_thread(pid: u32) -> anyhow::Result<OwnedHandle> {
        // Stable std::process::Child does not expose the initial thread handle.
        // CREATE_SUSPENDED guarantees that the primary thread has not run, so
        // require exactly one thread belonging to the retained process.
        // SAFETY: TH32CS_SNAPTHREAD is a read-only system thread snapshot.
        let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
        if raw as isize == -1 {
            return Err(io::Error::last_os_error()).context("snapshot launched child threads");
        }
        // SAFETY: Successful snapshot creation returns an owned handle.
        let snapshot = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut entry = ThreadEntry {
            size: size_of::<ThreadEntry>() as u32,
            usage: 0,
            tid: 0,
            owner_pid: 0,
            base_priority: 0,
            delta_priority: 0,
            flags: 0,
        };
        // SAFETY: The snapshot and correctly sized writable entry remain live.
        let mut found = unsafe { Thread32First(snapshot.as_raw_handle(), &mut entry) };
        let mut tid = None;
        while found != 0 {
            if entry.owner_pid == pid {
                anyhow::ensure!(tid.is_none(), "launched child has multiple initial threads");
                tid = Some(entry.tid);
            }
            entry.size = size_of::<ThreadEntry>() as u32;
            // SAFETY: Reuse the live snapshot and initialized output entry.
            found = unsafe { Thread32Next(snapshot.as_raw_handle(), &mut entry) };
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_NO_MORE_FILES) {
            return Err(error).context("enumerate launched child threads");
        }
        let tid = tid.context("launched child has no initial thread")?;
        // SAFETY: Request only suspend/resume and identity query rights.
        let raw = unsafe {
            OpenThread(
                THREAD_SUSPEND_RESUME | THREAD_QUERY_LIMITED_INFORMATION,
                0,
                tid,
            )
        };
        if raw.is_null() {
            return Err(io::Error::last_os_error()).context("open launched child initial thread");
        }
        // SAFETY: OpenThread returned an owned non-null handle.
        let thread = unsafe { OwnedHandle::from_raw_handle(raw) };
        // SAFETY: The thread handle is live and has query access. The caller
        // retains the child process handle, preventing its PID from being reused.
        let owner_pid = unsafe { GetProcessIdOfThread(thread.as_raw_handle()) };
        anyhow::ensure!(
            owner_pid == pid,
            "initial thread no longer belongs to launched child"
        );
        Ok(thread)
    }

    /// Mirrors std::process::Command's Windows lookup for the inherited environment.
    /// Explicit paths try an appended .exe; bare names search the application and
    /// Windows directories before PATH, adding .exe only if there is no dot.
    pub fn resolve_launch_path(program: &Path) -> anyhow::Result<PathBuf> {
        let bytes = program.as_os_str().as_encoded_bytes();
        if bytes.iter().any(|&byte| byte == b'\\' || byte == b'/') {
            if !bytes[bytes.len().saturating_sub(4)..].eq_ignore_ascii_case(b".exe") {
                let mut candidate = program.as_os_str().to_owned();
                candidate.push(".exe");
                let candidate = PathBuf::from(candidate);
                if launch_candidate_exists(&candidate)? {
                    return Ok(candidate);
                }
            }
            return Ok(program.to_owned());
        }

        let application_dir = env::current_exe()
            .ok()
            .and_then(|path| path.parent().map(Path::to_owned));
        let system_dir = windows_directory(GetSystemDirectoryW);
        let windows_dir = windows_directory(GetWindowsDirectoryW);
        let paths = env::var_os("PATH").unwrap_or_default();
        for directory in [application_dir, system_dir, windows_dir]
            .into_iter()
            .flatten()
            .chain(env::split_paths(&paths).filter(|path| !path.as_os_str().is_empty()))
        {
            let mut candidate = directory.join(program);
            if !bytes.contains(&b'.') {
                candidate.set_extension("exe");
            }
            if launch_candidate_exists(&candidate)? {
                return Ok(candidate);
            }
        }
        anyhow::bail!("launch executable {} not found", program.display())
    }

    fn launch_candidate_exists(path: &Path) -> io::Result<bool> {
        match fs::symlink_metadata(path) {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    // SAFETY: The callback must be GetSystemDirectoryW or GetWindowsDirectoryW,
    // which share the documented buffer and length contract used below.
    fn windows_directory(get: unsafe extern "system" fn(*mut u16, u32) -> u32) -> Option<PathBuf> {
        let mut buffer = vec![0u16; 32768];
        // SAFETY: The buffer has the advertised length and the API writes a UTF-16 path.
        let length = unsafe { get(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
        (length > 0 && length < buffer.len())
            .then(|| PathBuf::from(OsString::from_wide(&buffer[..length])))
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

        pub fn is_alive(&self) -> anyhow::Result<bool> {
            self.wait_for_exit(std::time::Duration::ZERO)
                .map(|exited| !exited)
        }

        pub(crate) fn as_raw_handle(&self) -> RawHandle {
            self.process.as_raw_handle()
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
        if wait_process(&process, 0)? {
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
            return if wait_process(&process, 0)? {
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
        if wait_process(&process, 0)? {
            return Ok(None);
        }
        Ok(Some(TargetProcess {
            name: String::from_utf16_lossy(name),
            pid,
            process,
        }))
    }

    fn wait_process(process: &OwnedHandle, milliseconds: u32) -> io::Result<bool> {
        // SAFETY: The live process handle has SYNCHRONIZE access.
        match unsafe { WaitForSingleObject(process.as_raw_handle(), milliseconds) } {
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
            if wait_process(process, milliseconds).context("wait for target exit")? {
                return Ok(true);
            }
            if remaining <= std::time::Duration::from_millis(u64::from(milliseconds))
                || started.elapsed() >= duration
            {
                return Ok(false);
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
