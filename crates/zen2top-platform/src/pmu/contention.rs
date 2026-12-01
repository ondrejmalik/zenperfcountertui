//! PMC hardware contention reporting, critical OS process protection, and safe eviction flows.

use serde::{Deserialize, Serialize};

use crate::core::HeadlessExitCode;

const MAX_ETW_SESSION_NAME_UTF16_UNITS: usize = 1024;

#[cfg(any(windows, test))]
const CSTR_EQUAL: i32 = 2;
#[cfg(any(windows, test))]
const CSTR_LESS_THAN: i32 = 1;
#[cfg(any(windows, test))]
const CSTR_GREATER_THAN: i32 = 3;

#[cfg(windows)]
// SAFETY: This declaration matches the Windows kernel32 CompareStringOrdinal ABI.
#[link(name = "kernel32")]
unsafe extern "system" {
    fn CompareStringOrdinal(
        first: *const u16,
        first_len: i32,
        second: *const u16,
        second_len: i32,
        ignore_case: i32,
    ) -> i32;
}

/// Classification of an entity currently holding PMC hardware counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PmcOccupantKind {
    EtwPmcSession,
    CompetingProcess,
    UnknownProtectedHolder,
}

/// Metadata describing a single PMC occupant and whether it may be evicted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PmcOccupant {
    pub kind: PmcOccupantKind,
    pub name: String,
    pub pid: Option<u32>,
    pub path: Option<String>,
    pub session_name: Option<String>,
    pub evictable: bool,
    pub refusal_reason: Option<String>,
}

/// Structured contention report surfaced to interactive UI or headless JSON output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PmcContentionReport {
    pub detected: bool,
    pub occupants: Vec<PmcOccupant>,
    pub summary: String,
    pub remediation: String,
}

/// Critical Windows OS processes that must never be terminated or evicted.
pub const CRITICAL_OS_PROCESSES: [&str; 8] = [
    "system",
    "smss.exe",
    "csrss.exe",
    "wininit.exe",
    "services.exe",
    "lsass.exe",
    "svchost.exe",
    "winlogon.exe",
];

/// Returns `true` if `name_or_path` refers to a critical OS process.
///
/// Strips Windows (`\`) and POSIX (`/`) directory prefixes, trims whitespace,
/// and compares ASCII case-insensitively against [`CRITICAL_OS_PROCESSES`].
pub fn is_critical_os_process(name_or_path: &str) -> bool {
    let trimmed = name_or_path.trim();
    if trimmed.is_empty() {
        return false;
    }
    let basename = trimmed.rsplit(['\\', '/']).next().unwrap_or(trimmed).trim();
    CRITICAL_OS_PROCESSES
        .iter()
        .any(|critical| basename.eq_ignore_ascii_case(critical))
}

fn occupant_is_critical_os_process(occupant: &PmcOccupant) -> bool {
    occupant.kind == PmcOccupantKind::CompetingProcess
        && (is_critical_os_process(&occupant.name)
            || occupant.path.as_deref().is_some_and(is_critical_os_process))
}

fn valid_identity(value: &str) -> bool {
    !value.trim().is_empty() && !value.contains('\0')
}

fn valid_session_identity(value: &str) -> bool {
    valid_identity(value)
        && value
            .encode_utf16()
            .take(MAX_ETW_SESSION_NAME_UTF16_UNITS + 1)
            .count()
            <= MAX_ETW_SESSION_NAME_UTF16_UNITS
}

#[cfg(windows)]
/// Uses Windows ordinal case-insensitive comparison; `None` means comparison failed.
fn windows_session_names_equal_ignore_case(first: &str, second: &str) -> Option<bool> {
    compare_session_names_ordinal(first, second, |first, first_len, second, second_len| {
        // SAFETY: Both slices contain the stated number of readable UTF-16 code units.
        unsafe { CompareStringOrdinal(first.as_ptr(), first_len, second.as_ptr(), second_len, 1) }
    })
}

// Keep raw API-result mapping separate so failure and out-of-domain results can be
// injected through the private per-call eviction seam in deterministic unit tests.
#[cfg(any(windows, test))]
fn compare_session_names_ordinal(
    first: &str,
    second: &str,
    compare: impl FnOnce(&[u16], i32, &[u16], i32) -> i32,
) -> Option<bool> {
    if first.is_empty() || second.is_empty() {
        return Some(first.is_empty() && second.is_empty());
    }

    let first: Vec<_> = first.encode_utf16().collect();
    let second: Vec<_> = second.encode_utf16().collect();
    let first_len = i32::try_from(first.len()).ok()?;
    let second_len = i32::try_from(second.len()).ok()?;
    match compare(&first, first_len, &second, second_len) {
        0 => None,
        CSTR_EQUAL => Some(true),
        CSTR_LESS_THAN | CSTR_GREATER_THAN => Some(false),
        _ => None,
    }
}

#[cfg(not(windows))]
/// ASCII comparisons are exact; non-ASCII equivalence is unknown without Windows.
fn windows_session_names_equal_ignore_case(first: &str, second: &str) -> Option<bool> {
    if first.is_ascii() && second.is_ascii() {
        Some(first.eq_ignore_ascii_case(second))
    } else {
        // The pure seam cannot establish Windows Unicode case equivalence off Windows.
        None
    }
}

fn session_names_same_or_ambiguous(
    first: &str,
    second: &str,
    compare: &mut impl FnMut(&str, &str) -> Option<bool>,
) -> bool {
    compare(first, second) != Some(false)
}

fn executable_basename(value: &str) -> Option<&str> {
    let basename = value.rsplit(['\\', '/']).next()?;
    (valid_identity(value)
        && valid_identity(basename)
        && !basename.ends_with(['.', ' '])
        && !basename.contains(['<', '>', ':', '"', '|', '?', '*'])
        && !basename.chars().any(char::is_control))
    .then_some(basename)
}

/// Validate the identity itself, not the caller's advisory evictable flag.
fn identity_refusal(occupant: &PmcOccupant) -> Option<&'static str> {
    match occupant.kind {
        PmcOccupantKind::UnknownProtectedHolder => {
            Some("Refused: unknown or protected PMC holder cannot be safely evicted.")
        }
        PmcOccupantKind::CompetingProcess => {
            if occupant_is_critical_os_process(occupant) {
                return Some("Refused: critical OS process cannot be evicted.");
            }
            let name = executable_basename(&occupant.name);
            if !occupant.pid.is_some_and(|pid| pid != 0)
                || name.is_none()
                || occupant.path.as_deref().is_some_and(|path| {
                    !executable_basename(path)
                        .zip(name)
                        .is_some_and(|(basename, name)| basename.eq_ignore_ascii_case(name))
                })
            {
                return Some("Refused: missing or inconsistent process identity.");
            }
            None
        }
        PmcOccupantKind::EtwPmcSession => {
            if !occupant
                .session_name
                .as_deref()
                .is_some_and(valid_session_identity)
            {
                return Some("Refused: missing or invalid ETW session identity.");
            }
            None
        }
    }
}

/// Builds a [`PmcOccupant`] with safety classification applied.
pub fn classify_occupant(
    kind: PmcOccupantKind,
    name: &str,
    pid: Option<u32>,
    path: Option<String>,
    session_name: Option<String>,
) -> PmcOccupant {
    let mut occupant = PmcOccupant {
        kind,
        name: name.to_string(),
        pid,
        path,
        session_name,
        evictable: false,
        refusal_reason: None,
    };
    occupant.refusal_reason = identity_refusal(&occupant).map(str::to_owned);
    occupant.evictable = occupant.refusal_reason.is_none();
    occupant
}

/// Outcome of resolving a PMC eviction prompt or headless contention check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EvictionDecision {
    PendingConfirmation,
    ConfirmedEvict,
    Declined,
    RefusedCriticalProcess,
    RefusedUnsafeOccupant,
    HeadlessExitContention,
}

/// Safe Default-No confirmation state machine for interactive and headless PMC contention.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvictionPromptState {
    report: PmcContentionReport,
    // Persisted or externally supplied reports cannot authorize eviction.
    #[serde(skip_deserializing)]
    selected_confirm: bool,
}

impl EvictionPromptState {
    /// Creates a new prompt state defaulting to **No** (`selected_confirm = false`).
    pub fn new(report: PmcContentionReport) -> Self {
        Self {
            report,
            selected_confirm: false,
        }
    }

    /// Returns the underlying contention report.
    pub fn report(&self) -> &PmcContentionReport {
        &self.report
    }

    /// Returns `true` while the prompt remains in its safe Default-No state.
    pub fn is_default_no(&self) -> bool {
        !self.selected_confirm
    }

    /// Returns the current confirmation selection.
    pub fn selected_confirm(&self) -> bool {
        self.selected_confirm
    }

    /// Toggles the confirmation choice between No and Yes.
    pub fn toggle_choice(&mut self) {
        self.selected_confirm = !self.selected_confirm;
    }

    /// Explicitly sets the confirmation choice.
    pub fn set_confirm(&mut self, confirm: bool) {
        self.selected_confirm = confirm;
    }

    fn occupant_is_eligible(&self, occupant: &PmcOccupant) -> bool {
        let mut compare = windows_session_names_equal_ignore_case;
        self.occupant_is_eligible_with(occupant, &mut compare)
    }

    fn occupant_is_eligible_with(
        &self,
        occupant: &PmcOccupant,
        compare: &mut impl FnMut(&str, &str) -> Option<bool>,
    ) -> bool {
        self.report.detected
            && occupant.evictable
            && occupant.refusal_reason.is_none()
            && identity_refusal(occupant).is_none()
            && !self.report.occupants.iter().any(|other| {
                !std::ptr::eq(occupant, other)
                    && match occupant.kind {
                        PmcOccupantKind::CompetingProcess => {
                            other.kind != PmcOccupantKind::EtwPmcSession
                                && occupant.pid == other.pid
                        }
                        PmcOccupantKind::EtwPmcSession => {
                            other.kind != PmcOccupantKind::CompetingProcess
                                && occupant
                                    .session_name
                                    .as_deref()
                                    .zip(other.session_name.as_deref())
                                    .is_some_and(|(a, b)| {
                                        session_names_same_or_ambiguous(a, b, compare)
                                    })
                        }
                        PmcOccupantKind::UnknownProtectedHolder => false,
                    }
            })
    }

    /// Returns all uniquely identified occupants that are eligible for eviction.
    pub fn evictable_occupants(&self) -> Vec<&PmcOccupant> {
        self.report
            .occupants
            .iter()
            .filter(|occ| self.occupant_is_eligible(occ))
            .collect()
    }

    /// Returns all occupants that are refused from eviction.
    pub fn refused_occupants(&self) -> Vec<&PmcOccupant> {
        self.report
            .occupants
            .iter()
            .filter(|occ| !self.occupant_is_eligible(occ))
            .collect()
    }

    /// Resolves an interactive eviction prompt.
    ///
    /// Returns [`EvictionDecision::Declined`] unless `selected_confirm` is `true`.
    /// Even when confirmed, refuses undetected contention, any critical OS process,
    /// or reports without an eligible target.
    pub fn resolve_interactive(&self) -> EvictionDecision {
        let mut compare = windows_session_names_equal_ignore_case;
        self.resolve_interactive_with(&mut compare)
    }

    fn resolve_interactive_with(
        &self,
        compare: &mut impl FnMut(&str, &str) -> Option<bool>,
    ) -> EvictionDecision {
        if !self.selected_confirm {
            return EvictionDecision::Declined;
        }

        let has_critical = self
            .report
            .occupants
            .iter()
            .any(occupant_is_critical_os_process);

        if has_critical {
            return EvictionDecision::RefusedCriticalProcess;
        }
        if !self
            .report
            .occupants
            .iter()
            .any(|occ| self.occupant_is_eligible_with(occ, compare))
        {
            return EvictionDecision::RefusedUnsafeOccupant;
        }

        EvictionDecision::ConfirmedEvict
    }

    /// Resolves contention in `--headless` mode without ever evicting any occupant.
    pub fn resolve_headless(&self) -> (HeadlessExitCode, PmcContentionReport) {
        (HeadlessExitCode::PmcContention, self.report.clone())
    }
}

/// Platform executor capable of evicting a single approved PMC occupant.
pub trait EvictionExecutor {
    fn evict_occupant(&mut self, occupant: &PmcOccupant) -> anyhow::Result<()>;
}

/// Applies eviction only when interactive mode is active, confirmed, and free of critical OS targets.
pub fn apply_confirmed_eviction<E: EvictionExecutor>(
    state: &EvictionPromptState,
    headless: bool,
    executor: &mut E,
) -> anyhow::Result<EvictionDecision> {
    let mut compare = windows_session_names_equal_ignore_case;
    apply_confirmed_eviction_with(state, headless, executor, &mut compare)
}

fn apply_confirmed_eviction_with<E, C>(
    state: &EvictionPromptState,
    headless: bool,
    executor: &mut E,
    compare: &mut C,
) -> anyhow::Result<EvictionDecision>
where
    E: EvictionExecutor,
    C: FnMut(&str, &str) -> Option<bool>,
{
    if headless {
        return Ok(EvictionDecision::HeadlessExitContention);
    }

    let decision = state.resolve_interactive_with(compare);
    if decision != EvictionDecision::ConfirmedEvict {
        return Ok(decision);
    }

    let mut evicted_any = false;
    for occupant in &state.report.occupants {
        // Do not trust the report's flag or the prompt decision at this boundary.
        if state.occupant_is_eligible_with(occupant, compare) {
            executor.evict_occupant(occupant)?;
            evicted_any = true;
        }
    }

    Ok(if evicted_any {
        EvictionDecision::ConfirmedEvict
    } else {
        EvictionDecision::RefusedUnsafeOccupant
    })
}

#[cfg(windows)]
pub use native::LivePmcContention;

#[cfg(windows)]
mod native {
    use super::*;
    use crate::win32::{handle::SafeHandle, process};
    use anyhow::{anyhow, ensure, Context, Result};
    use std::{
        collections::BTreeMap,
        ffi::c_void,
        fs::File,
        io,
        mem::{offset_of, size_of},
        os::windows::io::{AsRawHandle, RawHandle},
        ptr, slice,
        sync::Mutex,
        thread::{self, JoinHandle},
        time::{Duration, Instant},
    };

    const ERROR_MORE_DATA: u32 = 234;
    const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
    const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xc0000004u32 as i32;
    const STATUS_BUFFER_TOO_SMALL: i32 = 0xc0000023u32 as i32;
    const STATUS_BUFFER_OVERFLOW: i32 = 0x80000005u32 as i32;
    const SYSTEM_EXTENDED_HANDLE_INFORMATION: u32 = 64;
    const OBJECT_NAME_INFORMATION: u32 = 1;
    const OBJECT_TYPE_INFORMATION: u32 = 2;
    const TRACE_PMC_SESSION_INFORMATION: u32 = 27;
    const EVENT_TRACE_CONTROL_STOP: u32 = 1;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const PROCESS_DUP_HANDLE: u32 = 0x0040;
    const PROCESS_TERMINATE: u32 = 0x0001;
    const SYNCHRONIZE: u32 = 0x0010_0000;
    const DUPLICATE_SAME_ACCESS: u32 = 2;
    const WAIT_TIMEOUT: u32 = 258;
    const WAIT_OBJECT_0: u32 = 0;
    const TERMINATION_TIMEOUT_MS: u32 = 5000;
    const DEVICE_PROBE_TIMEOUT_MS: u32 = 250;
    const DEVICE_SCAN_TIMEOUT: Duration = Duration::from_secs(3);
    const FILE_TYPE_UNKNOWN: u32 = 0;
    const FILE_TYPE_CHAR: u32 = 2;
    const MAX_NATIVE_QUERY: usize = 64 * 1024 * 1024;
    const MAX_ETW_SESSIONS: usize = 1024;
    const MAX_CANDIDATE_HANDLES: usize = 4096;
    const DEVICE_NAMES: [&str; 2] = [r"\Device\AMDCpuProfiler0", r"\Device\AMDPCore0"];

    // The WNODE_HEADER union fields are represented by their 64-bit members.
    // These declarations follow the SDK's wmistr.h and evntrace.h layouts.
    #[repr(C)]
    struct WnodeHeader {
        buffer_size: u32,
        provider_id: u32,
        historical_context: u64,
        timestamp: i64,
        guid: [u8; 16],
        client_context: u32,
        flags: u32,
    }

    #[repr(C)]
    struct TraceProperties {
        wnode: WnodeHeader,
        buffer_size: u32,
        minimum_buffers: u32,
        maximum_buffers: u32,
        maximum_file_size: u32,
        log_file_mode: u32,
        flush_timer: u32,
        enable_flags: u32,
        age_limit: i32,
        number_of_buffers: u32,
        free_buffers: u32,
        events_lost: u32,
        buffers_written: u32,
        log_buffers_lost: u32,
        real_time_buffers_lost: u32,
        logger_thread_id: usize,
        log_file_name_offset: u32,
        logger_name_offset: u32,
    }

    #[repr(C)]
    struct TraceBuffer {
        properties: TraceProperties,
        name: [u16; MAX_ETW_SESSION_NAME_UTF16_UNITS + 1],
        file: [u16; MAX_ETW_SESSION_NAME_UTF16_UNITS + 1],
    }

    impl TraceBuffer {
        fn new() -> Self {
            // SAFETY: All fields are integers or arrays of integers; zero is valid.
            let mut buffer: Self = unsafe { std::mem::zeroed() };
            buffer.properties.wnode.buffer_size = size_of::<Self>() as u32;
            buffer.properties.logger_name_offset = offset_of!(Self, name) as u32;
            buffer.properties.log_file_name_offset = offset_of!(Self, file) as u32;
            buffer
        }

        fn identity(&self) -> Result<TraceIdentity> {
            let properties = &self.properties;
            ensure!(
                properties.logger_name_offset as usize == offset_of!(Self, name),
                "Unexpected ETW logger name offset"
            );
            let end = self
                .name
                .iter()
                .position(|&unit| unit == 0)
                .context("Unterminated ETW logger name")?;
            let name = String::from_utf16(&self.name[..end])?;
            let handle = properties.wnode.historical_context;
            ensure!(
                valid_session_identity(&name) && handle != 0,
                "Invalid ETW identity"
            );
            Ok(TraceIdentity {
                name,
                handle,
                guid: properties.wnode.guid,
                logger_thread_id: properties.logger_thread_id,
                timestamp: properties.wnode.timestamp,
            })
        }
    }

    #[repr(C)]
    #[derive(Default)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    // SAFETY: Signatures match the Windows SDK's ETW and process APIs.
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn QueryAllTracesW(
            properties: *mut *mut TraceProperties,
            count: u32,
            actual: *mut u32,
        ) -> u32;
        fn TraceQueryInformation(
            handle: u64,
            class: u32,
            data: *mut c_void,
            size: u32,
            actual: *mut u32,
        ) -> u32;
        fn ControlTraceW(
            handle: u64,
            name: *const u16,
            properties: *mut TraceProperties,
            code: u32,
        ) -> u32;
    }

    // SAFETY: Signatures match the SDK's kernel32 process/handle APIs.
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> RawHandle;
        fn GetCurrentProcess() -> RawHandle;
        fn DuplicateHandle(
            source: RawHandle,
            handle: RawHandle,
            target: RawHandle,
            result: *mut RawHandle,
            access: u32,
            inherit: i32,
            options: u32,
        ) -> i32;
        fn GetFileType(handle: RawHandle) -> u32;
        fn SetLastError(error: u32);
        fn GetLastError() -> u32;
        fn GetProcessTimes(
            process: RawHandle,
            creation: *mut FileTime,
            exit: *mut FileTime,
            kernel: *mut FileTime,
            user: *mut FileTime,
        ) -> i32;
        fn IsProcessCritical(process: RawHandle, critical: *mut i32) -> i32;
        fn WaitForSingleObject(handle: RawHandle, milliseconds: u32) -> u32;
        fn TerminateProcess(process: RawHandle, code: u32) -> i32;
    }

    // SAFETY: These native declarations match the NTSTATUS and pointer-sized ABI.
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtQuerySystemInformation(
            class: u32,
            buffer: *mut c_void,
            size: u32,
            actual: *mut u32,
        ) -> i32;
        fn NtQueryObject(
            handle: RawHandle,
            class: u32,
            buffer: *mut c_void,
            size: u32,
            actual: *mut u32,
        ) -> i32;
    }

    // Aligned storage for variable-length native query results. Never parse beyond
    // the API's reported length, even though the entire allocation is initialized.
    struct QueryBuffer {
        words: Vec<usize>,
        length: usize,
    }

    impl QueryBuffer {
        fn new(bytes: usize) -> Self {
            Self {
                words: vec![0; bytes.div_ceil(size_of::<usize>())],
                length: 0,
            }
        }

        fn capacity_bytes(&self) -> usize {
            self.words.len() * size_of::<usize>()
        }

        fn as_mut_ptr(&mut self) -> *mut c_void {
            self.words.as_mut_ptr().cast()
        }

        fn bytes(&self) -> &[u8] {
            // SAFETY: length is checked against the initialized allocation before assignment.
            unsafe { slice::from_raw_parts(self.words.as_ptr().cast(), self.length) }
        }

        fn set_length(&mut self, length: u32) -> Result<()> {
            ensure!(
                length as usize <= self.capacity_bytes(),
                "Native query length exceeds buffer"
            );
            self.length = length as usize;
            Ok(())
        }
    }

    fn grow_size(current: usize, required: u32, max: usize) -> Result<usize> {
        let next = current.saturating_mul(2).max(required as usize);
        ensure!(next <= max, "Native query exceeded bounded buffer");
        Ok(next)
    }

    fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
        Some(u16::from_le_bytes(
            bytes.get(offset..offset.checked_add(2)?)?.try_into().ok()?,
        ))
    }

    fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
        Some(u32::from_le_bytes(
            bytes.get(offset..offset.checked_add(4)?)?.try_into().ok()?,
        ))
    }

    fn read_usize(bytes: &[u8], offset: usize) -> Option<usize> {
        Some(usize::from_le_bytes(
            bytes
                .get(offset..offset.checked_add(size_of::<usize>())?)?
                .try_into()
                .ok()?,
        ))
    }

    // SDK ETW_PMC_SESSION_INFO: next offset, logger ID, reserved, source
    // count, hook count, then ULONG source IDs and USHORT hook IDs.
    fn parse_pmc_sources(mut bytes: &[u8]) -> Result<BTreeMap<u16, Vec<u32>>> {
        let mut sources = BTreeMap::new();
        while !bytes.is_empty() {
            let next = read_u32(bytes, 0).context("Truncated ETW PMC entry")? as usize;
            let logger = read_u16(bytes, 4).context("Truncated ETW logger ID")?;
            let count = read_u32(bytes, 8).context("Truncated PMC source count")? as usize;
            let hooks = read_u32(bytes, 12).context("Truncated PMC hook count")? as usize;
            let source_end = count
                .checked_mul(4)
                .and_then(|n| n.checked_add(16))
                .context("PMC source count overflow")?;
            let end = hooks
                .checked_mul(2)
                .and_then(|n| n.checked_add(source_end))
                .context("PMC hook count overflow")?;
            let entry_len = if next == 0 { bytes.len() } else { next };
            ensure!(
                end <= entry_len && (next == 0 || next < bytes.len()),
                "Invalid ETW PMC record length"
            );
            let ids = (16..source_end)
                .step_by(4)
                .map(|offset| read_u32(bytes, offset).context("Truncated PMC source ID"))
                .collect::<Result<Vec<_>>>()?;
            ensure!(
                sources.insert(logger, ids).is_none(),
                "Duplicate ETW PMC logger ID"
            );
            if next == 0 {
                break;
            }
            bytes = &bytes[next..];
        }
        Ok(sources)
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct TraceIdentity {
        name: String,
        handle: u64,
        guid: [u8; 16],
        logger_thread_id: usize,
        timestamp: i64,
    }

    impl TraceIdentity {
        fn logger_id(&self) -> u16 {
            // ETW's control trace identifier encodes the logger ID in its low 16 bits.
            self.handle as u16
        }

        fn has_distinguishing_evidence(&self) -> bool {
            // Logger IDs can be reused; the GUID may also be a shared
            // provider GUID. Neither alone distinguishes session instances.
            self.timestamp != 0 || self.logger_thread_id != 0
        }
    }

    fn query_traces() -> Result<Vec<TraceIdentity>> {
        let mut count = 64;
        loop {
            let mut buffers: Vec<_> = (0..count).map(|_| TraceBuffer::new()).collect();
            let mut properties: Vec<_> = buffers
                .iter_mut()
                .map(|b| &mut b.properties as *mut _)
                .collect();
            let mut actual = 0;
            let status = {
                // SAFETY: Each stable buffer contains the header and both advertised string buffers;
                // the pointer array has count entries, and actual is writable.
                unsafe { QueryAllTracesW(properties.as_mut_ptr(), count as u32, &mut actual) }
            };
            if status == ERROR_MORE_DATA || status == ERROR_INSUFFICIENT_BUFFER {
                count = grow_size(count, actual, MAX_ETW_SESSIONS)?;
                continue;
            }
            ensure!(status == 0, "QueryAllTracesW failed (Win32 {status})");
            ensure!(actual as usize <= count, "Invalid ETW logger count");
            return buffers[..actual as usize]
                .iter()
                .map(TraceBuffer::identity)
                .collect();
        }
    }

    fn query_pmc_sources() -> Result<BTreeMap<u16, Vec<u32>>> {
        let mut size = 4096;
        loop {
            let mut buffer = QueryBuffer::new(size);
            let mut actual = 0;
            // SAFETY: SDK class 27 expects trace ID zero and a writable output buffer.
            let status = unsafe {
                TraceQueryInformation(
                    0,
                    TRACE_PMC_SESSION_INFORMATION,
                    buffer.as_mut_ptr(),
                    buffer.capacity_bytes() as u32,
                    &mut actual,
                )
            };
            if status == ERROR_MORE_DATA || status == ERROR_INSUFFICIENT_BUFFER {
                size = grow_size(size, actual, MAX_NATIVE_QUERY)?;
                continue;
            }
            ensure!(
                status == 0,
                "ETW PMC source query unavailable (Win32 {status})"
            );
            buffer.set_length(actual)?;
            return parse_pmc_sources(buffer.bytes());
        }
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct TraceEvidence {
        identity: TraceIdentity,
        sources: Vec<u32>,
    }

    fn match_traces(
        traces: Vec<TraceIdentity>,
        sources: BTreeMap<u16, Vec<u32>>,
    ) -> Result<Vec<TraceEvidence>> {
        let mut evidence = Vec::new();
        for (logger, sources) in sources {
            if sources.is_empty() {
                continue;
            }
            let mut matches = traces.iter().filter(|trace| trace.logger_id() == logger);
            let identity = matches
                .next()
                .context("PMC logger disappeared or is inaccessible")?;
            ensure!(matches.next().is_none(), "Ambiguous ETW PMC logger ID");
            evidence.push(TraceEvidence {
                identity: identity.clone(),
                sources,
            });
        }
        Ok(evidence)
    }

    fn discover_traces() -> Result<Vec<TraceEvidence>> {
        // Bracket source enumeration with trace enumeration to reject churn.
        let before = query_traces()?;
        let sources = query_pmc_sources()?;
        let after = query_traces()?;
        let evidence = match_traces(after, sources)?;
        for entry in &evidence {
            ensure!(
                before.iter().any(|trace| trace == &entry.identity),
                "ETW PMC logger identity changed during discovery"
            );
        }
        Ok(evidence)
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct HandleEntry {
        pid: usize,
        handle: usize,
        object_type: u16,
    }

    fn parse_handles(bytes: &[u8]) -> Result<Vec<HandleEntry>> {
        let word = size_of::<usize>();
        let header = 2 * word;
        let entry_size = 3 * word + 16;
        let count = read_usize(bytes, 0).context("Truncated system handle header")?;
        let end = count
            .checked_mul(entry_size)
            .and_then(|n| n.checked_add(header))
            .context("System handle count overflow")?;
        ensure!(end <= bytes.len(), "Truncated system handle entries");
        (header..end)
            .step_by(entry_size)
            .map(|offset| {
                Ok(HandleEntry {
                    pid: read_usize(bytes, offset + word).context("Invalid handle PID")?,
                    handle: read_usize(bytes, offset + 2 * word).context("Invalid handle value")?,
                    object_type: read_u16(bytes, offset + 3 * word + 6)
                        .context("Invalid handle type")?,
                })
            })
            .collect()
    }

    fn query_handles() -> Result<Vec<HandleEntry>> {
        let mut size = 1024 * 1024;
        loop {
            let mut buffer = QueryBuffer::new(size);
            let mut actual = 0;
            // SAFETY: The aligned output allocation is writable for its supplied capacity.
            let status = unsafe {
                NtQuerySystemInformation(
                    SYSTEM_EXTENDED_HANDLE_INFORMATION,
                    buffer.as_mut_ptr(),
                    buffer.capacity_bytes() as u32,
                    &mut actual,
                )
            };
            if matches!(
                status,
                STATUS_INFO_LENGTH_MISMATCH | STATUS_BUFFER_TOO_SMALL | STATUS_BUFFER_OVERFLOW
            ) {
                size = grow_size(size, actual, MAX_NATIVE_QUERY)?;
                continue;
            }
            ensure!(
                status == 0,
                "System handle query failed (NTSTATUS {status:#x})"
            );
            buffer.set_length(actual)?;
            return parse_handles(buffer.bytes());
        }
    }

    fn file_object_type(handles: &[HandleEntry], probe: &File) -> Result<u16> {
        // A harmless NUL file reveals the per-boot type index without opening a PMC driver.
        handles
            .iter()
            .find(|entry| {
                entry.pid == std::process::id() as usize
                    && entry.handle == probe.as_raw_handle() as usize
            })
            .map(|entry| entry.object_type)
            .context("Cannot identify native File handle type")
    }

    fn parse_object_name(bytes: &[u8]) -> Result<String> {
        let length = read_u16(bytes, 0).context("Truncated object name length")? as usize;
        let max_length = read_u16(bytes, 2).context("Truncated object name capacity")? as usize;
        if length == 0 {
            return Ok(String::new());
        }
        let address =
            read_usize(bytes, size_of::<usize>()).context("Truncated object name pointer")?;
        let offset = address
            .checked_sub(bytes.as_ptr() as usize)
            .context("External object name pointer")?;
        ensure!(
            length <= max_length
                && length % 2 == 0
                && offset % 2 == 0
                && offset >= 2 * size_of::<usize>(),
            "Malformed native object name"
        );
        let end = offset
            .checked_add(length)
            .context("Object name range overflow")?;
        let name = bytes
            .get(offset..end)
            .context("Object name outside native buffer")?;
        let units: Vec<_> = name
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        Ok(String::from_utf16(&units)?)
    }

    fn query_object_string(handle: &SafeHandle, class: u32) -> Result<String> {
        let mut size = 4096;
        loop {
            let mut buffer = QueryBuffer::new(size);
            let mut actual = 0;
            // SAFETY: The owned handle stays live, and the aligned output buffer is writable.
            // Type information queries only object-manager metadata. The caller
            // requests name information only for verified File handles after
            // rejecting disk/pipe types.
            let status = unsafe {
                NtQueryObject(
                    handle.as_raw_handle(),
                    class,
                    buffer.as_mut_ptr(),
                    buffer.capacity_bytes() as u32,
                    &mut actual,
                )
            };
            if matches!(
                status,
                STATUS_INFO_LENGTH_MISMATCH | STATUS_BUFFER_TOO_SMALL | STATUS_BUFFER_OVERFLOW
            ) {
                size = grow_size(size, actual, 64 * 1024)?;
                continue;
            }
            ensure!(
                status == 0,
                "Driver object name query failed (NTSTATUS {status:#x})"
            );
            buffer.set_length(actual)?;
            return parse_object_name(buffer.bytes());
        }
    }

    fn candidate_profiler(name: &str) -> bool {
        // Candidate selection limits object-name queries on arbitrary File handles.
        // A name is never sufficient evidence of a holder.
        [
            "AMDuProfPcm.exe",
            "AMDuProfCLI.exe",
            "AMDuProf.exe",
            "AMDuProfSys.exe",
            "AMDProfilerService.exe",
            "AMDProfilerLoadService.exe",
        ]
        .iter()
        .any(|candidate| name.eq_ignore_ascii_case(candidate))
    }

    fn evictable_profiler(name: &str) -> bool {
        // A persistent AMD service or GUI may open the driver without owning
        // the conflicting counters. Restrict termination to known collectors.
        ["AMDuProfPcm.exe", "AMDuProfCLI.exe"]
            .iter()
            .any(|candidate| name.eq_ignore_ascii_case(candidate))
    }

    fn is_pmc_device(name: &str) -> bool {
        DEVICE_NAMES
            .iter()
            .any(|device| name.eq_ignore_ascii_case(device))
    }

    fn open_instance(pid: u32, rights: u32) -> Result<SafeHandle> {
        // SAFETY: Scalar PID and rights; a successful call yields a new owned process handle.
        let raw = unsafe { OpenProcess(rights, 0, pid) };
        // SAFETY: The return is either null or uniquely owned and CloseHandle-compatible.
        unsafe { SafeHandle::from_raw_owned(raw) }.ok_or_else(|| io::Error::last_os_error().into())
    }

    fn creation_time(handle: &SafeHandle) -> Result<u64> {
        let mut creation = FileTime::default();
        let mut exit = FileTime::default();
        let mut kernel = FileTime::default();
        let mut user = FileTime::default();
        // SAFETY: The process handle stays live and four initialized FILETIME buffers are writable.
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
            return Err(io::Error::last_os_error().into());
        }
        Ok((u64::from(creation.high) << 32) | u64::from(creation.low))
    }

    fn is_alive(handle: &SafeHandle) -> bool {
        // SAFETY: The process handle is owned with SYNCHRONIZE access; zero wait does not block.
        unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) == WAIT_TIMEOUT }
    }

    fn is_critical(handle: &SafeHandle) -> Result<bool> {
        let mut critical = 0;
        // SAFETY: The handle has query access and critical is a writable BOOL.
        if unsafe { IsProcessCritical(handle.as_raw_handle(), &mut critical) } == 0 {
            return Err(io::Error::last_os_error().into());
        }
        Ok(critical != 0)
    }

    fn duplicate_handle(source: RawHandle, value: usize) -> Result<SafeHandle> {
        let mut raw = ptr::null_mut();
        // SAFETY: Source process stays live; the numeric handle is used only as a
        // DuplicateHandle input, never dereferenced or closed in the source process.
        // The current-process pseudo handle is borrowed, not owned.
        if unsafe {
            DuplicateHandle(
                source,
                value as RawHandle,
                GetCurrentProcess(),
                &mut raw,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        } == 0
        {
            return Err(io::Error::last_os_error().into());
        }
        // SAFETY: DuplicateHandle created a new owned handle in the current process.
        unsafe { SafeHandle::from_raw_owned(raw) }.context("Invalid duplicated file handle")
    }

    type ProbeResult = Result<Option<String>>;

    // Both GetFileType and NtQueryObject may invoke a driver callback that
    // never returns. Closing the duplicate can also run driver code. There is
    // no safe way to forcibly terminate a Rust thread inside such a callback.
    // Track at most one worker for the entire process, retaining its JoinHandle
    // and at most one duplicated device handle until it finishes or the OS
    // tears down this process. No new worker may start while one is outstanding.
    // The worker never acquires the slot lock and never performs eviction.
    struct ProbeSlot(Mutex<Option<JoinHandle<ProbeResult>>>);

    static DEVICE_PROBE: ProbeSlot = ProbeSlot(Mutex::new(None));

    impl ProbeSlot {
        fn run<F, J>(&self, timeout_ms: u32, prepare: F) -> Result<ProbeResult>
        where
            F: FnOnce() -> Result<J>,
            J: FnOnce() -> ProbeResult + Send + 'static,
        {
            // A concurrent caller must fail immediately, even while the owner
            // is waiting for its bounded timeout. No worker holds this lock.
            let mut slot = self.0.try_lock().map_err(|_| {
                anyhow!(
                "Device probe unavailable; another inspection is active or the slot is poisoned"
            )
            })?;
            if let Some(worker) = slot.as_ref() {
                ensure!(
                    wait_probe(worker, 0) == WAIT_OBJECT_0,
                    "Previous device probe still outstanding; holder is opaque"
                );
                // Discard the late result; it is no longer live evidence.
                let _ = slot.take().expect("checked worker").join();
            }
            *slot = Some(
                thread::Builder::new()
                    .name("zen2top-device-probe".to_owned())
                    .spawn(prepare()?)
                    .context("Cannot start device probe")?,
            );
            let status = wait_probe(slot.as_ref().expect("started worker"), timeout_ms);
            ensure!(
                status == WAIT_OBJECT_0,
                "Device probe did not complete (wait result {status}); holder is opaque"
            );
            // The OS thread is signaled, including completion of all handle
            // drops, so joining cannot wait for the device callback.
            slot.take()
                .expect("completed worker")
                .join()
                .map_err(|_| anyhow!("Device probe worker panicked"))
        }
    }

    fn wait_probe(worker: &JoinHandle<ProbeResult>, timeout_ms: u32) -> u32 {
        // SAFETY: JoinHandle owns a live, waitable Windows thread handle.
        // Timeout is bounded; waiting does not terminate or mutate the thread.
        unsafe { WaitForSingleObject(worker.as_raw_handle(), timeout_ms) }
    }

    fn inspect_device_handle(handle: SafeHandle) -> ProbeResult {
        // The numeric source handle may have been recycled after the snapshot.
        ensure!(
            query_object_string(&handle, OBJECT_TYPE_INFORMATION)? == "File",
            "Candidate handle is no longer a File object"
        );
        // SAFETY: The error slot is thread-local and the duplicated handle is live.
        let (kind, error) = unsafe {
            SetLastError(0);
            let kind = GetFileType(handle.as_raw_handle());
            (kind, GetLastError())
        };
        ensure!(
            kind != FILE_TYPE_UNKNOWN || error == 0,
            "GetFileType failed (Win32 {error})"
        );
        // Avoid name queries on disk and pipe handles even in the isolated
        // worker. Device-like handle callbacks remain potentially blocking.
        if kind != FILE_TYPE_UNKNOWN && kind != FILE_TYPE_CHAR {
            return Ok(None);
        }
        let name = query_object_string(&handle, OBJECT_NAME_INFORMATION)?;
        Ok(is_pmc_device(&name).then_some(name))
    }

    #[derive(Debug)]
    struct DeviceProbeAborted;

    impl std::fmt::Display for DeviceProbeAborted {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("Driver handle scan aborted; retry or use --no-pmu")
        }
    }

    fn probe_timeout_ms(deadline: Instant) -> Result<u32> {
        let remaining = deadline
            .saturating_duration_since(Instant::now())
            .as_millis();
        ensure!(remaining > 0, "Driver handle scan deadline expired");
        Ok(remaining.min(u128::from(DEVICE_PROBE_TIMEOUT_MS)) as u32)
    }

    fn probe_device(process: &SafeHandle, value: usize, deadline: Instant) -> Result<ProbeResult> {
        let timeout = probe_timeout_ms(deadline).context(DeviceProbeAborted)?;
        DEVICE_PROBE
            .run(timeout, || {
                // SAFETY: GetCurrentProcess returns a borrowed pseudo handle.
                let current = unsafe { GetCurrentProcess() };
                // Copy only the already retained process handle on the caller.
                // The worker creates and closes the potentially blocking device
                // duplicate itself, even if the caller times out.
                let source = duplicate_handle(current, process.as_raw_handle() as usize)?;
                Ok(move || {
                    let handle = duplicate_handle(source.as_raw_handle(), value)?;
                    drop(source);
                    inspect_device_handle(handle)
                })
            })
            .context(DeviceProbeAborted)
    }

    fn inspect_driver_handles(
        process: &SafeHandle,
        pid: u32,
        handles: &[HandleEntry],
        file_type: u16,
        deadline: Instant,
    ) -> Result<Vec<String>> {
        let mut devices = Vec::new();
        let mut incomplete = false;
        for (index, entry) in handles
            .iter()
            .filter(|entry| entry.pid == pid as usize && entry.object_type == file_type)
            .enumerate()
        {
            ensure!(
                index < MAX_CANDIDATE_HANDLES,
                "Candidate handle inspection limit reached"
            );
            // A timeout or occupied slot invalidates the entire candidate,
            // even if an earlier handle matched. Do not retry in this scan.
            match probe_device(process, entry.handle, deadline)? {
                Ok(Some(name)) => {
                    if !devices
                        .iter()
                        .any(|device: &String| device.eq_ignore_ascii_case(&name))
                    {
                        devices.push(name);
                    }
                }
                Ok(None) => {}
                Err(_) => incomplete = true,
            }
        }
        ensure!(
            !devices.is_empty() || !incomplete,
            "Candidate driver handle inspection incomplete"
        );
        Ok(devices)
    }

    #[derive(Debug)]
    struct ProcessEvidence {
        pid: u32,
        path: String,
        creation: u64,
        devices: Vec<String>,
        // Retain the actual process object throughout the prompt lifetime.
        process: SafeHandle,
    }

    fn inspect_process(
        pid: u32,
        handles: &[HandleEntry],
        file_type: u16,
        deadline: Instant,
    ) -> Result<Option<(PmcOccupant, ProcessEvidence)>> {
        let process = open_instance(
            pid,
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_DUP_HANDLE | SYNCHRONIZE,
        )?;
        ensure!(is_alive(&process), "Candidate profiler exited");
        let path = process::process_image_path(&process)?
            .into_os_string()
            .into_string()
            .map_err(|_| anyhow!("Invalid UTF-16 candidate process path"))?;
        let name = executable_basename(&path).context("Invalid candidate process name")?;
        ensure!(
            candidate_profiler(name),
            "Candidate process identity changed"
        );
        let creation = creation_time(&process)?;
        let devices = inspect_driver_handles(&process, pid, handles, file_type, deadline)?;
        if devices.is_empty() {
            return Ok(None);
        }
        ensure!(
            is_alive(&process),
            "Candidate profiler exited during inspection"
        );
        let mut occupant = classify_occupant(
            PmcOccupantKind::CompetingProcess,
            name,
            Some(pid),
            Some(path.clone()),
            None,
        );
        if !evictable_profiler(name) {
            occupant.evictable = false;
            occupant.refusal_reason = Some(
                "Refused: AMD service or non-collector application; a driver handle does not prove exclusive PMC ownership.".to_owned(),
            );
        } else if pid == std::process::id() || is_critical(&process).unwrap_or(true) {
            occupant.evictable = false;
            occupant.refusal_reason =
                Some("Refused: current, critical, or protected process.".to_owned());
        }
        Ok(Some((
            occupant,
            ProcessEvidence {
                pid,
                path,
                creation,
                devices,
                process,
            },
        )))
    }

    fn discover_processes() -> Result<(Vec<(PmcOccupant, ProcessEvidence)>, bool)> {
        let deadline = Instant::now() + DEVICE_SCAN_TIMEOUT;
        let candidates = process::enumerate_processes()?;
        let probe = File::open("NUL").context("Open harmless File type probe")?;
        let handles = query_handles()?;
        let file_type = file_object_type(&handles, &probe)?;
        let mut evidence = Vec::new();
        let mut incomplete = false;
        for candidate in candidates
            .iter()
            .filter(|candidate| candidate_profiler(&candidate.name))
        {
            match inspect_process(candidate.pid, &handles, file_type, deadline) {
                Ok(Some(entry)) => evidence.push(entry),
                Ok(None) => {}
                // A failed bounded probe invalidates driver discovery for
                // this scan. Do not retry even if the worker has since exited.
                Err(error) if error.is::<DeviceProbeAborted>() => return Err(error),
                Err(_) => incomplete = true,
            }
        }
        Ok((evidence, incomplete))
    }

    enum Evidence {
        Trace(TraceEvidence),
        Process(ProcessEvidence),
    }

    /// Live evidence associated with one contention warning. Keep this value
    /// alive until the user resolves the prompt. Deserialized reports have no
    /// authority to stop a session or terminate a process.
    pub struct LivePmcContention {
        report: PmcContentionReport,
        evidence: Vec<(PmcOccupant, Evidence)>,
    }

    impl LivePmcContention {
        /// Discover possible holders after a real PMU busy failure.
        /// Access denial and unsupported queries are represented as opaque holders.
        pub fn discover() -> Self {
            Self::from_discovery(discover_traces(), discover_processes())
        }

        fn from_discovery(
            traces: Result<Vec<TraceEvidence>>,
            processes: Result<(Vec<(PmcOccupant, ProcessEvidence)>, bool)>,
        ) -> Self {
            let mut evidence = Vec::new();
            let mut unknown = Vec::new();
            match traces {
                Ok(traces) => {
                    for trace in traces {
                        let mut occupant = classify_occupant(
                            PmcOccupantKind::EtwPmcSession,
                            &trace.identity.name,
                            None,
                            None,
                            Some(trace.identity.name.clone()),
                        );
                        if !trace.identity.has_distinguishing_evidence() {
                            occupant.evictable = false;
                            occupant.refusal_reason = Some(
                                "Refused: ETW session lacks distinguishing live identity evidence."
                                    .to_owned(),
                            );
                        }
                        evidence.push((occupant, Evidence::Trace(trace)));
                    }
                }
                Err(error) => unknown.push(format!("ETW: {error:#}")),
            }
            match processes {
                Ok((processes, incomplete)) => {
                    evidence.extend(
                        processes
                            .into_iter()
                            .map(|(occupant, process)| (occupant, Evidence::Process(process))),
                    );
                    if incomplete {
                        unknown.push(
                            "Some profiler processes or handles could not be inspected.".to_owned(),
                        );
                    }
                }
                Err(error) => unknown.push(format!("Driver handles: {error:#}")),
            }
            let mut occupants: Vec<_> = evidence
                .iter()
                .map(|(occupant, _)| occupant.clone())
                .collect();
            if !occupants.iter().any(|occupant| occupant.evictable) || !unknown.is_empty() {
                let mut occupant = classify_occupant(
                    PmcOccupantKind::UnknownProtectedHolder,
                    "Unknown / Protected PMC holder",
                    None,
                    None,
                    None,
                );
                if !unknown.is_empty() {
                    occupant.refusal_reason = Some(format!(
                        "Refused: incomplete live discovery. {}",
                        unknown.join(" ")
                    ));
                }
                occupants.push(occupant);
            }
            Self {
                report: PmcContentionReport {
                    detected: true,
                    occupants,
                    summary: "PMC hardware counters are busy. Identified targets have live ETW source or known AMD driver handle evidence; this indicates possible contenders, not proof of exclusive ownership. Other holders may be opaque.".to_owned(),
                    remediation: "Review the exact targets before confirming. Stopping an ETW session interrupts tracing; terminating a profiler can lose its work. Retry, close the competing profiler manually, or use --no-pmu.".to_owned(),
                },
                evidence,
            }
        }

        pub fn report(&self) -> &PmcContentionReport {
            &self.report
        }

        /// Only the report from this discovery and a confirmed interactive prompt
        /// can reach the private native executor. Revalidate each target immediately
        /// before acting; headless mode never reaches the executor.
        pub fn apply_confirmed(
            &self,
            state: &EvictionPromptState,
            headless: bool,
        ) -> Result<EvictionDecision> {
            self.apply_with(state, headless, &mut NativeExecutor(&self.evidence))
        }

        fn apply_with(
            &self,
            state: &EvictionPromptState,
            headless: bool,
            executor: &mut impl EvictionExecutor,
        ) -> Result<EvictionDecision> {
            if headless {
                return Ok(EvictionDecision::HeadlessExitContention);
            }
            ensure!(
                state.report() == &self.report,
                "Eviction prompt does not match live discovery"
            );
            apply_confirmed_eviction(state, false, executor)
        }
    }

    struct NativeExecutor<'a>(&'a [(PmcOccupant, Evidence)]);

    impl EvictionExecutor for NativeExecutor<'_> {
        fn evict_occupant(&mut self, occupant: &PmcOccupant) -> Result<()> {
            ensure!(
                occupant.evictable
                    && occupant.refusal_reason.is_none()
                    && identity_refusal(occupant).is_none(),
                "Unsafe PMC eviction target"
            );
            let mut matches = self.0.iter().filter(|(candidate, _)| candidate == occupant);
            let (_, evidence) = matches.next().context("No live PMC evidence for target")?;
            ensure!(matches.next().is_none(), "Ambiguous live PMC evidence");
            match evidence {
                Evidence::Trace(trace) => stop_trace(trace),
                Evidence::Process(process) => terminate_profiler(process),
            }
        }
    }

    fn stop_trace(trace: &TraceEvidence) -> Result<()> {
        let name: Vec<_> = trace.identity.name.encode_utf16().chain([0]).collect();
        verify_trace(trace, &discover_traces()?)?;
        let mut buffer = TraceBuffer::new();
        // SAFETY: The exact revalidated session name is NUL-terminated and the
        // properties buffer is initialized. Using the name avoids stopping a
        // different-name session that recycled the logger ID. ETW provides no
        // atomic compare-and-stop operation: same-name recreation between
        // verification and stop remains a residual race. No host is terminated.
        let status = unsafe {
            ControlTraceW(
                0,
                name.as_ptr(),
                &mut buffer.properties,
                EVENT_TRACE_CONTROL_STOP,
            )
        };
        ensure!(
            status == 0,
            "ETW session stop failed (Win32 {status}); retry or use --no-pmu"
        );
        Ok(())
    }

    fn verify_trace(trace: &TraceEvidence, current: &[TraceEvidence]) -> Result<()> {
        ensure!(
            valid_session_identity(&trace.identity.name)
                && trace.identity.has_distinguishing_evidence()
                && !trace.sources.is_empty(),
            "ETW PMC session lacks distinguishing identity or source evidence"
        );
        ensure!(
            current
                .iter()
                .filter(|candidate| *candidate == trace)
                .count()
                == 1,
            "ETW PMC identity or source evidence changed; rediscover before confirming"
        );
        Ok(())
    }

    fn terminate_profiler(evidence: &ProcessEvidence) -> Result<()> {
        ensure!(
            evidence.pid != std::process::id()
                && is_alive(&evidence.process)
                && !is_critical_os_process(&evidence.path),
            "Process is no longer a safe eviction target"
        );
        // Re-open with termination rights only after confirmation, and retain the
        // original process object while validating its creation time and image.
        let handle = open_instance(
            evidence.pid,
            PROCESS_QUERY_LIMITED_INFORMATION
                | PROCESS_DUP_HANDLE
                | PROCESS_TERMINATE
                | SYNCHRONIZE,
        )
        .context("Cannot open confirmed profiler for termination")?;
        ensure!(
            creation_time(&handle)? == evidence.creation && is_alive(&handle),
            "Profiler process instance changed"
        );
        let path = process::process_image_path(&handle)?
            .into_os_string()
            .into_string()
            .map_err(|_| anyhow!("Invalid UTF-16 profiler path"))?;
        ensure!(
            path == evidence.path
                && executable_basename(&path).is_some_and(evictable_profiler)
                && !is_critical_os_process(&path)
                && !is_critical(&handle)?,
            "Critical or changed profiler process"
        );
        let deadline = Instant::now() + DEVICE_SCAN_TIMEOUT;
        let probe = File::open("NUL")?;
        let handles = query_handles()?;
        let file_type = file_object_type(&handles, &probe)?;
        let devices = inspect_driver_handles(&handle, evidence.pid, &handles, file_type, deadline)?;
        ensure!(
            devices.iter().any(|device| evidence
                .devices
                .iter()
                .any(|old| device.eq_ignore_ascii_case(old))),
            "Profiler no longer holds the observed PMC driver"
        );
        ensure!(
            is_alive(&evidence.process) && is_alive(&handle) && !is_critical(&handle)?,
            "Profiler became critical or exited"
        );
        // SAFETY: This exact retained process instance has been confirmed by the
        // caller, revalidated, and checked against both OS critical status and
        // the blocklist. Termination never uses an unverified PID or name.
        if unsafe { TerminateProcess(handle.as_raw_handle(), 1) } == 0 {
            return Err(io::Error::last_os_error())
                .context("Confirmed profiler termination failed");
        }
        // SAFETY: The exact terminated process handle has SYNCHRONIZE access.
        // TerminateProcess is asynchronous; confirm exit before resuming PMU use.
        let waited = unsafe { WaitForSingleObject(handle.as_raw_handle(), TERMINATION_TIMEOUT_MS) };
        ensure!(waited == WAIT_OBJECT_0,
            "Confirmed profiler termination did not complete (wait result {waited}); retry or use --no-pmu");
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn trace(name: &str, logger: u16) -> TraceIdentity {
            TraceIdentity {
                name: name.to_owned(),
                handle: 0xffff_ffff_0000_0000 | u64::from(logger),
                guid: [logger as u8; 16],
                logger_thread_id: usize::from(logger) + 100,
                timestamp: 0,
            }
        }

        fn pmc_entry(logger: u16, sources: &[u32], next: u32) -> Vec<u8> {
            let mut bytes = vec![0; 16 + sources.len() * 4];
            bytes[..4].copy_from_slice(&next.to_le_bytes());
            bytes[4..6].copy_from_slice(&logger.to_le_bytes());
            bytes[8..12].copy_from_slice(&(sources.len() as u32).to_le_bytes());
            for (index, source) in sources.iter().enumerate() {
                let offset = 16 + index * 4;
                bytes[offset..offset + 4].copy_from_slice(&source.to_le_bytes());
            }
            bytes
        }

        #[test]
        fn actual_sources_not_logger_name_select_etw_occupant() {
            let mut bytes = pmc_entry(7, &[], 16);
            bytes.extend(pmc_entry(8, &[19, 20], 0));
            let sources = parse_pmc_sources(&bytes).unwrap();
            let evidence = match_traces(
                vec![trace("SHS-suspect", 7), trace("Ordinary-name", 8)],
                sources,
            )
            .unwrap();
            assert_eq!(evidence.len(), 1);
            assert_eq!(evidence[0].identity.name, "Ordinary-name");
            assert_eq!(evidence[0].sources, [19, 20]);
            assert!(match_traces(vec![], parse_pmc_sources(&bytes).unwrap()).is_err());
            assert!(match_traces(
                vec![trace("A", 8), trace("B", 8)],
                parse_pmc_sources(&bytes).unwrap()
            )
            .is_err());
        }

        #[test]
        fn malformed_source_records_are_rejected() {
            let mut duplicate = pmc_entry(3, &[1], 20);
            duplicate.extend(pmc_entry(3, &[2], 0));
            assert!(parse_pmc_sources(&duplicate).is_err());
            assert!(parse_pmc_sources(&pmc_entry(3, &[1], 20)).is_err());
            assert!(parse_pmc_sources(&pmc_entry(3, &[1], 8)).is_err());
            let mut invalid_count = pmc_entry(3, &[1], 0);
            invalid_count[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
            assert!(parse_pmc_sources(&invalid_count).is_err());
            assert!(parse_pmc_sources(&[0; 15]).is_err());
        }

        #[test]
        fn native_handle_and_object_name_parsers_check_bounds() {
            let word = size_of::<usize>();
            let mut bytes = vec![0; 5 * word + 16];
            bytes[..word].copy_from_slice(&1usize.to_le_bytes());
            bytes[3 * word..4 * word].copy_from_slice(&123usize.to_le_bytes());
            bytes[4 * word..5 * word].copy_from_slice(&456usize.to_le_bytes());
            bytes[5 * word + 6..5 * word + 8].copy_from_slice(&37u16.to_le_bytes());
            assert_eq!(
                parse_handles(&bytes).unwrap(),
                [HandleEntry {
                    pid: 123,
                    handle: 456,
                    object_type: 37,
                }]
            );
            assert!(parse_handles(&bytes[..bytes.len() - 1]).is_err());
            let units: Vec<u16> = DEVICE_NAMES[0].encode_utf16().collect();
            let len = units.len() * 2;
            let mut object = vec![0u8; 2 * word + len];
            object[..2].copy_from_slice(&(len as u16).to_le_bytes());
            object[2..4].copy_from_slice(&(len as u16).to_le_bytes());
            let pointer = object.as_ptr() as usize + 2 * word;
            object[word..2 * word].copy_from_slice(&pointer.to_le_bytes());
            for (index, unit) in units.iter().enumerate() {
                let offset = 2 * word + index * 2;
                object[offset..offset + 2].copy_from_slice(&unit.to_le_bytes());
            }
            assert!(is_pmc_device(&parse_object_name(&object).unwrap()));
            assert!(parse_object_name(&object[..object.len() - 1]).is_err());
            object[word..2 * word].copy_from_slice(&usize::MAX.to_le_bytes());
            assert!(parse_object_name(&object).is_err());
            assert!(!is_pmc_device(r"\Device\AMDCpuProfiler0\other"));
            assert!(!is_pmc_device(r"\Device\AMDCpuProfiler01"));
            assert!(candidate_profiler("amduprofpcm.EXE"));
            assert!(!candidate_profiler("unrelated-amduprofpcm.exe"));
            assert!(evictable_profiler("AMDuProfPcm.exe"));
            assert!(evictable_profiler("AMDuProfCLI.exe"));
            for name in [
                "AMDProfilerLoadService.exe",
                "AMDProfilerService.exe",
                "AMDuProf.exe",
                "AMDuProfSys.exe",
            ] {
                assert!(candidate_profiler(name));
                assert!(!evictable_profiler(name));
            }
        }

        #[test]
        fn device_probe_timeout_keeps_one_worker_and_reaps_only_after_completion() {
            use std::{sync::mpsc, time::Duration};

            let slot = ProbeSlot(Mutex::new(None));
            let (release, blocked) = mpsc::channel();
            let (started, did_start) = mpsc::channel();
            let (finished, did_finish) = mpsc::channel();
            // A synthetic callback blocks until explicitly released. Even
            // if the scheduler delays its start, the slot must retain it.
            let timeout = slot.run(10, || {
                Ok(move || {
                    started.send(()).unwrap();
                    blocked.recv().unwrap();
                    finished.send(()).unwrap();
                    Ok(Some("stale result".to_owned()))
                })
            });
            assert!(timeout.is_err());
            did_start.recv_timeout(Duration::from_secs(5)).unwrap();
            for _ in 0..3 {
                assert!(slot
                    .run(10, || -> Result<fn() -> ProbeResult> {
                        panic!("busy slot must refuse before preparing another handle")
                    })
                    .is_err());
            }
            assert_eq!(
                wait_probe(slot.0.lock().unwrap().as_ref().unwrap(), 0),
                WAIT_TIMEOUT
            );
            release.send(()).unwrap();
            did_finish.recv_timeout(Duration::from_secs(5)).unwrap();
            // Test-only bounded wait observes OS thread exit; production only
            // reaps a signaled worker and never joins an outstanding callback.
            assert_eq!(
                wait_probe(slot.0.lock().unwrap().as_ref().unwrap(), 5000),
                WAIT_OBJECT_0
            );
            let result = slot
                .run(5000, || Ok(|| Ok(Some("fresh result".to_owned()))))
                .unwrap()
                .unwrap();
            assert_eq!(result.as_deref(), Some("fresh result"));
            assert!(slot.0.lock().unwrap().is_none());
        }

        #[test]
        fn concurrent_probe_refuses_without_waiting_for_active_slot_lock() {
            let slot = ProbeSlot(Mutex::new(None));
            let guard = slot.0.lock().unwrap();
            assert!(slot
                .run(5000, || -> Result<fn() -> ProbeResult> {
                    panic!("locked slot must refuse before preparing a worker")
                })
                .is_err());
            drop(guard);
            assert!(slot
                .run(5000, || Ok(|| Ok(None)))
                .unwrap()
                .unwrap()
                .is_none());
        }

        #[test]
        fn device_scan_deadline_caps_each_probe_and_refuses_expired_scans() {
            let now = Instant::now();
            assert_eq!(
                probe_timeout_ms(now + Duration::from_secs(10)).unwrap(),
                DEVICE_PROBE_TIMEOUT_MS
            );
            let remaining = probe_timeout_ms(Instant::now() + Duration::from_millis(100));
            if let Ok(remaining) = remaining {
                assert!(remaining <= 100);
            }
            let error = probe_timeout_ms(now)
                .context(DeviceProbeAborted)
                .unwrap_err();
            assert!(error.is::<DeviceProbeAborted>());
        }

        #[test]
        fn refused_only_trace_evidence_reports_unknown_and_cannot_stop() {
            let mut identity = trace("No-instance-evidence", 7);
            identity.logger_thread_id = 0;
            identity.timestamp = 0;
            let evidence = TraceEvidence {
                identity,
                sources: vec![1],
            };
            assert!(verify_trace(&evidence, std::slice::from_ref(&evidence)).is_err());
            let live = LivePmcContention::from_discovery(Ok(vec![evidence]), Ok((vec![], false)));
            assert_eq!(live.report().occupants.len(), 2);
            assert_eq!(
                live.report().occupants[0].kind,
                PmcOccupantKind::EtwPmcSession
            );
            assert_eq!(
                live.report().occupants[1].kind,
                PmcOccupantKind::UnknownProtectedHolder
            );
            assert!(live
                .report()
                .occupants
                .iter()
                .all(|occupant| !occupant.evictable));
            let mut state = EvictionPromptState::new(live.report().clone());
            state.set_confirm(true);
            assert_eq!(
                live.apply_confirmed(&state, false).unwrap(),
                EvictionDecision::RefusedUnsafeOccupant
            );
        }

        #[test]
        fn inaccessible_and_unproven_holders_are_opaque() {
            for live in [
                LivePmcContention::from_discovery(
                    Err(io::Error::from_raw_os_error(5).into()),
                    Err(io::Error::from_raw_os_error(5).into()),
                ),
                LivePmcContention::from_discovery(Ok(vec![]), Ok((vec![], true))),
                LivePmcContention::from_discovery(Ok(vec![]), Ok((vec![], false))),
            ] {
                let report = live.report();
                assert!(report.detected);
                assert_eq!(report.occupants.len(), 1);
                assert_eq!(
                    report.occupants[0].kind,
                    PmcOccupantKind::UnknownProtectedHolder
                );
                assert!(!report.occupants[0].evictable);
                let mut state = EvictionPromptState::new(report.clone());
                state.set_confirm(true);
                assert_eq!(
                    live.apply_confirmed(&state, false).unwrap(),
                    EvictionDecision::RefusedUnsafeOccupant
                );
            }
        }

        #[derive(Default)]
        struct TestExecutor(usize);

        impl EvictionExecutor for TestExecutor {
            fn evict_occupant(&mut self, _: &PmcOccupant) -> Result<()> {
                self.0 += 1;
                Ok(())
            }
        }

        #[test]
        fn native_entry_gate_and_revalidation_never_act_on_stale_evidence() {
            let original = TraceEvidence {
                identity: trace("Ordinary-name", 7),
                sources: vec![1],
            };
            let live =
                LivePmcContention::from_discovery(Ok(vec![original.clone()]), Ok((vec![], false)));
            let mut state = EvictionPromptState::new(live.report().clone());
            let mut executor = TestExecutor::default();
            assert_eq!(
                live.apply_with(&state, false, &mut executor).unwrap(),
                EvictionDecision::Declined
            );
            state.set_confirm(true);
            assert_eq!(
                live.apply_with(&state, true, &mut executor).unwrap(),
                EvictionDecision::HeadlessExitContention
            );
            let mut foreign_report = live.report().clone();
            foreign_report.occupants[0].session_name = Some("different".to_owned());
            let mut foreign_state = EvictionPromptState::new(foreign_report);
            foreign_state.set_confirm(true);
            assert!(live
                .apply_with(&foreign_state, false, &mut executor)
                .is_err());
            assert_eq!(executor.0, 0);
            assert_eq!(
                live.apply_with(&state, false, &mut executor).unwrap(),
                EvictionDecision::ConfirmedEvict
            );
            assert_eq!(executor.0, 1);

            assert!(verify_trace(&original, std::slice::from_ref(&original)).is_ok());
            assert!(verify_trace(&original, &[]).is_err());
            let mut stale = original.clone();
            stale.identity.logger_thread_id += 1;
            assert!(verify_trace(&original, &[stale]).is_err());
            let mut stale = original.clone();
            stale.sources = vec![2];
            assert!(verify_trace(&original, &[stale]).is_err());
            let mut forged = live.report().occupants[0].clone();
            forged.name = "different".to_owned();
            assert!(NativeExecutor(&live.evidence)
                .evict_occupant(&forged)
                .is_err());
        }

        /// Explicitly invoked on a host with a collector owned by the operator.
        /// Does not start, stop, terminate, or configure any process or session.
        #[test]
        #[ignore = "read-only hardware observation; requires operator-coordinated collector"]
        fn live_read_only_discovery() {
            let live = LivePmcContention::discover();
            eprintln!("{:#?}", live.report());
            if let Some(pid) = std::env::var_os("ZEN2TOP_PMC_DISCOVERY_PID") {
                let pid: u32 = pid.to_str().unwrap().parse().unwrap();
                assert!(
                    live.report().occupants.iter().any(|occupant| {
                        occupant.kind == PmcOccupantKind::CompetingProcess
                            && occupant.pid == Some(pid)
                    }),
                    "owned collector {pid} not identified by actual driver-handle evidence"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct RecordingExecutor(Vec<String>);

    impl EvictionExecutor for RecordingExecutor {
        fn evict_occupant(&mut self, occupant: &PmcOccupant) -> anyhow::Result<()> {
            self.0.push(
                occupant
                    .session_name
                    .clone()
                    .unwrap_or_else(|| occupant.name.clone()),
            );
            Ok(())
        }
    }

    fn session(name: &str) -> PmcOccupant {
        classify_occupant(
            PmcOccupantKind::EtwPmcSession,
            "ETW session",
            None,
            None,
            Some(name.to_owned()),
        )
    }

    fn confirmed_sessions(first: &str, second: &str) -> EvictionPromptState {
        let mut state = EvictionPromptState::new(PmcContentionReport {
            detected: true,
            occupants: vec![session(first), session(second)],
            summary: "PMC busy".to_owned(),
            remediation: "Review contention".to_owned(),
        });
        state.set_confirm(true);
        state
    }

    #[test]
    fn ordinal_api_failure_and_unexpected_results_refuse_duplicate_sessions() {
        for raw_result in [0, 4] {
            let state = confirmed_sessions("Trace-É", "Trace-é");
            let mut compare = |first: &str, second: &str| {
                compare_session_names_ordinal(first, second, |_, _, _, _| raw_result)
            };
            let mut executor = RecordingExecutor::default();

            assert_eq!(
                apply_confirmed_eviction_with(&state, false, &mut executor, &mut compare).unwrap(),
                EvictionDecision::RefusedUnsafeOccupant,
                "raw CompareStringOrdinal result {raw_result} must fail closed"
            );
            assert!(executor.0.is_empty());
        }
    }

    #[test]
    fn final_revalidation_refuses_when_every_occupant_becomes_ambiguous() {
        let state = confirmed_sessions("Trace-A", "Trace-B");
        let mut comparisons = 0;
        let mut compare = |_: &str, _: &str| {
            comparisons += 1;
            if comparisons == 1 {
                Some(false)
            } else {
                None
            }
        };
        let mut executor = RecordingExecutor::default();

        assert_eq!(
            apply_confirmed_eviction_with(&state, false, &mut executor, &mut compare).unwrap(),
            EvictionDecision::RefusedUnsafeOccupant
        );
        assert_eq!(comparisons, 3);
        assert!(executor.0.is_empty());
    }

    #[test]
    fn final_revalidation_executes_only_the_occupants_still_proven_distinct() {
        let state = confirmed_sessions("Trace-A", "Trace-B");
        let mut comparisons = 0;
        let mut compare = |_: &str, _: &str| {
            comparisons += 1;
            match comparisons {
                1 | 3 => Some(false),
                _ => None,
            }
        };
        let mut executor = RecordingExecutor::default();

        assert_eq!(
            apply_confirmed_eviction_with(&state, false, &mut executor, &mut compare).unwrap(),
            EvictionDecision::ConfirmedEvict
        );
        assert_eq!(comparisons, 3);
        assert_eq!(executor.0, vec!["Trace-B"]);
    }

    #[cfg(windows)]
    #[test]
    fn windows_ordinal_comparison_proves_unicode_case_insensitive_equality() {
        assert_eq!(
            windows_session_names_equal_ignore_case("Trace-É", "Trace-é"),
            Some(true)
        );
    }
}
