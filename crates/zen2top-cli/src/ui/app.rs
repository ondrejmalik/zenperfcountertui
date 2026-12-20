//! Shared TUI application state, live snapshot container, and keyboard dispatcher.

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use zen2top_platform::{
    allocator::AllocatorReport,
    core::{
        baseline::{BaselineDiff, BaselineSnapshot, DerivedBaselineRates, RawCumulativeCounters},
        config::Zen2Config,
        csv_parser::{CoreCounters, CounterId},
        diagnostics::{DiagnosticReport, Severity},
        metrics::{
            CcxSummary, CoreMetrics, MetricHistory, SmtPair, StallGearLock, StallStackDynamics,
        },
        packs::{pack_core_pmcs_for_family, MetricPack, PackPlan, PresetId},
    },
    etw::ProfilerSnapshot,
    headless::Win32EtwSummary,
    live::CoordinatedBurstOutcome,
    pmu::{
        contention::{EvictionPromptState, PmcContentionReport},
        recommended_sampling_interval_ms, sampling_interval_available,
        uprof_burst::BurstProgress,
        BurstRequest, SAMPLING_INTERVALS_MS,
    },
};

use super::{
    modals, tab_advisor, tab_cache, tab_memory, tab_overview, tab_profiler, tab_threads, tab_tlb,
};

/// Default history capacity for Braille trend plots (matches HTML prototype `HISTORY_LEN = 220`).
pub const HISTORY_CAPACITY: usize = 220;

/// Stepping presets cycled by the `w` shortcut (`1 -> 2 -> 5 -> 10 -> 15 -> 20 -> 1`).
pub const SMOOTH_STEPS: [u8; 6] = [1, 2, 5, 10, 15, 20];

/// Maximum number of raw PMU samples combined in the live counter-weighted smoothing window.
pub const MAX_SMOOTH_SAMPLES: u8 = 20;

/// Requested or measured interval, expressed as duration and frequency.
pub fn interval_label(ms: u64) -> String {
    let hz = format!("{:.2}", 1000.0 / ms as f64);
    format!(
        "{ms}ms ({}Hz)",
        hz.trim_end_matches('0').trim_end_matches('.')
    )
}

/// User-selected PMU core/CPU/CCX scope filter controlled from the `c` CCX strip or shortcuts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CoreScopeFilter {
    /// Aggregate across all observed CPUs (default, respecting any process affinity mask).
    #[default]
    All,
    /// Filter Core PMCs and L3 uncore PMCs to one CCX (`CCX0` / `CCX1`).
    Ccx(usize),
    /// Filter Core PMCs to both SMT siblings of one physical core (`P0..Pn`); L3 to its CCX.
    PhysicalCore {
        core_index: usize,
        cpu_a: usize,
        cpu_b: usize,
    },
    /// Filter Core PMCs to a single logical CPU (`C00..C11`); L3 to its owning CCX.
    LogicalCpu(usize),
}

impl CoreScopeFilter {
    pub const fn is_filtered(self) -> bool {
        !matches!(self, Self::All)
    }

    pub const fn matches_cpu(self, cpu_id: usize, ccx_id: usize) -> bool {
        match self {
            Self::All => true,
            Self::Ccx(id) => ccx_id == id,
            Self::PhysicalCore { cpu_a, cpu_b, .. } => cpu_id == cpu_a || cpu_id == cpu_b,
            Self::LogicalCpu(cpu) => cpu_id == cpu,
        }
    }

    /// Compact badge for the top chrome bar (`[C04]`, `[P2 C04/05]`, `[CCX0]`).
    pub fn short_badge(self) -> Option<String> {
        match self {
            Self::All => None,
            Self::Ccx(id) => Some(format!("CCX{id}")),
            Self::PhysicalCore {
                core_index,
                cpu_a,
                cpu_b,
            } => Some(format!("P{core_index} C{cpu_a:02}/{cpu_b:02}")),
            Self::LogicalCpu(cpu) => Some(format!("C{cpu:02}")),
        }
    }

    /// Human-readable description for status toasts and CCX strip header.
    pub fn label(self) -> String {
        match self {
            Self::All => "ALL CPUs".to_string(),
            Self::Ccx(id) => format!("CCX{id}"),
            Self::PhysicalCore {
                core_index,
                cpu_a,
                cpu_b,
            } => format!("P{core_index} (C{cpu_a:02}/C{cpu_b:02})"),
            Self::LogicalCpu(cpu) => format!("C{cpu:02}"),
        }
    }
}

/// Numeric shortcuts follow the displayed tab order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Overview = 1,
    UPipe = 2,
    Cache = 3,
    Tlb = 4,
    Memory = 5,
    Advisor = 6,
    Threads = 7,
    Profiler = 8,
}

impl Tab {
    pub const ALL: [Tab; 8] = [
        Self::Overview,
        Self::UPipe,
        Self::Cache,
        Self::Tlb,
        Self::Memory,
        Self::Advisor,
        Self::Threads,
        Self::Profiler,
    ];

    pub const fn number(self) -> u8 {
        self as u8
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Cache => "Cache",
            Self::Tlb => "TLB",
            Self::Memory => "Memory",
            Self::Advisor => "Advisor",
            Self::Threads => "Threads",
            Self::Profiler => "Profiler",
            Self::UPipe => "uPipe & 6Q",
        }
    }

    pub const fn from_digit(ch: char) -> Option<Self> {
        match ch {
            '1' => Some(Self::Overview),
            '2' => Some(Self::UPipe),
            '3' => Some(Self::Cache),
            '4' => Some(Self::Tlb),
            '5' => Some(Self::Memory),
            '6' => Some(Self::Advisor),
            '7' => Some(Self::Threads),
            '8' => Some(Self::Profiler),
            _ => None,
        }
    }

    pub const fn next(self) -> Self {
        match self {
            Self::Overview => Self::UPipe,
            Self::UPipe => Self::Cache,
            Self::Cache => Self::Tlb,
            Self::Tlb => Self::Memory,
            Self::Memory => Self::Advisor,
            Self::Advisor => Self::Threads,
            Self::Threads => Self::Profiler,
            Self::Profiler => Self::Overview,
        }
    }

    pub const fn prev(self) -> Self {
        match self {
            Self::Overview => Self::Profiler,
            Self::UPipe => Self::Overview,
            Self::Cache => Self::UPipe,
            Self::Tlb => Self::Cache,
            Self::Memory => Self::Tlb,
            Self::Advisor => Self::Memory,
            Self::Threads => Self::Advisor,
            Self::Profiler => Self::Threads,
        }
    }
}

/// Interactive modal overlays matching the HTML prototype (`#94` implements rich bodies).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModalKind {
    ProcessPicker,
    PackPicker,
    Baseline,
    IntervalPicker,
    Help,
    PmcContention,
    IfeoConfirm,
    Affinity,
}

/// Target attachment state shown in Top Chrome Line 1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetState {
    SystemWide,
    Attached { pid: u32, name: String },
    Waiting { name: String },
}

impl TargetState {
    pub fn is_attached(&self) -> bool {
        matches!(self, Self::Attached { .. })
    }
}

/// Optional non-blocking status banner displayed at the top of the main viewport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatusBanner {
    PmcLocked { summary: String },
    BurstActive { label: String, remaining_sec: u64 },
    WaitingTarget { name: String },
}

/// Lightweight process entry populated by the background worker for the picker modal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessEntry {
    pub pid: u32,
    pub name: String,
    pub exe_path: Option<String>,
    pub creation_time_100ns: Option<u64>,
    pub cpu_basis_points: Option<u32>,
    pub working_set_bytes: Option<u64>,
}

impl ProcessEntry {
    pub fn identity(&self) -> (u32, Option<u64>) {
        (self.pid, self.creation_time_100ns)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProcessSort {
    #[default]
    Cpu,
    WorkingSet,
    Name,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThreadSort {
    #[default]
    Cpu,
    CtxSw,
    Tid,
}

/// One live telemetry snapshot emitted non-blockingly from the background worker.
#[derive(Debug, Clone, Default)]
pub struct LiveSnapshot {
    pub sample_count: u64,
    pub elapsed_sec: f64,
    /// `true` on OS-only ticks that hold the most recent valid PMU reading
    /// between completed AMDuProfPcm batches so the UI never flashes `Unavailable`.
    pub pmu_held: bool,
    /// Persistent reason for unavailable hardware sampling, if initialization or polling failed.
    pub pmu_unavailable_reason: Option<String>,
    pub eff_ghz: Option<f64>,
    pub avg_c0_pct: Option<f64>,
    pub core_counters: CoreCounters,
    pub core_metrics: CoreMetrics,
    pub stall_dynamics: StallStackDynamics,
    pub l3_hit_pct: Option<f64>,
    pub l3_lat_cyc: Option<f64>,
    pub l3_lat_ns: Option<f64>,
    pub l3_access: Option<f64>,
    pub l3_miss: Option<f64>,
    pub l3_interval_sec: f64,
    pub ccx_summary: Vec<CcxSummary>,
    pub smt_pairs: Vec<SmtPair>,
    pub win32_etw: Win32EtwSummary,
    pub allocator_report: Option<AllocatorReport>,
    pub advisor: DiagnosticReport,
    pub baseline_diff: Option<BaselineDiff>,
    pub cumulative_rates: Option<DerivedBaselineRates>,
    pub raw_cumulative: RawCumulativeCounters,
    pub pmu_sample_count: u64,
    pub pmu_elapsed_sec: f64,
    pub baseline_pin_ready: bool,
    pub observed_affinity_mask: Option<u64>,
    #[cfg(windows)]
    pub thread_view: tab_threads::ThreadView,
    pub profiler: Option<ProfilerSnapshot>,
}

/// Commands dispatched from the UI thread to the background telemetry worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerCommand {
    SetPaused(bool),
    SetInterval(u64), // milliseconds
    SetSmoothing(u8), // 1..=MAX_SMOOTH_SAMPLES
    SetStallGearLock(StallGearLock),
    SetCoreScope(CoreScopeFilter),
    ApplyPacks {
        packs: Vec<MetricPack>,
        no_pmu: bool,
        interval_ms: u64,
    },
    AttachTarget(String),
    AttachPid {
        pid: u32,
        name: String,
        creation_time_100ns: u64,
    },
    DetachTarget,
    ResetWindow,
    PinBaseline {
        note: String,
    },
    StartTimedBaseline {
        seconds: u64,
        note: String,
    },
    CancelTimedBaseline,
    LoadBaseline(std::path::PathBuf),
    ClearBaseline,
    RefreshProcesses,
    ConfirmPmcEviction {
        generation: u64,
        prompt: EvictionPromptState,
    },
    RetryPmc {
        generation: u64,
    },
    RefreshIfeo {
        target: tab_tlb::IfeoTarget,
    },
    WriteIfeo(tab_tlb::IfeoChange),
    #[cfg(windows)]
    ApplyThreadAffinity {
        identity: zen2top_platform::win32::threads::ThreadIdentity,
        generation: u64,
        preset: tab_threads::AffinityPreset,
    },
    #[cfg(windows)]
    RevertThreadAffinity {
        identity: zen2top_platform::win32::threads::ThreadIdentity,
        generation: u64,
    },
    StartHardwareBurst(BurstRequest),
    CancelHardwareBurst,
    RunCalibration,
    ToggleEtwProfiler,
    ClearEtwProfiler,
    Shutdown,
}

/// Asynchronous events streamed from the background telemetry worker to the UI thread.
#[derive(Debug, Clone)]
pub enum WorkerEvent {
    Snapshot(Box<LiveSnapshot>),
    SamplingChanged,
    #[cfg(windows)]
    ThreadsObserved(tab_threads::ThreadView),
    TargetChanged {
        target: TargetState,
        affinity_mask: Option<u64>,
        ifeo_target: Option<tab_tlb::IfeoTarget>,
    },
    IfeoLoaded {
        target: tab_tlb::IfeoTarget,
        result: Result<tab_tlb::IfeoSnapshot, String>,
    },
    IfeoWritten {
        change: tab_tlb::IfeoChange,
        result: Result<(), String>,
    },
    Processes(Vec<ProcessEntry>),
    Contention {
        generation: u64,
        report: PmcContentionReport,
    },
    PmcRecovery {
        generation: u64,
        acquired: bool,
        message: String,
    },
    PmcRetrying {
        generation: u64,
    },
    BaselineChanged(Option<Box<BaselineSnapshot>>),
    BaselineCaptureProgress(Option<u64>),
    BaselineMeasurementReset,
    Calibrated {
        config: Box<Zen2Config>,
        summary: String,
    },
    EtwProfilerUpdated(Box<ProfilerSnapshot>),
    HardwareBurstProgress(BurstProgress),
    HardwareBurstFinished(Box<CoordinatedBurstOutcome>),
    StatusNotice(String),
}

/// Launch parameters assembled from CLI flags before entering the TUI.
#[derive(Debug, Clone)]
pub struct AppInit {
    pub config: Zen2Config,
    pub enabled_packs: Vec<MetricPack>,
    pub no_pmu: bool,
    pub interval_ms: u64,
    pub target: TargetState,
    pub logical_cpus: Option<usize>,
    pub active_baseline: Option<BaselineSnapshot>,
}

/// Shared TUI state consumed by chrome, tab modules, and modals.
#[derive(Debug, Clone)]
pub struct App {
    pub active_tab: Tab,
    pub open_modal: Option<ModalKind>,
    pub interval_selection: usize,
    interval_return_to_baseline: bool,
    /// Global CCX0/CCX1 + per-core SMT sibling strip visibility (default OFF per AG-06).
    pub ccx_open: bool,
    pub paused: bool,
    pub should_quit: bool,
    pub no_pmu: bool,
    pub interval_ms: u64,
    pub smooth_samples: u8,
    pub config: Zen2Config,
    pub enabled_packs: Vec<MetricPack>,
    pub pack_plan: Option<PackPlan>,
    pub target: TargetState,
    pub affinity_mask: Option<u64>,
    pub ifeo: tab_tlb::IfeoState,
    #[cfg(windows)]
    pub affinity_dialog: Option<tab_threads::AffinityDialog>,
    target_transition_pending: bool,
    sampling_changes_pending: usize,
    pub logical_cpus: Option<usize>,
    pub cpu_label: String,
    pub cpu_family: Option<u32>,
    pub active_baseline: Option<BaselineSnapshot>,
    pub contention: Option<PmcContentionReport>,
    pub eviction_prompt: Option<EvictionPromptState>,
    pub pmc_generation: u64,
    pub eviction_available: bool,
    pub eviction_pending: bool,
    pub eviction_page: usize,
    pub eviction_seen_pages: usize,
    pub eviction_viewport: Option<ratatui::layout::Rect>,
    pub eviction_confirm_visible: bool,
    pub timed_capture_remaining_sec: Option<u64>,
    pub baseline_path_input: Option<String>,
    pub baseline_note: String,
    pub baseline_note_editing: bool,
    pub burst_remaining: Option<(String, u64)>,
    pub ibs_burst: tab_profiler::IbsBurstUiState,
    pub snapshot: LiveSnapshot,
    pub(super) snapshot_recycle: Option<std::sync::mpsc::SyncSender<Box<LiveSnapshot>>>,
    pub(super) retain_history: bool,
    pub history: MetricHistory,
    /// Presentation-only fallback for a temporarily invalid mux-scaled SPEC
    /// ratio: value, receipt time, and number of fresh invalid observations.
    last_valid_speculation: Option<(f64, Instant, u8)>,
    /// Hold a complete, internally consistent slot budget, never combine a
    /// previous flush percentage with a different sample's retiring rate.
    last_valid_slot_budget: Option<((f64, f64, f64), Instant, u8)>,
    /// Keep the overview selection attached to a metric even when CPI sorting changes.
    pub overview_selected: Option<&'static str>,
    pub overview_detail: Option<&'static str>,
    pub pipeline_selected: usize,
    pub stall_gear_lock: StallGearLock,
    /// Active PMU core/CPU/CCX scope filter (default `All`).
    pub core_scope: CoreScopeFilter,
    pub processes: Vec<ProcessEntry>,
    pub processes_ready: bool,
    pub process_sort: ProcessSort,
    pub process_selected: Option<(u32, Option<u64>)>,
    pub process_filter_active: bool,
    pub status_message: Option<String>,
    pub status_message_at: Option<Instant>,
    pub selected_row: usize,
    pub filter_text: String,
    pub help_tab: u8,
    pub help_scroll: usize,
    pub mem_show_va_map: bool,
    pub cache_show_cpi: bool,
    pub thread_sort: ThreadSort,
    pub profiler_ui: tab_profiler::ProfilerUiState,
    pub last_click: Option<(Instant, u16, u16)>,
}

impl App {
    pub fn new(init: AppInit) -> Self {
        let pack_plan = if init.no_pmu {
            None
        } else {
            pack_core_pmcs_for_family(&init.enabled_packs, None).ok()
        };
        Self {
            active_tab: Tab::Overview,
            open_modal: None,
            interval_selection: 0,
            interval_return_to_baseline: false,
            ccx_open: false,
            paused: false,
            should_quit: false,
            no_pmu: init.no_pmu,
            interval_ms: init.interval_ms,
            smooth_samples: 1,
            config: init.config,
            enabled_packs: init.enabled_packs,
            pack_plan,
            target: init.target,
            affinity_mask: None,
            ifeo: tab_tlb::IfeoState::default(),
            #[cfg(windows)]
            affinity_dialog: None,
            target_transition_pending: false,
            sampling_changes_pending: 0,
            logical_cpus: init.logical_cpus,
            cpu_label: "Zen 2".to_string(),
            cpu_family: None,
            active_baseline: init.active_baseline,
            contention: None,
            eviction_prompt: None,
            pmc_generation: 0,
            eviction_available: false,
            eviction_pending: false,
            eviction_page: 0,
            eviction_seen_pages: 0,
            eviction_viewport: None,
            eviction_confirm_visible: false,
            timed_capture_remaining_sec: None,
            baseline_path_input: None,
            baseline_note: String::new(),
            baseline_note_editing: false,
            burst_remaining: None,
            ibs_burst: tab_profiler::IbsBurstUiState::default(),
            snapshot: LiveSnapshot::default(),
            snapshot_recycle: None,
            retain_history: true,
            history: MetricHistory::new(HISTORY_CAPACITY),
            last_valid_speculation: None,
            last_valid_slot_budget: None,
            overview_selected: None,
            overview_detail: None,
            pipeline_selected: super::tab_pipeline::BE_ID,
            stall_gear_lock: StallGearLock::Auto,
            core_scope: CoreScopeFilter::All,
            processes: Vec::new(),
            processes_ready: false,
            process_sort: ProcessSort::default(),
            process_selected: None,
            process_filter_active: false,
            status_message: None,
            status_message_at: None,
            selected_row: 0,
            filter_text: String::new(),
            help_tab: 1,
            help_scroll: 0,
            mem_show_va_map: false,
            cache_show_cpi: false,
            thread_sort: ThreadSort::default(),
            profiler_ui: tab_profiler::ProfilerUiState::default(),
            last_click: None,
        }
    }

    /// Sets a transient toast status message that auto-expires after 3.5 seconds.
    pub fn set_status(&mut self, msg: impl Into<String>) {
        self.status_message = Some(msg.into());
        self.status_message_at = Some(Instant::now());
    }

    /// Clears the transient toast after 3.5 seconds. Returns `true` if cleared.
    pub fn expire_stale_status(&mut self) -> bool {
        if self
            .status_message_at
            .is_some_and(|at| at.elapsed() >= Duration::from_millis(3500))
        {
            self.status_message = None;
            self.status_message_at = None;
            true
        } else {
            false
        }
    }

    /// Returns whether a metric pack is active in the current PMU plan.
    pub fn has_pack(&self, pack: MetricPack) -> bool {
        !self.no_pmu
            && self
                .pack_plan
                .as_ref()
                .is_some_and(|plan| plan.effective_packs.contains(&pack))
    }

    /// The raw SPEC metric stays unavailable when the observed dispatched and
    /// retired counts contradict each other. For presentation only, retain
    /// the last valid value over at most two fresh invalid samples and four
    /// nominal intervals of wall-clock time. The bool marks this fallback.
    pub(super) fn speculation_display(&self) -> Option<(f64, bool)> {
        if !self.has_pack(MetricPack::PipelineStalls)
            || !self.has_pack(MetricPack::OpCacheDecode)
            || !self.has_pack(MetricPack::ExactRetiring)
            || self.snapshot.pmu_unavailable_reason.is_some()
            || !self.accepts_live_snapshot()
        {
            return None;
        }
        if let Some(value) = self
            .snapshot
            .core_metrics
            .pipeline_stalls
            .speculation_ops_pct
        {
            return Some((value, self.snapshot.pmu_held));
        }
        if !Self::observed_spec_counts(&self.snapshot.core_counters) {
            return None;
        }
        if let Some((value, at, gaps)) = self.last_valid_speculation {
            if gaps <= 2
                && at.elapsed() <= Duration::from_millis(self.interval_ms.saturating_mul(4))
            {
                return Some((value, true));
            }
        }
        None
    }

    fn observed_spec_counts(counters: &CoreCounters) -> bool {
        counters.has_counter(CounterId::DecUops)
            && counters.has_counter(CounterId::OcUops)
            && counters.has_counter(CounterId::RetUops)
            && [counters.dec_uops, counters.oc_uops, counters.ret_uops]
                .into_iter()
                .all(|v| v.is_finite() && v >= 0.0)
            && (counters.dec_uops + counters.oc_uops).is_finite()
            && counters.dec_uops + counters.oc_uops > 0.0
    }

    fn observed_slot_budget(snap: &LiveSnapshot) -> Option<(f64, f64, f64)> {
        let retiring = snap.core_metrics.retiring;
        if !retiring.exact || !retiring.valid {
            return None;
        }
        let pipeline = &snap.core_metrics.pipeline_stalls;
        let values = (
            retiring.pct,
            pipeline.flush_slots_pct?,
            pipeline.undispatched_slots_pct?,
        );
        if [values.0, values.1, values.2]
            .into_iter()
            .all(|v| v.is_finite() && (0.0..=100.0).contains(&v))
            && (values.0 + values.1 + values.2 - 100.0).abs() <= 1e-6
        {
            Some(values)
        } else {
            None
        }
    }

    /// Presentation-only complete slot budget: retiring, flush, undispatched,
    /// held. Held values never enter exported metrics or graph history.
    pub(super) fn slot_budget_display(&self) -> Option<(f64, f64, f64, bool)> {
        if !self.has_pack(MetricPack::PipelineStalls)
            || !self.has_pack(MetricPack::OpCacheDecode)
            || !self.has_pack(MetricPack::ExactRetiring)
            || self.snapshot.pmu_unavailable_reason.is_some()
            || !self.accepts_live_snapshot()
        {
            return None;
        }
        if let Some((ret, flush, undisp)) = Self::observed_slot_budget(&self.snapshot) {
            return Some((ret, flush, undisp, self.snapshot.pmu_held));
        }
        if !Self::observed_spec_counts(&self.snapshot.core_counters)
            || !self.snapshot.core_metrics.retiring.valid
            || !self.snapshot.core_metrics.retiring.exact
        {
            return None;
        }
        self.last_valid_slot_budget
            .filter(|(_, at, gaps)| {
                *gaps <= 2
                    && at.elapsed() <= Duration::from_millis(self.interval_ms.saturating_mul(4))
            })
            .map(|((ret, flush, undisp), _, _)| (ret, flush, undisp, true))
    }

    fn observe_speculation(&mut self, snap: &LiveSnapshot) {
        if self.no_pmu
            || snap.pmu_unavailable_reason.is_some()
            || !self.has_pack(MetricPack::PipelineStalls)
            || !self.has_pack(MetricPack::OpCacheDecode)
            || !self.has_pack(MetricPack::ExactRetiring)
            || (snap.observed_affinity_mask.is_some()
                && snap.observed_affinity_mask != self.affinity_mask)
        {
            self.last_valid_speculation = None;
            self.last_valid_slot_budget = None;
            return;
        }
        if self.no_pmu || snap.pmu_unavailable_reason.is_some() || snap.pmu_held {
            return;
        }
        if self.has_pack(MetricPack::PipelineStalls)
            && self.has_pack(MetricPack::OpCacheDecode)
            && self.has_pack(MetricPack::ExactRetiring)
        {
            if let Some(values) = Self::observed_slot_budget(snap) {
                self.last_valid_slot_budget = Some((values, Instant::now(), 0));
            } else if !Self::observed_spec_counts(&snap.core_counters)
                || !snap.core_metrics.retiring.valid
                || !snap.core_metrics.retiring.exact
            {
                self.last_valid_slot_budget = None;
            } else if let Some((_, _, gaps)) = &mut self.last_valid_slot_budget {
                *gaps = gaps.saturating_add(1);
            }
        }
        if let Some(value) = snap.core_metrics.pipeline_stalls.speculation_ops_pct {
            if self.has_pack(MetricPack::PipelineStalls)
                && self.has_pack(MetricPack::OpCacheDecode)
                && self.has_pack(MetricPack::ExactRetiring)
            {
                self.last_valid_speculation = Some((value, Instant::now(), 0));
            }
        } else if !Self::observed_spec_counts(&snap.core_counters) {
            self.last_valid_speculation = None;
        } else if let Some((_, _, gaps)) = &mut self.last_valid_speculation {
            *gaps = gaps.saturating_add(1);
        }
    }

    /// Returns the number of High-severity Advisor findings when the evidence gate has passed.
    pub fn advisor_high_count(&self) -> usize {
        if !self.snapshot.advisor.ready {
            return 0;
        }
        self.snapshot
            .advisor
            .findings
            .iter()
            .filter(|finding| finding.severity == Severity::Hi)
            .count()
    }

    /// Returns an optional non-blocking banner if PMCs are locked, a burst is active, or waiting.
    pub fn status_banner(&self) -> Option<StatusBanner> {
        if let Some(report) = &self.contention {
            return Some(StatusBanner::PmcLocked {
                summary: report.summary.clone(),
            });
        }
        if let Some((label, remaining_sec)) = &self.burst_remaining {
            return Some(StatusBanner::BurstActive {
                label: label.clone(),
                remaining_sec: *remaining_sec,
            });
        }
        if let TargetState::Waiting { name } = &self.target {
            return Some(StatusBanner::WaitingTarget { name: name.clone() });
        }
        None
    }

    /// Cycles to the next canonical Zen 2 preset (`M` shortcut in prototype).
    pub fn fast_cycle_preset(&mut self) -> WorkerCommand {
        let current_slug = self
            .pack_plan
            .as_ref()
            .and_then(|plan| plan.preset_slug.as_deref());
        let next_idx = current_slug
            .and_then(|slug| PresetId::ALL.iter().position(|p| p.slug() == slug))
            .map_or(0, |idx| (idx + 1) % PresetId::ALL.len());
        let preset = PresetId::ALL[next_idx];
        self.no_pmu = false;
        self.enabled_packs = preset.packs().to_vec();
        self.pack_plan = pack_core_pmcs_for_family(&self.enabled_packs, self.cpu_family).ok();
        self.interval_ms = self.recommended_interval_ms();
        self.set_status(format!(
            "Switched preset: {} - {}",
            preset.display_name(),
            interval_label(self.interval_ms)
        ));
        WorkerCommand::ApplyPacks {
            packs: self.enabled_packs.clone(),
            no_pmu: false,
            interval_ms: self.interval_ms,
        }
    }

    /// Cycles the counter-weighted live smoothing window (`1 -> 2 -> 5 -> 10 -> 15 -> 20 -> 1`).
    pub fn cycle_smooth_samples(&mut self) -> WorkerCommand {
        self.smooth_samples = SMOOTH_STEPS
            .iter()
            .copied()
            .find(|&step| step > self.smooth_samples)
            .unwrap_or(SMOOTH_STEPS[0]);
        let msg = if self.smooth_samples == 1 {
            "Smoothing: 1 sample (raw)".to_string()
        } else {
            format!("Smoothing: {} samples", self.smooth_samples)
        };
        self.set_status(msg);
        WorkerCommand::SetSmoothing(self.smooth_samples)
    }

    /// Applies a new PMU core/CPU/CCX scope filter, clearing per-core graph history.
    pub fn apply_core_scope(&mut self, scope: CoreScopeFilter) -> WorkerCommand {
        self.core_scope = scope;
        self.history = MetricHistory::new(HISTORY_CAPACITY);
        self.last_valid_speculation = None;
        self.last_valid_slot_budget = None;
        self.snapshot.core_metrics = CoreMetrics::default();
        self.snapshot.core_counters = CoreCounters::default();
        self.sampling_changes_pending = self.sampling_changes_pending.saturating_add(1);
        self.set_status(format!("Core filter: {}", scope.label()));
        WorkerCommand::SetCoreScope(scope)
    }

    /// Toggles `target`: selecting the currently locked scope clears back to `All`.
    pub fn toggle_core_scope(&mut self, target: CoreScopeFilter) -> WorkerCommand {
        let next = if target == CoreScopeFilter::All || target == self.core_scope {
            CoreScopeFilter::All
        } else {
            target
        };
        self.apply_core_scope(next)
    }

    /// Cycles physical core filter (`All -> P0 -> P1 -> ... -> Pn -> All`).
    pub fn cycle_physical_core(&mut self, forward: bool) -> Option<WorkerCommand> {
        let mut choices = vec![CoreScopeFilter::All];
        for pair in &self.snapshot.smt_pairs {
            choices.push(CoreScopeFilter::PhysicalCore {
                core_index: pair.core_index,
                cpu_a: pair.cpu_a,
                cpu_b: pair.cpu_b,
            });
        }
        if choices.len() <= 1 {
            return None;
        }
        let next = cycle_scope_choice(&choices, self.core_scope, forward);
        Some(self.apply_core_scope(next))
    }

    /// Cycles logical CPU filter (`All -> C00 -> C01 -> ... -> Cnn -> All`).
    pub fn cycle_logical_cpu(&mut self, forward: bool) -> Option<WorkerCommand> {
        let mut cpus: Vec<usize> = Vec::new();
        for pair in &self.snapshot.smt_pairs {
            cpus.push(pair.cpu_a);
            if pair.cpu_b != pair.cpu_a {
                cpus.push(pair.cpu_b);
            }
        }
        if cpus.is_empty() {
            if let Some(count) = self.logical_cpus {
                cpus.extend(0..count);
            }
        }
        cpus.sort_unstable();
        cpus.dedup();
        if cpus.is_empty() {
            return None;
        }
        let mut choices = vec![CoreScopeFilter::All];
        choices.extend(cpus.into_iter().map(CoreScopeFilter::LogicalCpu));
        let next = cycle_scope_choice(&choices, self.core_scope, forward);
        Some(self.apply_core_scope(next))
    }

    /// Cycles CCX filter (`All -> CCX0 -> CCX1 -> All`).
    pub fn cycle_ccx_scope(&mut self) -> Option<WorkerCommand> {
        if self.snapshot.ccx_summary.is_empty() {
            return None;
        }
        let mut choices = vec![CoreScopeFilter::All];
        for ccx in &self.snapshot.ccx_summary {
            choices.push(CoreScopeFilter::Ccx(ccx.ccx_id));
        }
        let next = cycle_scope_choice(&choices, self.core_scope, true);
        Some(self.apply_core_scope(next))
    }

    pub fn recommended_interval_ms(&self) -> u64 {
        let groups = pack_core_pmcs_for_family(&self.enabled_packs, self.cpu_family)
            .map_or(0, |plan| plan.mux_groups);
        recommended_sampling_interval_ms(groups)
    }

    pub fn interval_choices(&self) -> Vec<u64> {
        let groups = self.pack_plan.as_ref().map_or(4, |plan| plan.mux_groups);
        SAMPLING_INTERVALS_MS
            .iter()
            .copied()
            .filter(|&ms| self.no_pmu || sampling_interval_available(ms, groups))
            .collect()
    }

    pub fn open_interval_picker(&mut self) {
        self.interval_return_to_baseline = self.open_modal == Some(ModalKind::Baseline);
        self.interval_selection = self
            .interval_choices()
            .iter()
            .position(|&ms| ms == self.interval_ms)
            .unwrap_or(0);
        self.open_modal = Some(ModalKind::IntervalPicker);
    }

    pub fn close_interval_picker(&mut self) {
        self.open_modal = self
            .interval_return_to_baseline
            .then_some(ModalKind::Baseline);
        self.interval_return_to_baseline = false;
    }

    pub fn confirm_interval_picker(&mut self) -> WorkerCommand {
        self.interval_ms = self
            .interval_choices()
            .get(self.interval_selection)
            .copied()
            .unwrap_or_else(|| self.recommended_interval_ms());
        self.close_interval_picker();
        self.set_status(format!(
            "Requested sampling: {}",
            interval_label(self.interval_ms)
        ));
        WorkerCommand::SetInterval(self.interval_ms)
    }

    /// Updates the detected CPUID family and refreshes the active Core PMC pack plan.
    pub fn set_cpu_family(&mut self, cpu_family: Option<u32>) {
        self.cpu_family = cpu_family;
        if !self.no_pmu {
            self.pack_plan = pack_core_pmcs_for_family(&self.enabled_packs, self.cpu_family).ok();
        }
    }

    /// Toggles `--no-pmu` Win32-only diagnostics mode.
    pub fn toggle_no_pmu(&mut self) -> WorkerCommand {
        self.no_pmu = !self.no_pmu;
        self.pack_plan = if self.no_pmu {
            None
        } else {
            pack_core_pmcs_for_family(&self.enabled_packs, self.cpu_family).ok()
        };
        if !self.interval_choices().contains(&self.interval_ms) {
            self.interval_ms = self.recommended_interval_ms();
        }
        self.set_status(if self.no_pmu {
            "Switched to No-PMU (Win32-only) mode"
        } else {
            "Hardware PMU collection enabled"
        });
        WorkerCommand::ApplyPacks {
            packs: self.enabled_packs.clone(),
            no_pmu: self.no_pmu,
            interval_ms: self.interval_ms,
        }
    }

    pub(super) fn accepts_live_snapshot(&self) -> bool {
        !self.target_transition_pending && self.sampling_changes_pending == 0
    }

    /// Applies an asynchronous event from the background telemetry worker.
    pub fn apply_worker_event(&mut self, event: WorkerEvent) {
        match event {
            WorkerEvent::Snapshot(mut snap) => {
                if self.accepts_live_snapshot() {
                    self.observe_speculation(&snap);
                    if self.retain_history && !snap.pmu_held {
                        self.history.push(&snap.core_metrics);
                        let active_packs = self
                            .pack_plan
                            .as_ref()
                            .map_or(self.enabled_packs.as_slice(), |p| {
                                p.effective_packs.as_slice()
                            });
                        self.history.push_pmu_extended(
                            snap.l3_lat_ns,
                            &snap.core_counters,
                            active_packs,
                        );
                    }
                    if self.retain_history {
                        let os = &snap.win32_etw;
                        let has_soft = os
                            .available_metrics
                            .iter()
                            .any(|m| m == "soft_page_faults_per_sec");
                        let has_hard = os
                            .available_metrics
                            .iter()
                            .any(|m| m == "hard_page_faults_per_sec");
                        if has_soft {
                            self.history
                                .page_faults_per_sec
                                .push_observation(Some(os.soft_page_faults_per_sec));
                        } else if has_hard {
                            self.history
                                .page_faults_per_sec
                                .push_observation(Some(os.hard_page_faults_per_sec));
                        }
                        if os.present_etw.frametime_avg_ms.is_finite()
                            && os.present_etw.frametime_avg_ms > 0.0
                        {
                            self.history
                                .frametime_ms
                                .push_observation(Some(os.present_etw.frametime_avg_ms));
                        }
                    }
                    if let Some(mask) = snap.observed_affinity_mask {
                        self.affinity_mask = Some(mask);
                    }
                    if let Some(profiler) = snap.profiler.as_ref() {
                        self.profiler_ui.sync_from_snapshot(profiler);
                    }
                    std::mem::swap(&mut self.snapshot, &mut *snap);
                    if self.retain_history && !self.snapshot.pmu_held {
                        tab_overview::record_history(self);
                    }
                }
                if let Some(recycle) = &self.snapshot_recycle {
                    let _ = recycle.try_send(snap);
                }
            }
            WorkerEvent::SamplingChanged => {
                self.sampling_changes_pending = self.sampling_changes_pending.saturating_sub(1);
            }
            #[cfg(windows)]
            WorkerEvent::ThreadsObserved(view) => {
                if !self.target_transition_pending {
                    self.snapshot.thread_view = view;
                }
            }
            WorkerEvent::TargetChanged {
                target,
                affinity_mask,
                ifeo_target,
            } => {
                self.target = target;
                self.affinity_mask = affinity_mask;
                self.ifeo.set_target(ifeo_target);
                self.target_transition_pending = false;
                self.burst_remaining = None;
                self.ibs_burst.reset_for_target_change();
                self.reset_target_observations();
                if self.open_modal == Some(ModalKind::IfeoConfirm) {
                    self.open_modal = None;
                }
            }
            WorkerEvent::IfeoLoaded { target, result } => {
                self.ifeo.apply_loaded(target, result);
            }
            WorkerEvent::IfeoWritten { change, result } => {
                self.ifeo.apply_written(change, result);
            }
            WorkerEvent::Processes(list) => {
                if self.open_modal == Some(ModalKind::ProcessPicker) {
                    modals::update_processes(self, list);
                }
            }
            WorkerEvent::Contention { generation, report } => {
                if generation > self.pmc_generation {
                    self.pmc_generation = generation;
                    self.eviction_available = true;
                    self.eviction_pending = false;
                    self.eviction_prompt = Some(EvictionPromptState::new(report.clone()));
                    self.contention = Some(report);
                    self.reset_eviction_review();
                }
            }
            WorkerEvent::PmcRecovery {
                generation,
                acquired,
                message,
            } => {
                if generation >= self.pmc_generation {
                    self.pmc_generation = generation;
                    self.eviction_available = false;
                    self.eviction_pending = false;
                    self.eviction_prompt = None;
                    self.reset_eviction_review();
                    if self.open_modal == Some(ModalKind::PmcContention) {
                        self.open_modal = None;
                    }
                    if acquired {
                        self.contention = None;
                    }
                    self.status_message = Some(message);
                }
            }
            WorkerEvent::PmcRetrying { generation } => {
                if generation > self.pmc_generation {
                    self.pmc_generation = generation;
                    self.eviction_available = false;
                    self.eviction_pending = true;
                    self.eviction_prompt = None;
                    self.reset_eviction_review();
                    if self.open_modal == Some(ModalKind::PmcContention) {
                        self.open_modal = None;
                    }
                    self.status_message = Some("Retrying PMC acquisition without eviction.".into());
                }
            }
            WorkerEvent::BaselineChanged(baseline) => {
                self.active_baseline = baseline.map(|baseline| *baseline);
                self.snapshot.baseline_diff = None;
            }
            WorkerEvent::BaselineCaptureProgress(remaining) => {
                self.timed_capture_remaining_sec = remaining;
            }
            WorkerEvent::BaselineMeasurementReset => {
                self.snapshot.raw_cumulative = RawCumulativeCounters::default();
                self.snapshot.pmu_sample_count = 0;
                self.snapshot.pmu_elapsed_sec = 0.0;
                self.snapshot.baseline_pin_ready = false;
                self.snapshot.baseline_diff = None;
            }
            WorkerEvent::Calibrated { config, summary } => {
                self.config = *config;
                if !self.no_pmu && self.snapshot.core_counters.inst > 0.0 {
                    let active_packs = self
                        .pack_plan
                        .as_ref()
                        .map_or(self.enabled_packs.as_slice(), |p| {
                            p.effective_packs.as_slice()
                        });
                    let l3_row = self.snapshot.l3_lat_cyc.map(|lat_cyc| {
                        zen2top_platform::core::csv_parser::CcxL3Row {
                            lat_cyc,
                            lat_cyc_valid: true,
                            ..Default::default()
                        }
                    });
                    self.snapshot.core_metrics =
                        zen2top_platform::core::metrics::compute_core_metrics(
                            &self.snapshot.core_counters,
                            &self.config,
                            active_packs,
                            l3_row.as_ref(),
                            self.snapshot.l3_interval_sec,
                        );
                }
                self.set_status(summary);
            }
            WorkerEvent::EtwProfilerUpdated(profiler) => {
                if !self.target_transition_pending {
                    self.profiler_ui.sync_from_snapshot(&profiler);
                    self.snapshot.profiler = Some(*profiler);
                }
            }
            WorkerEvent::HardwareBurstProgress(progress) => {
                let sec = match progress.phase {
                    zen2top_platform::pmu::uprof_burst::BurstPhase::Reporting => {
                        progress.elapsed_sec
                    }
                    _ => progress.remaining_sec,
                };
                self.burst_remaining = Some((
                    format!(
                        "{} ({})",
                        progress.kind.short_label(),
                        progress.phase.label()
                    ),
                    sec,
                ));
                self.ibs_burst.apply_progress(progress);
            }
            WorkerEvent::HardwareBurstFinished(outcome) => {
                self.burst_remaining = None;
                let summary = self.ibs_burst.apply_finished(*outcome);
                if self.ibs_burst.hot_function_count() > 0 {
                    self.profiler_ui.focus = tab_profiler::ProfilerFocus::Ibs;
                }
                self.set_status(summary);
            }
            WorkerEvent::StatusNotice(msg) => {
                self.set_status(msg);
            }
        }
    }

    pub fn reset_eviction_review(&mut self) {
        self.eviction_page = 0;
        self.eviction_seen_pages = 0;
        self.eviction_viewport = None;
        self.eviction_confirm_visible = false;
        if let Some(prompt) = &mut self.eviction_prompt {
            prompt.set_confirm(false);
        }
    }

    fn reset_target_observations(&mut self) {
        self.snapshot = LiveSnapshot::default();
        self.history = MetricHistory::new(HISTORY_CAPACITY);
        self.last_valid_speculation = None;
        self.last_valid_slot_budget = None;
        self.overview_selected = None;
        self.overview_detail = None;
        self.pipeline_selected = super::tab_pipeline::BE_ID;
        self.profiler_ui.reset_for_target_change();
        #[cfg(windows)]
        {
            self.affinity_dialog = None;
            if self.open_modal == Some(ModalKind::Affinity) {
                self.open_modal = None;
            }
        }
    }

    /// Picker actions may optimistically change the displayed target. Discard
    /// any old attachment evidence until the worker reports a new identity.
    fn invalidate_for_target_commands(&mut self, cmds: &[WorkerCommand]) {
        if cmds.iter().any(|cmd| {
            matches!(
                cmd,
                WorkerCommand::AttachTarget(_)
                    | WorkerCommand::AttachPid { .. }
                    | WorkerCommand::DetachTarget
            )
        }) {
            self.ifeo.set_target(None);
            self.target_transition_pending = true;
            self.burst_remaining = None;
            self.ibs_burst.reset_for_target_change();
            self.reset_target_observations();
            if self.open_modal == Some(ModalKind::IfeoConfirm) {
                self.open_modal = None;
            }
        }
    }

    fn invalidate_for_sampling_commands(&mut self, cmds: &[WorkerCommand]) {
        let changes = cmds
            .iter()
            .filter(|cmd| {
                matches!(
                    cmd,
                    WorkerCommand::ApplyPacks { .. }
                        | WorkerCommand::SetInterval(_)
                        | WorkerCommand::ResetWindow
                )
            })
            .count();
        if changes > 0 {
            self.sampling_changes_pending = self.sampling_changes_pending.saturating_add(changes);
            self.reset_target_observations();
        }
    }

    fn open_process_picker(&mut self, cmds: &mut Vec<WorkerCommand>) {
        self.open_modal = Some(ModalKind::ProcessPicker);
        self.processes.clear();
        self.processes_ready = false;
        self.process_selected = None;
        self.process_filter_active = false;
        self.filter_text.clear();
        self.status_message = None;
        cmds.push(WorkerCommand::RefreshProcesses);
    }

    fn navigate_tab(&mut self, tab: Tab, cmds: &mut Vec<WorkerCommand>) {
        let changed = self.active_tab != tab;
        self.active_tab = tab;
        self.overview_detail = None;
        self.selected_row = 0;
        if changed {
            self.status_message = None;
            self.status_message_at = None;
        }
        if changed
            && matches!(tab, Tab::Memory | Tab::Threads | Tab::Profiler)
            && self.target == TargetState::SystemWide
        {
            self.open_process_picker(cmds);
        }
    }

    /// Pure keyboard handler returning any background worker commands to dispatch.
    pub fn handle_key(&mut self, key: KeyEvent) -> Vec<WorkerCommand> {
        let mut cmds = Vec::new();

        // Always allow Ctrl+C to exit cleanly without stranding raw mode.
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C'))
        {
            self.should_quit = true;
            cmds.push(WorkerCommand::Shutdown);
            return cmds;
        }

        // Active modal intercepts input first.
        if self.open_modal.is_some() {
            #[cfg(windows)]
            if self.open_modal == Some(ModalKind::Affinity) {
                tab_threads::handle_affinity_modal(self, key, &mut cmds);
                return cmds;
            }
            if self.open_modal == Some(ModalKind::IfeoConfirm) {
                tab_tlb::handle_confirm(self, key, &mut cmds);
            } else if !modals::handle_key(self, key, &mut cmds) && key.code == KeyCode::Esc {
                self.open_modal = None;
            }
            self.invalidate_for_target_commands(&cmds);
            self.invalidate_for_sampling_commands(&cmds);
            return cmds;
        }

        // Inline filter text entry on Tab 5 or Tab 7 intercepts typing before global single-key hotkeys.
        if self.active_tab == Tab::Memory
            && !self.target.is_attached()
            && self.process_filter_active
            && tab_memory::handle_key(self, key, &mut cmds)
        {
            self.invalidate_for_target_commands(&cmds);
            return cmds;
        }
        if self.active_tab == Tab::Profiler
            && self.profiler_ui.filter_active
            && tab_profiler::handle_key(self, key, &mut cmds)
        {
            return cmds;
        }

        // Global navigation and primary chrome hotkeys (docs/ARCHITECTURE_RULES.md §6).
        match key.code {
            KeyCode::Char('q') => {
                self.should_quit = true;
                cmds.push(WorkerCommand::Shutdown);
                return cmds;
            }
            KeyCode::Char(ch @ '1'..='8') => {
                if let Some(tab) = Tab::from_digit(ch) {
                    self.navigate_tab(tab, &mut cmds);
                }
                return cmds;
            }
            KeyCode::Tab => {
                self.navigate_tab(self.active_tab.next(), &mut cmds);
                return cmds;
            }
            KeyCode::BackTab => {
                self.navigate_tab(self.active_tab.prev(), &mut cmds);
                return cmds;
            }
            KeyCode::Char('v')
                if matches!(self.active_tab, Tab::Overview | Tab::UPipe)
                    && self.overview_detail.is_none() =>
            {
                let tab = if self.active_tab == Tab::UPipe {
                    Tab::Overview
                } else {
                    Tab::UPipe
                };
                self.navigate_tab(tab, &mut cmds);
                return cmds;
            }
            KeyCode::Char('p') => {
                self.open_process_picker(&mut cmds);
                return cmds;
            }
            KeyCode::Char('m') => {
                self.open_modal = Some(ModalKind::PackPicker);
                self.selected_row = 0;
                return cmds;
            }
            KeyCode::Char('M') if self.active_tab != Tab::Profiler => {
                cmds.push(self.fast_cycle_preset());
                self.invalidate_for_sampling_commands(&cmds);
                return cmds;
            }
            KeyCode::Char('b') => {
                self.open_modal = Some(ModalKind::Baseline);
                self.baseline_path_input = None;
                self.baseline_note_editing = false;
                return cmds;
            }
            KeyCode::Char('i') => {
                self.open_interval_picker();
                return cmds;
            }
            KeyCode::Char('w') => {
                cmds.push(self.cycle_smooth_samples());
                return cmds;
            }
            KeyCode::Char('c') => {
                self.ccx_open = !self.ccx_open;
                return cmds;
            }
            KeyCode::Char('C') => {
                if let Some(cmd) = self.cycle_ccx_scope() {
                    cmds.push(cmd);
                }
                return cmds;
            }
            KeyCode::Char('[') => {
                if let Some(cmd) = self.cycle_physical_core(false) {
                    cmds.push(cmd);
                }
                return cmds;
            }
            KeyCode::Char(']') => {
                if let Some(cmd) = self.cycle_physical_core(true) {
                    cmds.push(cmd);
                }
                return cmds;
            }
            KeyCode::Char('{') => {
                if let Some(cmd) = self.cycle_logical_cpu(false) {
                    cmds.push(cmd);
                }
                return cmds;
            }
            KeyCode::Char('}') => {
                if let Some(cmd) = self.cycle_logical_cpu(true) {
                    cmds.push(cmd);
                }
                return cmds;
            }
            KeyCode::Char('0') if self.core_scope.is_filtered() => {
                cmds.push(self.apply_core_scope(CoreScopeFilter::All));
                return cmds;
            }
            KeyCode::Left if self.ccx_open => {
                if let Some(cmd) = self.cycle_logical_cpu(false) {
                    cmds.push(cmd);
                }
                return cmds;
            }
            KeyCode::Right if self.ccx_open => {
                if let Some(cmd) = self.cycle_logical_cpu(true) {
                    cmds.push(cmd);
                }
                return cmds;
            }
            KeyCode::Char('K') => {
                self.set_status("Calibrating host latencies (~1s)...");
                cmds.push(WorkerCommand::RunCalibration);
                return cmds;
            }
            KeyCode::Char('?') => {
                self.open_modal = Some(ModalKind::Help);
                self.help_scroll = 0;
                return cmds;
            }
            KeyCode::Char('d') => {
                self.target = TargetState::SystemWide;
                self.affinity_mask = None;
                self.set_status("Detached -> SYSTEM-WIDE");
                cmds.push(WorkerCommand::DetachTarget);
                self.invalidate_for_target_commands(&cmds);
                return cmds;
            }
            KeyCode::Char('u') if self.contention.is_some() => {
                if self.eviction_pending {
                    return cmds;
                }
                if let Some(report) = &self.contention {
                    self.eviction_prompt = Some(EvictionPromptState::new(report.clone()));
                    self.reset_eviction_review();
                    self.open_modal = Some(ModalKind::PmcContention);
                }
                return cmds;
            }
            KeyCode::Esc => {
                if self.active_tab == Tab::Profiler && self.ibs_burst.active.is_some() {
                    self.set_status("Cancelling hardware burst and resuming live PCM...");
                    cmds.push(WorkerCommand::CancelHardwareBurst);
                    return cmds;
                }
                if matches!(self.active_tab, Tab::Overview | Tab::UPipe)
                    && self.overview_detail.take().is_some()
                {
                    return cmds;
                }
                if self.active_tab == Tab::UPipe {
                    self.navigate_tab(Tab::Overview, &mut cmds);
                    return cmds;
                }
                if self.active_tab == Tab::Profiler && !self.profiler_ui.filter_query.is_empty() {
                    self.profiler_ui.filter_query.clear();
                    self.profiler_ui.selected_row = 0;
                    return cmds;
                }
                if matches!(self.target, TargetState::Waiting { .. }) {
                    self.target = TargetState::SystemWide;
                    cmds.push(WorkerCommand::DetachTarget);
                    self.invalidate_for_target_commands(&cmds);
                }
                self.status_message = None;
                return cmds;
            }
            _ => {}
        }

        // Delegate tab-specific keys before global Space/scroll fallbacks so tabs like
        // Tab 4 (IFEO Space toggle) or Tab 6 (Enter jump) can override cleanly in #90-#93.
        let consumed = match self.active_tab {
            Tab::Overview => tab_overview::handle_key(self, key, &mut cmds),
            Tab::Cache => tab_cache::handle_key(self, key, &mut cmds),
            Tab::Tlb => tab_tlb::handle_key(self, key, &mut cmds),
            Tab::Memory => tab_memory::handle_key(self, key, &mut cmds),
            Tab::Advisor => tab_advisor::handle_key(self, key, &mut cmds),
            Tab::Threads => tab_threads::handle_key(self, key, &mut cmds),
            Tab::Profiler => tab_profiler::handle_key(self, key, &mut cmds),
            Tab::UPipe => super::tab_pipeline::handle_key(self, key, &mut cmds),
        };
        if consumed {
            self.invalidate_for_target_commands(&cmds);
            return cmds;
        }

        match key.code {
            KeyCode::Char(' ') => {
                self.paused = !self.paused;
                cmds.push(WorkerCommand::SetPaused(self.paused));
            }
            KeyCode::Char('j') | KeyCode::Down => {
                self.selected_row = self.selected_row.saturating_add(1);
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.selected_row = self.selected_row.saturating_sub(1);
            }
            _ => {}
        }

        cmds
    }

    /// Computes the exact body rectangle matching `ui::draw_ui`.
    fn body_rect(&self, area: Rect) -> Rect {
        if area.height < 3 {
            return Rect::default();
        }
        let mut y = area.y + 2;
        let mut h = area.height - 3;
        if self.status_banner().is_some() && h > 0 {
            y += 1;
            h -= 1;
        }
        if self.ccx_open && h >= 6 {
            let ccx_h = super::chrome::ccx_strip_height(self).min(h.saturating_sub(3));
            let skip = ccx_h.saturating_add(1).min(h);
            y += skip;
            h -= skip;
        }
        Rect::new(area.x, y, area.width, h)
    }

    /// Pure mouse click & scroll handler returning any background worker commands to dispatch.
    pub fn handle_mouse(&mut self, mouse: MouseEvent, area: Rect) -> Vec<WorkerCommand> {
        let mut cmds = Vec::new();
        if area.width == 0 || area.height < 3 {
            return cmds;
        }

        match mouse.kind {
            MouseEventKind::ScrollUp => {
                return self.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
            }
            MouseEventKind::ScrollDown => {
                return self.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
            }
            MouseEventKind::Down(MouseButton::Left) => {}
            _ => return cmds,
        }

        let col = mouse.column;
        let row = mouse.row;
        let now = Instant::now();
        let double_click = self.last_click.is_some_and(|(prev_t, prev_c, prev_r)| {
            prev_r == row
                && prev_c.abs_diff(col) <= 3
                && now.saturating_duration_since(prev_t) <= Duration::from_millis(400)
        });
        self.last_click = Some((now, col, row));

        // 1. Active modal intercepts mouse clicks first.
        if self.open_modal.is_some() {
            if modals::handle_mouse(self, col, row, double_click, area, &mut cmds) {
                self.invalidate_for_target_commands(&cmds);
                self.invalidate_for_sampling_commands(&cmds);
            }
            return cmds;
        }

        // 2. Top chrome line 1: target / pack plan / baseline / LIVE-PAUSED toggle.
        if row == area.y {
            let rel_x = col.saturating_sub(area.x) as usize;
            let width = usize::from(area.width);
            if rel_x + 12 >= width {
                return self.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
            }
            // Compute exact X spans matching `chrome::render_top_line_1`.
            let target_len = match &self.target {
                TargetState::Waiting { name } => format!("WAITING: {name}").chars().count(),
                TargetState::Attached { pid, name } => {
                    name.chars().count() + format!(" ({pid})").chars().count()
                }
                TargetState::SystemWide => "SYSTEM-WIDE".len(),
            };
            let scope_badge_len = self
                .core_scope
                .short_badge()
                .map_or(0, |b| format!(" [{b}]").chars().count());
            let target_start = " zen2top │ ".chars().count();
            let target_end = target_start + target_len;
            let scope_end = target_end + scope_badge_len;
            let plan_start = scope_end + 3;
            let plan_label =
                super::chrome::format_plan_top_bar_label(self.pack_plan.as_ref(), self.no_pmu);
            let plan_end = plan_start + plan_label.chars().count();
            if (target_start..=target_end).contains(&rel_x) {
                self.open_process_picker(&mut cmds);
                return cmds;
            }
            if scope_badge_len > 0 && (target_end + 1..=scope_end).contains(&rel_x) {
                self.ccx_open = !self.ccx_open;
                return cmds;
            }
            if (plan_start..=plan_end).contains(&rel_x) {
                self.open_modal = Some(ModalKind::PackPicker);
                self.selected_row = 0;
                return cmds;
            }
            if rel_x > plan_end + 10 {
                self.open_modal = Some(ModalKind::Baseline);
                self.baseline_path_input = None;
                self.baseline_note_editing = false;
                return cmds;
            }
            return cmds;
        }

        // 3. Top chrome line 2: use the same layout as the renderer for hit testing.
        if row == area.y + 1 {
            let rel_x = col.saturating_sub(area.x) as usize;
            if let Some(tab) = super::chrome::tab_at_column(self, area.width, rel_x) {
                self.navigate_tab(tab, &mut cmds);
                return cmds;
            }
            if super::chrome::interval_at_column(self, area.width, rel_x) {
                self.open_interval_picker();
                return cmds;
            }
            return cmds;
        }

        // 4. CCX / SMT Core Selector strip clicks (when toggled ON with 'c').
        if self.ccx_open {
            let mut ccx_y = area.y + 2;
            let mut avail_h = area.height.saturating_sub(3);
            if self.status_banner().is_some() && avail_h > 0 {
                ccx_y += 1;
                avail_h -= 1;
            }
            if avail_h >= 6 {
                let ccx_h = super::chrome::ccx_strip_height(self).min(avail_h.saturating_sub(3));
                let ccx_rect = Rect::new(area.x, ccx_y, area.width, ccx_h);
                if row >= ccx_rect.y && row < ccx_rect.y + ccx_rect.height {
                    if let Some(target_scope) =
                        super::chrome::hit_test_ccx_strip(col, row, ccx_rect, self)
                    {
                        cmds.push(self.toggle_core_scope(target_scope));
                    }
                    return cmds;
                }
            }
        }

        // 5. Bottom chrome line: primary buttons on left + context hints on right.
        if row == area.y + area.height - 1 {
            let rel_x = col.saturating_sub(area.x) as usize;
            let mut cursor = 1usize;
            for (idx, (key, label)) in super::chrome::primary_bottom_items(self.active_tab)
                .iter()
                .enumerate()
            {
                if idx > 0 {
                    cursor += 2;
                }
                let len = key.chars().count() + 1 + label.chars().count();
                if rel_x >= cursor && rel_x < cursor + len {
                    let ch = match *key {
                        "1-8" => {
                            self.navigate_tab(self.active_tab.next(), &mut cmds);
                            return cmds;
                        }
                        "Space" => ' ',
                        other => other.chars().next().unwrap_or('q'),
                    };
                    return self.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
                }
                cursor += len;
            }

            // Right-side context hint clicks.
            let hint = super::chrome::bottom_hint(self);
            let hint_len = hint.chars().count() + 1;
            let hint_start = usize::from(area.width).saturating_sub(hint_len);
            if rel_x >= hint_start {
                let offset = rel_x - hint_start;
                let mut pos = 0usize;
                for segment in hint.split(" │ ") {
                    let seg_len = segment.chars().count();
                    if offset >= pos && offset <= pos + seg_len {
                        let key_code =
                            if segment.contains("Toggle VA/JIT") || segment.contains("+CPI") {
                                Some(KeyCode::Char('v'))
                            } else if segment.contains("Pause") {
                                Some(KeyCode::Char(' '))
                            } else if segment.contains("Detach") {
                                Some(KeyCode::Char('d'))
                            } else if segment.contains("Fast Preset") {
                                Some(KeyCode::Char('M'))
                            } else if segment.contains("Toggle DLL") {
                                Some(KeyCode::Enter)
                            } else if segment.contains("Master IFEO") {
                                Some(KeyCode::Char('U'))
                            } else if segment.contains("Sort") || segment.contains("Sources") {
                                Some(KeyCode::Char('s'))
                            } else if segment.contains("Jump") || segment.contains("Enter Detail") {
                                Some(KeyCode::Enter)
                            } else if segment.contains("2 uPipe") {
                                Some(KeyCode::Char('2'))
                            } else if segment.contains("Esc Back") {
                                Some(KeyCode::Esc)
                            } else if segment.contains("Affinity") {
                                Some(KeyCode::Char('a'))
                            } else if segment.contains("Revert") {
                                Some(KeyCode::Char('R'))
                            } else {
                                None
                            };
                        if let Some(code) = key_code {
                            return self.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
                        }
                        break;
                    }
                    pos += seg_len + 3;
                }
            }
            return cmds;
        }

        // 5. Status banner click (Unlock PMCs / Cancel).
        if self.status_banner().is_some() && row == area.y + 2 {
            if self.contention.is_some() {
                return self.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE));
            }
            return self.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        }

        // 6. Tab body interactive regions (lists, inline buttons, double-click actions).
        let body = self.body_rect(area);
        if row < body.y || row >= body.y.saturating_add(body.height) {
            return cmds;
        }
        let body_y = usize::from(row - body.y);
        let body_x = usize::from(col.saturating_sub(body.x));

        match self.active_tab {
            Tab::UPipe => {
                if super::tab_pipeline::select_at(self, body, row) && double_click {
                    return self.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
                }
            }
            Tab::Tlb => {
                // Top charts occupy ~36% of body height (min 6) + 1 rule line.
                let chart_h = if body.height >= 16 {
                    ((usize::from(body.height) * 36) / 100).clamp(6, 11)
                } else if body.height >= 10 {
                    5usize
                } else {
                    2usize
                };
                let lower_start = if chart_h > 0 { chart_h + 1 } else { 0 };
                if body_y >= lower_start {
                    let rel_y = body_y - lower_start;
                    // Line 0 of lower pane has right-aligned `[Sort: ...]` and `[Toggle Master (U)]`.
                    if rel_y == 0 {
                        let w = usize::from(body.width);
                        if body_x + 20 >= w {
                            return self
                                .handle_key(KeyEvent::new(KeyCode::Char('U'), KeyModifiers::NONE));
                        }
                        if body_x + 36 >= w {
                            return self
                                .handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE));
                        }
                    }
                    // Header lines above module rows: summary (2 or 3) + divider (1) + table header (1).
                    let has_jit = self.snapshot.win32_etw.va_map.jit_4k_mib >= 1.0;
                    let table_rows_start = if has_jit { 5usize } else { 4usize };
                    if rel_y >= table_rows_start {
                        let row_in_view = rel_y - table_rows_start;
                        let visible_h = usize::from(body.height)
                            .saturating_sub(lower_start + table_rows_start)
                            .max(1);
                        let scroll = self
                            .ifeo
                            .selected_index()
                            .saturating_sub(visible_h.saturating_sub(1));
                        let idx = scroll + row_in_view;
                        if idx < self.ifeo.module_count() {
                            self.ifeo.select_index(idx);
                            if double_click {
                                return self
                                    .handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
                            }
                        }
                    }
                }
            }
            Tab::Memory => {
                if !self.target.is_attached() {
                    // Detached inline process picker: header at lines 0..5, rows start at line 5.
                    if body_y >= 5 {
                        let row_in_view = body_y - 5;
                        let query = self.filter_text.trim().to_lowercase();
                        let mut filtered: Vec<_> = self
                            .processes
                            .iter()
                            .filter(|p| {
                                query.is_empty()
                                    || p.name.to_lowercase().contains(&query)
                                    || p.pid.to_string().contains(&query)
                            })
                            .collect();
                        filtered.sort_by_key(|p| {
                            let m = match self.process_sort {
                                ProcessSort::Cpu => p.cpu_basis_points.map(u64::from),
                                ProcessSort::WorkingSet => p.working_set_bytes,
                                ProcessSort::Name => None,
                            };
                            (std::cmp::Reverse(m), p.name.to_lowercase(), p.pid)
                        });
                        if let Some(entry) = filtered.get(row_in_view) {
                            self.process_selected = Some(entry.identity());
                            if double_click {
                                return self
                                    .handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
                            }
                        }
                    } else if body_y == 2 {
                        return self
                            .handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE));
                    }
                } else {
                    // Attached Memory tab: clicking the Layer / Mimalloc header row toggles VA Map (`v`).
                    let top_h = if body.height >= 16 {
                        ((usize::from(body.height) * 38) / 100).clamp(9, 12)
                    } else {
                        0usize
                    };
                    if top_h > 0 && body_y == top_h + 1 {
                        let w = usize::from(body.width);
                        let half = w / 2;
                        let hit_left_pill = body_x + 16 >= half && body_x <= half;
                        let hit_right_pill = body_x + 22 >= w;
                        if hit_left_pill || hit_right_pill {
                            return self
                                .handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE));
                        }
                    }
                }
            }
            Tab::Advisor => {
                // Header + divider + column header occupy lines 0..3; findings start at line 3.
                if body_y >= 3 {
                    let idx = body_y - 3;
                    let count = self.snapshot.advisor.findings.len();
                    if idx < count {
                        self.selected_row = idx;
                        if double_click {
                            return self
                                .handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
                        }
                    }
                }
            }
            #[cfg(windows)]
            Tab::Threads => {
                // Header + divider + column header occupy lines 0..3; threads start at line 3.
                if body_y >= 3 {
                    let row_in_view = body_y - 3;
                    let total = self.snapshot.thread_view.rows.len();
                    if row_in_view < total {
                        self.selected_row = row_in_view;
                        if double_click {
                            return self
                                .handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
                        }
                    }
                } else if body_y == 0 && body_x + 25 >= usize::from(body.width) {
                    return self.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE));
                }
            }
            _ => {}
        }

        cmds
    }
}

fn cycle_scope_choice(
    choices: &[CoreScopeFilter],
    current: CoreScopeFilter,
    forward: bool,
) -> CoreScopeFilter {
    let idx = choices.iter().position(|&c| c == current);
    let next = match (idx, forward) {
        (Some(i), true) => (i + 1) % choices.len(),
        (Some(i), false) => (i + choices.len() - 1) % choices.len(),
        (None, true) => 1 % choices.len(),
        (None, false) => choices.len() - 1,
    };
    choices[next]
}
