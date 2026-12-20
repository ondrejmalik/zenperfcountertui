//! Zero-PMC Windows kernel ETW profiler (`SampledProfile`, `CSwitch`, `ReadyThread`, `StackWalk`).
//!
//! Architecture:
//! - Pure-Rust MOF binary payload parsers + bounded PID-filtered correlation and
//!   call-tree aggregation engine (`EtwProfilerEngine`) — 100% unit-testable
//!   without admin privileges.
//! - Private Windows `EVENT_TRACE_SYSTEM_LOGGER_MODE` real-time ETW session
//!   (`Win32EtwOps`) whose name (`zen2top-etw-prof-{pid}-{seq}`) is strictly
//!   disjoint from `PresentEtwMonitor` (`zen2top-present-{pid}`) and
//!   `NT Kernel Logger`.
//! - Guaranteed RAII teardown (`EtwSessionGuard` + `EtwConsumerGuard` + `Drop`
//!   on `EtwProfiler`) calling `ControlTraceW(EVENT_TRACE_CONTROL_STOP)` and
//!   `CloseTrace` on stop, error, drop, or panic (`AG-09`).
//! - Graceful degradation on `ERROR_ACCESS_DENIED`, session conflicts, or
//!   exhausted system logger slots (`AG-10`); never fabricates samples (`AG-01`).

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    fmt,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
};

use serde::{Deserialize, Serialize};

use crate::{
    headless::{OffCpuWaitEntry, ProfilerFunctionEntry, ProfilerSummary},
    symbols::{ResolvedSymbol, SymbolResolver, SymbolTier},
};

/// Default bounded node cap per call tree / flat index (§3.7: ~20k nodes).
pub const DEFAULT_MAX_NODES: usize = 20_000;
/// Maximum stack frames retained per `StackWalk` event.
pub const DEFAULT_MAX_STACK_DEPTH: usize = 64;
/// Maximum pending uncorrelated `SampledProfile` / `CSwitch` / `StackWalk` records.
pub const DEFAULT_MAX_PENDING_EVENTS: usize = 16_384;
/// Default number of top flat hotspots exported per snapshot.
pub const DEFAULT_MAX_TOP_ENTRIES: usize = 64;

const MAX_TID_MAP_ENTRIES: usize = 65_536;
const MAX_OBSERVED_MODULES: usize = 2_048;
const MAX_TREE_EXPORT_CHILDREN: usize = 32;
const MAX_TREE_EXPORT_DEPTH: usize = 32;
const MAX_OFF_CPU_WAIT_MS: f64 = 60_000.0;
const PENDING_FLUSH_AGE_MS: f64 = 100.0;
const KERNEL_VA_START: u64 = 0xFFFF_8000_0000_0000;

/// Windows ETW GUID in standard C ABI layout.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct EtwGuid {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

/// `PerfInfoGuid`: `{CE1DBFB4-137E-4DA6-87B0-3F59AA102CBC}`
pub const GUID_PERFINFO: EtwGuid = EtwGuid {
    data1: 0xCE1D_BFB4,
    data2: 0x137E,
    data3: 0x4DA6,
    data4: [0x87, 0xB0, 0x3F, 0x59, 0xAA, 0x10, 0x2C, 0xBC],
};

/// `ThreadGuid`: `{3D6FA8D1-FE05-11D0-9DDA-00C04FD7BA7C}`
pub const GUID_THREAD: EtwGuid = EtwGuid {
    data1: 0x3D6F_A8D1,
    data2: 0xFE05,
    data3: 0x11D0,
    data4: [0x9D, 0xDA, 0x00, 0xC0, 0x4F, 0xD7, 0xBA, 0x7C],
};

/// `StackWalkGuid`: `{DEF2FE46-7BD6-4B80-BD94-F57FE20D0CE3}`
pub const GUID_STACKWALK: EtwGuid = EtwGuid {
    data1: 0xDEF2_FE46,
    data2: 0x7BD6,
    data3: 0x4B80,
    data4: [0xBD, 0x94, 0xF5, 0x7F, 0xE2, 0x0D, 0x0C, 0xE3],
};

/// `ImageLoadGuid`: `{2CB15D1D-5FC1-11D2-ABE1-00A0C911F518}`
pub const GUID_IMAGE_LOAD: EtwGuid = EtwGuid {
    data1: 0x2CB1_5D1D,
    data2: 0x5FC1,
    data3: 0x11D2,
    data4: [0xAB, 0xE1, 0x00, 0xA0, 0xC9, 0x11, 0xF5, 0x18],
};

pub const OPCODE_THREAD_START: u8 = 1;
pub const OPCODE_THREAD_END: u8 = 2;
pub const OPCODE_THREAD_DC_START: u8 = 3;
pub const OPCODE_THREAD_DC_END: u8 = 4;
pub const OPCODE_CSWITCH: u8 = 36;
pub const OPCODE_SAMPLED_PROFILE: u8 = 46;
pub const OPCODE_READY_THREAD: u8 = 50;
pub const OPCODE_STACKWALK: u8 = 32;
pub const OPCODE_IMAGE_UNLOAD: u8 = 2;
pub const OPCODE_IMAGE_DC_START: u8 = 3;
pub const OPCODE_IMAGE_DC_END: u8 = 4;
pub const OPCODE_IMAGE_LOAD: u8 = 10;

/// Returns `true` if `va` falls in the x64 Windows kernel virtual address range.
pub const fn is_kernel_va(va: u64) -> bool {
    va >= KERNEL_VA_START
}

/// Configuration for the bounded, PID-filtered ETW profiler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EtwProfilerConfig {
    pub target_pid: u32,
    pub max_nodes: usize,
    pub max_stack_depth: usize,
    pub max_pending_events: usize,
    pub max_top_entries: usize,
}

impl EtwProfilerConfig {
    pub fn for_pid(target_pid: u32) -> Self {
        Self {
            target_pid,
            max_nodes: DEFAULT_MAX_NODES,
            max_stack_depth: DEFAULT_MAX_STACK_DEPTH,
            max_pending_events: DEFAULT_MAX_PENDING_EVENTS,
            max_top_entries: DEFAULT_MAX_TOP_ENTRIES,
        }
    }

    fn normalized(mut self) -> Self {
        self.max_nodes = self.max_nodes.max(1);
        self.max_stack_depth = self.max_stack_depth.max(1);
        self.max_pending_events = self.max_pending_events.max(1);
        self.max_top_entries = self.max_top_entries.max(1);
        self
    }
}

/// Runtime availability/lifecycle state of the live ETW profiler (`AG-01`, `AG-10`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum EtwProfilerStatus {
    #[default]
    Idle,
    Running,
    Degraded {
        reason: String,
    },
}

impl EtwProfilerStatus {
    pub fn is_running(&self) -> bool {
        matches!(self, Self::Running)
    }

    pub fn degraded_reason(&self) -> Option<&str> {
        match self {
            Self::Degraded { reason } => Some(reason.as_str()),
            _ => None,
        }
    }
}

/// Structured startup error returned before degrading gracefully (`AG-10`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EtwStartError {
    InvalidPid,
    AccessDenied,
    SessionConflict { session_name: String },
    SystemResourcesExhausted,
    UnsupportedPlatform,
    ConsumerOpenFailed { code: u32 },
    ThreadSpawnFailed { message: String },
    OsError { code: u32 },
}

impl EtwStartError {
    pub fn from_win32_start_status(code: u32, session_name: String) -> Self {
        match code {
            5 => Self::AccessDenied,
            183 => Self::SessionConflict { session_name },
            1450 => Self::SystemResourcesExhausted,
            other => Self::OsError { code: other },
        }
    }
}

impl fmt::Display for EtwStartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPid => write!(f, "target PID must be non-zero"),
            Self::AccessDenied => write!(
                f,
                "ETW kernel profiling requires Administrator / Performance Log Users privileges (ERROR_ACCESS_DENIED)"
            ),
            Self::SessionConflict { session_name } => {
                write!(f, "ETW session conflict for '{session_name}' (ERROR_ALREADY_EXISTS)")
            }
            Self::SystemResourcesExhausted => write!(
                f,
                "Windows ETW system logger session limit reached (ERROR_NO_SYSTEM_RESOURCES)"
            ),
            Self::UnsupportedPlatform => {
                write!(f, "Windows kernel ETW profiling is unavailable on this platform")
            }
            Self::ConsumerOpenFailed { code } => {
                write!(f, "OpenTraceW failed with Win32 error {code}")
            }
            Self::ThreadSpawnFailed { message } => {
                write!(f, "failed to spawn ETW consumer thread: {message}")
            }
            Self::OsError { code: 170 } => write!(
                f,
                "ETW kernel profiler resource busy (ERROR_BUSY; another profiler or system logger may hold the profile source)"
            ),
            Self::OsError { code } => {
                write!(f, "StartTraceW failed with Win32 error {code}")
            }
        }
    }
}

impl std::error::Error for EtwStartError {}

/// Bounded, symbol-resolved call-tree node exported in [`ProfilerSnapshot`].
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CallTreeNode {
    pub key: String,
    pub module: String,
    pub name: String,
    pub tier: SymbolTier,
    pub is_kernel: bool,
    pub self_value: f64,
    pub total_value: f64,
    pub self_pct: f64,
    pub total_pct: f64,
    pub samples_or_wakes: u64,
    pub top_waker: Option<String>,
    pub children: Vec<CallTreeNode>,
}

/// Immutable snapshot of On-CPU & Off-CPU ETW profiler state for Tab 7 and headless reports.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ProfilerSnapshot {
    pub status: EtwProfilerStatus,
    pub target_pid: Option<u32>,
    pub on_cpu_samples: u64,
    pub off_cpu_events: u64,
    pub off_cpu_total_ms: f64,
    pub stack_walks_matched: u64,
    pub events_lost: u64,
    pub node_count: usize,
    pub node_cap: usize,
    pub node_cap_hit: bool,
    pub stack_walk_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_cpu_degraded_reason: Option<String>,
    pub on_cpu_flat: Vec<ProfilerFunctionEntry>,
    pub off_cpu_flat: Vec<OffCpuWaitEntry>,
    pub on_cpu_tree: Vec<CallTreeNode>,
    pub off_cpu_tree: Vec<CallTreeNode>,
    pub summary: ProfilerSummary,
}

impl ProfilerSnapshot {
    pub fn idle(target_pid: Option<u32>, node_cap: usize) -> Self {
        Self {
            status: EtwProfilerStatus::Idle,
            target_pid,
            node_cap,
            ..Default::default()
        }
    }

    pub fn degraded(target_pid: Option<u32>, node_cap: usize, reason: impl Into<String>) -> Self {
        Self {
            status: EtwProfilerStatus::Degraded {
                reason: reason.into(),
            },
            target_pid,
            node_cap,
            ..Default::default()
        }
    }
}

/// Platform-independent event header passed into [`EtwProfilerEngine::ingest_raw_record`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawEventHeader {
    pub provider_id: EtwGuid,
    pub opcode: u8,
    pub process_id: u32,
    pub thread_id: u32,
    pub timestamp: i64,
    pub pointer_size: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SampledProfileEvent {
    pub instruction_pointer: u64,
    pub thread_id: u32,
    pub count: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CSwitchEvent {
    pub new_thread_id: u32,
    pub old_thread_id: u32,
    pub old_thread_wait_reason: u8,
    pub old_thread_state: u8,
    pub new_thread_wait_time: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadyThreadEvent {
    pub readied_thread_id: u32,
    pub adjust_reason: i8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackWalkEvent {
    pub event_timestamp: u64,
    pub stack_process: u32,
    pub stack_thread: u32,
    pub frames: Vec<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThreadLifecycleEvent {
    pub process_id: u32,
    pub thread_id: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageLoadEvent {
    pub base_addr: u64,
    pub size_bytes: u64,
    pub process_id: u32,
    pub name: String,
    pub path: String,
}

/// Observed module mapping captured via `enumerate_modules` or ETW `ImageLoad`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedModule {
    pub name: String,
    pub path: String,
    pub base_addr: u64,
    pub size_bytes: u64,
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_u64_le(bytes: &[u8], offset: usize) -> Option<u64> {
    let slice = bytes.get(offset..offset.checked_add(8)?)?;
    Some(u64::from_le_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}

fn read_ptr_le(bytes: &[u8], offset: usize, pointer_size: usize) -> Option<u64> {
    match pointer_size {
        8 => read_u64_le(bytes, offset),
        4 => read_u32_le(bytes, offset).map(u64::from),
        _ => None,
    }
}

/// Parses a kernel `PerfInfo / SampledProfile` (opcode 46) MOF payload.
pub fn parse_sampled_profile(payload: &[u8], pointer_size: usize) -> Option<SampledProfileEvent> {
    let ip = read_ptr_le(payload, 0, pointer_size)?;
    let thread_id = read_u32_le(payload, pointer_size)?;
    let count = read_u32_le(payload, pointer_size + 4).unwrap_or(1);
    Some(SampledProfileEvent {
        instruction_pointer: ip,
        thread_id,
        count,
    })
}

/// Parses a kernel `Thread / CSwitch` (opcode 36) MOF payload (24 bytes).
pub fn parse_cswitch(payload: &[u8]) -> Option<CSwitchEvent> {
    if payload.len() < 20 {
        return None;
    }
    Some(CSwitchEvent {
        new_thread_id: read_u32_le(payload, 0)?,
        old_thread_id: read_u32_le(payload, 4)?,
        old_thread_wait_reason: payload[12],
        old_thread_state: payload[14],
        new_thread_wait_time: read_u32_le(payload, 16)?,
    })
}

/// Parses a kernel `Thread / ReadyThread` (opcode 50) MOF payload.
pub fn parse_ready_thread(payload: &[u8]) -> Option<ReadyThreadEvent> {
    let readied_thread_id = read_u32_le(payload, 0)?;
    let adjust_reason = payload.get(4).map_or(0, |&b| b as i8);
    Some(ReadyThreadEvent {
        readied_thread_id,
        adjust_reason,
    })
}

/// Parses a kernel `StackWalk / StackWalk_Event` (opcode 32) MOF payload.
pub fn parse_stack_walk(
    payload: &[u8],
    pointer_size: usize,
    max_depth: usize,
) -> Option<StackWalkEvent> {
    if !matches!(pointer_size, 4 | 8) || payload.len() < 16 {
        return None;
    }
    let event_timestamp = read_u64_le(payload, 0)?;
    let stack_process = read_u32_le(payload, 8)?;
    let stack_thread = read_u32_le(payload, 12)?;
    let frame_bytes = &payload[16..];
    let available = frame_bytes.len() / pointer_size;
    let count = available.min(max_depth);
    let mut frames = Vec::with_capacity(count);
    for idx in 0..count {
        if let Some(va) = read_ptr_le(frame_bytes, idx * pointer_size, pointer_size) {
            if va != 0 {
                frames.push(va);
            }
        }
    }
    Some(StackWalkEvent {
        event_timestamp,
        stack_process,
        stack_thread,
        frames,
    })
}

/// Parses a kernel `Thread` Start/End/DCStart/DCEnd MOF payload (`ProcessId`, `TThreadId`).
pub fn parse_thread_lifecycle(payload: &[u8]) -> Option<ThreadLifecycleEvent> {
    Some(ThreadLifecycleEvent {
        process_id: read_u32_le(payload, 0)?,
        thread_id: read_u32_le(payload, 4)?,
    })
}

/// Parses a kernel `Image` Load/Unload/DCStart/DCEnd MOF payload.
pub fn parse_image_load(payload: &[u8], pointer_size: usize) -> Option<ImageLoadEvent> {
    if !matches!(pointer_size, 4 | 8) {
        return None;
    }
    let base_addr = read_ptr_le(payload, 0, pointer_size)?;
    let size_bytes = read_ptr_le(payload, pointer_size, pointer_size)?;
    let process_id = read_u32_le(payload, pointer_size * 2)?;
    // On 64-bit Windows, MOF Image_Load v2/v3 places FileName (UTF-16 NUL-terminated)
    // after ImageBase(P), ImageSize(P), ProcessId(4), ImageChecksum(4), TimeDateStamp(4),
    // Reserved0(4), DefaultBase(P), Reserved1..4(16) => offset = 3*P + 32.
    let name_offset = pointer_size * 3 + 32;
    let raw_path = if payload.len() >= name_offset + 2 {
        decode_utf16_nul(&payload[name_offset..])
    } else {
        String::new()
    };
    let name = basename_from_windows_path(&raw_path);
    if name.is_empty() || base_addr == 0 || size_bytes == 0 {
        return None;
    }
    Some(ImageLoadEvent {
        base_addr,
        size_bytes,
        process_id,
        name,
        path: raw_path,
    })
}

fn decode_utf16_nul(bytes: &[u8]) -> String {
    let mut units = Vec::with_capacity(bytes.len() / 2);
    for chunk in bytes.chunks_exact(2) {
        let unit = u16::from_le_bytes([chunk[0], chunk[1]]);
        if unit == 0 {
            break;
        }
        units.push(unit);
    }
    String::from_utf16_lossy(&units)
}

fn basename_from_windows_path(path: &str) -> String {
    path.rsplit(['\\', '/'])
        .next()
        .unwrap_or("")
        .trim()
        .to_string()
}

#[derive(Debug, Clone)]
struct RawTreeNode {
    va: u64,
    self_value: f64,
    total_value: f64,
    samples_or_wakes: u64,
    children: BTreeMap<u64, usize>,
    wakers: HashMap<String, f64>,
}

impl RawTreeNode {
    fn new(va: u64) -> Self {
        Self {
            va,
            self_value: 0.0,
            total_value: 0.0,
            samples_or_wakes: 0,
            children: BTreeMap::new(),
            wakers: HashMap::new(),
        }
    }
}

#[derive(Debug, Clone)]
struct BoundedVaTree {
    nodes: Vec<RawTreeNode>,
    max_nodes: usize,
    cap_hit: bool,
}

impl BoundedVaTree {
    fn new(max_nodes: usize) -> Self {
        Self {
            nodes: vec![RawTreeNode::new(0)],
            max_nodes: max_nodes.max(1),
            cap_hit: false,
        }
    }

    fn clear(&mut self) {
        self.nodes.clear();
        self.nodes.push(RawTreeNode::new(0));
        self.cap_hit = false;
    }

    fn node_count(&self) -> usize {
        self.nodes.len().saturating_sub(1)
    }

    /// Inserts a stack in innermost-to-outermost order (`frames[0]` = leaf).
    /// Walks top-down from `frames.last()` (root) to `frames[0]` (leaf).
    fn record_stack(&mut self, frames_leaf_first: &[u64], weight: f64, waker: Option<&str>) {
        if frames_leaf_first.is_empty() || !weight.is_finite() || weight <= 0.0 {
            return;
        }
        let mut cur = 0usize;
        self.nodes[0].total_value += weight;
        for &va in frames_leaf_first.iter().rev() {
            if let Some(&next) = self.nodes[cur].children.get(&va) {
                cur = next;
                self.nodes[cur].total_value += weight;
            } else if self.node_count() < self.max_nodes {
                let next = self.nodes.len();
                let mut child = RawTreeNode::new(va);
                child.total_value = weight;
                self.nodes.push(child);
                self.nodes[cur].children.insert(va, next);
                cur = next;
            } else {
                self.cap_hit = true;
                break;
            }
        }
        self.nodes[cur].self_value += weight;
        self.nodes[cur].samples_or_wakes = self.nodes[cur].samples_or_wakes.saturating_add(1);
        if let Some(waker_name) = waker.filter(|w| !w.is_empty()) {
            record_waker_weight(&mut self.nodes[cur].wakers, waker_name.to_owned(), weight);
        }
    }
}

#[derive(Debug, Clone)]
struct PendingOnCpu {
    timestamp: u64,
    thread_id: u32,
    ip: u64,
    kernel_stack: Option<Vec<u64>>,
}

#[derive(Debug, Clone)]
struct PendingOffCpu {
    switch_out_ts: u64,
    wait_reason: u8,
    stack: Option<Vec<u64>>,
    waker_pid: Option<u32>,
    waker_tid: Option<u32>,
    waker_ready_ts: Option<u64>,
    waker_ip: Option<u64>,
}

#[derive(Debug, Clone)]
struct PendingOffCpuCommit {
    switch_in_ts: u64,
    blocked_ms: f64,
    pending: PendingOffCpu,
}

#[derive(Debug, Clone, Default)]
struct FlatOffCpuAccum {
    blocked_ms: f64,
    wakes: u64,
    wakers: HashMap<String, f64>,
}

/// Pure-Rust PID-filtered ETW correlation and bounded call-tree aggregation engine.
#[derive(Debug, Clone)]
pub struct EtwProfilerEngine {
    config: EtwProfilerConfig,
    qpc_freq: f64,
    last_timestamp: u64,
    tid_to_pid: HashMap<u32, u32>,
    target_tids: HashMap<u32, ()>,
    modules: Vec<ObservedModule>,
    kernel_modules: Vec<ObservedModule>,
    pending_on_cpu: HashMap<(u64, u32), PendingOnCpu>,
    pending_on_cpu_order: VecDeque<(u64, u32)>,
    pending_off_cpu: HashMap<u32, PendingOffCpu>,
    pending_off_cpu_commit: HashMap<(u64, u32), PendingOffCpuCommit>,
    pending_off_cpu_commit_order: VecDeque<(u64, u32)>,
    orphan_stacks: HashMap<(u64, u32), Vec<u64>>,
    orphan_stack_order: VecDeque<(u64, u32)>,
    on_cpu_tree: BoundedVaTree,
    off_cpu_tree: BoundedVaTree,
    on_cpu_flat: HashMap<u64, u64>,
    off_cpu_flat: HashMap<u64, FlatOffCpuAccum>,
    on_cpu_samples: u64,
    off_cpu_events: u64,
    off_cpu_total_ms: f64,
    stack_walks_matched: u64,
    flat_cap_hit: bool,
}

impl EtwProfilerEngine {
    pub fn new(config: EtwProfilerConfig, qpc_freq: f64) -> Self {
        let config = config.normalized();
        let qpc_freq = if qpc_freq.is_finite() && qpc_freq > 0.0 {
            qpc_freq
        } else {
            10_000_000.0
        };
        let tree_cap = config.max_nodes;
        Self {
            config,
            qpc_freq,
            last_timestamp: 0,
            tid_to_pid: HashMap::new(),
            target_tids: HashMap::new(),
            modules: Vec::new(),
            kernel_modules: Vec::new(),
            pending_on_cpu: HashMap::new(),
            pending_on_cpu_order: VecDeque::new(),
            pending_off_cpu: HashMap::new(),
            pending_off_cpu_commit: HashMap::new(),
            pending_off_cpu_commit_order: VecDeque::new(),
            orphan_stacks: HashMap::new(),
            orphan_stack_order: VecDeque::new(),
            on_cpu_tree: BoundedVaTree::new(tree_cap),
            off_cpu_tree: BoundedVaTree::new(tree_cap),
            on_cpu_flat: HashMap::new(),
            off_cpu_flat: HashMap::new(),
            on_cpu_samples: 0,
            off_cpu_events: 0,
            off_cpu_total_ms: 0.0,
            stack_walks_matched: 0,
            flat_cap_hit: false,
        }
    }

    pub fn config(&self) -> &EtwProfilerConfig {
        &self.config
    }

    pub fn target_pid(&self) -> u32 {
        self.config.target_pid
    }

    /// Registers a known thread belonging to a PID (seeded at startup or from ETW).
    pub fn register_thread(&mut self, pid: u32, tid: u32) {
        if tid == 0 {
            return;
        }
        if pid == self.config.target_pid {
            if self.target_tids.len() < MAX_TID_MAP_ENTRIES {
                self.target_tids.insert(tid, ());
            }
            self.tid_to_pid.insert(tid, pid);
        } else {
            self.target_tids.remove(&tid);
            if self.tid_to_pid.len() < MAX_TID_MAP_ENTRIES || self.tid_to_pid.contains_key(&tid) {
                self.tid_to_pid.insert(tid, pid);
            }
        }
    }

    /// Unregisters an exited thread and clears any stale pending off-CPU wait for it.
    pub fn unregister_thread(&mut self, tid: u32) {
        self.target_tids.remove(&tid);
        self.tid_to_pid.remove(&tid);
        self.pending_off_cpu.remove(&tid);
    }

    /// Registers a loaded user or kernel module address range for VA -> `(module, rva)` resolution.
    pub fn register_module(&mut self, pid: u32, module: ObservedModule) {
        if module.base_addr == 0 || module.size_bytes == 0 || module.name.is_empty() {
            return;
        }
        let target_list = if pid == self.config.target_pid {
            &mut self.modules
        } else if pid == 0 || is_kernel_va(module.base_addr) {
            &mut self.kernel_modules
        } else {
            return;
        };
        if let Some(existing) = target_list
            .iter_mut()
            .find(|m| m.base_addr == module.base_addr)
        {
            *existing = module;
            return;
        }
        if target_list.len() < MAX_OBSERVED_MODULES {
            target_list.push(module);
        }
    }

    pub fn observed_modules(&self) -> &[ObservedModule] {
        &self.modules
    }

    /// Clears all accumulated samples, call trees, and pending buffers while keeping
    /// target PID, known threads, and loaded module ranges intact.
    pub fn clear_samples(&mut self) {
        self.pending_on_cpu.clear();
        self.pending_on_cpu_order.clear();
        self.pending_off_cpu.clear();
        self.pending_off_cpu_commit.clear();
        self.pending_off_cpu_commit_order.clear();
        self.orphan_stacks.clear();
        self.orphan_stack_order.clear();
        self.on_cpu_tree.clear();
        self.off_cpu_tree.clear();
        self.on_cpu_flat.clear();
        self.off_cpu_flat.clear();
        self.on_cpu_samples = 0;
        self.off_cpu_events = 0;
        self.off_cpu_total_ms = 0.0;
        self.stack_walks_matched = 0;
        self.flat_cap_hit = false;
    }

    fn is_target_thread(&self, header_pid: u32, tid: u32) -> bool {
        let target = self.config.target_pid;
        if target == 0 {
            return false;
        }
        if header_pid == target {
            return true;
        }
        if header_pid != 0 && header_pid != u32::MAX && header_pid != target {
            return false;
        }
        self.target_tids.contains_key(&tid) || self.tid_to_pid.get(&tid) == Some(&target)
    }

    /// Ingests one raw ETW event record (kernel `PerfInfo`, `Thread`, `StackWalk`, or `Image`).
    pub fn ingest_raw_record(&mut self, header: &RawEventHeader, payload: &[u8]) {
        if header.timestamp > 0 {
            let ts = header.timestamp as u64;
            if ts > self.last_timestamp {
                self.last_timestamp = ts;
            }
        }

        if header.provider_id == GUID_PERFINFO && header.opcode == OPCODE_SAMPLED_PROFILE {
            if let Some(ev) = parse_sampled_profile(payload, header.pointer_size) {
                self.on_sampled_profile(header, ev);
            }
        } else if header.provider_id == GUID_THREAD {
            match header.opcode {
                OPCODE_THREAD_START | OPCODE_THREAD_DC_START => {
                    if let Some(ev) = parse_thread_lifecycle(payload) {
                        self.register_thread(ev.process_id, ev.thread_id);
                    }
                }
                OPCODE_THREAD_END | OPCODE_THREAD_DC_END => {
                    if let Some(ev) = parse_thread_lifecycle(payload) {
                        self.unregister_thread(ev.thread_id);
                    }
                }
                OPCODE_CSWITCH => {
                    if let Some(ev) = parse_cswitch(payload) {
                        self.on_cswitch(header, ev);
                    }
                }
                OPCODE_READY_THREAD => {
                    if let Some(ev) = parse_ready_thread(payload) {
                        self.on_ready_thread(header, ev);
                    }
                }
                _ => {}
            }
        } else if header.provider_id == GUID_STACKWALK && header.opcode == OPCODE_STACKWALK {
            if let Some(ev) =
                parse_stack_walk(payload, header.pointer_size, self.config.max_stack_depth)
            {
                self.on_stack_walk(ev);
            }
        } else if header.provider_id == GUID_IMAGE_LOAD {
            match header.opcode {
                OPCODE_IMAGE_LOAD | OPCODE_IMAGE_DC_START => {
                    if let Some(ev) = parse_image_load(payload, header.pointer_size) {
                        self.register_module(
                            ev.process_id,
                            ObservedModule {
                                name: ev.name,
                                path: ev.path,
                                base_addr: ev.base_addr,
                                size_bytes: ev.size_bytes,
                            },
                        );
                    }
                }
                OPCODE_IMAGE_UNLOAD | OPCODE_IMAGE_DC_END => {
                    if let Some(ev) = parse_image_load(payload, header.pointer_size) {
                        if ev.process_id == self.config.target_pid {
                            self.modules.retain(|m| m.base_addr != ev.base_addr);
                        } else if ev.process_id == 0 {
                            self.kernel_modules.retain(|m| m.base_addr != ev.base_addr);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn on_sampled_profile(&mut self, header: &RawEventHeader, ev: SampledProfileEvent) {
        if ev.instruction_pointer == 0 || !self.is_target_thread(header.process_id, ev.thread_id) {
            return;
        }
        if header.process_id == self.config.target_pid {
            self.register_thread(self.config.target_pid, ev.thread_id);
        }
        let ts = header.timestamp.max(0) as u64;
        let key = (ts, ev.thread_id);
        if let Some(frames) = self.orphan_stacks.remove(&key) {
            self.stack_walks_matched = self.stack_walks_matched.saturating_add(1);
            self.commit_on_cpu(ev.instruction_pointer, &frames);
            return;
        }

        while self.pending_on_cpu.len() >= self.config.max_pending_events {
            let Some(oldest_key) = self.pending_on_cpu_order.pop_front() else {
                break;
            };
            if let Some(oldest) = self.pending_on_cpu.remove(&oldest_key) {
                match oldest.kernel_stack.as_deref() {
                    Some(kstack) if !kstack.is_empty() => self.commit_on_cpu(oldest.ip, kstack),
                    _ => self.commit_on_cpu(oldest.ip, &[oldest.ip]),
                }
            }
        }
        self.pending_on_cpu.insert(
            key,
            PendingOnCpu {
                timestamp: ts,
                thread_id: ev.thread_id,
                ip: ev.instruction_pointer,
                kernel_stack: None,
            },
        );
        self.pending_on_cpu_order.push_back(key);
    }

    fn on_cswitch(&mut self, header: &RawEventHeader, ev: CSwitchEvent) {
        let ts = header.timestamp.max(0) as u64;

        // 1. Target thread switching OFF CPU -> start tracking its off-CPU wait window.
        if ev.old_thread_id != 0 && self.is_target_thread(0, ev.old_thread_id) {
            let key = (ts, ev.old_thread_id);
            let matched_stack = self.orphan_stacks.remove(&key);
            if matched_stack.is_some() {
                self.stack_walks_matched = self.stack_walks_matched.saturating_add(1);
            }
            if self.pending_off_cpu.len() >= self.config.max_pending_events
                && !self.pending_off_cpu.contains_key(&ev.old_thread_id)
            {
                if let Some(oldest_tid) = self
                    .pending_off_cpu
                    .iter()
                    .min_by_key(|(_, entry)| entry.switch_out_ts)
                    .map(|(&tid, _)| tid)
                {
                    self.pending_off_cpu.remove(&oldest_tid);
                }
            }
            self.pending_off_cpu.insert(
                ev.old_thread_id,
                PendingOffCpu {
                    switch_out_ts: ts,
                    wait_reason: ev.old_thread_wait_reason,
                    stack: matched_stack,
                    waker_pid: None,
                    waker_tid: None,
                    waker_ready_ts: None,
                    waker_ip: None,
                },
            );
        }

        // 2. Target thread switching BACK ON CPU -> complete its off-CPU wait duration.
        if ev.new_thread_id != 0 {
            if let Some(mut pending) = self.pending_off_cpu.remove(&ev.new_thread_id) {
                if ts > pending.switch_out_ts {
                    let delta_ticks = ts - pending.switch_out_ts;
                    let blocked_ms = (delta_ticks as f64 * 1000.0) / self.qpc_freq;
                    if blocked_ms.is_finite()
                        && blocked_ms > 0.0
                        && blocked_ms <= MAX_OFF_CPU_WAIT_MS
                    {
                        if pending.stack.is_some() {
                            self.commit_off_cpu(pending, blocked_ms);
                        } else if let Some(frames) =
                            self.orphan_stacks.remove(&(ts, ev.new_thread_id))
                        {
                            self.stack_walks_matched = self.stack_walks_matched.saturating_add(1);
                            pending.stack = Some(frames);
                            self.commit_off_cpu(pending, blocked_ms);
                        } else {
                            // Windows ETW emits `StackWalk` for `CSwitch` on `NewThreadId`
                            // at `ts` (switch-in) immediately after the `CSwitch` record.
                            // Park briefly until the trailing `StackWalk` arrives or ages out.
                            while self.pending_off_cpu_commit.len()
                                >= self.config.max_pending_events
                            {
                                let Some(oldest_key) =
                                    self.pending_off_cpu_commit_order.pop_front()
                                else {
                                    break;
                                };
                                if let Some(oldest) =
                                    self.pending_off_cpu_commit.remove(&oldest_key)
                                {
                                    self.commit_off_cpu(oldest.pending, oldest.blocked_ms);
                                }
                            }
                            let key = (ts, ev.new_thread_id);
                            self.pending_off_cpu_commit.insert(
                                key,
                                PendingOffCpuCommit {
                                    switch_in_ts: ts,
                                    blocked_ms,
                                    pending,
                                },
                            );
                            self.pending_off_cpu_commit_order.push_back(key);
                        }
                    }
                }
            }
        }
    }

    fn on_ready_thread(&mut self, header: &RawEventHeader, ev: ReadyThreadEvent) {
        let Some(pending) = self.pending_off_cpu.get_mut(&ev.readied_thread_id) else {
            return;
        };
        let waker_tid = header.thread_id;
        let waker_pid = if header.process_id != 0 && header.process_id != u32::MAX {
            Some(header.process_id)
        } else if waker_tid != 0 && waker_tid != u32::MAX {
            self.tid_to_pid.get(&waker_tid).copied()
        } else {
            None
        };
        let ready_ts = header.timestamp.max(0) as u64;
        pending.waker_pid = waker_pid;
        pending.waker_tid = (waker_tid != 0 && waker_tid != u32::MAX).then_some(waker_tid);
        pending.waker_ready_ts = Some(ready_ts);
        if let Some(tid) = pending.waker_tid {
            if let Some(waker_frames) = self.orphan_stacks.remove(&(ready_ts, tid)) {
                if let Some(&va) = select_attribution_va(&waker_frames) {
                    pending.waker_ip = Some(va);
                }
            }
        }
    }

    fn on_stack_walk(&mut self, ev: StackWalkEvent) {
        if ev.stack_process != 0 && ev.stack_process != u32::MAX && ev.stack_thread != 0 {
            self.register_thread(ev.stack_process, ev.stack_thread);
        }

        let key = (ev.event_timestamp, ev.stack_thread);
        let kernel_only = !ev.frames.is_empty() && ev.frames.iter().all(|&va| is_kernel_va(va));

        // 1. Correlate with pending On-CPU SampledProfile.
        //    Windows ETW splits kernel-mode and user-mode StackWalk_Event records under the
        //    same (EventTimeStamp, StackThread): hold a kernel-only walk briefly so the
        //    following user-mode walk can be appended before committing.
        if kernel_only {
            if let Some(sample) = self.pending_on_cpu.get_mut(&key) {
                if sample.kernel_stack.is_none() {
                    self.stack_walks_matched = self.stack_walks_matched.saturating_add(1);
                    sample.kernel_stack = Some(ev.frames);
                    return;
                }
            }
        } else if let Some(sample) = self.pending_on_cpu.remove(&key) {
            if sample.kernel_stack.is_none() {
                self.stack_walks_matched = self.stack_walks_matched.saturating_add(1);
            }
            let combined = merge_kernel_user_frames(
                sample.kernel_stack.as_deref(),
                &ev.frames,
                self.config.max_stack_depth,
            );
            self.commit_on_cpu(sample.ip, &combined);
            return;
        }

        // 2a. Correlate with a completed Off-CPU CSwitch awaiting its switch-in StackWalk
        //     (standard Windows kernel ETW behavior: kernel StackWalk at DISPATCH_LEVEL,
        //     followed by user-mode StackWalk at APC with identical (T_in, NewThreadId)).
        if kernel_only {
            if let Some(item) = self.pending_off_cpu_commit.get_mut(&key) {
                if item.pending.stack.is_none() {
                    self.stack_walks_matched = self.stack_walks_matched.saturating_add(1);
                    item.pending.stack = Some(ev.frames);
                    return;
                }
            }
        } else if let Some(mut item) = self.pending_off_cpu_commit.remove(&key) {
            if item.pending.stack.is_none() {
                self.stack_walks_matched = self.stack_walks_matched.saturating_add(1);
            }
            let combined = merge_kernel_user_frames(
                item.pending.stack.as_deref(),
                &ev.frames,
                self.config.max_stack_depth,
            );
            item.pending.stack = Some(combined);
            self.commit_off_cpu(item.pending, item.blocked_ms);
            return;
        }

        // 2b. Correlate with pending Off-CPU CSwitch at switch-out timestamp (T_out).
        if let Some(pending) = self.pending_off_cpu.get_mut(&ev.stack_thread) {
            if pending.switch_out_ts == ev.event_timestamp {
                if pending.stack.is_none() {
                    self.stack_walks_matched = self.stack_walks_matched.saturating_add(1);
                    pending.stack = Some(ev.frames);
                } else if !kernel_only {
                    pending.stack = Some(merge_kernel_user_frames(
                        pending.stack.as_deref(),
                        &ev.frames,
                        self.config.max_stack_depth,
                    ));
                }
                return;
            }
        }

        // 3. Correlate with a ReadyThread waker stack (even if waker is in another process).
        let mut matched_waker = false;
        for pending in self.pending_off_cpu.values_mut() {
            if pending.waker_tid == Some(ev.stack_thread)
                && pending.waker_ready_ts == Some(ev.event_timestamp)
            {
                if let Some(&va) = select_attribution_va(&ev.frames) {
                    pending.waker_ip = Some(va);
                }
                matched_waker = true;
            }
        }
        if matched_waker {
            return;
        }

        // 4. Keep out-of-order StackWalk briefly ONLY for our target PID (bounded).
        if !self.is_target_thread(ev.stack_process, ev.stack_thread) || ev.frames.is_empty() {
            return;
        }
        while self.orphan_stacks.len() >= self.config.max_pending_events {
            let Some(oldest) = self.orphan_stack_order.pop_front() else {
                break;
            };
            self.orphan_stacks.remove(&oldest);
        }
        self.orphan_stacks.insert(key, ev.frames);
        self.orphan_stack_order.push_back(key);
    }

    fn commit_on_cpu(&mut self, ip: u64, stack_frames: &[u64]) {
        self.on_cpu_samples = self.on_cpu_samples.saturating_add(1);
        let frames_storage: [u64; 1] = [ip];
        let frames: &[u64] = if stack_frames.is_empty() {
            &frames_storage
        } else {
            stack_frames
        };
        let leaf_va = if is_kernel_va(ip) {
            frames[0]
        } else {
            *select_attribution_va(frames).unwrap_or(&frames[0])
        };
        self.on_cpu_tree.record_stack(frames, 1.0, None);
        if let Some(count) = self.on_cpu_flat.get_mut(&leaf_va) {
            *count = count.saturating_add(1);
        } else if self.on_cpu_flat.len() < self.config.max_nodes {
            self.on_cpu_flat.insert(leaf_va, 1);
        } else {
            self.flat_cap_hit = true;
        }
    }

    fn commit_off_cpu(&mut self, pending: PendingOffCpu, blocked_ms: f64) {
        self.off_cpu_events = self.off_cpu_events.saturating_add(1);
        self.off_cpu_total_ms += blocked_ms;
        let waker_label = format_waker_key(
            pending.waker_pid,
            pending.waker_tid,
            pending.waker_ip,
            self.config.target_pid,
        );
        let fallback_va = synthetic_wait_va(pending.wait_reason);
        let fallback_slice = [fallback_va];
        let frames: &[u64] = match pending.stack.as_deref() {
            Some(stack) if !stack.is_empty() => stack,
            _ => &fallback_slice,
        };
        let leaf_va = *select_attribution_va(frames).unwrap_or(&frames[0]);
        self.off_cpu_tree
            .record_stack(frames, blocked_ms, waker_label.as_deref());
        if let Some(acc) = self.off_cpu_flat.get_mut(&leaf_va) {
            acc.blocked_ms += blocked_ms;
            acc.wakes = acc.wakes.saturating_add(1);
            if let Some(w) = waker_label {
                record_waker_weight(&mut acc.wakers, w, blocked_ms);
            }
        } else if self.off_cpu_flat.len() < self.config.max_nodes {
            let mut acc = FlatOffCpuAccum {
                blocked_ms,
                wakes: 1,
                wakers: HashMap::new(),
            };
            if let Some(w) = waker_label {
                record_waker_weight(&mut acc.wakers, w, blocked_ms);
            }
            self.off_cpu_flat.insert(leaf_va, acc);
        } else {
            self.flat_cap_hit = true;
        }
    }

    /// Flushes pending On-CPU samples that have waited longer than `PENDING_FLUSH_AGE_MS`
    /// (or all pending samples when `flush_all` is `true`, e.g. on stop).
    pub fn flush_pending_samples(&mut self, flush_all: bool) {
        let min_age_ticks = ((PENDING_FLUSH_AGE_MS / 1000.0) * self.qpc_freq) as u64;
        let cutoff = self.last_timestamp.saturating_sub(min_age_ticks);
        let mut drained = Vec::new();
        while let Some(&front) = self.pending_on_cpu_order.front() {
            let Some(entry) = self.pending_on_cpu.get(&front) else {
                self.pending_on_cpu_order.pop_front();
                continue;
            };
            if !flush_all && entry.timestamp > cutoff {
                break;
            }
            self.pending_on_cpu_order.pop_front();
            if let Some(entry) = self.pending_on_cpu.remove(&front) {
                drained.push(entry);
            }
        }
        for entry in drained {
            let _ = entry.thread_id;
            match entry.kernel_stack.as_deref() {
                Some(kstack) if !kstack.is_empty() => self.commit_on_cpu(entry.ip, kstack),
                _ => self.commit_on_cpu(entry.ip, &[entry.ip]),
            }
        }

        let mut drained_off = Vec::new();
        while let Some(&front) = self.pending_off_cpu_commit_order.front() {
            let Some(item) = self.pending_off_cpu_commit.get(&front) else {
                self.pending_off_cpu_commit_order.pop_front();
                continue;
            };
            if !flush_all && item.switch_in_ts > cutoff {
                break;
            }
            self.pending_off_cpu_commit_order.pop_front();
            if let Some(item) = self.pending_off_cpu_commit.remove(&front) {
                drained_off.push(item);
            }
        }
        for item in drained_off {
            self.commit_off_cpu(item.pending, item.blocked_ms);
        }
    }

    /// Resolves a single virtual address against `resolver` + observed user/kernel module ranges.
    fn resolve_cached(
        &self,
        va: u64,
        resolver: &dyn SymbolResolver,
        cache: &mut HashMap<u64, ResolvedSymbol>,
    ) -> ResolvedSymbol {
        if let Some(existing) = cache.get(&va) {
            return existing.clone();
        }
        let resolved = if let Some(wait_reason) = decode_synthetic_wait_va(va) {
            let label = describe_wait_reason_code(wait_reason);
            ResolvedSymbol {
                module: "wait".into(),
                va: 0,
                name: format!("Wait:{label}"),
                display_name: format!("Wait:{label}"),
                signature: format!("Wait:{label} (no StackWalk)"),
                tier: SymbolTier::Raw,
                key: format!("wait!{label}"),
                ..Default::default()
            }
        } else {
            let direct = resolver.resolve_va(va);
            if direct.module != "unknown" {
                direct
            } else if let Some((mod_name, rva)) = find_module_rva(&self.modules, va) {
                resolver.resolve(mod_name, rva)
            } else if let Some((mod_name, rva)) = find_module_rva(&self.kernel_modules, va) {
                resolver.resolve(mod_name, rva)
            } else if is_kernel_va(va) {
                let tag = format!("0x{va:X}");
                ResolvedSymbol {
                    module: "kernel".into(),
                    va,
                    name: format!("kernel!{tag}"),
                    display_name: tag.clone(),
                    signature: format!("kernel+{tag}"),
                    tier: SymbolTier::Raw,
                    key: format!("kernel!{tag}"),
                    ..Default::default()
                }
            } else {
                direct
            }
        };
        cache.insert(va, resolved.clone());
        resolved
    }

    fn resolve_waker_label(
        &self,
        raw_waker: &str,
        resolver: &dyn SymbolResolver,
        cache: &mut HashMap<u64, ResolvedSymbol>,
    ) -> String {
        if let Some(rest) = raw_waker.strip_prefix("va:") {
            let mut parts = rest.splitn(2, '|');
            if let (Some(hex), Some(suffix)) = (parts.next(), parts.next()) {
                if let Ok(va) = u64::from_str_radix(hex, 16) {
                    let sym = self.resolve_cached(va, resolver, cache);
                    return format!("{} ({suffix})", sym.display_name);
                }
            }
        }
        raw_waker.to_owned()
    }

    /// Exports a bounded, symbol-resolved [`ProfilerSnapshot`] suitable for Tab 7 and headless JSON.
    pub fn snapshot(
        &mut self,
        resolver: &dyn SymbolResolver,
        status: EtwProfilerStatus,
        events_lost: u64,
        stack_walk_enabled: bool,
        flush_all: bool,
    ) -> ProfilerSnapshot {
        self.flush_pending_samples(flush_all);

        let mut sym_cache: HashMap<u64, ResolvedSymbol> = HashMap::new();

        // 1. Flat On-CPU hotspots merged by resolved symbol key.
        let mut on_cpu_merged: BTreeMap<String, ProfilerFunctionEntry> = BTreeMap::new();
        for (&va, &samples) in &self.on_cpu_flat {
            if samples == 0 {
                continue;
            }
            let sym = self.resolve_cached(va, resolver, &mut sym_cache);
            let entry = on_cpu_merged
                .entry(sym.key)
                .or_insert_with(|| ProfilerFunctionEntry {
                    module: sym.module,
                    name: sym.name,
                    tier: sym.tier,
                    self_pct: 0.0,
                    samples: 0,
                });
            entry.samples = entry.samples.saturating_add(samples);
        }
        let mut on_cpu_flat: Vec<ProfilerFunctionEntry> = on_cpu_merged.into_values().collect();
        let on_total = self.on_cpu_samples;
        for entry in &mut on_cpu_flat {
            entry.self_pct = if on_total > 0 {
                (entry.samples as f64 / on_total as f64) * 100.0
            } else {
                0.0
            };
        }
        on_cpu_flat.sort_by(|a, b| b.samples.cmp(&a.samples).then_with(|| a.name.cmp(&b.name)));
        on_cpu_flat.truncate(self.config.max_top_entries);

        // 2. Flat Off-CPU waits merged by resolved symbol key.
        let mut off_cpu_merged: BTreeMap<String, (OffCpuWaitEntry, HashMap<String, f64>)> =
            BTreeMap::new();
        for (&va, acc) in &self.off_cpu_flat {
            if acc.blocked_ms <= 0.0 {
                continue;
            }
            let sym = self.resolve_cached(va, resolver, &mut sym_cache);
            let (entry, wakers) = off_cpu_merged.entry(sym.key).or_insert_with(|| {
                (
                    OffCpuWaitEntry {
                        module: sym.module,
                        name: sym.name,
                        blocked_ms: 0.0,
                        wakes: 0,
                        top_waker: None,
                    },
                    HashMap::new(),
                )
            });
            entry.blocked_ms += acc.blocked_ms;
            entry.wakes = entry.wakes.saturating_add(acc.wakes);
            for (raw_waker, &w_ms) in &acc.wakers {
                let resolved_waker = self.resolve_waker_label(raw_waker, resolver, &mut sym_cache);
                *wakers.entry(resolved_waker).or_default() += w_ms;
            }
        }
        let mut off_cpu_flat: Vec<OffCpuWaitEntry> = off_cpu_merged
            .into_values()
            .map(|(mut entry, wakers)| {
                entry.top_waker = dominant_waker(&wakers);
                entry
            })
            .collect();
        off_cpu_flat.sort_by(|a, b| {
            b.blocked_ms
                .total_cmp(&a.blocked_ms)
                .then_with(|| a.name.cmp(&b.name))
        });
        off_cpu_flat.truncate(self.config.max_top_entries);

        // 3. Call trees merged by resolved symbol key.
        let on_cpu_tree = self.export_tree(
            &self.on_cpu_tree,
            self.on_cpu_samples as f64,
            resolver,
            &mut sym_cache,
        );
        let off_cpu_tree = self.export_tree(
            &self.off_cpu_tree,
            self.off_cpu_total_ms,
            resolver,
            &mut sym_cache,
        );

        let summary = ProfilerSummary {
            on_cpu_top: on_cpu_flat.clone(),
            off_cpu_top: off_cpu_flat.clone(),
        };

        let node_count = self
            .on_cpu_tree
            .node_count()
            .saturating_add(self.off_cpu_tree.node_count());
        let node_cap_hit =
            self.on_cpu_tree.cap_hit || self.off_cpu_tree.cap_hit || self.flat_cap_hit;

        ProfilerSnapshot {
            status,
            target_pid: Some(self.config.target_pid),
            on_cpu_samples: self.on_cpu_samples,
            off_cpu_events: self.off_cpu_events,
            off_cpu_total_ms: self.off_cpu_total_ms,
            stack_walks_matched: self.stack_walks_matched,
            events_lost,
            node_count,
            node_cap: self.config.max_nodes,
            node_cap_hit,
            stack_walk_enabled,
            on_cpu_degraded_reason: None,
            on_cpu_flat,
            off_cpu_flat,
            on_cpu_tree,
            off_cpu_tree,
            summary,
        }
    }

    fn export_tree(
        &self,
        tree: &BoundedVaTree,
        total_weight: f64,
        resolver: &dyn SymbolResolver,
        sym_cache: &mut HashMap<u64, ResolvedSymbol>,
    ) -> Vec<CallTreeNode> {
        if total_weight <= 0.0 || tree.nodes.is_empty() {
            return Vec::new();
        }
        let mut root_children: BTreeMap<String, MergedTreeNode> = BTreeMap::new();
        for &child_idx in tree.nodes[0].children.values() {
            self.merge_raw_subtree(tree, child_idx, 0, resolver, sym_cache, &mut root_children);
        }
        finalize_merged_nodes(root_children, total_weight)
    }

    fn merge_raw_subtree(
        &self,
        tree: &BoundedVaTree,
        node_idx: usize,
        depth: usize,
        resolver: &dyn SymbolResolver,
        sym_cache: &mut HashMap<u64, ResolvedSymbol>,
        target_map: &mut BTreeMap<String, MergedTreeNode>,
    ) {
        if depth >= MAX_TREE_EXPORT_DEPTH {
            return;
        }
        let raw = &tree.nodes[node_idx];
        let sym = self.resolve_cached(raw.va, resolver, sym_cache);
        let sym_key = sym.key.clone();
        let kernel = is_kernel_va(raw.va);
        let mut resolved_wakers = Vec::with_capacity(raw.wakers.len());
        for (raw_waker, &w_ms) in &raw.wakers {
            resolved_wakers.push((
                self.resolve_waker_label(raw_waker, resolver, sym_cache),
                w_ms,
            ));
        }

        let entry = target_map
            .entry(sym_key.clone())
            .or_insert_with(|| MergedTreeNode {
                key: sym.key,
                module: sym.module,
                name: sym.name,
                tier: sym.tier,
                is_kernel: kernel,
                self_value: 0.0,
                total_value: 0.0,
                samples_or_wakes: 0,
                wakers: HashMap::new(),
                children: BTreeMap::new(),
            });
        entry.self_value += raw.self_value;
        entry.total_value += raw.total_value;
        entry.samples_or_wakes = entry.samples_or_wakes.saturating_add(raw.samples_or_wakes);
        for (w_name, w_ms) in resolved_wakers {
            *entry.wakers.entry(w_name).or_default() += w_ms;
        }

        // Borrow split: temporarily extract children map to recurse cleanly.
        let mut child_map = std::mem::take(&mut entry.children);
        for &child_idx in raw.children.values() {
            self.merge_raw_subtree(
                tree,
                child_idx,
                depth + 1,
                resolver,
                sym_cache,
                &mut child_map,
            );
        }
        if let Some(entry) = target_map.get_mut(&sym_key) {
            entry.children = child_map;
        }
    }
}

struct MergedTreeNode {
    key: String,
    module: String,
    name: String,
    tier: SymbolTier,
    is_kernel: bool,
    self_value: f64,
    total_value: f64,
    samples_or_wakes: u64,
    wakers: HashMap<String, f64>,
    children: BTreeMap<String, MergedTreeNode>,
}

fn finalize_merged_nodes(
    map: BTreeMap<String, MergedTreeNode>,
    root_total: f64,
) -> Vec<CallTreeNode> {
    let mut out: Vec<CallTreeNode> = map
        .into_values()
        .map(|node| CallTreeNode {
            key: node.key,
            module: node.module,
            name: node.name,
            tier: node.tier,
            is_kernel: node.is_kernel,
            self_value: node.self_value,
            total_value: node.total_value,
            self_pct: if root_total > 0.0 {
                (node.self_value / root_total) * 100.0
            } else {
                0.0
            },
            total_pct: if root_total > 0.0 {
                (node.total_value / root_total) * 100.0
            } else {
                0.0
            },
            samples_or_wakes: node.samples_or_wakes,
            top_waker: dominant_waker(&node.wakers),
            children: finalize_merged_nodes(node.children, root_total),
        })
        .collect();
    out.sort_by(|a, b| {
        b.total_value
            .total_cmp(&a.total_value)
            .then_with(|| a.name.cmp(&b.name))
    });
    out.truncate(MAX_TREE_EXPORT_CHILDREN);
    out
}

fn find_module_rva(modules: &[ObservedModule], va: u64) -> Option<(&str, u32)> {
    for m in modules {
        let end = m.base_addr.saturating_add(m.size_bytes);
        if va >= m.base_addr && va < end {
            let rva = u32::try_from(va - m.base_addr).ok()?;
            return Some((m.name.as_str(), rva));
        }
    }
    None
}

/// For Off-CPU `CSwitch` stacks, prefer the innermost user-mode frame when present
/// so flat hotspots attribute wait time to user callers instead of `ntoskrnl!KiSwapContext`.
fn select_attribution_va(frames_leaf_first: &[u64]) -> Option<&u64> {
    frames_leaf_first
        .iter()
        .find(|&&va| !is_kernel_va(va))
        .or_else(|| frames_leaf_first.first())
}

fn merge_kernel_user_frames(
    kernel_frames: Option<&[u64]>,
    user_frames: &[u64],
    max_depth: usize,
) -> Vec<u64> {
    let mut combined = Vec::with_capacity(
        kernel_frames
            .map_or(0, <[u64]>::len)
            .saturating_add(user_frames.len())
            .min(max_depth),
    );
    if let Some(kframes) = kernel_frames {
        for &va in kframes {
            if combined.len() >= max_depth {
                break;
            }
            combined.push(va);
        }
    }
    for &va in user_frames {
        if combined.len() >= max_depth {
            break;
        }
        combined.push(va);
    }
    combined
}

fn record_waker_weight(wakers: &mut HashMap<String, f64>, waker: String, blocked_ms: f64) {
    if let Some(existing) = wakers.get_mut(&waker) {
        *existing += blocked_ms;
    } else if wakers.len() < 16 {
        wakers.insert(waker, blocked_ms);
    }
}

fn dominant_waker(wakers: &HashMap<String, f64>) -> Option<String> {
    wakers
        .iter()
        .max_by(|a, b| a.1.total_cmp(b.1).then_with(|| b.0.cmp(a.0)))
        .map(|(name, _)| name.clone())
}

fn format_waker_key(
    waker_pid: Option<u32>,
    waker_tid: Option<u32>,
    waker_ip: Option<u64>,
    target_pid: u32,
) -> Option<String> {
    let tid = waker_tid?;
    let suffix = match waker_pid {
        Some(pid) if pid != target_pid => format!("PID {pid} TID {tid}"),
        _ => format!("TID {tid}"),
    };
    if let Some(va) = waker_ip {
        Some(format!("va:{va:X}|{suffix}"))
    } else {
        Some(suffix)
    }
}

const SYNTHETIC_WAIT_VA_TAG: u64 = 0xFFFF_FFFF_FFFF_FF00;

fn synthetic_wait_va(wait_reason: u8) -> u64 {
    SYNTHETIC_WAIT_VA_TAG | u64::from(wait_reason)
}

fn decode_synthetic_wait_va(va: u64) -> Option<u8> {
    ((va & 0xFFFF_FFFF_FFFF_FF00) == SYNTHETIC_WAIT_VA_TAG).then_some((va & 0xFF) as u8)
}

fn describe_wait_reason_code(reason: u8) -> &'static str {
    match reason {
        0 => "Executive",
        1 => "FreePage",
        2 => "PageIn",
        3 => "PoolAllocation",
        4 => "DelayExecution",
        5 => "Suspended",
        6 => "UserRequest",
        7 => "WrExecutive",
        13 => "WrUserRequest",
        14 => "WrEventPair",
        15 => "WrQueue",
        16 => "WrLpcReceive",
        17 => "WrLpcReply",
        20 => "WrRendezvous",
        21 => "WrKeyedEvent",
        27 => "WrResource",
        28 => "WrPushLock",
        29 => "WrMutex",
        30 => "WrQuantumEnd",
        32 => "WrPreempted",
        33 => "WrYieldExecution",
        34 => "WrFastMutex",
        35 => "WrGuardedMutex",
        37 => "WrAlertByThreadId",
        _ => "KernelWait",
    }
}

/// Shared state accessed by the ETW consumer callback thread and the profiler handle.
pub struct EtwShared {
    stop: AtomicBool,
    events_lost: AtomicU64,
    engine: Mutex<EtwProfilerEngine>,
}

impl EtwShared {
    pub fn new(engine: EtwProfilerEngine) -> Self {
        Self {
            stop: AtomicBool::new(false),
            events_lost: AtomicU64::new(0),
            engine: Mutex::new(engine),
        }
    }

    pub fn should_stop(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    pub fn request_stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    pub fn record_events_lost(&self, lost: u64) {
        self.events_lost.fetch_max(lost, Ordering::Relaxed);
    }

    pub fn events_lost(&self) -> u64 {
        self.events_lost.load(Ordering::Relaxed)
    }

    pub fn ingest(&self, header: &RawEventHeader, payload: &[u8]) {
        if self.should_stop() {
            return;
        }
        if let Ok(mut engine) = self.engine.lock() {
            engine.ingest_raw_record(header, payload);
        }
    }
}

/// Abstract ETW session/consumer control seam enabling deterministic RAII teardown tests.
pub trait SessionControlOps: Send + Sync + 'static {
    fn qpc_frequency(&self) -> f64;
    fn start_session(&self, session_name: &str) -> Result<u64, EtwStartError>;
    /// Enables `SystemProfileProviderGuid` (`SampledProfile`) on an active system logger session.
    /// Returns `Ok(())` when On-CPU sampling is active, or `Err(reason)` if only Off-CPU
    /// (`CSwitch` / `ReadyThread`) stacks are available (e.g., `ERROR_BUSY` when another PMU/profiler
    /// holds the HAL hardware profile counter).
    fn enable_sampled_profile(&self, _session_handle: u64) -> Result<(), String> {
        Ok(())
    }
    fn enable_stack_walk(&self, session_handle: u64) -> Result<(), u32>;
    fn stop_session(&self, session_handle: u64, session_name: &str);
    fn open_consumer(
        &self,
        session_name: &str,
        shared: &Arc<EtwShared>,
    ) -> Result<u64, EtwStartError>;
    fn process_trace(&self, consumer_handle: u64);
    fn close_consumer(&self, consumer_handle: u64);
}

/// RAII guard guaranteeing `ControlTraceW(EVENT_TRACE_CONTROL_STOP)` on drop, error, or panic.
struct EtwSessionGuard<Ops: SessionControlOps> {
    ops: Arc<Ops>,
    session_name: String,
    session_handle: u64,
    active: bool,
}

impl<Ops: SessionControlOps> EtwSessionGuard<Ops> {
    fn new(ops: Arc<Ops>, session_name: String, session_handle: u64) -> Self {
        Self {
            ops,
            session_name,
            session_handle,
            active: true,
        }
    }

    fn stop_now(&mut self) {
        if self.active {
            self.active = false;
            self.ops
                .stop_session(self.session_handle, &self.session_name);
        }
    }
}

impl<Ops: SessionControlOps> Drop for EtwSessionGuard<Ops> {
    fn drop(&mut self) {
        self.stop_now();
    }
}

/// RAII guard guaranteeing `CloseTrace` on drop, error, or panic.
struct EtwConsumerGuard<Ops: SessionControlOps> {
    ops: Arc<Ops>,
    consumer_handle: u64,
    active: bool,
}

impl<Ops: SessionControlOps> EtwConsumerGuard<Ops> {
    fn new(ops: Arc<Ops>, consumer_handle: u64) -> Self {
        Self {
            ops,
            consumer_handle,
            active: true,
        }
    }

    fn handle(&self) -> u64 {
        self.consumer_handle
    }

    fn close_now(&mut self) {
        if self.active {
            self.active = false;
            self.ops.close_consumer(self.consumer_handle);
        }
    }
}

impl<Ops: SessionControlOps> Drop for EtwConsumerGuard<Ops> {
    fn drop(&mut self) {
        self.close_now();
    }
}

static SESSION_SEQ: AtomicU64 = AtomicU64::new(1);

/// Generates a unique ETW profiler session name guaranteed never to collide
/// with `PresentEtwMonitor` (`zen2top-present-{pid}`) or `NT Kernel Logger`.
pub fn next_profiler_session_name() -> String {
    let seq = SESSION_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("zen2top-etw-prof-{}-{seq}", std::process::id())
}

struct RunningSession<Ops: SessionControlOps> {
    session_name: String,
    stack_walk_enabled: bool,
    on_cpu_degraded_reason: Option<String>,
    shared: Arc<EtwShared>,
    session_guard: EtwSessionGuard<Ops>,
    consumer_guard: EtwConsumerGuard<Ops>,
    thread: Option<JoinHandle<()>>,
}

impl<Ops: SessionControlOps> RunningSession<Ops> {
    fn shutdown(&mut self) {
        self.shared.request_stop();
        self.session_guard.stop_now();
        self.consumer_guard.close_now();
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl<Ops: SessionControlOps> Drop for RunningSession<Ops> {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Live zero-PMC ETW profiler with RAII session teardown and graceful degradation.
pub struct EtwProfiler<Ops: SessionControlOps = PlatformEtwOps> {
    config: EtwProfilerConfig,
    status: EtwProfilerStatus,
    running: Option<RunningSession<Ops>>,
    retained_engine: Option<EtwProfilerEngine>,
    retained_events_lost: u64,
    retained_stack_walk_enabled: bool,
    retained_on_cpu_degraded_reason: Option<String>,
}

impl EtwProfiler<PlatformEtwOps> {
    /// Starts a live Windows zero-PMC kernel ETW profiler for `config.target_pid`.
    /// Never panics on `ERROR_ACCESS_DENIED`, session conflicts, or non-Windows hosts;
    /// degrades cleanly to [`EtwProfilerStatus::Degraded`] (`AG-10`, `AG-01`).
    pub fn start_live(config: EtwProfilerConfig) -> Self {
        let ops = Arc::new(PlatformEtwOps);
        Self::start_with_ops(config, ops, seed_live_target_metadata)
    }
}

impl<Ops: SessionControlOps> EtwProfiler<Ops> {
    /// Starts a profiler using an injectable [`SessionControlOps`] backend (used by
    /// both live Windows execution and deterministic RAII/error-path unit tests).
    pub fn start_with_ops<F>(config: EtwProfilerConfig, ops: Arc<Ops>, seed_fn: F) -> Self
    where
        F: FnOnce(&mut EtwProfilerEngine),
    {
        let config = config.normalized();
        if config.target_pid == 0 {
            return Self::degraded(config, EtwStartError::InvalidPid);
        }

        let session_name = next_profiler_session_name();
        let session_handle = match ops.start_session(&session_name) {
            Ok(handle) => handle,
            Err(err) => return Self::degraded(config, err),
        };
        // Immediately arm RAII teardown so any subsequent error or panic stops the session.
        let session_guard =
            EtwSessionGuard::new(Arc::clone(&ops), session_name.clone(), session_handle);

        let on_cpu_degraded_reason = ops.enable_sampled_profile(session_handle).err();
        let stack_walk_enabled = ops.enable_stack_walk(session_handle).is_ok();

        let mut engine = EtwProfilerEngine::new(config.clone(), ops.qpc_frequency());
        seed_fn(&mut engine);
        let shared = Arc::new(EtwShared::new(engine));

        let consumer_handle = match ops.open_consumer(&session_name, &shared) {
            Ok(handle) => handle,
            Err(err) => {
                drop(session_guard);
                return Self::degraded(config, err);
            }
        };
        let consumer_guard = EtwConsumerGuard::new(Arc::clone(&ops), consumer_handle);

        let thread_ops = Arc::clone(&ops);
        let thread_shared = Arc::clone(&shared);
        let handle_copy = consumer_guard.handle();
        let thread = match thread::Builder::new()
            .name("zen2top-etw-profiler".into())
            .spawn(move || {
                let _keep_alive = thread_shared;
                thread_ops.process_trace(handle_copy);
            }) {
            Ok(t) => t,
            Err(err) => {
                drop(consumer_guard);
                drop(session_guard);
                return Self::degraded(
                    config,
                    EtwStartError::ThreadSpawnFailed {
                        message: err.to_string(),
                    },
                );
            }
        };

        Self {
            config,
            status: EtwProfilerStatus::Running,
            running: Some(RunningSession {
                session_name,
                stack_walk_enabled,
                on_cpu_degraded_reason: on_cpu_degraded_reason.clone(),
                shared,
                session_guard,
                consumer_guard,
                thread: Some(thread),
            }),
            retained_engine: None,
            retained_events_lost: 0,
            retained_stack_walk_enabled: stack_walk_enabled,
            retained_on_cpu_degraded_reason: on_cpu_degraded_reason,
        }
    }

    fn degraded(config: EtwProfilerConfig, error: EtwStartError) -> Self {
        Self {
            config,
            status: EtwProfilerStatus::Degraded {
                reason: error.to_string(),
            },
            running: None,
            retained_engine: None,
            retained_events_lost: 0,
            retained_stack_walk_enabled: false,
            retained_on_cpu_degraded_reason: None,
        }
    }

    pub fn status(&self) -> &EtwProfilerStatus {
        &self.status
    }

    pub fn target_pid(&self) -> u32 {
        self.config.target_pid
    }

    pub fn session_name(&self) -> Option<&str> {
        self.running.as_ref().map(|r| r.session_name.as_str())
    }

    /// Returns modules observed for the target PID (seeded at start + ETW `ImageLoad`).
    pub fn observed_modules(&self) -> Vec<ObservedModule> {
        if let Some(running) = &self.running {
            if let Ok(engine) = running.shared.engine.lock() {
                return engine.observed_modules().to_vec();
            }
        }
        self.retained_engine
            .as_ref()
            .map_or_else(Vec::new, |engine| engine.observed_modules().to_vec())
    }

    /// Clears collected samples while keeping the ETW session running.
    pub fn clear(&mut self) {
        if let Some(running) = &self.running {
            if let Ok(mut engine) = running.shared.engine.lock() {
                engine.clear_samples();
            }
        }
        if let Some(engine) = &mut self.retained_engine {
            engine.clear_samples();
        }
    }

    /// Stops the live ETW session cleanly via `ControlTraceW(EVENT_TRACE_CONTROL_STOP)`
    /// and retains collected samples for final snapshot export.
    pub fn stop(&mut self) {
        if let Some(mut running) = self.running.take() {
            running.shutdown();
            self.retained_events_lost = running.shared.events_lost();
            self.retained_stack_walk_enabled = running.stack_walk_enabled;
            self.retained_on_cpu_degraded_reason = running.on_cpu_degraded_reason.clone();
            if let Ok(mut engine) = running.shared.engine.lock() {
                engine.flush_pending_samples(true);
                self.retained_engine = Some(engine.clone());
            }
            self.status = EtwProfilerStatus::Idle;
        }
    }

    /// Captures a bounded, symbol-resolved snapshot without stopping the live session.
    pub fn snapshot(&mut self, resolver: &dyn SymbolResolver) -> ProfilerSnapshot {
        if let Some(running) = &self.running {
            if let Ok(mut engine) = running.shared.engine.lock() {
                let mut snap = engine.snapshot(
                    resolver,
                    self.status.clone(),
                    running.shared.events_lost(),
                    running.stack_walk_enabled,
                    false,
                );
                snap.on_cpu_degraded_reason = running.on_cpu_degraded_reason.clone();
                return snap;
            }
        }
        if let Some(engine) = &mut self.retained_engine {
            let mut snap = engine.snapshot(
                resolver,
                self.status.clone(),
                self.retained_events_lost,
                self.retained_stack_walk_enabled,
                true,
            );
            snap.on_cpu_degraded_reason = self.retained_on_cpu_degraded_reason.clone();
            return snap;
        }
        match &self.status {
            EtwProfilerStatus::Degraded { reason } => ProfilerSnapshot::degraded(
                Some(self.config.target_pid),
                self.config.max_nodes,
                reason.clone(),
            ),
            EtwProfilerStatus::Idle => {
                ProfilerSnapshot::idle(Some(self.config.target_pid), self.config.max_nodes)
            }
            EtwProfilerStatus::Running => ProfilerSnapshot {
                status: EtwProfilerStatus::Running,
                target_pid: Some(self.config.target_pid),
                node_cap: self.config.max_nodes,
                ..Default::default()
            },
        }
    }
}

impl<Ops: SessionControlOps> Drop for EtwProfiler<Ops> {
    fn drop(&mut self) {
        if let Some(mut running) = self.running.take() {
            running.shutdown();
        }
        self.status = EtwProfilerStatus::Idle;
    }
}

fn seed_live_target_metadata(engine: &mut EtwProfilerEngine) {
    #[cfg(windows)]
    {
        let pid = engine.target_pid();
        if let Ok(modules) = crate::win32::modules::enumerate_modules(pid) {
            for module in modules {
                engine.register_module(
                    pid,
                    ObservedModule {
                        name: module.name.to_string_lossy().into_owned(),
                        path: module.path.display().to_string(),
                        base_addr: module.base_address as u64,
                        size_bytes: u64::from(module.size_bytes),
                    },
                );
            }
        }
        let mut thread_sampler = crate::win32::threads::ThreadSampler::default();
        if let Ok(threads) = thread_sampler.sample(pid) {
            for t in threads {
                engine.register_thread(pid, t.identity.tid);
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = engine;
    }
}

/// Platform ETW session control backend (`Win32` on Windows, graceful unsupported stub elsewhere).
#[derive(Debug, Default, Clone, Copy)]
pub struct PlatformEtwOps;

#[cfg(not(windows))]
impl SessionControlOps for PlatformEtwOps {
    fn qpc_frequency(&self) -> f64 {
        10_000_000.0
    }

    fn start_session(&self, _session_name: &str) -> Result<u64, EtwStartError> {
        Err(EtwStartError::UnsupportedPlatform)
    }

    fn enable_stack_walk(&self, _session_handle: u64) -> Result<(), u32> {
        Err(1)
    }

    fn stop_session(&self, _session_handle: u64, _session_name: &str) {}

    fn open_consumer(
        &self,
        _session_name: &str,
        _shared: &Arc<EtwShared>,
    ) -> Result<u64, EtwStartError> {
        Err(EtwStartError::UnsupportedPlatform)
    }

    fn process_trace(&self, _consumer_handle: u64) {}

    fn close_consumer(&self, _consumer_handle: u64) {}
}

#[cfg(windows)]
mod win32_etw {
    use super::*;
    use crate::win32::handle::SafeHandle;
    use std::{
        ffi::c_void,
        mem::size_of,
        os::windows::io::{AsRawHandle, RawHandle},
        ptr,
        sync::OnceLock,
    };

    const EVENT_TRACE_REAL_TIME_MODE: u32 = 0x0000_0100;
    const EVENT_TRACE_SYSTEM_LOGGER_MODE: u32 = 0x0200_0000;
    const EVENT_TRACE_CONTROL_STOP: u32 = 1;
    const EVENT_CONTROL_CODE_ENABLE_PROVIDER: u32 = 1;
    const TRACE_LEVEL_INFORMATION: u8 = 4;
    const WNODE_FLAG_TRACED_GUID: u32 = 0x0002_0000;
    const TRACE_STACK_TRACING_INFO: u32 = 3;

    const EVENT_TRACE_FLAG_THREAD: u32 = 0x0000_0002;
    const EVENT_TRACE_FLAG_IMAGE_LOAD: u32 = 0x0000_0004;
    const EVENT_TRACE_FLAG_CSWITCH: u32 = 0x0000_0010;
    const EVENT_TRACE_FLAG_DISPATCHER: u32 = 0x0000_0800;

    /// `SystemProcessProviderGuid`: `{151F55DC-467D-471F-83B5-5F889D46FF66}` (`evntrace.h`).
    const GUID_SYSTEM_PROCESS: EtwGuid = EtwGuid {
        data1: 0x151F_55DC,
        data2: 0x467D,
        data3: 0x471F,
        data4: [0x83, 0xB5, 0x5F, 0x88, 0x9D, 0x46, 0xFF, 0x66],
    };
    /// `SystemSchedulerProviderGuid`: `{599A2A76-4D91-4910-9AC7-7D33F2E97A6C}` (`evntrace.h`).
    const GUID_SYSTEM_SCHEDULER: EtwGuid = EtwGuid {
        data1: 0x599A_2A76,
        data2: 0x4D91,
        data3: 0x4910,
        data4: [0x9A, 0xC7, 0x7D, 0x33, 0xF2, 0xE9, 0x7A, 0x6C],
    };
    /// `SystemProfileProviderGuid`: `{BFEB0324-1CEE-496F-A409-2AC2B48A6322}` (`evntrace.h`).
    const GUID_SYSTEM_PROFILE: EtwGuid = EtwGuid {
        data1: 0xBFEB_0324,
        data2: 0x1CEE,
        data3: 0x496F,
        data4: [0xA4, 0x09, 0x2A, 0xC2, 0xB4, 0x8A, 0x63, 0x22],
    };

    const SYSTEM_PROCESS_KW_THREAD: u64 = 0x0000_0000_0000_0800;
    const SYSTEM_PROCESS_KW_LOADER: u64 = 0x0000_0000_0000_1000;
    const SYSTEM_SCHEDULER_KW_DISPATCHER: u64 = 0x0000_0000_0000_0002;
    const SYSTEM_SCHEDULER_KW_CONTEXT_SWITCH: u64 = 0x0000_0000_0000_0200;
    const SYSTEM_PROFILE_KW_GENERAL: u64 = 0x0000_0000_0000_0001;

    const ERROR_SUCCESS: u32 = 0;
    const ERROR_ACCESS_DENIED: u32 = 5;
    const ERROR_NOT_SUPPORTED: u32 = 50;
    const ERROR_INVALID_PARAMETER: u32 = 87;
    const ERROR_BUSY: u32 = 170;
    const ERROR_PRIVILEGE_NOT_HELD: u32 = 1314;
    const ERROR_WMI_GUID_NOT_FOUND: u32 = 4200;

    const PROCESS_TRACE_MODE_REAL_TIME: u32 = 0x0000_0100;
    const PROCESS_TRACE_MODE_RAW_TIMESTAMP: u32 = 0x0000_1000;
    const PROCESS_TRACE_MODE_EVENT_RECORD: u32 = 0x1000_0000;
    const CONSUMER_PROCESS_TRACE_MODE: u32 = PROCESS_TRACE_MODE_REAL_TIME
        | PROCESS_TRACE_MODE_EVENT_RECORD
        | PROCESS_TRACE_MODE_RAW_TIMESTAMP;
    const INVALID_PROCESSTRACE_HANDLE: u64 = u64::MAX;

    const EVENT_HEADER_FLAG_32_BIT_HEADER: u16 = 0x0020;
    const EVENT_HEADER_FLAG_64_BIT_HEADER: u16 = 0x0040;

    const TOKEN_ADJUST_PRIVILEGES: u32 = 0x0020;
    const TOKEN_QUERY: u32 = 0x0008;
    const SE_PRIVILEGE_ENABLED: u32 = 0x0000_0002;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Luid {
        low_part: u32,
        high_part: i32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct LuidAndAttributes {
        luid: Luid,
        attributes: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct TokenPrivileges {
        privilege_count: u32,
        privileges: [LuidAndAttributes; 1],
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct ClassicEventId {
        event_guid: EtwGuid,
        type_id: u8,
        reserved: [u8; 7],
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct WnodeHeader {
        buffer_size: u32,
        provider_id: u32,
        historical_context: u64,
        timestamp: i64,
        guid: EtwGuid,
        client_context: u32,
        flags: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct EventTraceProperties {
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
    struct PropertiesBuffer {
        props: EventTraceProperties,
        name: [u16; 128],
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct EventDescriptor {
        id: u16,
        version: u8,
        channel: u8,
        level: u8,
        opcode: u8,
        task: u16,
        keyword: u64,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct EventHeader {
        size: u16,
        header_type: u16,
        flags: u16,
        event_property: u16,
        thread_id: u32,
        process_id: u32,
        timestamp: i64,
        provider_id: EtwGuid,
        event_descriptor: EventDescriptor,
        kernel_time: u32,
        user_time: u32,
        activity_id: EtwGuid,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct EtwBufferContext {
        processor_number: u8,
        alignment: u8,
        logger_id: u16,
    }

    #[repr(C)]
    struct EventRecord {
        event_header: EventHeader,
        buffer_context: EtwBufferContext,
        extended_data_count: u16,
        user_data_length: u16,
        extended_data: *const c_void,
        user_data: *const u8,
        user_context: *mut c_void,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct EventTraceHeader {
        size: u16,
        field_type_flags: u16,
        version: u32,
        thread_id: u32,
        process_id: u32,
        timestamp: i64,
        guid: EtwGuid,
        kernel_time: u32,
        user_time: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct EventTrace {
        header: EventTraceHeader,
        instance_id: u32,
        parent_instance_id: u32,
        parent_guid: EtwGuid,
        mof_data: usize,
        mof_length: u32,
        client_context: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct TraceLogfileHeader {
        buffer_size: u32,
        version: u32,
        provider_version: u32,
        number_of_processors: u32,
        end_time: i64,
        timer_resolution: u32,
        maximum_file_size: u32,
        log_file_mode: u32,
        buffers_written: u32,
        log_instance_guid: EtwGuid,
        logger_name: usize,
        log_file_name: usize,
        time_zone: [u8; 172],
        boot_time: i64,
        perf_freq: i64,
        start_time: i64,
        reserved_flags: u32,
        buffers_lost: u32,
    }

    impl Default for TraceLogfileHeader {
        fn default() -> Self {
            Self {
                buffer_size: 0,
                version: 0,
                provider_version: 0,
                number_of_processors: 0,
                end_time: 0,
                timer_resolution: 0,
                maximum_file_size: 0,
                log_file_mode: 0,
                buffers_written: 0,
                log_instance_guid: EtwGuid::default(),
                logger_name: 0,
                log_file_name: 0,
                time_zone: [0; 172],
                boot_time: 0,
                perf_freq: 0,
                start_time: 0,
                reserved_flags: 0,
                buffers_lost: 0,
            }
        }
    }

    #[repr(C)]
    struct EventTraceLogfileW {
        log_file_name: *mut u16,
        logger_name: *mut u16,
        current_time: i64,
        buffers_read: u32,
        process_trace_mode: u32,
        current_event: EventTrace,
        logfile_header: TraceLogfileHeader,
        // SAFETY: ETW invokes this callback on the consumer thread with a valid `EventTraceLogfileW` pointer.
        buffer_callback: Option<unsafe extern "system" fn(*mut EventTraceLogfileW) -> u32>,
        buffer_size: u32,
        filled: u32,
        events_lost: u32,
        // SAFETY: ETW invokes this callback on the consumer thread with a valid `EventRecord` pointer.
        event_record_callback: Option<unsafe extern "system" fn(*mut EventRecord)>,
        is_kernel_trace: u32,
        context: *mut c_void,
    }

    const _: () = {
        assert!(size_of::<EtwGuid>() == 16);
        assert!(size_of::<ClassicEventId>() == 24);
        assert!(size_of::<WnodeHeader>() == 48);
        assert!(size_of::<EventDescriptor>() == 16);
        assert!(size_of::<EventHeader>() == 80);
        if cfg!(target_pointer_width = "64") {
            assert!(size_of::<EventTraceProperties>() == 120);
            assert!(size_of::<EventTraceHeader>() == 48);
            assert!(size_of::<EventTrace>() == 88);
            assert!(size_of::<TraceLogfileHeader>() == 280);
            assert!(size_of::<EventTraceLogfileW>() == 448);
        }
    };

    // SAFETY: These declarations match the documented Windows advapi32 ETW and token privilege ABIs.
    // `ControlTraceW` and `OpenTraceW` are resolved dynamically from already-linked `advapi32.dll`
    // so they never clash with private struct types declared in sibling platform modules.
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn StartTraceW(
            trace_handle: *mut u64,
            instance_name: *const u16,
            properties: *mut EventTraceProperties,
        ) -> u32;
        fn EnableTraceEx2(
            trace_handle: u64,
            provider_id: *const EtwGuid,
            control_code: u32,
            level: u8,
            match_any_keyword: u64,
            match_all_keyword: u64,
            timeout: u32,
            enable_parameters: *const c_void,
        ) -> u32;
        fn TraceSetInformation(
            session_handle: u64,
            information_class: u32,
            trace_information: *const c_void,
            information_length: u32,
        ) -> u32;
        fn ProcessTrace(
            handle_array: *const u64,
            handle_count: u32,
            start_time: *const i64,
            end_time: *const i64,
        ) -> u32;
        fn CloseTrace(trace_handle: u64) -> u32;
        fn OpenProcessToken(process: RawHandle, access: u32, token: *mut RawHandle) -> i32;
        fn LookupPrivilegeValueW(system_name: *const u16, name: *const u16, luid: *mut Luid)
            -> i32;
        fn AdjustTokenPrivileges(
            token: RawHandle,
            disable_all: i32,
            new_state: *const TokenPrivileges,
            buffer_length: u32,
            previous_state: *mut c_void,
            return_length: *mut u32,
        ) -> i32;
    }

    // SAFETY: These declarations match the documented kernel32 QPC, process, and module lookup ABIs.
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn QueryPerformanceFrequency(freq: *mut i64) -> i32;
        fn GetCurrentProcess() -> RawHandle;
        fn GetLastError() -> u32;
        fn GetModuleHandleW(module_name: *const u16) -> RawHandle;
        fn GetProcAddress(module: RawHandle, proc_name: *const u8) -> *const c_void;
    }

    // SAFETY: Matches the documented advapi32 `ControlTraceW` ABI.
    type ControlTraceWFn = unsafe extern "system" fn(u64, *const u16, *mut c_void, u32) -> u32;
    // SAFETY: Matches the documented advapi32 `OpenTraceW` ABI.
    type OpenTraceWFn = unsafe extern "system" fn(*mut EventTraceLogfileW) -> u64;

    fn resolve_advapi32_proc(name_nul: &'static [u8]) -> Option<*const c_void> {
        let dll = encode_utf16_nul("advapi32.dll");
        // SAFETY: `advapi32.dll` is statically linked into this binary; `dll` is NUL-terminated UTF-16.
        let module = unsafe { GetModuleHandleW(dll.as_ptr()) };
        if module.is_null() {
            return None;
        }
        // SAFETY: `module` is a live handle to `advapi32.dll` and `name_nul` is NUL-terminated ASCII.
        let proc = unsafe { GetProcAddress(module, name_nul.as_ptr()) };
        (!proc.is_null()).then_some(proc)
    }

    fn control_trace_w_fn() -> Option<ControlTraceWFn> {
        static FN: OnceLock<Option<ControlTraceWFn>> = OnceLock::new();
        *FN.get_or_init(|| {
            let ptr = resolve_advapi32_proc(b"ControlTraceW\0")?;
            // SAFETY: `ControlTraceW` in `advapi32.dll` has the exact `ControlTraceWFn` signature.
            Some(unsafe { std::mem::transmute::<*const c_void, ControlTraceWFn>(ptr) })
        })
    }

    fn open_trace_w_fn() -> Option<OpenTraceWFn> {
        static FN: OnceLock<Option<OpenTraceWFn>> = OnceLock::new();
        *FN.get_or_init(|| {
            let ptr = resolve_advapi32_proc(b"OpenTraceW\0")?;
            // SAFETY: `OpenTraceW` in `advapi32.dll` has the exact `OpenTraceWFn` signature.
            Some(unsafe { std::mem::transmute::<*const c_void, OpenTraceWFn>(ptr) })
        })
    }

    fn encode_utf16_nul(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn enable_system_profile_privilege_best_effort() {
        let mut raw_token: RawHandle = ptr::null_mut();
        // SAFETY: `GetCurrentProcess` returns a valid pseudo-handle and `raw_token` is writable.
        let ok = unsafe {
            OpenProcessToken(
                GetCurrentProcess(),
                TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
                &mut raw_token,
            )
        };
        if ok == 0 {
            return;
        }
        // SAFETY: A successful `OpenProcessToken` returns a uniquely owned CloseHandle-compatible handle.
        let Some(token) = (unsafe { SafeHandle::from_raw_owned(raw_token) }) else {
            return;
        };
        let priv_name = encode_utf16_nul("SeSystemProfilePrivilege");
        let mut luid = Luid::default();
        // SAFETY: `priv_name` is NUL-terminated UTF-16 and `luid` is valid writable storage.
        if unsafe { LookupPrivilegeValueW(ptr::null(), priv_name.as_ptr(), &mut luid) } == 0 {
            return;
        }
        let tp = TokenPrivileges {
            privilege_count: 1,
            privileges: [LuidAndAttributes {
                luid,
                attributes: SE_PRIVILEGE_ENABLED,
            }],
        };
        // SAFETY: `token` is a live owned handle and `tp` is initialized with 1 privilege entry.
        unsafe {
            let _ = AdjustTokenPrivileges(
                token.as_raw_handle(),
                0,
                &tp,
                size_of::<TokenPrivileges>() as u32,
                ptr::null_mut(),
                ptr::null_mut(),
            );
        }
    }

    fn unique_session_guid(session_name: &str) -> EtwGuid {
        // Deterministic unique per-session GUID (distinct from SystemTraceControlGuid)
        // derived from a private namespace + FNV-1a hash of the unique session name + PID.
        let mut h: u64 = 0xCBF2_9CE4_8422_2325;
        for b in session_name.as_bytes() {
            h ^= u64::from(*b);
            h = h.wrapping_mul(0x0100_0000_01B3);
        }
        let pid = std::process::id();
        EtwGuid {
            data1: (h as u32) ^ pid,
            data2: ((h >> 32) as u16) ^ 0x7E20,
            data3: 0x4000 | (((h >> 48) as u16) & 0x0FFF),
            data4: [
                0x80 | ((h & 0x3F) as u8),
                ((h >> 8) as u8) ^ 0x5A,
                ((h >> 16) as u8) ^ 0x32,
                ((h >> 24) as u8) ^ 0x54,
                (pid & 0xFF) as u8,
                ((pid >> 8) & 0xFF) as u8,
                ((pid >> 16) & 0xFF) as u8,
                ((pid >> 24) & 0xFF) as u8,
            ],
        }
    }

    fn make_properties_buffer(
        session_name: &[u16],
        session_guid: EtwGuid,
        enable_flags: u32,
    ) -> PropertiesBuffer {
        let mut buf = PropertiesBuffer {
            props: EventTraceProperties::default(),
            name: [0; 128],
        };
        let copy_len = session_name.len().min(buf.name.len() - 1);
        buf.name[..copy_len].copy_from_slice(&session_name[..copy_len]);
        buf.props.wnode.buffer_size = size_of::<PropertiesBuffer>() as u32;
        buf.props.wnode.guid = session_guid;
        buf.props.wnode.client_context = 1; // QPC timestamps
        buf.props.wnode.flags = WNODE_FLAG_TRACED_GUID;
        buf.props.buffer_size = 128; // 128 KiB per buffer to avoid lost StackWalk events
        buf.props.minimum_buffers = 8;
        buf.props.maximum_buffers = 64;
        buf.props.log_file_mode = EVENT_TRACE_REAL_TIME_MODE | EVENT_TRACE_SYSTEM_LOGGER_MODE;
        buf.props.flush_timer = 1;
        buf.props.enable_flags = enable_flags;
        buf.props.logger_name_offset = size_of::<EventTraceProperties>() as u32;
        buf
    }

    // SAFETY: Invoked by Windows ETW on the consumer thread while `context` points to a
    // live `Arc<EtwShared>` kept alive until `ProcessTrace` returns.
    unsafe extern "system" fn buffer_callback(logfile: *mut EventTraceLogfileW) -> u32 {
        if logfile.is_null() {
            return 0;
        }
        // SAFETY: `logfile` is guaranteed non-null and valid for the duration of this callback.
        let (ctx, lost) = unsafe {
            (
                (*logfile).context as *const EtwShared,
                (*logfile).events_lost,
            )
        };
        if ctx.is_null() {
            return 0;
        }
        // SAFETY: `EtwShared` is pinned behind an `Arc` owned by the consumer thread until return.
        let shared = unsafe { &*ctx };
        shared.record_events_lost(u64::from(lost));
        u32::from(!shared.should_stop())
    }

    // SAFETY: Invoked by Windows ETW on the consumer thread while `user_context` points to
    // a live `Arc<EtwShared>` kept alive until `ProcessTrace` returns.
    unsafe extern "system" fn event_record_callback(record: *mut EventRecord) {
        if record.is_null() {
            return;
        }
        // SAFETY: `record` is non-null and valid for the duration of this ETW callback.
        let rec = unsafe { &*record };
        if rec.user_context.is_null() {
            return;
        }
        // SAFETY: `user_context` points to `EtwShared` kept alive by the consumer thread.
        let shared = unsafe { &*(rec.user_context as *const EtwShared) };
        if shared.should_stop() {
            return;
        }
        let flags = rec.event_header.flags;
        let pointer_size = if flags & EVENT_HEADER_FLAG_64_BIT_HEADER != 0 {
            8
        } else if flags & EVENT_HEADER_FLAG_32_BIT_HEADER != 0 {
            4
        } else {
            size_of::<usize>()
        };
        let header = RawEventHeader {
            provider_id: rec.event_header.provider_id,
            opcode: rec.event_header.event_descriptor.opcode,
            process_id: rec.event_header.process_id,
            thread_id: rec.event_header.thread_id,
            timestamp: rec.event_header.timestamp,
            pointer_size,
        };
        let payload = if !rec.user_data.is_null() && rec.user_data_length > 0 {
            // SAFETY: ETW guarantees `user_data` is readable for `user_data_length` bytes.
            unsafe { std::slice::from_raw_parts(rec.user_data, usize::from(rec.user_data_length)) }
        } else {
            &[]
        };
        shared.ingest(&header, payload);
    }

    impl SessionControlOps for PlatformEtwOps {
        fn qpc_frequency(&self) -> f64 {
            let mut freq = 0i64;
            // SAFETY: `freq` is a valid writable stack `i64`.
            let ok = unsafe { QueryPerformanceFrequency(&mut freq) };
            if ok != 0 && freq > 0 {
                freq as f64
            } else {
                10_000_000.0
            }
        }

        fn start_session(&self, session_name: &str) -> Result<u64, EtwStartError> {
            enable_system_profile_privilege_best_effort();
            let wide_name = encode_utf16_nul(session_name);
            let session_guid = unique_session_guid(session_name);

            // Windows 10 20H1+ / Windows 11 modern system logger path: start with
            // `EVENT_TRACE_SYSTEM_LOGGER_MODE` + `enable_flags = 0`, then enable
            // System Providers individually via `EnableTraceEx2`. Isolating
            // `SystemProfileProviderGuid` allows Off-CPU (`CSwitch`/`ReadyThread`)
            // stack profiling to stay live even when another PMU/profiler holds
            // the HAL hardware profile counter (`ERROR_BUSY`).
            let mut props = make_properties_buffer(&wide_name, session_guid, 0);
            let mut handle = 0u64;
            // SAFETY: `props` has `wnode.buffer_size` set to `size_of::<PropertiesBuffer>()`
            // and `wide_name` is NUL-terminated UTF-16.
            let status = unsafe {
                StartTraceW(
                    &mut handle,
                    wide_name.as_ptr(),
                    &mut props.props as *mut EventTraceProperties,
                )
            };
            if status != ERROR_SUCCESS || handle == 0 {
                return Err(EtwStartError::from_win32_start_status(
                    status,
                    session_name.to_owned(),
                ));
            }

            let proc_kw = SYSTEM_PROCESS_KW_THREAD | SYSTEM_PROCESS_KW_LOADER;
            let sched_kw = SYSTEM_SCHEDULER_KW_CONTEXT_SWITCH | SYSTEM_SCHEDULER_KW_DISPATCHER;
            // SAFETY: `handle` is an active ETW session handle and provider GUIDs are static.
            let proc_status = unsafe {
                EnableTraceEx2(
                    handle,
                    &GUID_SYSTEM_PROCESS,
                    EVENT_CONTROL_CODE_ENABLE_PROVIDER,
                    TRACE_LEVEL_INFORMATION,
                    proc_kw,
                    0,
                    0,
                    ptr::null(),
                )
            };
            let sched_status = if proc_status == ERROR_SUCCESS {
                // SAFETY: `handle` is an active ETW session handle and provider GUIDs are static.
                unsafe {
                    EnableTraceEx2(
                        handle,
                        &GUID_SYSTEM_SCHEDULER,
                        EVENT_CONTROL_CODE_ENABLE_PROVIDER,
                        TRACE_LEVEL_INFORMATION,
                        sched_kw,
                        0,
                        0,
                        ptr::null(),
                    )
                }
            } else {
                proc_status
            };

            if sched_status == ERROR_SUCCESS {
                return Ok(handle);
            }

            // Always tear down the half-configured session before retrying or returning error.
            self.stop_session(handle, session_name);

            if matches!(
                sched_status,
                ERROR_INVALID_PARAMETER | ERROR_NOT_SUPPORTED | ERROR_WMI_GUID_NOT_FOUND
            ) {
                // Pre-20H1 fallback: enable non-profile kernel flags directly on StartTraceW.
                let legacy_flags = EVENT_TRACE_FLAG_CSWITCH
                    | EVENT_TRACE_FLAG_DISPATCHER
                    | EVENT_TRACE_FLAG_THREAD
                    | EVENT_TRACE_FLAG_IMAGE_LOAD;
                let mut legacy_props =
                    make_properties_buffer(&wide_name, session_guid, legacy_flags);
                let mut legacy_handle = 0u64;
                // SAFETY: `legacy_props` is initialized with exact size and NUL-terminated name.
                let legacy_status = unsafe {
                    StartTraceW(
                        &mut legacy_handle,
                        wide_name.as_ptr(),
                        &mut legacy_props.props as *mut EventTraceProperties,
                    )
                };
                if legacy_status == ERROR_SUCCESS && legacy_handle != 0 {
                    return Ok(legacy_handle);
                }
                return Err(EtwStartError::from_win32_start_status(
                    legacy_status,
                    session_name.to_owned(),
                ));
            }

            Err(EtwStartError::from_win32_start_status(
                sched_status,
                session_name.to_owned(),
            ))
        }

        fn enable_sampled_profile(&self, session_handle: u64) -> Result<(), String> {
            // SAFETY: `session_handle` is an active ETW system logger handle and GUID is static.
            let status = unsafe {
                EnableTraceEx2(
                    session_handle,
                    &GUID_SYSTEM_PROFILE,
                    EVENT_CONTROL_CODE_ENABLE_PROVIDER,
                    TRACE_LEVEL_INFORMATION,
                    SYSTEM_PROFILE_KW_GENERAL,
                    0,
                    0,
                    ptr::null(),
                )
            };
            match status {
                ERROR_SUCCESS => Ok(()),
                ERROR_BUSY => Err(
                    "On-CPU SampledProfile unavailable (ERROR_BUSY; another profiler or PMU driver such as AMDuProfPcm holds the hardware profile counter) — Off-CPU CSwitch/ReadyThread stacks remain active"
                        .to_owned(),
                ),
                ERROR_ACCESS_DENIED | ERROR_PRIVILEGE_NOT_HELD => Err(
                    "On-CPU SampledProfile unavailable (SeSystemProfilePrivilege not held) — Off-CPU CSwitch/ReadyThread stacks remain active"
                        .to_owned(),
                ),
                other => Err(format!(
                    "On-CPU SampledProfile unavailable (Win32 error {other}) — Off-CPU CSwitch/ReadyThread stacks remain active"
                )),
            }
        }

        fn enable_stack_walk(&self, session_handle: u64) -> Result<(), u32> {
            let all_events = [
                ClassicEventId {
                    event_guid: GUID_PERFINFO,
                    type_id: OPCODE_SAMPLED_PROFILE,
                    reserved: [0; 7],
                },
                ClassicEventId {
                    event_guid: GUID_THREAD,
                    type_id: OPCODE_CSWITCH,
                    reserved: [0; 7],
                },
                ClassicEventId {
                    event_guid: GUID_THREAD,
                    type_id: OPCODE_READY_THREAD,
                    reserved: [0; 7],
                },
            ];
            // SAFETY: `session_handle` is an active ETW session handle and `all_events` is a valid
            // contiguous array of `CLASSIC_EVENT_ID` structs with exact byte length.
            let status = unsafe {
                TraceSetInformation(
                    session_handle,
                    TRACE_STACK_TRACING_INFO,
                    all_events.as_ptr().cast::<c_void>(),
                    std::mem::size_of_val(&all_events) as u32,
                )
            };
            if status == ERROR_SUCCESS {
                return Ok(());
            }
            // Retry with Off-CPU scheduler events alone if SampledProfile was unavailable.
            let off_cpu_events = &all_events[1..];
            // SAFETY: `off_cpu_events` is a valid subslice of `CLASSIC_EVENT_ID` structs.
            let fallback_status = unsafe {
                TraceSetInformation(
                    session_handle,
                    TRACE_STACK_TRACING_INFO,
                    off_cpu_events.as_ptr().cast::<c_void>(),
                    std::mem::size_of_val(off_cpu_events) as u32,
                )
            };
            if fallback_status == ERROR_SUCCESS {
                Ok(())
            } else {
                Err(fallback_status)
            }
        }

        fn stop_session(&self, session_handle: u64, session_name: &str) {
            let Some(control_trace_w) = control_trace_w_fn() else {
                return;
            };
            let wide_name = encode_utf16_nul(session_name);
            let mut buf = make_properties_buffer(&wide_name, EtwGuid::default(), 0);
            // SAFETY: `buf` is initialized with `wnode.buffer_size` and NUL-terminated name.
            unsafe {
                let _ = control_trace_w(
                    0,
                    wide_name.as_ptr(),
                    (&mut buf.props as *mut EventTraceProperties).cast::<c_void>(),
                    EVENT_TRACE_CONTROL_STOP,
                );
            }
            if session_handle != 0 {
                let mut handle_buf = make_properties_buffer(&wide_name, EtwGuid::default(), 0);
                // SAFETY: Best-effort stop by trace handle in addition to session name.
                unsafe {
                    let _ = control_trace_w(
                        session_handle,
                        ptr::null(),
                        (&mut handle_buf.props as *mut EventTraceProperties).cast::<c_void>(),
                        EVENT_TRACE_CONTROL_STOP,
                    );
                }
            }
        }

        fn open_consumer(
            &self,
            session_name: &str,
            shared: &Arc<EtwShared>,
        ) -> Result<u64, EtwStartError> {
            let Some(open_trace_w) = open_trace_w_fn() else {
                return Err(EtwStartError::ConsumerOpenFailed { code: 127 });
            };
            let mut wide_name = encode_utf16_nul(session_name);
            let mut logfile = EventTraceLogfileW {
                log_file_name: ptr::null_mut(),
                logger_name: wide_name.as_mut_ptr(),
                current_time: 0,
                buffers_read: 0,
                process_trace_mode: CONSUMER_PROCESS_TRACE_MODE,
                current_event: EventTrace::default(),
                logfile_header: TraceLogfileHeader::default(),
                buffer_callback: Some(buffer_callback),
                buffer_size: 0,
                filled: 0,
                events_lost: 0,
                event_record_callback: Some(event_record_callback),
                is_kernel_trace: 0,
                context: Arc::as_ptr(shared) as *mut c_void,
            };
            // SAFETY: `logfile` references valid NUL-terminated `wide_name` and `shared`;
            // `OpenTraceW` copies the logger name internally before returning the handle.
            let handle = unsafe { open_trace_w(&mut logfile) };
            if handle == INVALID_PROCESSTRACE_HANDLE {
                // SAFETY: `GetLastError` reads the calling thread's last Win32 error code.
                let code = unsafe { GetLastError() };
                return Err(EtwStartError::ConsumerOpenFailed { code });
            }
            Ok(handle)
        }

        fn process_trace(&self, consumer_handle: u64) {
            let handles = [consumer_handle];
            // SAFETY: `consumer_handle` is valid and `EtwShared` is kept alive by the caller thread.
            unsafe {
                let _ = ProcessTrace(handles.as_ptr(), 1, ptr::null(), ptr::null());
            }
        }

        fn close_consumer(&self, consumer_handle: u64) {
            if consumer_handle != INVALID_PROCESSTRACE_HANDLE {
                // SAFETY: Closing a valid consumer handle cleanly unblocks `ProcessTrace`.
                unsafe {
                    let _ = CloseTrace(consumer_handle);
                }
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn profiler_consumer_mode_enables_raw_qpc_timestamps() {
            assert_eq!(PROCESS_TRACE_MODE_RAW_TIMESTAMP, 0x0000_1000);
            assert_ne!(
                CONSUMER_PROCESS_TRACE_MODE & PROCESS_TRACE_MODE_RAW_TIMESTAMP,
                0,
                "OpenTraceW must set PROCESS_TRACE_MODE_RAW_TIMESTAMP so EventHeader.TimeStamp matches StackWalk EventTimeStamp in raw QPC ticks"
            );
            assert_ne!(
                CONSUMER_PROCESS_TRACE_MODE & PROCESS_TRACE_MODE_REAL_TIME,
                0
            );
            assert_ne!(
                CONSUMER_PROCESS_TRACE_MODE & PROCESS_TRACE_MODE_EVENT_RECORD,
                0
            );
        }

        #[test]
        fn system_provider_session_properties_use_modern_enable_trace_ex2_mode() {
            let wide = encode_utf16_nul("zen2top-etw-prof-1234-1");
            let guid = unique_session_guid("zen2top-etw-prof-1234-1");
            let buf = make_properties_buffer(&wide, guid, 0);
            assert_eq!(buf.props.wnode.client_context, 1);
            assert_eq!(
                buf.props.log_file_mode,
                EVENT_TRACE_REAL_TIME_MODE | EVENT_TRACE_SYSTEM_LOGGER_MODE
            );
            assert_eq!(buf.props.enable_flags, 0);
            assert_ne!(buf.props.wnode.guid, EtwGuid::default());
        }
    }
}
