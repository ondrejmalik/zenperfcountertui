//! Process discovery and read-only attachment by PID.

use super::handle::SafeHandle;
use std::{
    collections::HashMap,
    ffi::OsString,
    io,
    mem::size_of,
    os::windows::{
        ffi::OsStringExt,
        io::{AsRawHandle, RawHandle},
    },
    path::PathBuf,
    time::Instant,
};

const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
const PROCESS_QUERY_INFORMATION: u32 = 0x0400;
const PROCESS_VM_READ: u32 = 0x0010;
const ERROR_ACCESS_DENIED: i32 = 5;
const ERROR_NO_MORE_FILES: i32 = 18;
const ERROR_INVALID_PARAMETER: i32 = 87;

#[repr(C)]
#[derive(Default)]
struct FileTime {
    low: u32,
    high: u32,
}

impl FileTime {
    fn ticks(&self) -> u64 {
        (u64::from(self.high) << 32) | u64::from(self.low)
    }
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

    fn name(&self) -> String {
        let end = self
            .exe_file
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(self.exe_file.len());
        String::from_utf16_lossy(&self.exe_file[..end])
    }
}

// SAFETY: These declarations match the kernel32 ABI and PROCESSENTRY32W layout.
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
    fn GetProcessTimes(
        process: RawHandle,
        creation: *mut FileTime,
        exit: *mut FileTime,
        kernel: *mut FileTime,
        user: *mut FileTime,
    ) -> i32;
}

// SAFETY: OneCore exports the documented Win32 process-object comparison API.
#[link(name = "onecore")]
unsafe extern "system" {
    fn CompareObjectHandles(first: RawHandle, second: RawHandle) -> i32;
}

/// Request only the rights needed by the intended read operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessAccess {
    /// Executable path and basic process metadata.
    Query,
    /// Memory reads and memory-region/working-set queries.
    ReadMemory,
}

impl ProcessAccess {
    fn rights(self) -> u32 {
        match self {
            Self::Query => PROCESS_QUERY_LIMITED_INFORMATION,
            Self::ReadMemory => PROCESS_QUERY_INFORMATION | PROCESS_VM_READ,
        }
    }
}

/// Expected restrictions and processes that disappeared are explicit outcomes.
#[derive(Debug)]
pub enum ProcessOpen {
    Opened(SafeHandle),
    AccessDenied,
    NotFound,
}

fn classify_open_error(error: io::Error) -> io::Result<ProcessOpen> {
    match error.raw_os_error() {
        Some(ERROR_ACCESS_DENIED) => Ok(ProcessOpen::AccessDenied),
        Some(ERROR_INVALID_PARAMETER) => Ok(ProcessOpen::NotFound),
        _ => Err(error),
    }
}

/// Opens a non-inheritable process handle. Retain the returned handle to refer
/// to the same process instance even if the PID is later recycled.
pub fn open_process(pid: u32, access: ProcessAccess) -> io::Result<ProcessOpen> {
    // SAFETY: The access mask grants only read/query rights; the PID is a scalar.
    let raw = unsafe { OpenProcess(access.rights(), 0, pid) };
    if raw.is_null() {
        return classify_open_error(io::Error::last_os_error());
    }
    // SAFETY: OpenProcess returned an owned CloseHandle-compatible handle.
    let handle = unsafe { SafeHandle::from_raw_owned(raw) }
        .ok_or_else(|| io::Error::other("OpenProcess returned an invalid handle"))?;
    Ok(ProcessOpen::Opened(handle))
}

/// Snapshot process identity. An unavailable path retains its reason, without
/// dropping the process from the picker or inventing a path.
#[derive(Debug)]
pub struct ProcessInfo {
    pub pid: u32,
    pub name: String,
    pub exe_path: Option<PathBuf>,
    pub path_error: Option<io::Error>,
}

/// Reads the executable path from an existing process handle.
pub fn process_image_path(process: &SafeHandle) -> io::Result<PathBuf> {
    let mut image = vec![0u16; 32768];
    let mut length = image.len() as u32;
    // SAFETY: The borrowed handle remains live and the buffer has the advertised UTF-16 capacity.
    if unsafe {
        QueryFullProcessImageNameW(process.as_raw_handle(), 0, image.as_mut_ptr(), &mut length)
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let units = image
        .get(..length as usize)
        .ok_or_else(|| io::Error::other("invalid process image path length"))?;
    Ok(PathBuf::from(OsString::from_wide(units)))
}

fn query_handle_for_pid(pid: u32) -> io::Result<SafeHandle> {
    match open_process(pid, ProcessAccess::Query)? {
        ProcessOpen::Opened(handle) => Ok(handle),
        ProcessOpen::AccessDenied => Err(io::Error::from_raw_os_error(ERROR_ACCESS_DENIED)),
        ProcessOpen::NotFound => Err(io::Error::from_raw_os_error(ERROR_INVALID_PARAMETER)),
    }
}

/// Enumerates the process snapshot, obtaining each path with query-only access.
/// Protected or exited processes remain listed with an explicit path error.
pub fn enumerate_processes() -> io::Result<Vec<ProcessInfo>> {
    enumerate_processes_with(|info, _| info)
}

fn enumerate_processes_with<T>(
    mut map: impl FnMut(ProcessInfo, Option<SafeHandle>) -> T,
) -> io::Result<Vec<T>> {
    // SAFETY: This flag requests only a read-only process snapshot; PID is ignored.
    let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    // SAFETY: The API returns an owned snapshot handle or INVALID_HANDLE_VALUE.
    let snapshot = unsafe { SafeHandle::from_raw_owned(raw) };
    let snapshot = snapshot.ok_or_else(io::Error::last_os_error)?;
    let mut entry = ProcessEntry::new();
    let mut processes = Vec::new();
    // SAFETY: The live snapshot and writable entry satisfy Process32FirstW's contract.
    let mut found = unsafe { Process32FirstW(snapshot.as_raw_handle(), &mut entry) };
    while found != 0 {
        let (handle, exe_path, path_error) = match query_handle_for_pid(entry.pid) {
            Ok(handle) => {
                let (path, error) = match process_image_path(&handle) {
                    Ok(path) => (Some(path), None),
                    Err(error) => (None, Some(error)),
                };
                (Some(handle), path, error)
            }
            Err(error) => (None, None, Some(error)),
        };
        // Prefer the name from the opened image when available, so a recycled
        // PID cannot pair the old snapshot name with a different image path.
        let name = exe_path
            .as_ref()
            .and_then(|path| path.file_name())
            .map_or_else(|| entry.name(), |name| name.to_string_lossy().into_owned());
        processes.push(map(
            ProcessInfo {
                pid: entry.pid,
                name,
                exe_path,
                path_error,
            },
            handle,
        ));
        entry.size = size_of::<ProcessEntry>() as u32;
        // SAFETY: The same live snapshot and initialized entry remain valid.
        found = unsafe { Process32NextW(snapshot.as_raw_handle(), &mut entry) };
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() != Some(ERROR_NO_MORE_FILES) {
        return Err(error);
    }
    Ok(processes)
}

fn process_times(handle: &SafeHandle) -> io::Result<(u64, u64)> {
    let (mut creation, mut exit, mut kernel, mut user) = (
        FileTime::default(),
        FileTime::default(),
        FileTime::default(),
        FileTime::default(),
    );
    // SAFETY: The live query handle and four writable FILETIME buffers satisfy GetProcessTimes.
    if unsafe {
        GetProcessTimes(
            handle.as_raw_handle(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let total = kernel
        .ticks()
        .checked_add(user.ticks())
        .ok_or_else(|| io::Error::other("process CPU time overflow"))?;
    Ok((creation.ticks(), total))
}

fn same_process(first: &SafeHandle, second: RawHandle) -> bool {
    // SAFETY: Both handles are borrowed from live owned process handles for the call.
    unsafe { CompareObjectHandles(first.as_raw_handle(), second) != 0 }
}

/// Native picker observation. CPU usage is normalized to all logical CPUs and
/// reported in hundredths of one percent; an unavailable observation stays None.
#[derive(Debug)]
pub struct ProcessSample {
    pub info: ProcessInfo,
    pub creation_time_100ns: Option<u64>,
    pub cpu_basis_points: Option<u32>,
    pub working_set_bytes: Option<u64>,
}

struct ProcessHistory {
    handle: SafeHandle,
    creation: u64,
    cpu_ticks: u64,
    observed_at: Instant,
}

/// Keeps query-only process handles while the picker is open so attachment can
/// validate the actual object selected, even if a PID has been recycled.
#[derive(Default)]
pub struct ProcessSampler {
    previous: HashMap<u32, ProcessHistory>,
}

impl ProcessSampler {
    pub fn sample(&mut self, logical_cpus: Option<usize>) -> io::Result<Vec<ProcessSample>> {
        let mut next = HashMap::new();
        let rows = enumerate_processes_with(|info, handle| {
            let mut row = ProcessSample {
                info,
                creation_time_100ns: None,
                cpu_basis_points: None,
                working_set_bytes: None,
            };
            if let Some(handle) = handle.filter(|_| row.info.exe_path.is_some()) {
                row.working_set_bytes = super::memory::process_memory(&handle)
                    .ok()
                    .map(|m| m.working_set_bytes);
                if let Ok((creation, cpu_ticks)) = process_times(&handle) {
                    let observed_at = Instant::now();
                    row.creation_time_100ns = Some(creation);
                    if let Some(old) = self.previous.get(&row.info.pid).filter(|old| {
                        old.creation == creation
                            && same_process(&old.handle, handle.as_raw_handle())
                    }) {
                        if let (Some(delta), Some(cpus)) = (
                            cpu_ticks.checked_sub(old.cpu_ticks),
                            logical_cpus.filter(|&n| n > 0),
                        ) {
                            let elapsed = observed_at.duration_since(old.observed_at).as_secs_f64();
                            if elapsed >= 0.1 {
                                row.cpu_basis_points = Some(
                                    (delta as f64 / 10_000_000.0 / elapsed / cpus as f64 * 10_000.0)
                                        .clamp(0.0, 10_000.0)
                                        .round() as u32,
                                );
                            }
                        }
                    }
                    next.insert(
                        row.info.pid,
                        ProcessHistory {
                            handle,
                            creation,
                            cpu_ticks,
                            observed_at,
                        },
                    );
                }
            }
            row
        })?;
        self.previous = next;
        Ok(rows)
    }

    /// Validate the newly retained attachment against the exact sampled object.
    pub fn attach_selected(
        &self,
        pid: u32,
        creation: u64,
    ) -> anyhow::Result<crate::headless_host::TargetProcess> {
        let previous = self
            .previous
            .get(&pid)
            .filter(|p| p.creation == creation)
            .ok_or_else(|| {
                anyhow::anyhow!("Selected process is no longer in the live picker snapshot")
            })?;
        let target = crate::headless_host::attach_target(&pid.to_string())?
            .ok_or_else(|| anyhow::anyhow!("Selected process exited"))?;
        anyhow::ensure!(
            same_process(&previous.handle, target.as_raw_handle()),
            "Selected PID now refers to a different process"
        );
        anyhow::ensure!(target.is_alive()?, "Selected process exited");
        Ok(target)
    }

    pub fn clear(&mut self) {
        self.previous.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expected_open_failures_are_explicit() {
        assert!(matches!(
            classify_open_error(io::Error::from_raw_os_error(5)).unwrap(),
            ProcessOpen::AccessDenied
        ));
        assert!(matches!(
            classify_open_error(io::Error::from_raw_os_error(87)).unwrap(),
            ProcessOpen::NotFound
        ));
        assert!(classify_open_error(io::Error::from_raw_os_error(8)).is_err());
        assert!(matches!(
            open_process(0, ProcessAccess::Query).unwrap(),
            ProcessOpen::NotFound
        ));
    }

    #[test]
    fn finds_and_attaches_to_current_process() {
        let pid = std::process::id();
        let processes = enumerate_processes().unwrap();
        let entry = processes
            .iter()
            .find(|entry| entry.pid == pid)
            .expect("current process in snapshot");
        let path = entry.exe_path.as_ref().expect("own executable path");
        assert!(path.is_absolute());
        assert_eq!(entry.name, path.file_name().unwrap().to_string_lossy());
        assert!(entry.path_error.is_none());
        for access in [ProcessAccess::Query, ProcessAccess::ReadMemory] {
            let ProcessOpen::Opened(handle) = open_process(pid, access).unwrap() else {
                panic!("cannot attach to current process")
            };
            assert_eq!(process_image_path(&handle).unwrap(), *path);
        }
    }

    #[test]
    fn picker_samples_native_metrics_and_requires_the_retained_identity() {
        let pid = std::process::id();
        let cpus = std::thread::available_parallelism().unwrap().get();
        let mut sampler = ProcessSampler::default();
        let rows = sampler.sample(Some(cpus)).unwrap();
        let first = rows.iter().find(|row| row.info.pid == pid).unwrap();
        let creation = first.creation_time_100ns.unwrap();
        assert!(first.working_set_bytes.unwrap() > 0);
        assert!(first.cpu_basis_points.is_none());
        std::thread::sleep(std::time::Duration::from_millis(120));
        let rows = sampler.sample(Some(cpus)).unwrap();
        let second = rows.iter().find(|row| row.info.pid == pid).unwrap();
        assert_eq!(second.creation_time_100ns, Some(creation));
        assert!(second.cpu_basis_points.unwrap() <= 10_000);
        assert!(sampler
            .attach_selected(pid, creation.wrapping_add(1))
            .is_err());
        let target = sampler.attach_selected(pid, creation).unwrap();
        assert_eq!(target.pid, pid);
        assert!(target.is_alive().unwrap());
        sampler.clear();
        assert!(sampler.attach_selected(pid, creation).is_err());
    }
}
