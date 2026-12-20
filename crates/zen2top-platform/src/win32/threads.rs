//! Native thread sampling and explicit, live scheduler controls.
//!
//! SystemProcessInformation is a scheduler snapshot; affinity is queried
//! separately through an identity-checked thread handle. No target is paused.

use super::{handle::SafeHandle, topology::GroupMask};
use crate::live::DiscoveredTopology;
use std::{
    collections::{BTreeMap, HashMap},
    ffi::c_void,
    io,
    mem::size_of,
    os::windows::io::{AsRawHandle, RawHandle},
    ptr,
};

const SYSTEM_PROCESS_INFORMATION: u32 = 5;
const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xc000_0004_u32 as i32;
const MAX_SNAPSHOT_BYTES: usize = 128 * 1024 * 1024;
const THREAD_QUERY_LIMITED_INFORMATION: u32 = 0x0800;
const THREAD_SET_INFORMATION: u32 = 0x0020;
const SYNCHRONIZE: u32 = 0x0010_0000;
const WAIT_OBJECT_0: u32 = 0;
const WAIT_TIMEOUT: u32 = 258;
const PROCESS_QUERY_INFORMATION: u32 = 0x0400;
const PROCESS_SET_INFORMATION: u32 = 0x0200;
const PROCESS_POWER_THROTTLING: u32 = 4;
const EXECUTION_SPEED: u32 = 1;
const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;

#[repr(C)]
#[derive(Clone, Copy)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: usize,
}

// SYSTEM_PROCESS_INFORMATION, through the last I/O counter. The variable
// array of SYSTEM_THREAD_INFORMATION begins immediately after this header.
// Pointer-sized fields are represented as integers; embedded pointers are
// never dereferenced.
#[repr(C)]
#[derive(Clone, Copy)]
struct SystemProcess {
    next_entry_offset: u32,
    number_of_threads: u32,
    working_set_private_size: i64,
    hard_fault_count: u32,
    number_of_threads_high_watermark: u32,
    cycle_time: u64,
    create_time: i64,
    user_time: i64,
    kernel_time: i64,
    image_name: UnicodeString,
    base_priority: i32,
    unique_process_id: usize,
    inherited_from_unique_process_id: usize,
    handle_count: u32,
    session_id: u32,
    unique_process_key: usize,
    peak_virtual_size: usize,
    virtual_size: usize,
    page_fault_count: u32,
    peak_working_set_size: usize,
    working_set_size: usize,
    quota_peak_paged_pool_usage: usize,
    quota_paged_pool_usage: usize,
    quota_peak_non_paged_pool_usage: usize,
    quota_non_paged_pool_usage: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
    private_page_count: usize,
    read_operation_count: i64,
    write_operation_count: i64,
    other_operation_count: i64,
    read_transfer_count: i64,
    write_transfer_count: i64,
    other_transfer_count: i64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SystemThread {
    kernel_time: i64,
    user_time: i64,
    create_time: i64,
    wait_time: u32,
    start_address: usize,
    unique_process: usize,
    unique_thread: usize,
    priority: i32,
    base_priority: i32,
    context_switches: u32,
    thread_state: u32,
    wait_reason: u32,
}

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
#[derive(Default)]
struct GroupAffinity {
    mask: usize,
    group: u16,
    reserved: [u16; 3],
}

impl From<GroupMask> for GroupAffinity {
    fn from(value: GroupMask) -> Self {
        Self {
            mask: value.mask,
            group: value.group,
            reserved: [0; 3],
        }
    }
}

impl From<GroupAffinity> for GroupMask {
    fn from(value: GroupAffinity) -> Self {
        Self {
            group: value.group,
            mask: value.mask,
        }
    }
}

#[repr(C)]
#[derive(Default)]
struct ProcessorNumber {
    group: u16,
    number: u8,
    reserved: u8,
}

#[repr(C)]
struct PowerThrottlingState {
    version: u32,
    control_mask: u32,
    state_mask: u32,
}

// SAFETY: These native declarations match the Windows system ABI and the
// SystemProcessInformation layout above.
#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQuerySystemInformation(
        information_class: u32,
        buffer: *mut c_void,
        length: u32,
        returned: *mut u32,
    ) -> i32;
    fn RtlNtStatusToDosError(status: i32) -> u32;
}

// SAFETY: These kernel32 declarations use the documented Win32 ABI.
#[link(name = "kernel32")]
unsafe extern "system" {
    fn OpenThread(access: u32, inherit: i32, tid: u32) -> RawHandle;
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> RawHandle;
    fn GetCurrentProcess() -> RawHandle;
    fn GetProcessIdOfThread(thread: RawHandle) -> u32;
    fn GetThreadDescription(thread: RawHandle, description: *mut *mut u16) -> i32;
    fn LocalFree(memory: *mut c_void) -> *mut c_void;
    fn WaitForSingleObject(handle: RawHandle, milliseconds: u32) -> u32;
    fn GetActiveProcessorGroupCount() -> u16;
    fn GetThreadTimes(
        thread: RawHandle,
        creation: *mut FileTime,
        exit: *mut FileTime,
        kernel: *mut FileTime,
        user: *mut FileTime,
    ) -> i32;
    fn GetThreadGroupAffinity(thread: RawHandle, affinity: *mut GroupAffinity) -> i32;
    fn GetThreadIdealProcessorEx(thread: RawHandle, ideal: *mut ProcessorNumber) -> i32;
    fn SetThreadGroupAffinity(
        thread: RawHandle,
        affinity: *const GroupAffinity,
        previous: *mut GroupAffinity,
    ) -> i32;
    fn GetProcessAffinityMask(process: RawHandle, mask: *mut usize, system: *mut usize) -> i32;
    fn SetProcessAffinityMask(process: RawHandle, mask: usize) -> i32;
    fn GetPriorityClass(process: RawHandle) -> u32;
    fn SetPriorityClass(process: RawHandle, priority: u32) -> i32;
    fn GetProcessInformation(
        process: RawHandle,
        class: u32,
        information: *mut c_void,
        size: u32,
    ) -> i32;
    fn SetProcessInformation(
        process: RawHandle,
        class: u32,
        information: *const c_void,
        size: u32,
    ) -> i32;
}

/// Expected platform and target restrictions are distinguishable from other
/// OS errors. The caller can keep sampling even when a control is unavailable.
#[derive(Debug)]
pub enum SchedulerError {
    AccessDenied,
    NotFound,
    Unsupported,
    InvalidAffinity,
    Other(io::Error),
}

impl std::fmt::Display for SchedulerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AccessDenied => f.write_str("scheduler access denied"),
            Self::NotFound => f.write_str("target no longer exists or identity changed"),
            Self::Unsupported => f.write_str("scheduler operation unavailable"),
            Self::InvalidAffinity => f.write_str("invalid or unsupported processor mask"),
            Self::Other(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for SchedulerError {}

#[derive(Clone, Copy)]
enum Operation {
    Open,
    Query,
    Affinity,
    Power,
}

fn classify(error: io::Error, operation: Operation) -> SchedulerError {
    match (error.raw_os_error(), operation) {
        (Some(5), _) => SchedulerError::AccessDenied,
        (Some(6 | 1168), _) | (Some(87), Operation::Open) => SchedulerError::NotFound,
        (Some(1 | 50 | 120 | 127), _) | (Some(87), Operation::Power) => SchedulerError::Unsupported,
        (Some(87), Operation::Affinity) => SchedulerError::InvalidAffinity,
        _ => SchedulerError::Other(error),
    }
}

fn last_error(operation: Operation) -> SchedulerError {
    classify(io::Error::last_os_error(), operation)
}

/// A thread lifetime, rather than a recycled TID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ThreadIdentity {
    pub pid: u32,
    pub tid: u32,
    /// Windows creation time in 100 ns units since 1601.
    pub creation_time_100ns: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadState {
    Initialized,
    Ready,
    Running,
    Standby,
    Terminated,
    Waiting,
    Transition,
    DeferredReady,
    GateWait,
    WaitingForProcessInSwap,
    Unknown(u32),
}

impl From<u32> for ThreadState {
    fn from(value: u32) -> Self {
        match value {
            0 => Self::Initialized,
            1 => Self::Ready,
            2 => Self::Running,
            3 => Self::Standby,
            4 => Self::Terminated,
            5 => Self::Waiting,
            6 => Self::Transition,
            7 => Self::DeferredReady,
            8 => Self::GateWait,
            9 => Self::WaitingForProcessInSwap,
            n => Self::Unknown(n),
        }
    }
}

/// Native KWAIT_REASON value. Preserve newer, unknown values verbatim.
/// Only meaningful for waiting threads; it is not a guessed blocking reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WaitReason(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThreadTimes {
    pub kernel_100ns: u64,
    pub user_100ns: u64,
}

impl ThreadTimes {
    /// Returns None on counter rollback, rather than an invented CPU delta.
    pub fn delta_since(self, previous: Self) -> Option<Self> {
        Some(Self {
            kernel_100ns: self.kernel_100ns.checked_sub(previous.kernel_100ns)?,
            user_100ns: self.user_100ns.checked_sub(previous.user_100ns)?,
        })
    }

    pub fn total_100ns(self) -> u64 {
        self.kernel_100ns.saturating_add(self.user_100ns)
    }
}

#[derive(Debug)]
pub struct ThreadSample {
    pub identity: ThreadIdentity,
    /// Native scheduler start address, zero if Windows does not supply one.
    pub start_address: usize,
    /// Optional native thread name. Missing or inaccessible names remain absent.
    pub description: Option<String>,
    pub times: ThreadTimes,
    /// None for a newly observed thread or a discontinuity.
    pub cpu_delta: Option<ThreadTimes>,
    pub priority: i32,
    pub base_priority: i32,
    pub state: ThreadState,
    pub wait_reason: Option<WaitReason>,
    pub context_switches: u32,
    pub context_switch_delta: Option<u32>,
    /// On Windows 11 this is the thread's primary-group affinity, not
    /// necessarily its entire cross-group scheduling eligibility.
    pub affinity: Result<GroupMask, SchedulerError>,
    /// Ideal processor `(group, number)` reported by `GetThreadIdealProcessorEx`.
    pub ideal_processor: Option<(u16, u8)>,
}

/// Process-level working set private bytes and cumulative CPU/elapsed times
/// read directly from `NtQuerySystemInformation(SystemProcessInformation)`.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProcessOsInfo {
    pub working_set_bytes: u64,
    pub private_working_set_bytes: u64,
    pub user_sec: f64,
    pub sys_sec: f64,
    pub elapsed_sec: f64,
}

/// Lightweight per-thread scheduler state derived directly from
/// `SystemProcessInformation` without opening individual thread handles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThreadSummarySample {
    pub identity: ThreadIdentity,
    pub state: ThreadState,
    pub wait_reason: Option<WaitReason>,
    pub context_switch_delta: Option<u32>,
}

/// Per-process cumulative CPU reading from `SystemProcessInformation` (no process handles opened).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessCpuSample {
    pub pid: u32,
    pub creation_time_100ns: u64,
    pub name: String,
    pub total_cpu_100ns: u64,
}

fn process_os_info_from_header(process: &SystemProcess) -> ProcessOsInfo {
    let now_100ns = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_nanos() as u64 / 100 + 116_444_736_000_000_000);
    let elapsed_sec = now_100ns
        .and_then(|now| {
            u64::try_from(process.create_time)
                .ok()
                .and_then(|c| now.checked_sub(c))
        })
        .map_or(0.0, |ticks| ticks as f64 / 10_000_000.0);
    ProcessOsInfo {
        working_set_bytes: process.working_set_size as u64,
        private_working_set_bytes: u64::try_from(process.working_set_private_size).unwrap_or(0),
        user_sec: u64::try_from(process.user_time).unwrap_or(0) as f64 / 10_000_000.0,
        sys_sec: u64::try_from(process.kernel_time).unwrap_or(0) as f64 / 10_000_000.0,
        elapsed_sec,
    }
}

/// Queries private working set and cumulative user/kernel/elapsed seconds for `pid`.
pub fn process_os_info(pid: u32) -> io::Result<ProcessOsInfo> {
    process_os_info_from_bytes(ProcessSnapshotBuffer::default().query()?, pid)
}

fn process_os_info_from_bytes(mut bytes: &[u8], pid: u32) -> io::Result<ProcessOsInfo> {
    loop {
        let process = read_process(bytes)?;
        if process.unique_process_id == pid as usize {
            return Ok(process_os_info_from_header(&process));
        }
        if process.next_entry_offset == 0 {
            return Err(io::Error::new(io::ErrorKind::NotFound, "process not found"));
        }
        let next = process.next_entry_offset as usize;
        bytes = bytes.get(next..).ok_or_else(invalid_snapshot)?;
    }
}

fn thread_ideal_processor(thread: &SafeHandle) -> Option<(u16, u8)> {
    let mut num = ProcessorNumber::default();
    // SAFETY: The borrowed thread handle stays live and `num` is a writable PROCESSOR_NUMBER.
    if unsafe { GetThreadIdealProcessorEx(thread.as_raw_handle(), &mut num) } != 0 {
        Some((num.group, num.number))
    } else {
        None
    }
}

#[derive(Clone, Copy)]
struct Counters {
    times: ThreadTimes,
    switches: u32,
}

/// Tracks only threads present in the last successful snapshot.
#[derive(Default)]
pub struct ThreadSampler {
    previous: HashMap<ThreadIdentity, Counters>,
    next: HashMap<ThreadIdentity, Counters>,
    snapshot: ProcessSnapshotBuffer,
    threads: Vec<SystemThread>,
}

impl ThreadSampler {
    /// Reuse native snapshot storage for process-level telemetry.
    pub fn process_os_info(&mut self, pid: u32) -> io::Result<ProcessOsInfo> {
        process_os_info_from_bytes(self.snapshot.query()?, pid)
    }

    /// Collect process counters and lightweight scheduler state using one native
    /// process snapshot. Reuse snapshot, thread, sample and counter storage.
    pub fn sample_process_and_summary_into(
        &mut self,
        pid: u32,
        samples: &mut Vec<ThreadSummarySample>,
    ) -> io::Result<Option<ProcessOsInfo>> {
        let mut unused_cpu = Vec::new();
        self.sample_process_summary_and_cpu_into(pid, samples, &mut unused_cpu, false)
    }

    /// Collect all non-idle/non-System process CPU totals from one native snapshot
    /// without opening any process handles (`AG-08`, zero `SuspendThread`).
    pub fn sample_process_cpu_into(&mut self, out: &mut Vec<ProcessCpuSample>) -> io::Result<()> {
        parse_all_process_cpu(self.snapshot.query()?, out)
    }

    /// Collect target process OS info, target thread summaries, and all-process
    /// cumulative CPU totals from a single `SystemProcessInformation` syscall.
    pub fn sample_process_summary_and_cpu_into(
        &mut self,
        pid: u32,
        samples: &mut Vec<ThreadSummarySample>,
        process_cpu: &mut Vec<ProcessCpuSample>,
        collect_all_cpu: bool,
    ) -> io::Result<Option<ProcessOsInfo>> {
        let snapshot = self.snapshot.query()?;
        if collect_all_cpu {
            parse_all_process_cpu(snapshot, process_cpu)?;
        }
        let os_info = parse_target_threads(snapshot, pid, &mut self.threads)?;
        self.next.clear();
        self.next.reserve(self.threads.len());
        samples.clear();
        samples.reserve(self.threads.len());
        for &thread in &self.threads {
            let identity = ThreadIdentity {
                pid,
                tid: u32::try_from(thread.unique_thread).map_err(|_| invalid_snapshot())?,
                creation_time_100ns: u64::try_from(thread.create_time)
                    .map_err(|_| invalid_snapshot())?,
            };
            let times = ThreadTimes {
                kernel_100ns: u64::try_from(thread.kernel_time).map_err(|_| invalid_snapshot())?,
                user_100ns: u64::try_from(thread.user_time).map_err(|_| invalid_snapshot())?,
            };
            let counters = Counters {
                times,
                switches: thread.context_switches,
            };
            let previous = self.previous.get(&identity);
            let state = ThreadState::from(thread.thread_state);
            samples.push(ThreadSummarySample {
                identity,
                state,
                wait_reason: matches!(state, ThreadState::Waiting | ThreadState::GateWait)
                    .then_some(WaitReason(thread.wait_reason)),
                context_switch_delta: previous
                    .map(|old| counters.switches.wrapping_sub(old.switches)),
            });
            self.next.insert(identity, counters);
        }
        std::mem::swap(&mut self.previous, &mut self.next);
        Ok(os_info)
    }

    pub fn sample(&mut self, pid: u32) -> io::Result<Vec<ThreadSample>> {
        let mut samples = Vec::new();
        self.sample_into(pid, &mut samples)?;
        Ok(samples)
    }

    /// Replace the caller's samples, retaining the vector allocation.
    pub fn sample_into(&mut self, pid: u32, samples: &mut Vec<ThreadSample>) -> io::Result<()> {
        parse_target_threads(self.snapshot.query()?, pid, &mut self.threads)?;
        self.next.clear();
        self.next.reserve(self.threads.len());
        samples.clear();
        samples.reserve(self.threads.len());
        for &thread in &self.threads {
            let identity = ThreadIdentity {
                pid,
                tid: u32::try_from(thread.unique_thread).map_err(|_| invalid_snapshot())?,
                creation_time_100ns: u64::try_from(thread.create_time)
                    .map_err(|_| invalid_snapshot())?,
            };
            let times = ThreadTimes {
                kernel_100ns: u64::try_from(thread.kernel_time).map_err(|_| invalid_snapshot())?,
                user_100ns: u64::try_from(thread.user_time).map_err(|_| invalid_snapshot())?,
            };
            let counters = Counters {
                times,
                switches: thread.context_switches,
            };
            let previous = self.previous.get(&identity);
            let state = ThreadState::from(thread.thread_state);
            let (affinity, description, ideal_processor) = match open_thread(identity, false) {
                Ok(handle) => (
                    thread_affinity(&handle),
                    thread_description(&handle),
                    thread_ideal_processor(&handle),
                ),
                Err(error) => (Err(error), None, None),
            };
            samples.push(ThreadSample {
                identity,
                start_address: thread.start_address,
                description,
                times,
                cpu_delta: previous.and_then(|old| times.delta_since(old.times)),
                priority: thread.priority,
                base_priority: thread.base_priority,
                state,
                wait_reason: matches!(state, ThreadState::Waiting | ThreadState::GateWait)
                    .then_some(WaitReason(thread.wait_reason)),
                context_switches: counters.switches,
                context_switch_delta: previous
                    .map(|old| counters.switches.wrapping_sub(old.switches)),
                affinity,
                ideal_processor,
            });
            self.next.insert(identity, counters);
        }
        std::mem::swap(&mut self.previous, &mut self.next);
        Ok(())
    }
}

fn invalid_snapshot() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid native process snapshot",
    )
}

/// Native output must be aligned; keep its initialized backing allocation at
/// the high-water mark and borrow only the bytes reported by a successful query.
#[derive(Default)]
struct ProcessSnapshotBuffer {
    storage: Vec<u64>,
}

impl ProcessSnapshotBuffer {
    fn query(&mut self) -> io::Result<&[u8]> {
        let mut capacity = (self.storage.len() * size_of::<u64>()).max(256 * 1024);
        loop {
            self.storage.resize(capacity / size_of::<u64>(), 0);
            let mut returned = 0u32;
            // SAFETY: Storage is aligned and writable for capacity bytes, returned
            // is writable, and the query class requires no embedded pointers.
            let status = unsafe {
                NtQuerySystemInformation(
                    SYSTEM_PROCESS_INFORMATION,
                    self.storage.as_mut_ptr().cast(),
                    capacity as u32,
                    &mut returned,
                )
            };
            if status == STATUS_INFO_LENGTH_MISMATCH {
                capacity = capacity
                    .saturating_mul(2)
                    .max((returned as usize).saturating_add(7) & !7);
                if capacity > MAX_SNAPSHOT_BYTES {
                    return Err(io::Error::other(
                        "native process snapshot exceeds size limit",
                    ));
                }
                continue;
            }
            if status < 0 {
                // SAFETY: RtlNtStatusToDosError accepts any NTSTATUS scalar.
                let error = unsafe { RtlNtStatusToDosError(status) };
                return Err(io::Error::from_raw_os_error(error as i32));
            }
            let length = returned as usize;
            if length == 0 || length > capacity {
                return Err(invalid_snapshot());
            }
            // SAFETY: Storage contains at least length initialized bytes. The
            // borrow prevents another query (or resize) while the slice is live.
            return Ok(unsafe {
                std::slice::from_raw_parts(self.storage.as_ptr().cast::<u8>(), length)
            });
        }
    }
}

fn read_process(bytes: &[u8]) -> io::Result<SystemProcess> {
    if bytes.len() < size_of::<SystemProcess>() {
        return Err(invalid_snapshot());
    }
    // SAFETY: Bounds checked above; the layout contains only integer fields,
    // all bit patterns are valid, and unaligned reads are supported.
    Ok(unsafe { ptr::read_unaligned(bytes.as_ptr().cast()) })
}

fn read_thread(bytes: &[u8]) -> io::Result<SystemThread> {
    if bytes.len() < size_of::<SystemThread>() {
        return Err(invalid_snapshot());
    }
    // SAFETY: Bounds checked above; all fields are integers and unaligned
    // reads are supported.
    Ok(unsafe { ptr::read_unaligned(bytes.as_ptr().cast()) })
}

fn read_image_name(snapshot: &[u8], image_name: UnicodeString) -> Option<String> {
    let byte_len = usize::from(image_name.length);
    if byte_len == 0 || byte_len % 2 != 0 || image_name.buffer == 0 {
        return None;
    }
    let base = snapshot.as_ptr() as usize;
    let offset = image_name.buffer.checked_sub(base)?;
    let raw = snapshot.get(offset..offset.checked_add(byte_len)?)?;
    let units: Vec<u16> = raw
        .chunks_exact(2)
        .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]))
        .collect();
    let text = String::from_utf16_lossy(&units);
    let trimmed = text.trim_end_matches('\0').trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn parse_all_process_cpu(snapshot: &[u8], out: &mut Vec<ProcessCpuSample>) -> io::Result<()> {
    out.clear();
    let mut bytes = snapshot;
    loop {
        let process = read_process(bytes)?;
        let end = if process.next_entry_offset == 0 {
            bytes.len()
        } else {
            process.next_entry_offset as usize
        };
        if end == 0 || end > bytes.len() {
            return Err(invalid_snapshot());
        }
        if let Ok(pid) = u32::try_from(process.unique_process_id) {
            // Exclude System Idle Process (PID 0) and kernel System process (PID 4).
            if pid != 0 && pid != 4 {
                if let Some(name) = read_image_name(snapshot, process.image_name) {
                    if !name.eq_ignore_ascii_case("System Idle Process")
                        && !name.eq_ignore_ascii_case("System")
                    {
                        let kernel_100ns = u64::try_from(process.kernel_time).unwrap_or(0);
                        let user_100ns = u64::try_from(process.user_time).unwrap_or(0);
                        out.push(ProcessCpuSample {
                            pid,
                            creation_time_100ns: u64::try_from(process.create_time).unwrap_or(0),
                            name,
                            total_cpu_100ns: kernel_100ns.saturating_add(user_100ns),
                        });
                    }
                }
            }
        }
        if process.next_entry_offset == 0 {
            return Ok(());
        }
        bytes = &bytes[end..];
    }
}

fn parse_target_threads(
    mut bytes: &[u8],
    pid: u32,
    threads: &mut Vec<SystemThread>,
) -> io::Result<Option<ProcessOsInfo>> {
    threads.clear();
    loop {
        let process = read_process(bytes)?;
        let end = if process.next_entry_offset == 0 {
            bytes.len()
        } else {
            process.next_entry_offset as usize
        };
        let entry = bytes.get(..end).ok_or_else(invalid_snapshot)?;
        let thread_bytes = entry
            .get(size_of::<SystemProcess>()..)
            .ok_or_else(invalid_snapshot)?;
        let count = process.number_of_threads as usize;
        if count > thread_bytes.len() / size_of::<SystemThread>() {
            return Err(invalid_snapshot());
        }
        if process.unique_process_id == pid as usize {
            threads.reserve(count);
            for chunk in thread_bytes
                .chunks_exact(size_of::<SystemThread>())
                .take(count)
            {
                let thread = read_thread(chunk)?;
                if thread.unique_process != pid as usize {
                    return Err(invalid_snapshot());
                }
                threads.push(thread);
            }
            return Ok(Some(process_os_info_from_header(&process)));
        }
        if process.next_entry_offset == 0 {
            return Ok(None);
        }
        bytes = &bytes[end..];
    }
}

/// Opens and validates a thread lifetime before querying or mutating it.
/// The owned handle retains the identity even if the TID is subsequently reused.
pub fn open_thread(identity: ThreadIdentity, control: bool) -> Result<SafeHandle, SchedulerError> {
    let access =
        THREAD_QUERY_LIMITED_INFORMATION | if control { THREAD_SET_INFORMATION } else { 0 };
    open_thread_with_access(identity, access)
}

fn open_thread_with_access(
    identity: ThreadIdentity,
    access: u32,
) -> Result<SafeHandle, SchedulerError> {
    // SAFETY: Access is limited to the requested query/control rights.
    let raw = unsafe { OpenThread(access, 0, identity.tid) };
    // SAFETY: OpenThread returns a uniquely owned CloseHandle-compatible handle or null.
    let handle = unsafe { SafeHandle::from_raw_owned(raw) };
    let handle = handle.ok_or_else(|| last_error(Operation::Open))?;
    let mut creation = FileTime::default();
    let mut exit = FileTime::default();
    let mut kernel = FileTime::default();
    let mut user = FileTime::default();
    // SAFETY: All output pointers refer to writable FILETIMEs and the handle is live.
    if unsafe {
        GetThreadTimes(
            handle.as_raw_handle(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    } == 0
    {
        return Err(last_error(Operation::Query));
    }
    // SAFETY: The handle has thread query access and is retained for the call.
    let pid = unsafe { GetProcessIdOfThread(handle.as_raw_handle()) };
    if pid == 0 {
        return Err(last_error(Operation::Query));
    }
    // GetThreadTimes leaves the exit time undefined for a live thread.
    if pid != identity.pid || creation.ticks() != identity.creation_time_100ns {
        return Err(SchedulerError::NotFound);
    }
    Ok(handle)
}

/// Read an optional native thread name using the retained query handle.
pub fn thread_description(thread: &SafeHandle) -> Option<String> {
    struct LocalString(*mut u16);
    impl Drop for LocalString {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: GetThreadDescription allocates this string with
                // LocalAlloc and transfers ownership to its caller.
                unsafe { LocalFree(self.0.cast()) };
            }
        }
    }

    let mut name = LocalString(ptr::null_mut());
    // SAFETY: The thread handle is retained and the output pointer is writable.
    let status = unsafe { GetThreadDescription(thread.as_raw_handle(), &mut name.0) };
    if status < 0 || name.0.is_null() {
        return None;
    }
    // SAFETY: On success Windows returns a NUL-terminated UTF-16 string,
    // owned by name until the copied Rust string is constructed.
    let text = unsafe {
        let mut len = 0;
        while *name.0.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(name.0, len))
    };
    (!text.is_empty()).then_some(text)
}

/// Query the primary-group affinity without changing target scheduling.
pub fn thread_affinity(thread: &SafeHandle) -> Result<GroupMask, SchedulerError> {
    let mut affinity = GroupAffinity::default();
    // SAFETY: The retained handle and writable GROUP_AFFINITY satisfy the API.
    if unsafe { GetThreadGroupAffinity(thread.as_raw_handle(), &mut affinity) } == 0 {
        return Err(last_error(Operation::Affinity));
    }
    Ok(affinity.into())
}

/// True if the requested processor set is nonempty and wholly allowed.
pub fn valid_affinity_mask(requested: usize, allowed: usize) -> bool {
    requested != 0 && requested & !allowed == 0
}

/// Explicit caller-authorized affinity change, returning the previous primary
/// group affinity. On multi-group systems this cannot describe a previous
/// default affinity spanning multiple groups.
pub fn set_thread_affinity(
    thread: &SafeHandle,
    mask: GroupMask,
) -> Result<GroupMask, SchedulerError> {
    if mask.mask == 0 {
        return Err(SchedulerError::InvalidAffinity);
    }
    let affinity = mask.into();
    let mut previous = GroupAffinity::default();
    // SAFETY: The handle is retained; both structures have the correct ABI
    // and reserved fields are zero. Windows validates the requested mask.
    if unsafe { SetThreadGroupAffinity(thread.as_raw_handle(), &affinity, &mut previous) } == 0 {
        return Err(last_error(Operation::Affinity));
    }
    Ok(previous.into())
}

/// Topology-derived presets for a selected thread. SingleCore includes the
/// eligible siblings of one physical core; PhysicalOnly selects one per core.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AffinityPreset {
    Ccx0,
    Ccx1,
    PhysicalOnly,
    SingleCore,
}

/// Compute a preset in native group coordinates, intersecting with the process
/// eligibility mask. Missing mappings are errors, never guessed CPU numbers.
pub fn affinity_preset_mask(
    topology: &DiscoveredTopology,
    allowed: GroupMask,
    preset: AffinityPreset,
) -> Result<GroupMask, SchedulerError> {
    if allowed.mask == 0 {
        return Err(SchedulerError::InvalidAffinity);
    }
    if topology.group_cpu_to_logical.is_empty()
        || topology
            .group_cpu_to_logical
            .keys()
            .any(|&(group, _)| group != allowed.group)
    {
        return Err(SchedulerError::Unsupported);
    }

    let mut remaining = allowed.mask;
    let mut mask = 0usize;
    let mut cores = BTreeMap::<u32, usize>::new();
    while remaining != 0 {
        let bit = remaining.trailing_zeros() as u8;
        let native_bit = 1usize << bit;
        remaining &= remaining - 1;
        let logical = topology
            .group_cpu_to_logical
            .get(&(allowed.group, bit))
            .ok_or(SchedulerError::Unsupported)?;
        match preset {
            AffinityPreset::Ccx0 | AffinityPreset::Ccx1 => {
                let ccx = topology
                    .ccx_topology
                    .as_ref()
                    .and_then(|ccx| ccx.ccx_for_cpu(*logical))
                    .ok_or(SchedulerError::Unsupported)?;
                let requested = usize::from(preset == AffinityPreset::Ccx1);
                if ccx == requested {
                    mask |= native_bit;
                }
            }
            AffinityPreset::PhysicalOnly | AffinityPreset::SingleCore => {
                let core = topology
                    .cpu_to_physical_core
                    .get(logical)
                    .ok_or(SchedulerError::Unsupported)?;
                *cores.entry(*core).or_default() |= native_bit;
            }
        }
    }
    match preset {
        AffinityPreset::PhysicalOnly => {
            for siblings in cores.values() {
                mask |= siblings & siblings.wrapping_neg();
            }
        }
        AffinityPreset::SingleCore => {
            mask = cores.first_key_value().map_or(0, |(_, &siblings)| siblings);
        }
        AffinityPreset::Ccx0 | AffinityPreset::Ccx1 => {}
    }
    if !valid_affinity_mask(mask, allowed.mask) {
        return Err(SchedulerError::InvalidAffinity);
    }
    Ok(GroupMask {
        group: allowed.group,
        mask,
    })
}

fn require_single_group() -> Result<(), SchedulerError> {
    // SAFETY: This parameterless API returns the active processor group count.
    if unsafe { GetActiveProcessorGroupCount() } != 1 {
        return Err(SchedulerError::Unsupported);
    }
    Ok(())
}

fn require_live_thread(thread: &SafeHandle) -> Result<(), SchedulerError> {
    // SAFETY: The control handle has SYNCHRONIZE access, and zero timeout
    // checks the exact retained thread object without blocking.
    match unsafe { WaitForSingleObject(thread.as_raw_handle(), 0) } {
        WAIT_TIMEOUT => Ok(()),
        WAIT_OBJECT_0 => Err(SchedulerError::NotFound),
        _ => Err(last_error(Operation::Query)),
    }
}

fn eligible_preset(
    thread: &SafeHandle,
    process: &SafeHandle,
    topology: &DiscoveredTopology,
    preset: AffinityPreset,
) -> Result<GroupMask, SchedulerError> {
    require_single_group()?;
    require_live_thread(thread)?;
    let current = thread_affinity(thread)?;
    let process = process_affinity(process)?;
    if current.group != 0 || !valid_affinity_mask(process.process_mask, process.system_mask) {
        return Err(SchedulerError::Unsupported);
    }
    let requested = affinity_preset_mask(
        topology,
        GroupMask {
            group: current.group,
            mask: process.process_mask,
        },
        preset,
    )?;
    require_live_thread(thread)?;
    Ok(requested)
}

/// Retains the exact thread lifetime and its original affinity across repeated
/// confirmed preset changes. Dropping this token closes handles only; callers
/// explicitly revert on request or before detaching from the target.
#[derive(Debug)]
pub struct ThreadAffinityRevert {
    identity: ThreadIdentity,
    thread: SafeHandle,
    process: SafeHandle,
    original: GroupMask,
    applied: GroupMask,
}

impl ThreadAffinityRevert {
    pub fn identity(&self) -> ThreadIdentity {
        self.identity
    }

    pub fn original(&self) -> GroupMask {
        self.original
    }

    pub fn applied(&self) -> GroupMask {
        self.applied
    }

    /// Apply another explicitly confirmed preset without replacing the first
    /// original mask. A failed operation leaves the revert token intact.
    pub fn apply_preset(
        &mut self,
        topology: &DiscoveredTopology,
        preset: AffinityPreset,
    ) -> Result<(), SchedulerError> {
        let requested = eligible_preset(&self.thread, &self.process, topology, preset)?;
        set_thread_affinity(&self.thread, requested)?;
        self.applied = requested;
        Ok(())
    }

    /// Restore the exact original affinity on the retained thread object.
    /// The caller can discard the token after success or target termination.
    pub fn revert(&self) -> Result<(), SchedulerError> {
        require_live_thread(&self.thread)?;
        require_single_group()?;
        set_thread_affinity(&self.thread, self.original)?;
        Ok(())
    }
}

/// Apply an explicitly confirmed preset to one identity-checked thread. The
/// original mask comes from the successful native mutation itself. Multi-group
/// hosts are unsupported because Windows cannot report a restorable original
/// cross-group affinity through Get/SetThreadGroupAffinity.
pub fn apply_thread_affinity_preset(
    identity: ThreadIdentity,
    topology: &DiscoveredTopology,
    preset: AffinityPreset,
) -> Result<ThreadAffinityRevert, SchedulerError> {
    require_single_group()?;
    let thread = open_thread_with_access(
        identity,
        THREAD_QUERY_LIMITED_INFORMATION | THREAD_SET_INFORMATION | SYNCHRONIZE,
    )?;
    require_live_thread(&thread)?;
    let process = open_scheduler_process(identity.pid, false)?;
    // The thread must still be live after opening the PID, ensuring that the
    // retained process belongs to its original process lifetime.
    let applied = eligible_preset(&thread, &process, topology, preset)?;
    let original = set_thread_affinity(&thread, applied)?;
    Ok(ThreadAffinityRevert {
        identity,
        thread,
        process,
        original,
        applied,
    })
}

/// Opens a process with the rights required by these scheduler APIs. Callers
/// should retain this handle across reads and explicitly authorized changes.
pub fn open_scheduler_process(pid: u32, control: bool) -> Result<SafeHandle, SchedulerError> {
    let access = PROCESS_QUERY_INFORMATION | if control { PROCESS_SET_INFORMATION } else { 0 };
    // SAFETY: The access flags request only query and optional scheduler changes.
    let raw = unsafe { OpenProcess(access, 0, pid) };
    // SAFETY: OpenProcess returns a uniquely owned handle or null.
    unsafe { SafeHandle::from_raw_owned(raw) }.ok_or_else(|| last_error(Operation::Open))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessAffinity {
    pub process_mask: usize,
    pub system_mask: usize,
}

/// Primary-group masks. A zero mask from Windows indicates a process whose
/// affinity cannot be represented by this API.
pub fn process_affinity(process: &SafeHandle) -> Result<ProcessAffinity, SchedulerError> {
    let mut process_mask = 0;
    let mut system_mask = 0;
    // SAFETY: The handle is live and both mask pointers are writable.
    if unsafe {
        GetProcessAffinityMask(process.as_raw_handle(), &mut process_mask, &mut system_mask)
    } == 0
    {
        return Err(last_error(Operation::Affinity));
    }
    if process_mask == 0 || system_mask == 0 {
        return Err(SchedulerError::Unsupported);
    }
    Ok(ProcessAffinity {
        process_mask,
        system_mask,
    })
}

/// Change process affinity within its primary processor group; Windows
/// rejects masks that cannot be applied to multi-group processes.
pub fn set_process_affinity(process: &SafeHandle, mask: usize) -> Result<(), SchedulerError> {
    if !valid_affinity_mask(mask, process_affinity(process)?.system_mask) {
        return Err(SchedulerError::InvalidAffinity);
    }
    // SAFETY: The handle remains live and the requested mask is nonempty and
    // a subset of the queried system mask. Windows validates current eligibility.
    if unsafe { SetProcessAffinityMask(process.as_raw_handle(), mask) } == 0 {
        return Err(last_error(Operation::Affinity));
    }
    Ok(())
}

/// Native process priority class (GetPriorityClass).
pub fn process_priority(process: &SafeHandle) -> Result<u32, SchedulerError> {
    // SAFETY: The handle remains live throughout the call.
    let priority = unsafe { GetPriorityClass(process.as_raw_handle()) };
    if priority == 0 {
        return Err(last_error(Operation::Query));
    }
    Ok(priority)
}

/// Explicit caller-authorized process priority class change. The value is
/// a documented Windows priority class, validated by Windows.
pub fn set_process_priority(process: &SafeHandle, priority: u32) -> Result<(), SchedulerError> {
    // SAFETY: The handle is live and priority is a scalar validated by Windows.
    if unsafe { SetPriorityClass(process.as_raw_handle(), priority) } == 0 {
        return Err(last_error(Operation::Query));
    }
    Ok(())
}

/// Lowers the current process to `BELOW_NORMAL_PRIORITY_CLASS` so live
/// telemetry polling does not preempt `NORMAL_PRIORITY_CLASS` targets.
pub fn lower_current_process_priority() -> Result<(), SchedulerError> {
    // SAFETY: GetCurrentProcess returns a valid pseudo-handle and
    // BELOW_NORMAL_PRIORITY_CLASS is a documented Win32 priority class.
    if unsafe { SetPriorityClass(GetCurrentProcess(), BELOW_NORMAL_PRIORITY_CLASS) } == 0 {
        return Err(last_error(Operation::Query));
    }
    Ok(())
}

/// Execution-speed power policy. SystemManaged is distinct from an explicit
/// high-performance (Disabled) request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EcoQos {
    SystemManaged,
    Enabled,
    Disabled,
}

impl EcoQos {
    fn from_state(state: &PowerThrottlingState) -> Self {
        if state.control_mask & EXECUTION_SPEED == 0 {
            Self::SystemManaged
        } else if state.state_mask & EXECUTION_SPEED != 0 {
            Self::Enabled
        } else {
            Self::Disabled
        }
    }

    fn state(self) -> PowerThrottlingState {
        PowerThrottlingState {
            version: 1,
            control_mask: if self == Self::SystemManaged {
                0
            } else {
                EXECUTION_SPEED
            },
            state_mask: if self == Self::Enabled {
                EXECUTION_SPEED
            } else {
                0
            },
        }
    }
}

/// Query process power throttling. Unsupported Windows builds are reported
/// without crashing or treating missing information as Disabled.
pub fn process_ecoqos(process: &SafeHandle) -> Result<EcoQos, SchedulerError> {
    let mut state = EcoQos::SystemManaged.state();
    // SAFETY: A writable versioned PROCESS_POWER_THROTTLING_STATE of the
    // advertised size is passed with a retained process handle.
    if unsafe {
        GetProcessInformation(
            process.as_raw_handle(),
            PROCESS_POWER_THROTTLING,
            (&mut state as *mut PowerThrottlingState).cast(),
            size_of::<PowerThrottlingState>() as u32,
        )
    } == 0
    {
        return Err(last_error(Operation::Power));
    }
    Ok(EcoQos::from_state(&state))
}

/// Explicit caller-authorized execution-speed power policy change, preserving other explicit power
/// throttling flags (for example IGNORE_TIMER_RESOLUTION) when present.
pub fn set_process_ecoqos(process: &SafeHandle, policy: EcoQos) -> Result<(), SchedulerError> {
    let mut state = EcoQos::SystemManaged.state();
    // SAFETY: The versioned structure and its size match the information class.
    if unsafe {
        GetProcessInformation(
            process.as_raw_handle(),
            PROCESS_POWER_THROTTLING,
            (&mut state as *mut PowerThrottlingState).cast(),
            size_of::<PowerThrottlingState>() as u32,
        )
    } == 0
    {
        return Err(last_error(Operation::Power));
    }
    let requested = policy.state();
    state.control_mask = (state.control_mask & !EXECUTION_SPEED) | requested.control_mask;
    state.state_mask = (state.state_mask & !EXECUTION_SPEED) | requested.state_mask;
    // SAFETY: The retained process handle and initialized versioned
    // PROCESS_POWER_THROTTLING_STATE match the documented API.
    if unsafe {
        SetProcessInformation(
            process.as_raw_handle(),
            PROCESS_POWER_THROTTLING,
            (&state as *const PowerThrottlingState).cast(),
            size_of::<PowerThrottlingState>() as u32,
        )
    } == 0
    {
        return Err(last_error(Operation::Power));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::Read,
        process::{Child, Command, Stdio},
        sync::mpsc,
        time::Duration,
    };

    #[test]
    fn native_layout() {
        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(size_of::<SystemProcess>(), 256);
            assert_eq!(size_of::<SystemThread>(), 80);
        }
        #[cfg(target_pointer_width = "32")]
        {
            assert_eq!(size_of::<SystemProcess>(), 184);
            assert_eq!(size_of::<SystemThread>(), 64);
        }
    }

    #[test]
    fn cpu_delta_and_identity() {
        let before = ThreadTimes {
            kernel_100ns: 15,
            user_100ns: 20,
        };
        let after = ThreadTimes {
            kernel_100ns: 20,
            user_100ns: 35,
        };
        assert_eq!(after.delta_since(before).unwrap().total_100ns(), 20);
        assert!(before.delta_since(after).is_none());
        let identity = ThreadIdentity {
            pid: 1,
            tid: 2,
            creation_time_100ns: 3,
        };
        let mut previous = HashMap::new();
        previous.insert(identity, before);
        assert_eq!(previous.get(&identity), Some(&before));
        assert_eq!(
            previous.get(&ThreadIdentity {
                creation_time_100ns: 4,
                ..identity
            }),
            None
        );
        assert_eq!(previous.get(&ThreadIdentity { pid: 4, ..identity }), None);
    }

    #[test]
    fn affinity_and_error_mapping() {
        assert!(valid_affinity_mask(0b0101, 0b1111));
        assert!(!valid_affinity_mask(0, usize::MAX));
        assert!(!valid_affinity_mask(0b1000, 0b0111));
        let mask = GroupMask { group: 2, mask: 8 };
        assert_eq!(GroupMask::from(GroupAffinity::from(mask)), mask);
        assert!(matches!(
            classify(io::Error::from_raw_os_error(5), Operation::Power),
            SchedulerError::AccessDenied
        ));
        assert!(matches!(
            classify(io::Error::from_raw_os_error(87), Operation::Power),
            SchedulerError::Unsupported
        ));
        assert!(matches!(
            classify(io::Error::from_raw_os_error(87), Operation::Open),
            SchedulerError::NotFound
        ));
        assert!(matches!(
            classify(io::Error::from_raw_os_error(87), Operation::Affinity),
            SchedulerError::InvalidAffinity
        ));
        assert!(matches!(
            classify(io::Error::from_raw_os_error(8), Operation::Query),
            SchedulerError::Other(_)
        ));
        for state in [EcoQos::SystemManaged, EcoQos::Enabled, EcoQos::Disabled] {
            assert_eq!(EcoQos::from_state(&state.state()), state);
        }
        assert_eq!(ThreadState::from(5), ThreadState::Waiting);
        assert_eq!(ThreadState::from(123), ThreadState::Unknown(123));
    }

    #[test]
    fn affinity_presets_follow_native_topology_and_process_eligibility() {
        use crate::core::csv_parser::CcxTopology;

        // Sparse native IDs, nonadjacent siblings and unrelated flat IDs.
        let mut topology = DiscoveredTopology {
            group_cpu_to_logical: [((0, 1), 20), ((0, 4), 9), ((0, 6), 30), ((0, 9), 3)]
                .into_iter()
                .collect(),
            cpu_to_physical_core: [(20, 7), (9, 2), (30, 7), (3, 2)].into_iter().collect(),
            ccx_topology: Some(CcxTopology::from_cpu_ccx_pairs(&[
                (20, 0),
                (30, 0),
                (9, 1),
                (3, 1),
            ])),
            ..Default::default()
        };
        let allowed = GroupMask {
            group: 0,
            mask: (1 << 1) | (1 << 4) | (1 << 6) | (1 << 9),
        };
        for (preset, expected) in [
            (AffinityPreset::Ccx0, (1 << 1) | (1 << 6)),
            (AffinityPreset::Ccx1, (1 << 4) | (1 << 9)),
            (AffinityPreset::PhysicalOnly, (1 << 1) | (1 << 4)),
            (AffinityPreset::SingleCore, (1 << 4) | (1 << 9)),
        ] {
            assert_eq!(
                affinity_preset_mask(&topology, allowed, preset).unwrap(),
                GroupMask {
                    group: 0,
                    mask: expected
                },
            );
        }
        let restricted = GroupMask {
            group: 0,
            mask: (1 << 6) | (1 << 9),
        };
        assert_eq!(
            affinity_preset_mask(&topology, restricted, AffinityPreset::PhysicalOnly).unwrap(),
            restricted,
        );
        assert!(matches!(
            affinity_preset_mask(
                &topology,
                GroupMask {
                    group: 0,
                    mask: 1 << 6
                },
                AffinityPreset::Ccx1
            ),
            Err(SchedulerError::InvalidAffinity)
        ));
        topology.ccx_topology = None;
        assert!(matches!(
            affinity_preset_mask(&topology, allowed, AffinityPreset::Ccx0),
            Err(SchedulerError::Unsupported)
        ));
        topology.cpu_to_physical_core.remove(&20);
        assert!(matches!(
            affinity_preset_mask(&topology, allowed, AffinityPreset::PhysicalOnly),
            Err(SchedulerError::Unsupported)
        ));
        topology.group_cpu_to_logical.insert((1, 0), 50);
        assert!(matches!(
            affinity_preset_mask(&topology, restricted, AffinityPreset::SingleCore),
            Err(SchedulerError::Unsupported)
        ));
    }

    #[test]
    fn malformed_snapshot_rejected() {
        let mut threads = Vec::new();
        assert!(parse_target_threads(&[0; 8], 1, &mut threads).is_err());
        let mut bytes = vec![0; size_of::<SystemProcess>()];
        bytes[..4].copy_from_slice(&1u32.to_ne_bytes());
        assert!(parse_target_threads(&bytes, 1, &mut threads).is_err());
        bytes[..4].fill(0);
        bytes[4..8].copy_from_slice(&u32::MAX.to_ne_bytes());
        assert!(parse_target_threads(&bytes, 1, &mut threads).is_err());
    }

    #[test]
    fn process_snapshot_retains_aligned_storage() {
        let mut snapshot = ProcessSnapshotBuffer::default();
        let pid = std::process::id();
        assert!(process_os_info_from_bytes(snapshot.query().unwrap(), pid).is_ok());
        let len = snapshot.storage.len();
        let ptr = snapshot.storage.as_ptr();
        assert_eq!(ptr.align_offset(std::mem::align_of::<u64>()), 0);
        assert!(process_os_info_from_bytes(snapshot.query().unwrap(), pid).is_ok());
        assert!(snapshot.storage.len() >= len);
        if snapshot.storage.len() == len {
            assert_eq!(snapshot.storage.as_ptr(), ptr);
        }
    }

    #[test]
    fn current_process_thread_sampling_and_control() {
        // SAFETY: GetCurrentThreadId returns the current thread's ID.
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentThreadId() -> u32;
        }
        let (id_tx, id_rx) = mpsc::channel();
        let (stop_tx, stop_rx) = mpsc::channel();
        let worker = std::thread::Builder::new()
            .name("zen2top-affinity-test-λ".into())
            .spawn(move || {
                // SAFETY: The API takes no parameters and returns the calling TID.
                id_tx.send(unsafe { GetCurrentThreadId() }).unwrap();
                let _ = stop_rx.recv_timeout(Duration::from_secs(30));
            })
            .unwrap();
        let tid = id_rx.recv().unwrap();
        let pid = std::process::id();
        let mut sampler = ThreadSampler::default();
        let first = sampler.sample(pid).unwrap();
        let sample = first
            .iter()
            .find(|sample| sample.identity.tid == tid)
            .unwrap();
        assert!(sample.cpu_delta.is_none());
        assert!(sample.times.total_100ns() < u64::MAX);
        // Windows can return zero for an unavailable start address.
        let mut snapshot = ProcessSnapshotBuffer::default();
        let mut native = Vec::new();
        parse_target_threads(snapshot.query().unwrap(), pid, &mut native).unwrap();
        let native_thread = native
            .iter()
            .find(|thread| thread.unique_thread == tid as usize)
            .unwrap();
        assert_eq!(sample.start_address, native_thread.start_address);
        assert_eq!(
            sample.description.as_deref(),
            Some("zen2top-affinity-test-λ")
        );
        let affinity = *sample.affinity.as_ref().unwrap();
        assert_ne!(affinity.mask, 0);
        let identity = sample.identity;
        let handle = open_thread(identity, true).unwrap();
        assert!(matches!(
            open_thread(
                ThreadIdentity {
                    creation_time_100ns: identity.creation_time_100ns + 1,
                    ..identity
                },
                false
            ),
            Err(SchedulerError::NotFound)
        ));
        let topology = crate::live::discover_topology();
        let sandbox = if require_single_group().is_ok() {
            let single = GroupMask {
                group: affinity.group,
                mask: affinity.mask & affinity.mask.wrapping_neg(),
            };
            let previous = set_thread_affinity(&handle, single).unwrap();
            let observed = thread_affinity(&handle).unwrap();
            set_thread_affinity(&handle, previous).unwrap();
            assert_eq!(observed, single);
            assert_eq!(thread_affinity(&handle).unwrap(), affinity);

            let mut sandbox =
                apply_thread_affinity_preset(identity, &topology, AffinityPreset::SingleCore)
                    .unwrap();
            assert_eq!(sandbox.identity(), identity);
            assert_eq!(sandbox.original(), affinity);
            assert_eq!(thread_affinity(&handle).unwrap(), sandbox.applied());
            sandbox
                .apply_preset(&topology, AffinityPreset::PhysicalOnly)
                .unwrap();
            assert_eq!(sandbox.original(), affinity);
            assert_eq!(thread_affinity(&handle).unwrap(), sandbox.applied());
            let last_applied = sandbox.applied();
            assert!(matches!(
                sandbox.apply_preset(&DiscoveredTopology::default(), AffinityPreset::SingleCore),
                Err(SchedulerError::Unsupported)
            ));
            assert_eq!(sandbox.applied(), last_applied);
            assert_eq!(thread_affinity(&handle).unwrap(), last_applied);
            sandbox.revert().unwrap();
            assert_eq!(thread_affinity(&handle).unwrap(), affinity);
            Some(sandbox)
        } else {
            // A cross-group default cannot be restored by the primary-group API.
            // Assert refusal and leave the controlled thread's affinity untouched.
            assert!(matches!(
                apply_thread_affinity_preset(identity, &topology, AffinityPreset::SingleCore),
                Err(SchedulerError::Unsupported)
            ));
            assert_eq!(thread_affinity(&handle).unwrap(), affinity);
            None
        };
        let second = sampler.sample(pid).unwrap();
        let sample = second
            .iter()
            .find(|sample| sample.identity == identity)
            .unwrap();
        assert!(sample.cpu_delta.is_some());
        assert!(sample.context_switch_delta.is_some());
        stop_tx.send(()).unwrap();
        worker.join().unwrap();
        if let Some(sandbox) = sandbox {
            assert!(matches!(sandbox.revert(), Err(SchedulerError::NotFound)));
        }
        assert!(sampler
            .sample(pid)
            .unwrap()
            .iter()
            .all(|sample| sample.identity != identity));
        let process = open_scheduler_process(pid, false).unwrap();
        match process_affinity(&process) {
            Ok(affinity) => assert_ne!(affinity.process_mask, 0),
            Err(SchedulerError::Unsupported) if require_single_group().is_err() => {}
            Err(error) => panic!("unexpected own-process affinity query error: {error}"),
        }
        assert_ne!(process_priority(&process).unwrap(), 0);
        assert!(matches!(
            process_ecoqos(&process),
            Ok(_) | Err(SchedulerError::Unsupported)
        ));
    }

    #[test]
    fn disposable_process_controls() {
        const CHILD_MARKER: &str = "ZEN2TOP_SCHEDULER_TEST_CHILD";
        if std::env::var_os(CHILD_MARKER).is_some() {
            // The parent's pipe remains open for the duration of the test.
            let _ = io::stdin().read(&mut [0u8; 1]);
            return;
        }

        struct TestChild(Child);
        impl Drop for TestChild {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        let child = TestChild(
            Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "win32::threads::tests::disposable_process_controls",
                ])
                .env(CHILD_MARKER, "1")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let process = open_scheduler_process(child.0.id(), true).unwrap();
        let affinity = process_affinity(&process).unwrap();
        let single = affinity.process_mask & affinity.process_mask.wrapping_neg();
        set_process_affinity(&process, single).unwrap();
        let observed = process_affinity(&process).unwrap().process_mask;
        set_process_affinity(&process, affinity.process_mask).unwrap();
        assert_eq!(observed, single);
        assert_eq!(process_affinity(&process).unwrap(), affinity);
        assert!(matches!(
            set_process_affinity(&process, 0),
            Err(SchedulerError::InvalidAffinity)
        ));

        let priority = process_priority(&process).unwrap();
        let replacement = if priority == 0x4000 { 0x20 } else { 0x4000 };
        set_process_priority(&process, replacement).unwrap();
        let observed = process_priority(&process).unwrap();
        set_process_priority(&process, priority).unwrap();
        assert_eq!(observed, replacement);
        assert_eq!(process_priority(&process).unwrap(), priority);

        match process_ecoqos(&process) {
            Ok(original) => {
                set_process_ecoqos(&process, EcoQos::Enabled).unwrap();
                let enabled = process_ecoqos(&process).unwrap();
                set_process_ecoqos(&process, EcoQos::Disabled).unwrap();
                let disabled = process_ecoqos(&process).unwrap();
                set_process_ecoqos(&process, original).unwrap();
                assert_eq!(enabled, EcoQos::Enabled);
                assert_eq!(disabled, EcoQos::Disabled);
                assert_eq!(process_ecoqos(&process).unwrap(), original);
            }
            Err(SchedulerError::Unsupported) => assert!(matches!(
                set_process_ecoqos(&process, EcoQos::Enabled),
                Err(SchedulerError::Unsupported)
            )),
            Err(error) => panic!("unexpected own-child EcoQoS query error: {error}"),
        }
    }

    #[test]
    fn single_syscall_process_and_thread_summary_tracks_current_process() {
        let pid = std::process::id();
        let mut sampler = ThreadSampler::default();
        let mut samples = Vec::new();
        let os_first = sampler
            .sample_process_and_summary_into(pid, &mut samples)
            .unwrap();
        let threads_first = &samples;
        let os_first = os_first.expect("current process info present");
        assert!(os_first.working_set_bytes > 0);
        assert!(!threads_first.is_empty());
        assert!(threads_first
            .iter()
            .all(|t| t.context_switch_delta.is_none()));

        let capacity = samples.capacity();
        let os_second = sampler
            .sample_process_and_summary_into(pid, &mut samples)
            .unwrap();
        let threads_second = &samples;
        assert!(os_second.is_some());
        assert!(threads_second
            .iter()
            .any(|t| t.context_switch_delta.is_some()));

        let missing_os = sampler
            .sample_process_and_summary_into(u32::MAX, &mut samples)
            .unwrap();
        assert!(missing_os.is_none());
        assert!(samples.is_empty());
        assert!(samples.capacity() >= capacity);
    }

    #[test]
    fn sample_process_cpu_excludes_idle_and_system_and_finds_self() {
        let pid = std::process::id();
        let mut sampler = ThreadSampler::default();
        let mut procs = Vec::new();
        sampler.sample_process_cpu_into(&mut procs).unwrap();
        assert!(
            procs.iter().all(|p| p.pid != 0 && p.pid != 4),
            "PID 0 (Idle) and PID 4 (System) must be excluded"
        );
        let me = procs
            .iter()
            .find(|p| p.pid == pid)
            .expect("current test executable must appear in process CPU snapshot");
        assert!(!me.name.is_empty());
    }
}
