//! Native thread sampling and explicit, live scheduler controls.
//!
//! SystemProcessInformation is a scheduler snapshot; affinity is queried
//! separately through an identity-checked thread handle. No target is paused.

use super::{handle::SafeHandle, topology::GroupMask};
use std::{
    collections::HashMap,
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
const PROCESS_QUERY_INFORMATION: u32 = 0x0400;
const PROCESS_SET_INFORMATION: u32 = 0x0200;
const PROCESS_POWER_THROTTLING: u32 = 4;
const EXECUTION_SPEED: u32 = 1;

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
    fn GetProcessIdOfThread(thread: RawHandle) -> u32;
    fn GetThreadTimes(
        thread: RawHandle,
        creation: *mut FileTime,
        exit: *mut FileTime,
        kernel: *mut FileTime,
        user: *mut FileTime,
    ) -> i32;
    fn GetThreadGroupAffinity(thread: RawHandle, affinity: *mut GroupAffinity) -> i32;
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
}

impl ThreadSampler {
    pub fn sample(&mut self, pid: u32) -> io::Result<Vec<ThreadSample>> {
        let buffer = query_system_processes()?;
        let threads = parse_target_threads(&buffer, pid)?;
        let mut next = HashMap::with_capacity(threads.len());
        let mut samples = Vec::with_capacity(threads.len());
        for thread in threads {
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
            samples.push(ThreadSample {
                identity,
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
                affinity: open_thread(identity, false).and_then(|handle| thread_affinity(&handle)),
            });
            next.insert(identity, counters);
        }
        self.previous = next;
        Ok(samples)
    }
}

fn invalid_snapshot() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid native process snapshot",
    )
}

fn query_system_processes() -> io::Result<Vec<u8>> {
    let mut capacity = 256 * 1024;
    loop {
        // Use u64 backing for native alignment; all bytes are initialized.
        let mut storage = vec![0u64; capacity / size_of::<u64>()];
        let mut returned = 0u32;
        // SAFETY: Storage is aligned and writable for capacity bytes, returned
        // is writable, and the query class requires no embedded pointers.
        let status = unsafe {
            NtQuerySystemInformation(
                SYSTEM_PROCESS_INFORMATION,
                storage.as_mut_ptr().cast(),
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
        // SAFETY: Storage contains at least length initialized bytes and
        // remains alive until the resulting slice has been copied.
        let bytes = unsafe { std::slice::from_raw_parts(storage.as_ptr().cast::<u8>(), length) };
        return Ok(bytes.to_vec());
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

fn parse_target_threads(mut bytes: &[u8], pid: u32) -> io::Result<Vec<SystemThread>> {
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
            let mut threads = Vec::with_capacity(count);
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
            return Ok(threads);
        }
        if process.next_entry_offset == 0 {
            return Ok(Vec::new());
        }
        bytes = &bytes[end..];
    }
}

/// Opens and validates a thread lifetime before querying or mutating it.
/// The owned handle retains the identity even if the TID is subsequently reused.
pub fn open_thread(identity: ThreadIdentity, control: bool) -> Result<SafeHandle, SchedulerError> {
    let access =
        THREAD_QUERY_LIMITED_INFORMATION | if control { THREAD_SET_INFORMATION } else { 0 };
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
    fn malformed_snapshot_rejected() {
        assert!(parse_target_threads(&[0; 8], 1).is_err());
        let mut bytes = vec![0; size_of::<SystemProcess>()];
        bytes[..4].copy_from_slice(&1u32.to_ne_bytes());
        assert!(parse_target_threads(&bytes, 1).is_err());
        bytes[..4].fill(0);
        bytes[4..8].copy_from_slice(&u32::MAX.to_ne_bytes());
        assert!(parse_target_threads(&bytes, 1).is_err());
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
        let worker = std::thread::spawn(move || {
            // SAFETY: The API takes no parameters and returns the calling TID.
            id_tx.send(unsafe { GetCurrentThreadId() }).unwrap();
            let _ = stop_rx.recv_timeout(Duration::from_secs(30));
        });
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
        let single = GroupMask {
            group: affinity.group,
            mask: affinity.mask & affinity.mask.wrapping_neg(),
        };
        let previous = set_thread_affinity(&handle, single).unwrap();
        let observed = thread_affinity(&handle).unwrap();
        set_thread_affinity(&handle, previous).unwrap();
        assert_eq!(observed, single);
        assert_eq!(thread_affinity(&handle).unwrap(), affinity);
        let second = sampler.sample(pid).unwrap();
        let sample = second
            .iter()
            .find(|sample| sample.identity == identity)
            .unwrap();
        assert!(sample.cpu_delta.is_some());
        assert!(sample.context_switch_delta.is_some());
        stop_tx.send(()).unwrap();
        worker.join().unwrap();
        assert!(sampler
            .sample(pid)
            .unwrap()
            .iter()
            .all(|sample| sample.identity != identity));
        let process = open_scheduler_process(pid, false).unwrap();
        assert_ne!(process_affinity(&process).unwrap().process_mask, 0);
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
}
