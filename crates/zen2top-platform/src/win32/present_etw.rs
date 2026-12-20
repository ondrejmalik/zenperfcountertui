//! Real-time Windows DXGI / DxgKrnl ETW frame pacing monitor and 1-second spike correlator.
//!
//! Tracks exact per-frame QPC intervals for the attached target PID (`FPS`,
//! `Avg ms`, `p50`, `p95`, `1% Low` / `p99`, `0.1% Low` / `p99.9`, Flip Mode,
//! and timestamp-aligned 1-second spike correlation against OS/GPU/PMU telemetry).
//! Stops and cleans up its private ETW session deterministically via RAII on
//! `Drop`, error, or stop (`AG-09`), and degrades gracefully on access denial
//! or missing providers (`AG-10`).

use std::{
    collections::VecDeque,
    error::Error,
    ffi::c_void,
    fmt,
    mem::size_of,
    ptr,
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::Instant,
};

use crate::headless::PresentEtwSummary;

const EVENT_TRACE_REAL_TIME_MODE: u32 = 0x0000_0100;
const WNODE_FLAG_TRACED_GUID: u32 = 0x0002_0000;
const EVENT_CONTROL_CODE_ENABLE_PROVIDER: u32 = 1;
const TRACE_LEVEL_INFORMATION: u8 = 4;
const PROCESS_TRACE_MODE_REAL_TIME: u32 = 0x0000_0100;
const PROCESS_TRACE_MODE_RAW_TIMESTAMP: u32 = 0x0000_1000;
const PROCESS_TRACE_MODE_EVENT_RECORD: u32 = 0x1000_0000;
const CONSUMER_PROCESS_TRACE_MODE: u32 = PROCESS_TRACE_MODE_REAL_TIME
    | PROCESS_TRACE_MODE_EVENT_RECORD
    | PROCESS_TRACE_MODE_RAW_TIMESTAMP;
const INVALID_PROCESSTRACE_HANDLE: u64 = u64::MAX;

/// Win32 `ERROR_SUCCESS`.
pub const ERROR_SUCCESS: u32 = 0;
/// Win32 `ERROR_ACCESS_DENIED`.
pub const ERROR_ACCESS_DENIED: u32 = 5;
/// Win32 `ERROR_ALREADY_EXISTS`.
pub const ERROR_ALREADY_EXISTS: u32 = 183;
/// Win32 `ERROR_NO_SYSTEM_RESOURCES` (e.g. Windows 64-session ETW limit reached).
pub const ERROR_NO_SYSTEM_RESOURCES: u32 = 1450;
/// Win32 `ERROR_WMI_INSTANCE_NOT_FOUND` (ETW session is not running).
pub const ERROR_WMI_INSTANCE_NOT_FOUND: u32 = 4201;

/// `Microsoft-Windows-DXGI` (`{CA11C036-0102-4A2D-A6AD-F03CFED5D3C9}`).
const GUID_DXGI: Guid = Guid {
    data1: 0xCA11_C036,
    data2: 0x0102,
    data3: 0x4A2D,
    data4: [0xA6, 0xAD, 0xF0, 0x3C, 0xFE, 0xD5, 0xD3, 0xC9],
};

/// `Microsoft-Windows-DxgKrnl` (`{802EC45A-1E99-4B83-9920-87C98277BA9D}`).
const GUID_DXGKRNL: Guid = Guid {
    data1: 0x802E_C45A,
    data2: 0x1E99,
    data3: 0x4B83,
    data4: [0x99, 0x20, 0x87, 0xC9, 0x82, 0x77, 0xBA, 0x9D],
};

/// `Microsoft-Windows-DXGI` `Present_Start` event ID.
pub const DXGI_PRESENT_START_ID: u16 = 42;
/// `DXGI_PRESENT_TEST` flag (bit 0 of `Flags` at byte offset 8 in x64 `Present_Start`).
pub const DXGI_PRESENT_TEST_FLAG: u32 = 0x0001;
/// `Microsoft-Windows-DxgKrnl` `PresentHistory_Start` event ID.
pub const DXGKRNL_PRESENT_HISTORY_START_ID: u16 = 171;
/// `Microsoft-Windows-DxgKrnl` `Present_Info` event ID.
pub const DXGKRNL_PRESENT_INFO_ID: u16 = 184;
/// `Microsoft-Windows-DxgKrnl` `PresentHistoryDetailed_Start` event ID.
pub const DXGKRNL_PRESENT_HISTORY_DETAILED_ID: u16 = 215;
const DXGKRNL_KEYWORD_PRESENT: u64 = 0x0800_0000;

/// Maximum correlation window (1 second) for aligning telemetry buckets with a frame spike.
pub const SPIKE_CORRELATION_WINDOW_MS: u64 = 1_000;

const MAX_FRAME_SAMPLES: usize = 1024;
const MAX_FLIP_SAMPLES: usize = 256;
const MAX_SPIKES: usize = 32;
const MAX_TELEMETRY_BUCKETS: usize = 64;
const DEFAULT_MAX_STALE_MS: u64 = 3_000;

static SESSION_SEQ: AtomicU64 = AtomicU64::new(1);

/// ETW provider consumed by [`PresentEtwMonitor`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresentProvider {
    Dxgi,
    DxgKrnl,
}

impl PresentProvider {
    fn guid(self) -> &'static Guid {
        match self {
            Self::Dxgi => &GUID_DXGI,
            Self::DxgKrnl => &GUID_DXGKRNL,
        }
    }

    fn match_any_keyword(self) -> u64 {
        match self {
            Self::Dxgi => 0xFFFF_FFFF_FFFF_FFFF,
            Self::DxgKrnl => DXGKRNL_KEYWORD_PRESENT,
        }
    }
}

impl fmt::Display for PresentProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Dxgi => f.write_str("Microsoft-Windows-DXGI"),
            Self::DxgKrnl => f.write_str("Microsoft-Windows-DxgKrnl"),
        }
    }
}

/// Typed startup/degradation reason for [`PresentEtwMonitor`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PresentEtwError {
    AccessDenied,
    SessionLimitReached,
    AlreadyExists,
    ProviderEnableFailed {
        provider: PresentProvider,
        code: u32,
    },
    OpenTraceFailed(u32),
    ThreadSpawnFailed,
    OsError(u32),
}

impl fmt::Display for PresentEtwError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AccessDenied => {
                f.write_str("access denied (requires Administrator or Performance Log Users)")
            }
            Self::SessionLimitReached => {
                f.write_str("ETW session limit reached (ERROR_NO_SYSTEM_RESOURCES)")
            }
            Self::AlreadyExists => f.write_str("ETW session name conflict (ERROR_ALREADY_EXISTS)"),
            Self::ProviderEnableFailed { provider, code } => {
                write!(f, "failed to enable {provider} (Win32 error {code})")
            }
            Self::OpenTraceFailed(code) => {
                write!(f, "OpenTraceW failed (Win32 error {code})")
            }
            Self::ThreadSpawnFailed => f.write_str("failed to spawn ETW consumer thread"),
            Self::OsError(code) => write!(f, "StartTraceW failed (Win32 error {code})"),
        }
    }
}

impl Error for PresentEtwError {}

/// Decoded presentation model classification from DxgKrnl `PresentHistory` events.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlipClassification {
    pub label: &'static str,
    pub composed: bool,
}

/// Classifies a `D3DKMT_PRESENT_MODEL` value into a human-readable flip mode.
pub fn classify_flip_model(model: u32) -> Option<FlipClassification> {
    match model {
        1 | 6 => Some(FlipClassification {
            label: "Composed: Copy with CPU GDI",
            composed: true,
        }),
        2 => Some(FlipClassification {
            label: "Composed: Flip",
            composed: true,
        }),
        3 | 4 => Some(FlipClassification {
            label: "Composed: Copy with GPU GDI",
            composed: true,
        }),
        7 | 8 => Some(FlipClassification {
            label: "Hardware: Independent Flip",
            composed: false,
        }),
        _ => None,
    }
}

/// Decoded DXGI or DxgKrnl ETW present event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParsedPresentEvent {
    DxgiPresent {
        timestamp_qpc: i64,
    },
    DxgKrnlPresentHistory {
        timestamp_qpc: i64,
        flip_model: Option<u32>,
    },
    DxgKrnlPresentInfo {
        timestamp_qpc: i64,
    },
}

/// Parses a raw DXGI/DxgKrnl ETW event payload into a typed [`ParsedPresentEvent`].
///
/// Filters out `DXGI_PRESENT_TEST` probing calls and handles truncated payloads
/// without panicking.
pub fn parse_present_event(
    provider: PresentProvider,
    event_id: u16,
    timestamp_qpc: i64,
    user_data: &[u8],
) -> Option<ParsedPresentEvent> {
    match (provider, event_id) {
        (PresentProvider::Dxgi, DXGI_PRESENT_START_ID) => {
            // x64 layout: pIDXGISwapChain (u64 @ 0), Flags (u32 @ 8).
            if let Some(flag_bytes) = user_data.get(8..12) {
                let flags = u32::from_le_bytes([
                    flag_bytes[0],
                    flag_bytes[1],
                    flag_bytes[2],
                    flag_bytes[3],
                ]);
                if flags & DXGI_PRESENT_TEST_FLAG != 0 {
                    return None;
                }
            }
            Some(ParsedPresentEvent::DxgiPresent { timestamp_qpc })
        }
        (
            PresentProvider::DxgKrnl,
            DXGKRNL_PRESENT_HISTORY_START_ID | DXGKRNL_PRESENT_HISTORY_DETAILED_ID,
        ) => {
            // x64 layout: hAdapter (8B) + Token (8B) + Model (u32 @ 16).
            let flip_model = user_data
                .get(16..20)
                .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
            Some(ParsedPresentEvent::DxgKrnlPresentHistory {
                timestamp_qpc,
                flip_model,
            })
        }
        (PresentProvider::DxgKrnl, DXGKRNL_PRESENT_INFO_ID) => {
            Some(ParsedPresentEvent::DxgKrnlPresentInfo { timestamp_qpc })
        }
        _ => None,
    }
}

/// Timestamped OS/GPU/PMU telemetry bucket used for 1-second frametime spike correlation.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SpikeTelemetrySample {
    /// Start of the measured telemetry window in QPC milliseconds.
    pub window_start_ms: u64,
    /// End of the measured telemetry window in QPC milliseconds.
    pub window_end_ms: u64,
    /// Peak DPC+IRQ percentage observed on a hot core (`C0 >= 60%`).
    pub max_hot_core_dpc_irq_pct: Option<f64>,
    /// Vendor-agnostic GPU 3D engine utilization percentage.
    pub gpu_3d_pct: Option<f64>,
    /// System hard page faults per second (`Page Reads/sec`).
    pub hard_page_faults_per_sec: Option<f64>,
    /// Target soft page faults per second.
    pub soft_page_faults_per_sec: Option<f64>,
    /// Target context switches per second.
    pub ctx_sw_per_sec: Option<f64>,
    /// Target synchronization wait percentage.
    pub sync_wait_pct: Option<f64>,
    /// Target disk read throughput in MB/s.
    pub disk_read_mb_s: Option<f64>,
    /// Target disk write throughput in MB/s.
    pub disk_write_mb_s: Option<f64>,
    /// Live measured L3/DRAM miss latency in nanoseconds.
    pub dram_lat_ns: Option<f64>,
}

impl SpikeTelemetrySample {
    /// Creates an empty telemetry bucket spanning `[window_end_ms - elapsed_ms, window_end_ms]`.
    pub fn from_interval(window_end_ms: u64, elapsed_ms: u64) -> Self {
        Self {
            window_start_ms: window_end_ms.saturating_sub(elapsed_ms),
            window_end_ms,
            ..Default::default()
        }
    }

    /// Creates a point-timestamped telemetry bucket at `ts_ms`.
    pub fn at_point(ts_ms: u64) -> Self {
        Self {
            window_start_ms: ts_ms,
            window_end_ms: ts_ms,
            ..Default::default()
        }
    }

    fn normalized(mut self) -> Self {
        if self.window_start_ms > self.window_end_ms {
            std::mem::swap(&mut self.window_start_ms, &mut self.window_end_ms);
        }
        self
    }

    fn overlaps_spike(&self, spike: &SpikeEvent) -> bool {
        let frame_start_ms = spike
            .ts_ms
            .saturating_sub(spike.frametime_ms.round() as u64);
        let bucket_span_ms = self.window_end_ms.saturating_sub(self.window_start_ms);
        if bucket_span_ms >= SPIKE_CORRELATION_WINDOW_MS {
            // Interval >= 1s: correlate only when the frame itself overlaps the bucket.
            self.window_end_ms >= frame_start_ms && self.window_start_ms <= spike.ts_ms
        } else {
            // Point or sub-second sample: correlate when the sample overlaps the 1-second
            // causal window ending at the frame present timestamp.
            let win_start =
                frame_start_ms.min(spike.ts_ms.saturating_sub(SPIKE_CORRELATION_WINDOW_MS));
            self.window_end_ms >= win_start && self.window_start_ms <= spike.ts_ms
        }
    }
}

#[derive(Debug, Clone)]
struct SpikeEvent {
    ts_ms: u64,
    frametime_ms: f64,
    source: &'static str,
}

#[derive(Default)]
struct PeakTelemetry {
    dpc_irq_pct: Option<f64>,
    gpu_3d_pct: Option<f64>,
    hard_pf: Option<f64>,
    soft_pf: Option<f64>,
    ctx_sw: Option<f64>,
    sync_wait_pct: Option<f64>,
    disk_read_mb_s: Option<f64>,
    disk_write_mb_s: Option<f64>,
    dram_lat_ns: Option<f64>,
}

impl PeakTelemetry {
    fn fold_max(slot: &mut Option<f64>, value: Option<f64>) {
        if let Some(v) = value.filter(|v| v.is_finite() && *v >= 0.0) {
            *slot = Some(slot.map_or(v, |prev| prev.max(v)));
        }
    }

    fn merge(&mut self, sample: &SpikeTelemetrySample) {
        Self::fold_max(&mut self.dpc_irq_pct, sample.max_hot_core_dpc_irq_pct);
        Self::fold_max(&mut self.gpu_3d_pct, sample.gpu_3d_pct);
        Self::fold_max(&mut self.hard_pf, sample.hard_page_faults_per_sec);
        Self::fold_max(&mut self.soft_pf, sample.soft_page_faults_per_sec);
        Self::fold_max(&mut self.ctx_sw, sample.ctx_sw_per_sec);
        Self::fold_max(&mut self.sync_wait_pct, sample.sync_wait_pct);
        Self::fold_max(&mut self.disk_read_mb_s, sample.disk_read_mb_s);
        Self::fold_max(&mut self.disk_write_mb_s, sample.disk_write_mb_s);
        Self::fold_max(&mut self.dram_lat_ns, sample.dram_lat_ns);
    }

    fn format_causes(&self) -> Vec<String> {
        let mut causes = Vec::new();
        if let Some(v) = self.dpc_irq_pct.filter(|&v| v >= 5.0) {
            causes.push(format!("DPC/IRQ {v:.1}%"));
        }
        if let Some(v) = self.hard_pf.filter(|&v| v >= 20.0) {
            causes.push(format!("HardPF {v:.0}/s"));
        }
        if let Some(v) = self.dram_lat_ns.filter(|&v| v >= 110.0) {
            causes.push(format!("DRAM lat {v:.0}ns"));
        }
        if let Some(v) = self.gpu_3d_pct.filter(|&v| v >= 97.0) {
            causes.push(format!("GPU 3D {v:.0}%"));
        }
        if let Some(v) = self.ctx_sw.filter(|&v| v >= 50_000.0) {
            if let Some(sync) = self.sync_wait_pct.filter(|&s| s >= 40.0) {
                causes.push(format!("CtxSw {:.0}k/s + SyncWait {sync:.0}%", v / 1000.0));
            } else {
                causes.push(format!("CtxSw {:.0}k/s", v / 1000.0));
            }
        }
        let r = self.disk_read_mb_s.unwrap_or(0.0);
        let w = self.disk_write_mb_s.unwrap_or(0.0);
        if r >= 50.0 || w >= 50.0 {
            causes.push(format!("Disk R/W {r:.0}/{w:.0} MB/s"));
        }
        if let Some(v) = self.soft_pf.filter(|&v| v >= 2_000.0) {
            causes.push(format!("SoftPF {v:.0}/s"));
        }
        causes
    }
}

/// Linearly interpolated percentile on a pre-sorted non-empty slice (`R-7` quantile).
fn percentile_sorted(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    if sorted.len() == 1 {
        return sorted[0];
    }
    let pos = p.clamp(0.0, 1.0) * (sorted.len() - 1) as f64;
    let lo = pos.floor() as usize;
    let hi = pos.ceil() as usize;
    if lo == hi {
        sorted[lo]
    } else {
        let frac = pos - lo as f64;
        sorted[lo] + (sorted[hi] - sorted[lo]) * frac
    }
}

/// Converts a QPC tick counter to milliseconds using exact `u128` arithmetic when possible.
pub fn qpc_ticks_to_ms(ticks: i64, qpc_freq: f64) -> u64 {
    if ticks <= 0 || !qpc_freq.is_finite() || qpc_freq <= 0.0 {
        return 0;
    }
    if qpc_freq >= 1.0 && qpc_freq.fract() == 0.0 && qpc_freq <= u64::MAX as f64 {
        let freq = qpc_freq as u128;
        ((ticks as u128).saturating_mul(1_000) / freq) as u64
    } else {
        ((ticks as f64 / qpc_freq) * 1_000.0).floor().max(0.0) as u64
    }
}

/// Pure, deterministic DXGI/DxgKrnl frametime, flip-mode, and 1-second spike correlation engine.
pub struct PresentTracker {
    qpc_freq: f64,
    using_dxgi: bool,
    using_dxgkrnl_history: bool,
    last_ts_qpc: Option<i64>,
    last_frame_ms: Option<u64>,
    frames_ms: VecDeque<f64>,
    flip_mode: Option<&'static str>,
    flip_composed: VecDeque<bool>,
    spikes: VecDeque<SpikeEvent>,
    telemetry_buckets: VecDeque<SpikeTelemetrySample>,
}

impl PresentTracker {
    /// Creates a new tracker calibrated to `qpc_freq` ticks per second.
    pub fn new(qpc_freq: f64) -> Self {
        let qpc_freq = if qpc_freq.is_finite() && qpc_freq > 0.0 {
            qpc_freq
        } else {
            10_000_000.0
        };
        Self {
            qpc_freq,
            using_dxgi: false,
            using_dxgkrnl_history: false,
            last_ts_qpc: None,
            last_frame_ms: None,
            frames_ms: VecDeque::new(),
            flip_mode: None,
            flip_composed: VecDeque::new(),
            spikes: VecDeque::new(),
            telemetry_buckets: VecDeque::new(),
        }
    }

    /// Resets per-target frame, flip, and spike state (used when target PID changes).
    /// Retains recent system telemetry buckets only when desired; here clears all state cleanly.
    pub fn reset(&mut self) {
        self.using_dxgi = false;
        self.using_dxgkrnl_history = false;
        self.last_ts_qpc = None;
        self.last_frame_ms = None;
        self.frames_ms.clear();
        self.flip_mode = None;
        self.flip_composed.clear();
        self.spikes.clear();
        self.telemetry_buckets.clear();
    }

    pub fn frame_count(&self) -> usize {
        self.frames_ms.len()
    }

    pub fn spike_count(&self) -> usize {
        self.spikes.len()
    }

    pub fn telemetry_bucket_count(&self) -> usize {
        self.telemetry_buckets.len()
    }

    /// Records a DxgKrnl presentation model observation.
    pub fn record_flip_model(&mut self, model: u32) {
        if let Some(classified) = classify_flip_model(model) {
            self.flip_mode = Some(classified.label);
            if self.flip_composed.len() >= MAX_FLIP_SAMPLES {
                self.flip_composed.pop_front();
            }
            self.flip_composed.push_back(classified.composed);
        }
    }

    /// Percentage of observed presentation-model samples that were DWM-composed.
    pub fn composed_flip_pct(&self) -> Option<f64> {
        if self.flip_composed.is_empty() {
            return None;
        }
        let composed = self.flip_composed.iter().filter(|&&c| c).count();
        Some((composed as f64 / self.flip_composed.len() as f64) * 100.0)
    }

    /// Records a timestamped OS/GPU/PMU telemetry bucket for 1-second spike correlation.
    pub fn record_telemetry_sample(&mut self, sample: SpikeTelemetrySample) {
        if self.telemetry_buckets.len() >= MAX_TELEMETRY_BUCKETS {
            self.telemetry_buckets.pop_front();
        }
        self.telemetry_buckets.push_back(sample.normalized());
    }

    /// Consumes a parsed DXGI or DxgKrnl present event.
    pub fn record_event(&mut self, event: ParsedPresentEvent) {
        match event {
            ParsedPresentEvent::DxgiPresent { timestamp_qpc } => {
                if !self.using_dxgi {
                    self.using_dxgi = true;
                    self.last_ts_qpc = None;
                    self.frames_ms.clear();
                    self.spikes.clear();
                }
                self.record_ts(timestamp_qpc, "DXGI Present");
                if self.flip_mode.is_none() {
                    self.flip_mode = Some("DXGI Present");
                }
            }
            ParsedPresentEvent::DxgKrnlPresentHistory {
                timestamp_qpc,
                flip_model,
            } => {
                if let Some(model) = flip_model {
                    self.record_flip_model(model);
                }
                // Fallback frametime tracking for Vulkan / OpenGL / D3D9 titles bypassing DXGI.
                if !self.using_dxgi {
                    if !self.using_dxgkrnl_history {
                        self.using_dxgkrnl_history = true;
                        self.last_ts_qpc = None;
                        self.frames_ms.clear();
                        self.spikes.clear();
                    }
                    self.record_ts(timestamp_qpc, "DxgKrnl Present");
                    if self.flip_mode.is_none() {
                        self.flip_mode = Some("DxgKrnl Present");
                    }
                }
            }
            ParsedPresentEvent::DxgKrnlPresentInfo { timestamp_qpc } => {
                if !self.using_dxgi && !self.using_dxgkrnl_history {
                    self.record_ts(timestamp_qpc, "DxgKrnl Present");
                    if self.flip_mode.is_none() {
                        self.flip_mode = Some("DxgKrnl Present");
                    }
                }
            }
        }
    }

    fn is_frame_spike(&self, ms: f64) -> bool {
        if self.frames_ms.len() < 8 {
            return ms >= 25.0;
        }
        let mut recent: Vec<f64> = self.frames_ms.iter().rev().take(64).copied().collect();
        recent.sort_by(|a, b| a.total_cmp(b));
        let median = percentile_sorted(&recent, 0.50);
        let threshold = (median * 1.5).max(16.7);
        ms >= threshold && ms >= median + 8.0
    }

    fn record_ts(&mut self, ts_qpc: i64, source: &'static str) {
        let ts_ms = qpc_ticks_to_ms(ts_qpc, self.qpc_freq);
        if let Some(prev) = self.last_ts_qpc {
            if ts_qpc <= prev {
                return;
            }
            let delta = ts_qpc.saturating_sub(prev);
            let ms = (delta as f64 * 1_000.0) / self.qpc_freq;
            if (0.2..=2_000.0).contains(&ms) {
                let is_spike = self.is_frame_spike(ms);
                if self.frames_ms.len() >= MAX_FRAME_SAMPLES {
                    self.frames_ms.pop_front();
                }
                self.frames_ms.push_back(ms);
                if is_spike {
                    if self.spikes.len() >= MAX_SPIKES {
                        self.spikes.pop_front();
                    }
                    self.spikes.push_back(SpikeEvent {
                        ts_ms,
                        frametime_ms: ms,
                        source,
                    });
                }
            }
        }
        self.last_ts_qpc = Some(ts_qpc);
        self.last_frame_ms = Some(ts_ms);
    }

    fn correlate_spike(&self, spike: &SpikeEvent) -> (u64, f64, String) {
        let bucket_sec = spike.ts_ms / 1_000;
        let mut peak = PeakTelemetry::default();
        let mut matched_buckets = 0usize;
        for bucket in &self.telemetry_buckets {
            if bucket.overlaps_spike(spike) {
                matched_buckets += 1;
                peak.merge(bucket);
            }
        }
        let label = if matched_buckets == 0 {
            format!("{}: no aligned telemetry in 1s window", spike.source)
        } else {
            let causes = peak.format_causes();
            if causes.is_empty() {
                format!("{}: uncorrelated (1s window clean)", spike.source)
            } else {
                causes.join(", ")
            }
        };
        (bucket_sec, spike.frametime_ms, label)
    }

    /// Computes a real-time summary without checking wall-clock staleness.
    pub fn snapshot(&self) -> Option<PresentEtwSummary> {
        if self.frames_ms.len() < 3 {
            return None;
        }
        let mut sorted: Vec<f64> = self.frames_ms.iter().copied().collect();
        let avg = sorted.iter().sum::<f64>() / sorted.len() as f64;
        if !avg.is_finite() || avg <= 0.0 {
            return None;
        }
        sorted.sort_by(|a, b| a.total_cmp(b));
        let p50 = percentile_sorted(&sorted, 0.50);
        let p95 = percentile_sorted(&sorted, 0.95);
        let p99 = percentile_sorted(&sorted, 0.99);
        let p999 = percentile_sorted(&sorted, 0.999);
        let fps_1pct_low = if p99 > 0.0 { 1_000.0 / p99 } else { 0.0 };
        let fps_01pct_low = if p999 > 0.0 { 1_000.0 / p999 } else { 0.0 };
        let spike_correlations = self
            .spikes
            .iter()
            .map(|spike| self.correlate_spike(spike))
            .collect();

        Some(PresentEtwSummary {
            fps: 1_000.0 / avg,
            frametime_avg_ms: avg,
            frametime_p50_ms: p50,
            frametime_p95_ms: p95,
            frametime_p99_ms: p99,
            frametime_p999_ms: p999,
            fps_1pct_low,
            fps_01pct_low,
            flip_mode: self.flip_mode.unwrap_or("DXGI Present").to_string(),
            composed_flip_pct: self.composed_flip_pct(),
            spike_correlations,
            degraded_reason: None,
        })
    }

    /// Computes a summary only if the last observed frame is within `max_stale_ms` of `now_ms`.
    pub fn snapshot_at(&self, now_ms: u64, max_stale_ms: u64) -> Option<PresentEtwSummary> {
        let last_ms = self.last_frame_ms?;
        if now_ms.saturating_sub(last_ms) > max_stale_ms {
            return None;
        }
        self.snapshot()
    }
}

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Default)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct WnodeHeader {
    buffer_size: u32,
    provider_id: u32,
    historical_context: u64,
    timestamp: i64,
    guid: Guid,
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
    provider_id: Guid,
    event_descriptor: EventDescriptor,
    kernel_time: u32,
    user_time: u32,
    activity_id: Guid,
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
    guid: Guid,
    kernel_time: u32,
    user_time: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct EventTrace {
    header: EventTraceHeader,
    instance_id: u32,
    parent_instance_id: u32,
    parent_guid: Guid,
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
    log_instance_guid: Guid,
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
            log_instance_guid: Guid::default(),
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

// SAFETY: These declarations match the documented Windows ETW (`advapi32`) ABIs.
#[link(name = "advapi32")]
unsafe extern "system" {
    fn StartTraceW(
        trace_handle: *mut u64,
        instance_name: *const u16,
        properties: *mut EventTraceProperties,
    ) -> u32;
    fn StopTraceW(
        trace_handle: u64,
        instance_name: *const u16,
        properties: *mut EventTraceProperties,
    ) -> u32;
    fn QueryTraceW(
        trace_handle: u64,
        instance_name: *const u16,
        properties: *mut EventTraceProperties,
    ) -> u32;
    fn EnableTraceEx2(
        trace_handle: u64,
        provider_id: *const Guid,
        control_code: u32,
        level: u8,
        match_any_keyword: u64,
        match_all_keyword: u64,
        timeout: u32,
        enable_parameters: *const c_void,
    ) -> u32;
    fn OpenTraceW(logfile: *mut EventTraceLogfileW) -> u64;
    fn ProcessTrace(
        handle_array: *const u64,
        handle_count: u32,
        start_time: *const i64,
        end_time: *const i64,
    ) -> u32;
    fn CloseTrace(trace_handle: u64) -> u32;
}

// SAFETY: Standard kernel32 scalar QPC and thread-local error queries.
#[link(name = "kernel32")]
unsafe extern "system" {
    fn QueryPerformanceFrequency(freq: *mut i64) -> i32;
    fn QueryPerformanceCounter(counter: *mut i64) -> i32;
    fn GetLastError() -> u32;
}

/// Returns the host QueryPerformanceCounter frequency in ticks per second.
pub fn qpc_frequency() -> f64 {
    let mut freq = 0i64;
    // SAFETY: `freq` is a valid stack `i64` pointer.
    let ok = unsafe { QueryPerformanceFrequency(&mut freq) };
    if ok != 0 && freq > 0 {
        freq as f64
    } else {
        10_000_000.0
    }
}

/// Returns the current QueryPerformanceCounter timestamp converted to milliseconds.
pub fn qpc_now_ms() -> u64 {
    let mut counter = 0i64;
    // SAFETY: `counter` is a valid stack `i64` pointer.
    let ok = unsafe { QueryPerformanceCounter(&mut counter) };
    if ok != 0 && counter > 0 {
        qpc_ticks_to_ms(counter, qpc_frequency())
    } else {
        0
    }
}

fn encode_utf16_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn make_properties_buffer(session_name: &[u16]) -> PropertiesBuffer {
    let mut buf = PropertiesBuffer {
        props: EventTraceProperties::default(),
        name: [0; 128],
    };
    let copy_len = session_name.len().min(buf.name.len() - 1);
    buf.name[..copy_len].copy_from_slice(&session_name[..copy_len]);
    buf.props.wnode.buffer_size = size_of::<PropertiesBuffer>() as u32;
    buf.props.wnode.client_context = 1; // QPC timestamps
    buf.props.wnode.flags = WNODE_FLAG_TRACED_GUID;
    buf.props.buffer_size = 64;
    buf.props.minimum_buffers = 2;
    buf.props.maximum_buffers = 16;
    buf.props.log_file_mode = EVENT_TRACE_REAL_TIME_MODE;
    buf.props.flush_timer = 1;
    buf.props.logger_name_offset = size_of::<EventTraceProperties>() as u32;
    buf
}

/// Queries Windows ETW via `QueryTraceW` to verify whether a named trace session is
/// currently active.
///
/// Returns `Some(true)` if active, `Some(false)` if not found, or `None` if inaccessible
/// (e.g. `ERROR_ACCESS_DENIED`).
pub fn is_session_active(session_name: &str) -> Option<bool> {
    let wide = encode_utf16_nul(session_name);
    let mut buf = make_properties_buffer(&wide);
    // SAFETY: `buf` has `wnode.buffer_size` set and `wide` is NUL-terminated UTF-16.
    let status = unsafe {
        QueryTraceW(
            0,
            wide.as_ptr(),
            &mut buf.props as *mut EventTraceProperties,
        )
    };
    match status {
        ERROR_SUCCESS => Some(true),
        ERROR_WMI_INSTANCE_NOT_FOUND => Some(false),
        _ => None,
    }
}

struct PresentRing {
    tracker: PresentTracker,
    last_frame_at: Option<Instant>,
}

impl PresentRing {
    fn new(qpc_freq: f64) -> Self {
        Self {
            tracker: PresentTracker::new(qpc_freq),
            last_frame_at: None,
        }
    }

    fn reset(&mut self) {
        self.tracker.reset();
        self.last_frame_at = None;
    }
}

struct PresentShared {
    target_pid: AtomicU32,
    stop: AtomicBool,
    ring: Mutex<PresentRing>,
}

/// Safe event sink delivered to [`PresentSessionDriver`] implementations and Win32 ETW callbacks.
#[derive(Clone)]
pub struct PresentEventSink {
    shared: Arc<PresentShared>,
}

impl PresentEventSink {
    /// Returns `true` once shutdown has been requested on the owning monitor.
    pub fn is_stopped(&self) -> bool {
        self.shared.stop.load(Ordering::Relaxed)
    }

    /// Returns the currently watched target PID (`0` when detached).
    pub fn target_pid(&self) -> u32 {
        self.shared.target_pid.load(Ordering::Relaxed)
    }

    /// Filters by target PID, parses a raw DXGI/DxgKrnl event, and updates the frame ring.
    pub fn push_raw_event(
        &self,
        pid: u32,
        provider: PresentProvider,
        event_id: u16,
        timestamp_qpc: i64,
        user_data: &[u8],
    ) {
        if self.is_stopped() {
            return;
        }
        let target = self.target_pid();
        if target == 0 || pid != target {
            return;
        }
        let Some(parsed) = parse_present_event(provider, event_id, timestamp_qpc, user_data) else {
            return;
        };
        if let Ok(mut ring) = self.shared.ring.lock() {
            ring.tracker.record_event(parsed);
            ring.last_frame_at = Some(Instant::now());
        }
    }
}

/// Safe abstraction over Windows ETW session control for deterministic RAII & failure testing.
pub trait PresentSessionDriver: Send + Sync + 'static {
    fn start_trace(&self, session_name: &str) -> Result<u64, u32>;
    fn enable_provider(&self, session_handle: u64, provider: PresentProvider) -> Result<(), u32>;
    fn open_consumer(&self, session_name: &str, sink: &PresentEventSink) -> Result<u64, u32>;
    fn process_consumer(&self, consumer_handle: u64) -> u32;
    fn close_consumer(&self, consumer_handle: u64) -> u32;
    fn stop_trace(&self, session_handle: u64, session_name: &str) -> u32;
}

struct Win32EtwDriver;

impl PresentSessionDriver for Win32EtwDriver {
    fn start_trace(&self, session_name: &str) -> Result<u64, u32> {
        let wide = encode_utf16_nul(session_name);
        let mut props_buf = make_properties_buffer(&wide);
        let mut session_handle = 0u64;
        // SAFETY: `props_buf` is properly initialized and `wide` is NUL-terminated UTF-16.
        let status = unsafe {
            StartTraceW(
                &mut session_handle,
                wide.as_ptr(),
                &mut props_buf.props as *mut EventTraceProperties,
            )
        };
        if status == ERROR_SUCCESS && session_handle != 0 {
            Ok(session_handle)
        } else {
            Err(if status == ERROR_SUCCESS { 1 } else { status })
        }
    }

    fn enable_provider(&self, session_handle: u64, provider: PresentProvider) -> Result<(), u32> {
        // SAFETY: `session_handle` is a live ETW session handle and `provider.guid()` is static.
        let status = unsafe {
            EnableTraceEx2(
                session_handle,
                provider.guid(),
                EVENT_CONTROL_CODE_ENABLE_PROVIDER,
                TRACE_LEVEL_INFORMATION,
                provider.match_any_keyword(),
                0,
                0,
                ptr::null(),
            )
        };
        if status == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(status)
        }
    }

    fn open_consumer(&self, session_name: &str, sink: &PresentEventSink) -> Result<u64, u32> {
        let mut logger_name = encode_utf16_nul(session_name);
        let mut logfile = EventTraceLogfileW {
            log_file_name: ptr::null_mut(),
            logger_name: logger_name.as_mut_ptr(),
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
            context: Arc::as_ptr(&sink.shared) as *mut c_void,
        };
        // SAFETY: `logfile` references valid NUL-terminated `logger_name` and `sink.shared`;
        // `OpenTraceW` copies the logger name internally and `PresentEtwMonitor` keeps
        // `PresentShared` alive until `ProcessTrace` returns and the consumer thread joins.
        let handle = unsafe { OpenTraceW(&mut logfile) };
        if handle == INVALID_PROCESSTRACE_HANDLE {
            // SAFETY: `GetLastError` reads the calling thread's Win32 error slot.
            let err = unsafe { GetLastError() };
            Err(if err == 0 { 1 } else { err })
        } else {
            Ok(handle)
        }
    }

    fn process_consumer(&self, consumer_handle: u64) -> u32 {
        let handles = [consumer_handle];
        // SAFETY: `consumer_handle` is an open ETW consumer handle and `PresentShared`
        // is kept alive by the calling consumer thread for the duration of `ProcessTrace`.
        unsafe { ProcessTrace(handles.as_ptr(), 1, ptr::null(), ptr::null()) }
    }

    fn close_consumer(&self, consumer_handle: u64) -> u32 {
        // SAFETY: Closing a valid open ETW consumer handle unblocks `ProcessTrace` cleanly.
        unsafe { CloseTrace(consumer_handle) }
    }

    fn stop_trace(&self, session_handle: u64, session_name: &str) -> u32 {
        let wide = encode_utf16_nul(session_name);
        let mut buf = make_properties_buffer(&wide);
        // SAFETY: `buf` has `wnode.buffer_size` set and `wide` is NUL-terminated UTF-16.
        let status = unsafe {
            StopTraceW(
                0,
                wide.as_ptr(),
                &mut buf.props as *mut EventTraceProperties,
            )
        };
        if status != ERROR_SUCCESS && session_handle != 0 {
            let mut handle_buf = make_properties_buffer(&wide);
            // SAFETY: Best-effort stop by handle with properly sized properties buffer.
            unsafe {
                return StopTraceW(
                    session_handle,
                    ptr::null(),
                    &mut handle_buf.props as *mut EventTraceProperties,
                );
            }
        }
        status
    }
}

// SAFETY: Called by Windows ETW on the consumer thread while `context` points
// to a live `Arc<PresentShared>` kept alive until `ProcessTrace` returns.
unsafe extern "system" fn buffer_callback(logfile: *mut EventTraceLogfileW) -> u32 {
    if logfile.is_null() {
        return 0;
    }
    // SAFETY: `logfile` is valid for the duration of the callback; `context` points to `PresentShared`.
    let ctx = unsafe { (*logfile).context } as *const PresentShared;
    if ctx.is_null() {
        return 0;
    }
    // SAFETY: `PresentShared` outlives `ProcessTrace`.
    let shared = unsafe { &*ctx };
    u32::from(!shared.stop.load(Ordering::Relaxed))
}

// SAFETY: Called by Windows ETW on the consumer thread while `user_context` points
// to a live `Arc<PresentShared>` kept alive until `ProcessTrace` returns.
unsafe extern "system" fn event_record_callback(record: *mut EventRecord) {
    if record.is_null() {
        return;
    }
    // SAFETY: `record` is valid for the duration of the ETW callback.
    let rec = unsafe { &*record };
    if rec.user_context.is_null() {
        return;
    }
    // SAFETY: `user_context` points to `PresentShared` which outlives `ProcessTrace`.
    let shared = unsafe { &*(rec.user_context as *const PresentShared) };
    if shared.stop.load(Ordering::Relaxed) {
        return;
    }
    let target = shared.target_pid.load(Ordering::Relaxed);
    if target == 0 || rec.event_header.process_id != target {
        return;
    }

    let provider = if rec.event_header.provider_id == GUID_DXGI {
        PresentProvider::Dxgi
    } else if rec.event_header.provider_id == GUID_DXGKRNL {
        PresentProvider::DxgKrnl
    } else {
        return;
    };

    let user_data = if !rec.user_data.is_null() && rec.user_data_length > 0 {
        // SAFETY: `user_data` is valid for `user_data_length` bytes during the callback.
        unsafe { std::slice::from_raw_parts(rec.user_data, usize::from(rec.user_data_length)) }
    } else {
        &[]
    };

    let Some(parsed) = parse_present_event(
        provider,
        rec.event_header.event_descriptor.id,
        rec.event_header.timestamp,
        user_data,
    ) else {
        return;
    };

    if let Ok(mut ring) = shared.ring.lock() {
        ring.tracker.record_event(parsed);
        ring.last_frame_at = Some(Instant::now());
    }
}

/// RAII rollback guard ensuring partial startup failures never leak an ETW session or handle.
struct StartSessionGuard<'a> {
    driver: &'a dyn PresentSessionDriver,
    session_name: &'a str,
    session_handle: u64,
    consumer_handle: u64,
    armed: bool,
}

impl<'a> StartSessionGuard<'a> {
    fn new(
        driver: &'a dyn PresentSessionDriver,
        session_name: &'a str,
        session_handle: u64,
    ) -> Self {
        Self {
            driver,
            session_name,
            session_handle,
            consumer_handle: INVALID_PROCESSTRACE_HANDLE,
            armed: true,
        }
    }

    fn set_consumer(&mut self, consumer_handle: u64) {
        self.consumer_handle = consumer_handle;
    }

    fn disarm(mut self) {
        self.armed = false;
    }
}

impl Drop for StartSessionGuard<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if self.consumer_handle != INVALID_PROCESSTRACE_HANDLE {
            let _ = self.driver.close_consumer(self.consumer_handle);
        }
        let _ = self
            .driver
            .stop_trace(self.session_handle, self.session_name);
    }
}

/// Live DXGI/DxgKrnl ETW monitor for the attached process; stops cleanly on `Drop`.
pub struct PresentEtwMonitor {
    session_name: String,
    session_handle: u64,
    consumer_handle: u64,
    dxgkrnl_enabled: bool,
    stopped: bool,
    driver: Arc<dyn PresentSessionDriver>,
    shared: Arc<PresentShared>,
    thread: Option<JoinHandle<()>>,
}

impl PresentEtwMonitor {
    /// Starts a private real-time DXGI/DxgKrnl ETW session. Returns `None` cleanly if
    /// elevation/ETW privileges are unavailable so callers degrade gracefully.
    pub fn start() -> Option<Self> {
        Self::start_checked().ok()
    }

    /// Starts a private real-time DXGI/DxgKrnl ETW session, returning a typed degradation
    /// error on access denial, session exhaustion, or provider failure (`AG-10`).
    pub fn start_checked() -> Result<Self, PresentEtwError> {
        let seq = SESSION_SEQ.fetch_add(1, Ordering::Relaxed);
        let session_name = format!("zen2top-present-{}-{seq}", std::process::id());
        Self::start_with_driver(session_name, qpc_frequency(), Arc::new(Win32EtwDriver))
    }

    /// Starts a monitor using an injectable [`PresentSessionDriver`] (for deterministic testing).
    pub fn start_with_driver(
        session_name: String,
        qpc_freq: f64,
        driver: Arc<dyn PresentSessionDriver>,
    ) -> Result<Self, PresentEtwError> {
        let session_handle = match driver.start_trace(&session_name) {
            Ok(handle) => handle,
            Err(ERROR_ALREADY_EXISTS) => {
                // Clean up a stale session with our exact name and retry once.
                let _ = driver.stop_trace(0, &session_name);
                driver
                    .start_trace(&session_name)
                    .map_err(map_start_trace_error)?
            }
            Err(code) => return Err(map_start_trace_error(code)),
        };

        let mut guard = StartSessionGuard::new(driver.as_ref(), &session_name, session_handle);

        // Enable Microsoft-Windows-DXGI (required for primary present events).
        driver
            .enable_provider(session_handle, PresentProvider::Dxgi)
            .map_err(|code| PresentEtwError::ProviderEnableFailed {
                provider: PresentProvider::Dxgi,
                code,
            })?;

        // Best-effort enable Microsoft-Windows-DxgKrnl (non-fatal: DXGI timestamps still work).
        let dxgkrnl_enabled = driver
            .enable_provider(session_handle, PresentProvider::DxgKrnl)
            .is_ok();

        let shared = Arc::new(PresentShared {
            target_pid: AtomicU32::new(0),
            stop: AtomicBool::new(false),
            ring: Mutex::new(PresentRing::new(qpc_freq)),
        });
        let sink = PresentEventSink {
            shared: Arc::clone(&shared),
        };

        let consumer_handle = driver
            .open_consumer(&session_name, &sink)
            .map_err(PresentEtwError::OpenTraceFailed)?;
        guard.set_consumer(consumer_handle);

        let thread_shared = Arc::clone(&shared);
        let thread_driver = Arc::clone(&driver);
        let thread = thread::Builder::new()
            .name("zen2top-present-etw".into())
            .spawn(move || {
                let _keep_alive = thread_shared;
                let _ = thread_driver.process_consumer(consumer_handle);
            })
            .map_err(|_| PresentEtwError::ThreadSpawnFailed)?;

        guard.disarm();

        Ok(Self {
            session_name,
            session_handle,
            consumer_handle,
            dxgkrnl_enabled,
            stopped: false,
            driver,
            shared,
            thread: Some(thread),
        })
    }

    /// Returns the private ETW session name owned by this monitor.
    pub fn session_name(&self) -> &str {
        &self.session_name
    }

    /// Returns `true` if `Microsoft-Windows-DxgKrnl` was enabled alongside DXGI.
    pub fn dxgkrnl_enabled(&self) -> bool {
        self.dxgkrnl_enabled
    }

    /// Updates the watched target PID, resetting frame history on PID changes.
    pub fn set_target_pid(&self, pid: Option<u32>) {
        let want = pid.unwrap_or(0);
        let prev = self.shared.target_pid.swap(want, Ordering::Relaxed);
        if prev != want {
            if let Ok(mut ring) = self.shared.ring.lock() {
                ring.reset();
            }
        }
    }

    /// Feeds a timestamped OS/GPU/PMU telemetry bucket into the 1-second spike correlator.
    pub fn record_telemetry_sample(&self, sample: SpikeTelemetrySample) {
        if let Ok(mut ring) = self.shared.ring.lock() {
            ring.tracker.record_telemetry_sample(sample);
        }
    }

    /// Updates the watched target PID and returns a real-time frame pacing summary
    /// if recent frames (`<= 3s` old) have been observed for that PID.
    pub fn snapshot(&self, pid: Option<u32>) -> Option<PresentEtwSummary> {
        let want = pid.unwrap_or(0);
        let prev = self.shared.target_pid.swap(want, Ordering::Relaxed);
        let mut ring = self.shared.ring.lock().ok()?;
        if prev != want {
            ring.reset();
            return None;
        }
        if want == 0 {
            return None;
        }
        let fresh = ring
            .last_frame_at
            .is_some_and(|t| t.elapsed().as_millis() <= u128::from(DEFAULT_MAX_STALE_MS));
        if !fresh {
            return None;
        }
        ring.tracker.snapshot()
    }

    /// Deterministically stops the ETW session, closes the consumer handle, and joins
    /// the consumer thread. Idempotent with `Drop`.
    pub fn stop(&mut self) {
        if self.stopped {
            return;
        }
        self.stopped = true;
        self.shared.stop.store(true, Ordering::SeqCst);
        let _ = self
            .driver
            .stop_trace(self.session_handle, &self.session_name);
        if self.consumer_handle != INVALID_PROCESSTRACE_HANDLE {
            let _ = self.driver.close_consumer(self.consumer_handle);
            self.consumer_handle = INVALID_PROCESSTRACE_HANDLE;
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for PresentEtwMonitor {
    fn drop(&mut self) {
        self.stop();
    }
}

fn map_start_trace_error(code: u32) -> PresentEtwError {
    match code {
        ERROR_ACCESS_DENIED => PresentEtwError::AccessDenied,
        ERROR_NO_SYSTEM_RESOURCES => PresentEtwError::SessionLimitReached,
        ERROR_ALREADY_EXISTS => PresentEtwError::AlreadyExists,
        other => PresentEtwError::OsError(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn etw_struct_sizes_match_windows_x64_abi() {
        assert_eq!(size_of::<Guid>(), 16);
        assert_eq!(size_of::<WnodeHeader>(), 48);
        assert_eq!(size_of::<EventDescriptor>(), 16);
        assert_eq!(size_of::<EventHeader>(), 80);
        if cfg!(target_pointer_width = "64") {
            assert_eq!(size_of::<EventTraceProperties>(), 120);
            assert_eq!(size_of::<EventTraceHeader>(), 48);
            assert_eq!(size_of::<EventTrace>(), 88);
            assert_eq!(size_of::<TraceLogfileHeader>(), 280);
            assert_eq!(size_of::<EventTraceLogfileW>(), 448);
        }
    }

    #[test]
    fn present_tracker_computes_composed_flip_percentage() {
        let mut tracker = PresentTracker::new(10_000_000.0);
        assert_eq!(tracker.composed_flip_pct(), None);

        tracker.record_flip_model(2); // Composed: Flip
        tracker.record_flip_model(4); // Composed: Copy with GPU GDI
        assert_eq!(tracker.flip_mode, Some("Composed: Copy with GPU GDI"));
        assert_eq!(tracker.composed_flip_pct(), Some(100.0));

        tracker.record_flip_model(7); // Hardware: Independent Flip
        tracker.record_flip_model(8); // Hardware: Independent Flip
        assert_eq!(tracker.flip_mode, Some("Hardware: Independent Flip"));
        assert_eq!(tracker.composed_flip_pct(), Some(50.0));
    }

    #[test]
    fn consumer_process_trace_mode_enables_raw_qpc_timestamps() {
        assert_ne!(
            CONSUMER_PROCESS_TRACE_MODE & PROCESS_TRACE_MODE_RAW_TIMESTAMP,
            0,
            "OpenTraceW must request PROCESS_TRACE_MODE_RAW_TIMESTAMP (0x1000) for QPC sessions"
        );
        assert_ne!(
            CONSUMER_PROCESS_TRACE_MODE & PROCESS_TRACE_MODE_REAL_TIME,
            0
        );
        assert_ne!(
            CONSUMER_PROCESS_TRACE_MODE & PROCESS_TRACE_MODE_EVENT_RECORD,
            0
        );
        assert_eq!(PROCESS_TRACE_MODE_RAW_TIMESTAMP, 0x0000_1000);
    }

    #[test]
    fn qpc_raw_timestamps_align_with_qpc_now_ms_for_spike_correlation() {
        let freq = qpc_frequency();
        let mut now_qpc = 0i64;
        // SAFETY: `now_qpc` is a valid writable stack `i64`.
        assert_ne!(unsafe { QueryPerformanceCounter(&mut now_qpc) }, 0);
        assert!(now_qpc > 0);

        let now_ms = qpc_ticks_to_ms(now_qpc, freq);
        let live_now_ms = qpc_now_ms();
        assert!(
            live_now_ms.abs_diff(now_ms) < 500,
            "qpc_ticks_to_ms({now_qpc})={now_ms} must match qpc_now_ms()={live_now_ms}"
        );

        let ticks_per_ms = (freq / 1_000.0).round() as i64;
        let mut tracker = PresentTracker::new(freq);
        // 10 steady 16ms frames ending 50ms ago, followed by a 45ms GPU-bound spike at `now_qpc`.
        let mut ts = now_qpc - 45 * ticks_per_ms - 10 * 16 * ticks_per_ms;
        for _ in 0..10 {
            tracker.record_event(ParsedPresentEvent::DxgiPresent { timestamp_qpc: ts });
            ts += 16 * ticks_per_ms;
        }
        tracker.record_event(ParsedPresentEvent::DxgiPresent {
            timestamp_qpc: now_qpc,
        });

        let mut bucket = SpikeTelemetrySample::from_interval(live_now_ms, 500);
        bucket.gpu_3d_pct = Some(99.4);
        tracker.record_telemetry_sample(bucket);

        let snap = tracker.snapshot().expect("present snapshot");
        assert_eq!(tracker.spike_count(), 1);
        assert_eq!(snap.spike_correlations.len(), 1);
        let (bucket_sec, spike_ms, reason) = &snap.spike_correlations[0];
        assert!(spike_ms >= &40.0);
        assert!(
            bucket_sec.abs_diff(now_ms / 1_000) <= 1,
            "spike bucket_sec {bucket_sec} must be in QPC seconds (~{})",
            now_ms / 1_000
        );
        assert!(
            reason.contains("GPU 3D 99%"),
            "expected aligned GPU 3D spike cause, got: {reason}"
        );
        assert!(!reason.contains("no aligned telemetry"));
    }
}
