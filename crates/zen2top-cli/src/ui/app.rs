//! Shared TUI application state, live snapshot container, and keyboard dispatcher.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use zen2top_platform::{
    allocator::AllocatorReport,
    core::{
        baseline::{BaselineDiff, BaselineSnapshot, DerivedBaselineRates, RawCumulativeCounters},
        config::Zen2Config,
        csv_parser::CoreCounters,
        diagnostics::{DiagnosticReport, Severity},
        metrics::{CcxSummary, CoreMetrics, MetricHistory, SmtPair},
        packs::{pack_core_pmcs, MetricPack, PackPlan, PresetId},
    },
    headless::Win32EtwSummary,
    pmu::contention::{EvictionPromptState, PmcContentionReport},
};

use super::{
    modals, tab_advisor, tab_cache, tab_memory, tab_overview, tab_profiler, tab_threads, tab_tlb,
};

/// Default history capacity for Braille trend plots (matches HTML prototype `HISTORY_LEN = 220`).
pub const HISTORY_CAPACITY: usize = 220;

/// Canonical 7-tab positions matching `docs/ARCHITECTURE_RULES.md` §6 and the HTML prototype.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Overview = 1,
    Cache = 2,
    Tlb = 3,
    Memory = 4,
    Advisor = 5,
    Threads = 6,
    Profiler = 7,
}

impl Tab {
    pub const ALL: [Tab; 7] = [
        Self::Overview,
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
        }
    }

    pub const fn from_digit(ch: char) -> Option<Self> {
        match ch {
            '1' => Some(Self::Overview),
            '2' => Some(Self::Cache),
            '3' => Some(Self::Tlb),
            '4' => Some(Self::Memory),
            '5' => Some(Self::Advisor),
            '6' => Some(Self::Threads),
            '7' => Some(Self::Profiler),
            _ => None,
        }
    }

    pub const fn next(self) -> Self {
        match self {
            Self::Overview => Self::Cache,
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
            Self::Cache => Self::Overview,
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
    pub eff_ghz: Option<f64>,
    pub avg_c0_pct: Option<f64>,
    pub core_counters: CoreCounters,
    pub core_metrics: CoreMetrics,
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
}

/// Commands dispatched from the UI thread to the background telemetry worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerCommand {
    SetPaused(bool),
    SetInterval(u64),
    ApplyPacks {
        packs: Vec<MetricPack>,
        no_pmu: bool,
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
    StatusNotice(String),
}

/// Launch parameters assembled from CLI flags before entering the TUI.
#[derive(Debug, Clone)]
pub struct AppInit {
    pub config: Zen2Config,
    pub enabled_packs: Vec<MetricPack>,
    pub no_pmu: bool,
    pub interval_sec: u64,
    pub target: TargetState,
    pub logical_cpus: Option<usize>,
    pub active_baseline: Option<BaselineSnapshot>,
}

/// Shared TUI state consumed by `chrome`, all 7 `tab_*` modules, and `modals`.
#[derive(Debug, Clone)]
pub struct App {
    pub active_tab: Tab,
    pub open_modal: Option<ModalKind>,
    /// Global CCX0/CCX1 + per-core SMT sibling strip visibility (default OFF per AG-06).
    pub ccx_open: bool,
    pub paused: bool,
    pub should_quit: bool,
    pub no_pmu: bool,
    pub interval_sec: u64,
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
    pub snapshot: LiveSnapshot,
    pub history: MetricHistory,
    pub processes: Vec<ProcessEntry>,
    pub processes_ready: bool,
    pub process_sort: ProcessSort,
    pub process_selected: Option<(u32, Option<u64>)>,
    pub process_filter_active: bool,
    pub status_message: Option<String>,
    pub selected_row: usize,
    pub filter_text: String,
    pub help_tab: u8,
    pub help_scroll: usize,
    pub mem_show_va_map: bool,
    pub thread_sort: ThreadSort,
}

impl App {
    pub fn new(init: AppInit) -> Self {
        let pack_plan = if init.no_pmu {
            None
        } else {
            pack_core_pmcs(&init.enabled_packs).ok()
        };
        Self {
            active_tab: Tab::Overview,
            open_modal: None,
            ccx_open: false,
            paused: false,
            should_quit: false,
            no_pmu: init.no_pmu,
            interval_sec: init.interval_sec,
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
            snapshot: LiveSnapshot::default(),
            history: MetricHistory::new(HISTORY_CAPACITY),
            processes: Vec::new(),
            processes_ready: false,
            process_sort: ProcessSort::default(),
            process_selected: None,
            process_filter_active: false,
            status_message: None,
            selected_row: 0,
            filter_text: String::new(),
            help_tab: 1,
            help_scroll: 0,
            mem_show_va_map: false,
            thread_sort: ThreadSort::default(),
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
        self.pack_plan = Some(preset.plan());
        self.status_message = Some(format!("Switched preset: {}", preset.display_name()));
        WorkerCommand::ApplyPacks {
            packs: self.enabled_packs.clone(),
            no_pmu: false,
        }
    }

    /// Cycles the sampling interval through 1s -> 2s -> 5s -> 1s.
    pub fn cycle_interval(&mut self) -> WorkerCommand {
        self.interval_sec = match self.interval_sec {
            1 => 2,
            2 => 5,
            _ => 1,
        };
        self.status_message = Some(format!("Sampling interval: {}s", self.interval_sec));
        WorkerCommand::SetInterval(self.interval_sec)
    }

    /// Toggles `--no-pmu` Win32-only diagnostics mode.
    pub fn toggle_no_pmu(&mut self) -> WorkerCommand {
        self.no_pmu = !self.no_pmu;
        self.pack_plan = if self.no_pmu {
            None
        } else {
            pack_core_pmcs(&self.enabled_packs).ok()
        };
        self.status_message = Some(if self.no_pmu {
            "Switched to No-PMU (Win32-only) mode".to_string()
        } else {
            "Hardware PMU collection enabled".to_string()
        });
        WorkerCommand::ApplyPacks {
            packs: self.enabled_packs.clone(),
            no_pmu: self.no_pmu,
        }
    }

    /// Applies an asynchronous event from the background telemetry worker.
    pub fn apply_worker_event(&mut self, event: WorkerEvent) {
        match event {
            WorkerEvent::Snapshot(snap) => {
                if !self.target_transition_pending && self.sampling_changes_pending == 0 {
                    if !snap.pmu_held {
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
                    if let Some(mask) = snap.observed_affinity_mask {
                        self.affinity_mask = Some(mask);
                    }
                    self.snapshot = *snap;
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
            WorkerEvent::StatusNotice(msg) => {
                self.status_message = Some(msg);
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
        self.selected_row = 0;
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

        // Inline filter text entry on Tab 4 intercepts typing before global single-key hotkeys.
        if self.active_tab == Tab::Memory
            && !self.target.is_attached()
            && self.process_filter_active
            && tab_memory::handle_key(self, key, &mut cmds)
        {
            self.invalidate_for_target_commands(&cmds);
            return cmds;
        }

        // Global navigation and primary chrome hotkeys (docs/ARCHITECTURE_RULES.md §6).
        match key.code {
            KeyCode::Char('q') => {
                self.should_quit = true;
                cmds.push(WorkerCommand::Shutdown);
                return cmds;
            }
            KeyCode::Char(ch @ '1'..='7') => {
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
            KeyCode::Char('c') => {
                self.ccx_open = !self.ccx_open;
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
                self.status_message = Some("Detached -> SYSTEM-WIDE".to_string());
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
        // Tab 3 (IFEO Space toggle) or Tab 5 (Enter jump) can override cleanly in #90-#93.
        let consumed = match self.active_tab {
            Tab::Overview => tab_overview::handle_key(self, key, &mut cmds),
            Tab::Cache => tab_cache::handle_key(self, key, &mut cmds),
            Tab::Tlb => tab_tlb::handle_key(self, key, &mut cmds),
            Tab::Memory => tab_memory::handle_key(self, key, &mut cmds),
            Tab::Advisor => tab_advisor::handle_key(self, key, &mut cmds),
            Tab::Threads => tab_threads::handle_key(self, key, &mut cmds),
            Tab::Profiler => tab_profiler::handle_key(self, key, &mut cmds),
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
}
