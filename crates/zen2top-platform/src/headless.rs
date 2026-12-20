//! Full `schema_version: 1` headless capture pipeline (`--no-pmu` and mock PMU backends).

use crate::core::csv_parser::checked_ratio as ratio;
use crate::core::{baseline::*, config::*, csv_parser::*, diagnostics::*, metrics::*, packs::*, *};
use crate::{allocator::*, pmu::contention::*, pmu::*, symbols::*};
use anyhow::Context;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TargetSummary {
    pub pid: Option<u32>,
    pub name: Option<String>,
    pub exited_early: bool,
    pub affinity_mask: Option<u64>,
    pub allocator_detected: Option<String>,
    pub allocator_detection_method: Option<String>,
    pub rminject_eligibility: Option<RminjectEligibility>,
    pub has_lock_memory_privilege: bool,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CaptureSummary {
    /// Metrics supported by observations across the measured window, including observed zeros.
    pub available_metrics: Vec<MetricName>,
    /// Sum of accepted core sample intervals, excluding gaps.
    pub measurement_elapsed_sec: f64,
    pub ipc: f64,
    pub actual_cpi: f64,
    pub retiring_pct: f64,
    pub retiring_exact: bool,
    pub inst_per_sec: f64,
    pub cyc_per_sec: f64,
    pub eff_ghz: f64,
    pub avg_c0_pct: f64,
    /// Unavailable L3 observations are null, not measured zeroes.
    pub l3_hit_pct: Option<f64>,
    pub l3_lat_cyc: Option<f64>,
    pub l3_lat_ns: Option<f64>,
    pub cpi_stack: CpiStack,
    /// Observed pipeline proxies, not an exclusive top-down slot decomposition.
    pub pipeline_stalls: PipelineStalls,
    pub backend_queues6: BackendQueues6,
    pub ccx_summary: Vec<CcxSummary>,
    pub smt_pairs: Vec<SmtPair>,
    pub raw_cumulative_counters: RawCumulativeCounters,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct VaMapBreakdown {
    pub private_rw_2m_mib: f64,
    pub private_rw_4k_mib: f64,
    pub jit_2m_mib: f64,
    pub jit_4k_mib: f64,
    pub mapped_2m_mib: f64,
    pub mapped_4k_mib: f64,
    pub image_2m_mib: f64,
    pub image_4k_mib: f64,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PresentEtwSummary {
    pub fps: f64,
    pub frametime_avg_ms: f64,
    pub frametime_p50_ms: f64,
    pub frametime_p95_ms: f64,
    pub frametime_p99_ms: f64,
    pub frametime_p999_ms: f64,
    pub fps_1pct_low: f64,
    pub fps_01pct_low: f64,
    pub flip_mode: String,
    pub composed_flip_pct: Option<f64>,
    pub spike_correlations: Vec<(u64, f64, String)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub degraded_reason: Option<String>,
}

impl PresentEtwSummary {
    /// Constructs a degraded, zero-data summary reporting why Present ETW is unavailable.
    pub fn degraded(reason: impl Into<String>) -> Self {
        Self {
            degraded_reason: Some(reason.into()),
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Win32EtwSummary {
    /// Names of measured OS metrics, including measured zero values.
    pub available_metrics: Vec<MetricName>,
    /// Identity-bearing CPU measurements covering the same capture window.
    pub cpu_topology: Vec<DiagnosticCpu>,
    /// Host-wide logical CPU count from an observed OS topology.
    pub logical_cpus: Option<usize>,
    pub gpu_3d_pct: Option<f64>,
    pub cpu_usr_pct: f64,
    pub cpu_sys_pct: f64,
    pub commit_pct: f64,
    pub max_hot_core_dpc_irq_pct: f64,
    pub hard_page_faults_per_sec: f64,
    pub soft_page_faults_per_sec: f64,
    pub free_ram_pct: f64,
    pub disk_read_mb_s: f64,
    pub disk_read_iops: f64,
    pub disk_write_mb_s: f64,
    pub disk_write_iops: f64,
    pub ctx_sw_per_sec: f64,
    pub sync_wait_pct: f64,
    pub top_wait_reason: String,
    pub composed_flip_pct: Option<f64>,
    /// Measured total huge-page working set, distinct from private-RW huge reservations.
    pub target_huge_mib: Option<f64>,
    pub target_ws_mib: Option<f64>,
    pub target_private_ws_mib: Option<f64>,
    pub target_shared_ws_mib: Option<f64>,
    pub target_commit_mib: Option<f64>,
    pub target_peak_commit_mib: Option<f64>,
    pub target_page_faults_total: Option<u64>,
    pub target_user_sec: Option<f64>,
    pub target_sys_sec: Option<f64>,
    pub target_elapsed_sec: Option<f64>,
    pub priority_class: String,
    pub ecoqos_active: Option<bool>,
    pub noisy_neighbors: Vec<(String, u32, f64)>,
    pub va_map: VaMapBreakdown,
    pub present_etw: PresentEtwSummary,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ProfilerFunctionEntry {
    pub module: String,
    pub name: String,
    pub tier: SymbolTier,
    pub self_pct: f64,
    pub samples: u64,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct OffCpuWaitEntry {
    pub module: String,
    pub name: String,
    pub blocked_ms: f64,
    pub wakes: u64,
    pub top_waker: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ProfilerSummary {
    pub on_cpu_top: Vec<ProfilerFunctionEntry>,
    pub off_cpu_top: Vec<OffCpuWaitEntry>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RawProfilerSample {
    pub module: String,
    pub rva: u32,
    pub weight: u64,
    pub blocked_ms: Option<f64>,
    pub waker: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CaptureMeta {
    pub schema_version: u32,
    pub zen2top_version: String,
    pub timestamp_utc: String,
    pub calibrated: bool,
    pub preset: String,
    pub enabled_packs: Vec<MetricPack>,
    pub core_pmc_slots: u8,
    pub mux_groups: u8,
    /// Legacy whole-second interval (nominal 1 for subsecond sampling).
    pub interval_sec: u64,
    /// Exact requested sampling interval in milliseconds.
    pub interval_ms: u64,
    pub elapsed_sec: f64,
    pub sample_count: u64,
    pub evidence_gate_passed: bool,
    pub evidence_gate_reason: String,
    pub no_pmu: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub baseline_status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profiler_status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pmc_contention: Option<PmcContentionReport>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct HeadlessCaptureReport {
    pub meta: CaptureMeta,
    pub target: TargetSummary,
    pub summary: CaptureSummary,
    pub win32_etw: Win32EtwSummary,
    pub advisor: DiagnosticReport,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub baseline_diff: Option<BaselineDiff>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profiler: Option<ProfilerSummary>,
}

#[derive(Debug, Clone, Default)]
pub struct CaptureRequest {
    pub config: Zen2Config,
    pub preset: String,
    pub packs: Option<Vec<MetricPack>>,
    pub interval_sec: Option<u64>,
    pub interval_ms: Option<u64>,
    pub duration_sec: u64,
    pub no_pmu: bool,
    pub target_pid: Option<u32>,
    pub target_name: Option<String>,
    pub target_missing_or_exited: bool,
    pub target_exited_early: bool,
    pub affinity_mask: Option<u64>,
    /// Explicit discovered/fixture topology; never infer from processor numbering.
    pub topology: Option<CcxTopology>,
    /// CPUID display family (e.g. `0x17` for Zen 1/2), used to omit silicon-absent events.
    pub cpu_family: Option<u32>,
    pub smt_pairs: Vec<(usize, usize)>,
    pub timestamp_utc: String,
    pub include_profiler: bool,
    pub baseline: Option<BaselineSnapshot>,
    pub contention: Option<PmcContentionReport>,
    pub win32_etw: Win32EtwSummary,
    pub win32_sample_count: u64,
    /// Start and exclusive end in milliseconds, in the same clock domain as PMU sample ends.
    pub win32_window_ms: Option<(u64, u64)>,
    pub avg_c0_override_pct: Option<f64>,
    pub allocator_obs: Option<AllocatorObservation>,
    pub profiler_samples: Vec<RawProfilerSample>,
    pub profiler_summary: Option<ProfilerSummary>,
    pub profiler_degraded_reason: Option<String>,
}

impl CaptureRequest {
    /// Applies a live ETW [`crate::etw::ProfilerSnapshot`] into this headless request,
    /// preserving honest degraded status when ETW profiling could not run (`AG-01`).
    pub fn apply_profiler_snapshot(&mut self, snapshot: &crate::etw::ProfilerSnapshot) {
        if !snapshot.summary.on_cpu_top.is_empty() || !snapshot.summary.off_cpu_top.is_empty() {
            self.profiler_summary = Some(snapshot.summary.clone());
            self.profiler_degraded_reason = snapshot.on_cpu_degraded_reason.clone();
        } else if let Some(reason) = snapshot
            .status
            .degraded_reason()
            .or(snapshot.on_cpu_degraded_reason.as_deref())
        {
            self.profiler_summary = None;
            self.profiler_degraded_reason = Some(reason.to_owned());
        }
    }
    fn effective_interval_ms(&self) -> anyhow::Result<u64> {
        anyhow::ensure!(
            self.interval_ms.is_none() || self.interval_sec.is_none(),
            "--interval-ms conflicts with --interval"
        );
        if let Some(ms) = self.interval_ms {
            anyhow::ensure!(
                SUPPORTED_SAMPLING_INTERVALS_MS.contains(&ms),
                "bad --interval-ms {ms}"
            );
            return Ok(ms);
        }
        let seconds = self.interval_sec.unwrap_or(1);
        anyhow::ensure!(matches!(seconds, 1 | 2 | 5), "bad --interval {seconds}");
        Ok(seconds * 1000)
    }
}

#[derive(Default)]
struct CaptureWindow {
    summary: CaptureSummary,
    sample_count: u64,
    elapsed_sec: f64,
    cpu_topology: Vec<DiagnosticCpu>,
    complete_topology: bool,
    ccx_latency: Vec<DiagnosticCcxLatency>,
    window_ms: Option<(u64, u64)>,
}
type CollectPmu = fn(&PackPlan) -> anyhow::Result<CaptureWindow>;
type CaptureResult = anyhow::Result<(HeadlessExitCode, HeadlessCaptureReport)>;

pub fn run_no_pmu_capture(req: &CaptureRequest) -> CaptureResult {
    run_no_pmu_capture_with_symbols(req, None)
}

pub fn run_no_pmu_capture_with_symbols(
    req: &CaptureRequest,
    symbols: Option<&dyn SymbolResolver>,
) -> CaptureResult {
    run_inner(req, None::<CollectPmu>, None, symbols)
}

pub fn run_headless_capture<B: PmuBackend>(
    req: &CaptureRequest,
    c: Option<&mut PmuCoordinator<B>>,
    a: Option<&dyn AllocatorInspector>,
    s: Option<&dyn SymbolResolver>,
) -> CaptureResult {
    let f = c.map(|c| move |p: &PackPlan| collect_pmu(req, p, c));
    run_inner(req, f, a, s)
}

fn run_inner<F: FnOnce(&PackPlan) -> anyhow::Result<CaptureWindow>>(
    req: &CaptureRequest,
    col: Option<F>,
    alloc: Option<&dyn AllocatorInspector>,
    syms: Option<&dyn SymbolResolver>,
) -> CaptureResult {
    use HeadlessExitCode::*;
    let interval_ms = req.effective_interval_ms()?;
    let packs = req.config.resolve_default_packs(
        (!req.preset.is_empty()).then_some(req.preset.as_str()),
        req.packs.as_deref(),
    )?;
    let plan = pack_core_pmcs_for_family(&packs, req.cpu_family)?;
    let observation = req.allocator_obs.as_ref();
    let inspector = alloc.unwrap_or(&Layer1AllocatorInspector);
    let allocator_report = observation.map(|o| inspector.inspect(o)).transpose()?;
    let target = TargetSummary {
        pid: req.target_pid,
        name: req.target_name.clone(),
        exited_early: req.target_exited_early || req.target_missing_or_exited,
        affinity_mask: req.affinity_mask,
        allocator_detected: allocator_report.as_ref().map(|r| r.label.clone()),
        allocator_detection_method: allocator_report
            .as_ref()
            .map(|r| r.detection_method.clone()),
        rminject_eligibility: allocator_report
            .as_ref()
            .map(|r| r.rminject_eligibility.clone()),
        has_lock_memory_privilege: observation.is_some_and(|o| o.has_lock_memory_privilege),
    };
    let (mut code, mut window, mut abort_reason, mut pmc_contention) =
        (Ok, CaptureWindow::default(), None, None);
    let contention = req.contention.as_ref();
    let contention = contention.filter(|x| !req.no_pmu && x.detected);
    if req.target_missing_or_exited {
        (code, abort_reason) = (TargetUnavailable, Some("target_unavailable"));
    } else if let Some(c) = contention {
        let (exit_code, r) = EvictionPromptState::new(c.clone()).resolve_headless();
        (code, abort_reason, pmc_contention) = (exit_code, Some("pmc_contention"), Some(r));
    } else if req.no_pmu {
        let duration_ms = req
            .duration_sec
            .checked_mul(1000)
            .context("capture duration overflows milliseconds")?;
        anyhow::ensure!(
            req.win32_sample_count <= duration_ms / interval_ms,
            "OS sample window exceeds requested capture duration"
        );
        let n = req.win32_sample_count;
        let window_ms = req.win32_window_ms;
        anyhow::ensure!(
            n == 0
                || window_ms.is_some_and(|(start, end)| {
                    end.checked_sub(start) == n.checked_mul(interval_ms)
                }),
            "OS sample count requires matching observed timestamp window"
        );
        let mut s = CaptureSummary::default();
        let c0_from_topology = valid_os_topology(req).then(|| {
            let cpus = &req.win32_etw.cpu_topology;
            cpus.iter().map(|cpu| cpu.c0_pct).sum::<f64>() / cpus.len() as f64
        });
        if let Some(c0) = req
            .avg_c0_override_pct
            .or(c0_from_topology)
            .filter(|v| n > 0 && (0.0..=100.0).contains(v))
        {
            s.avg_c0_pct = c0;
            s.available_metrics.push("avg_c0_pct".into());
        }
        let elapsed_sec = (n * interval_ms) as f64 / 1000.0;
        window = CaptureWindow {
            summary: s,
            sample_count: n,
            elapsed_sec,
            window_ms,
            ..Default::default()
        };
    } else {
        window =
            col.context("Live PMU collection requires --no-pmu or a mock PmuCoordinator.")?(&plan)?;
    }
    let include_profiler = abort_reason.is_none() && req.include_profiler;
    let profiler = if include_profiler {
        if let Some(summary) = req
            .profiler_summary
            .clone()
            .filter(|p| !p.on_cpu_top.is_empty() || !p.off_cpu_top.is_empty())
        {
            Some(summary)
        } else {
            let default_resolver = {
                let mut r = TieredSymbolResolver::new();
                #[cfg(windows)]
                if syms.is_none() && !req.profiler_samples.is_empty() {
                    if let Some(pid) = req.target_pid {
                        let _ = r.populate_from_pid(pid, &SymbolLoadOptions::default());
                    }
                }
                r
            };
            let resolver = syms.unwrap_or(&default_resolver);
            Some(build_profiler(&req.profiler_samples, resolver)?)
                .filter(|p| !p.on_cpu_top.is_empty() || !p.off_cpu_top.is_empty())
        }
    } else {
        None
    };
    let profiler_status = req.include_profiler.then(|| {
        if profiler.is_some() {
            if let Some(reason) = req
                .profiler_degraded_reason
                .as_deref()
                .filter(|r| !r.is_empty())
            {
                format!("measured_partial: {reason}")
            } else {
                "measured".to_owned()
            }
        } else if abort_reason.is_some() {
            "capture_aborted".to_owned()
        } else if let Some(reason) = req
            .profiler_degraded_reason
            .as_deref()
            .filter(|r| !r.is_empty())
        {
            format!("degraded: {reason}")
        } else {
            "unavailable_no_samples".to_owned()
        }
    });
    let CaptureWindow {
        summary,
        sample_count,
        elapsed_sec,
        cpu_topology,
        complete_topology,
        ccx_latency,
        window_ms,
    } = window;
    let win32 = &req.win32_etw;
    let os_window_aligned = os_window_matches(req, interval_ms, window_ms, elapsed_sec)
        && (req.no_pmu || summary.measurement_elapsed_sec == elapsed_sec);
    let timestamp_utc = req.timestamp_utc.clone();
    let baseline_diff = (abort_reason.is_none()
        && !req.no_pmu
        && summary.measurement_elapsed_sec > 0.0)
        .then_some(req.baseline.as_ref())
        .flatten()
        .and_then(|base| {
            let current = BaselineSnapshot {
                name: "current".into(),
                timestamp_utc: timestamp_utc.clone(),
                elapsed_sec: summary.measurement_elapsed_sec,
                sample_count,
                target_name: target.name.clone(),
                affinity_mask: target.affinity_mask,
                enabled_packs: plan.effective_packs.clone(),
                core_pmc_slots: plan.core_slots,
                mux_groups: plan.mux_groups,
                counters: summary.raw_cumulative_counters.clone(),
                ..Default::default()
            };
            (base.is_measured() && current.is_measured()).then(|| compare_baselines(base, &current))
        });
    let advisor = if let Some(m) = abort_reason {
        DiagnosticReport {
            evidence_gate_reason: m.into(),
            verdict_id: "insufficient_data".into(),
            verdict_label: "Insufficient Data".into(),
            ..Default::default()
        }
    } else {
        let counters = &summary.raw_cumulative_counters;
        let r = counters.derived_rates(&plan.effective_packs);
        let image_mib = win32.va_map.image_2m_mib + win32.va_map.image_4k_mib;
        let mut d = DiagnosticInput {
            avg_c0_pct: summary.avg_c0_pct,
            inst_per_sec: summary.inst_per_sec,
            ipc: summary.ipc,
            actual_cpi: summary.actual_cpi,
            retiring_pct: summary.retiring_pct,
            retiring_exact: summary.retiring_exact,
            eff_ghz: summary.eff_ghz,
            l3_hit_pct: summary.l3_hit_pct.unwrap_or_default(),
            l3_lat_ns: summary.l3_lat_ns.unwrap_or_default(),
            l3_lat_cyc: summary.l3_lat_cyc.unwrap_or_default(),
            gpu_3d_pct: os_window_aligned.then_some(win32.gpu_3d_pct).flatten(),
            cpu_usr_pct: win32.cpu_usr_pct,
            cpu_sys_pct: win32.cpu_sys_pct,
            commit_pct: win32.commit_pct,
            hard_page_faults_per_sec: win32.hard_page_faults_per_sec,
            soft_page_faults_per_sec: win32.soft_page_faults_per_sec,
            ctx_sw_per_sec: win32.ctx_sw_per_sec,
            sync_wait_pct: win32.sync_wait_pct,
            ecoqos_active: os_window_aligned.then_some(win32.ecoqos_active).flatten(),
            disk_read_mb_s: win32.disk_read_mb_s,
            disk_read_iops: win32.disk_read_iops,
            top_wait_reason: win32.top_wait_reason.clone(),
            composed_flip_pct: os_window_aligned
                .then_some(
                    win32
                        .composed_flip_pct
                        .or(win32.present_etw.composed_flip_pct),
                )
                .flatten(),
            config: req.config.clone(),
            enabled_packs: plan.effective_packs.clone(),
            no_pmu: req.no_pmu,
            mux_groups: plan.mux_groups,
            sample_count,
            tier_cpi: TierCpiSummary::from(&summary.cpi_stack),
            cpu_topology,
            ccx_latency,
            modeled_cpi: summary.cpi_stack.modeled_cpi,
            modeled_cpi_partial: !summary.cpi_stack.modeled_complete,
            ooo_hidden_cpi: summary.cpi_stack.hidden_ooo_mlp,
            avail_phys_pct: win32.free_ram_pct,
            priority_class: win32.priority_class.clone(),
            has_lock_memory_privilege: target.has_lock_memory_privilege,
            target_present: target.pid.is_some() || target.name.is_some(),
            // A name-only target remains unresolved. The Advisor must not
            // treat same-name processes as known competitors without a PID.
            target_pid: target.pid,
            target_name: target.name.clone(),
            target_ws_mib: req.allocator_obs.as_ref().map_or(0.0, |o| o.ws_mib),
            target_huge_mib: win32.target_huge_mib.unwrap_or_default(),
            jit_exec_4k_mib: win32.va_map.jit_4k_mib,
            image_large_2m_pct: if image_mib > 0.0 {
                (win32.va_map.image_2m_mib / image_mib) * 100.0
            } else {
                0.0
            },
            frametime_spikes: win32.present_etw.spike_correlations.len() as u64,
            noisy_neighbors: win32.noisy_neighbors.clone(),
            baseline_diff: baseline_diff.clone(),
            top_on_cpu_fn: profiler
                .as_ref()
                .and_then(|p| p.on_cpu_top.first())
                .map(|f| format!("{} ({:.1}%)", f.name, f.self_pct)),
            top_off_cpu_wait: profiler
                .as_ref()
                .and_then(|p| p.off_cpu_top.first())
                .map(|o| format!("{} ({:.1}ms)", o.name, o.blocked_ms)),
            ..Default::default()
        };
        d.available_metrics = summary.available_metrics.clone();
        // OS fields require explicit measurement provenance. Optional fields carry their
        // own provenance, but only a complete identified topology can justify per-CPU rules.
        for name in win32.available_metrics.iter().filter(|_| os_window_aligned) {
            let diagnostic_name = match name.as_ref() {
                "free_ram_pct" => "avail_phys_pct".into(),
                "image_large_2m_pct" if image_mib > 0.0 => "image_large_2m_pct".into(),
                "hard_page_faults_per_sec"
                | "soft_page_faults_per_sec"
                | "ctx_sw_per_sec"
                | "sync_wait_pct"
                | "disk_read_mb_s"
                | "disk_read_iops"
                | "top_wait_reason"
                | "priority_class"
                | "noisy_neighbors"
                | "jit_exec_4k_mib"
                | "cpu_usr_pct"
                | "cpu_sys_pct"
                | "commit_pct"
                | "frametime_spikes" => name.clone(),
                _ => continue,
            };
            d.available_metrics.push(diagnostic_name);
        }
        if req.no_pmu {
            d.cpu_topology = win32.cpu_topology.clone();
            if os_window_aligned && valid_os_topology(req) {
                d.available_metrics.push("cpu_topology".into());
            }
        } else if complete_topology {
            d.available_metrics.push("cpu_topology".into());
        }
        if let Some(count) = req
            .topology
            .as_ref()
            .map(|topology| topology.cpu_ids().count())
            .filter(|count| *count > 0)
            .or_else(|| {
                os_window_aligned
                    .then_some(win32.logical_cpus)
                    .flatten()
                    .filter(|count| *count > 0)
            })
        {
            d.config.logical_cpus = count;
            d.available_metrics.push("logical_cpus".into());
        }
        if !os_window_aligned {
            for cpu in &mut d.cpu_topology {
                cpu.dpc_pct = None;
                cpu.irq_pct = None;
            }
        }
        if os_window_aligned
            && win32
                .target_huge_mib
                .is_some_and(|v| v.is_finite() && v >= 0.0)
        {
            d.available_metrics.push("target_huge_mib".into());
        }
        if let Some(o) = observation {
            if o.total_ram_gib.is_finite()
                && o.total_ram_gib > 0.0
                && (0.0..=100.0).contains(&o.avail_phys_pct)
                && !d
                    .available_metrics
                    .iter()
                    .any(|name| name == "avail_phys_pct")
            {
                d.avail_phys_pct = o.avail_phys_pct;
                d.available_metrics.push("avail_phys_pct".into());
            }
            // The allocator observation carries no availability for working-set fields;
            // do not assume its default zero is a measured zero.
            if o.ws_mib.is_finite() && o.ws_mib > 0.0 {
                d.available_metrics.push("target_ws_mib".into());
            }
            d.available_metrics.push("has_lock_memory_privilege".into());
        }
        map_pmu_diagnostics(&mut d, &r, counters);
        d.available_metrics.sort();
        d.available_metrics.dedup();
        let measured_sec = if req.no_pmu {
            elapsed_sec
        } else {
            summary.measurement_elapsed_sec
        };
        DiagnosticEngine::evaluate_with_duration(&d, measured_sec, 1000)
    };
    let baseline_status = req.baseline.as_ref().map(|_| {
        if baseline_diff
            .as_ref()
            .is_some_and(|diff| !diff.deltas.is_empty())
        {
            "compared"
        } else if baseline_diff.is_some() {
            "unavailable_incomparable"
        } else if req.no_pmu {
            "unavailable_no_pmu"
        } else if abort_reason.is_some() {
            "capture_aborted"
        } else {
            "unavailable_unmeasured"
        }
        .to_owned()
    });
    let (pass, g) = (advisor.evidence_gate_passed, &advisor.evidence_gate_reason);
    let reason: String = abort_reason
        .unwrap_or(if pass { "passed" } else { g })
        .into();
    let meta = CaptureMeta {
        schema_version: HEADLESS_SCHEMA_VERSION,
        zen2top_version: env!("CARGO_PKG_VERSION").into(),
        timestamp_utc,
        calibrated: req.config.calibrated,
        preset: plan.preset_slug.clone().unwrap_or_else(|| "custom".into()),
        enabled_packs: plan.effective_packs.clone(),
        core_pmc_slots: plan.core_slots,
        mux_groups: plan.mux_groups,
        interval_sec: (interval_ms / 1000).max(1),
        interval_ms,
        elapsed_sec,
        sample_count,
        evidence_gate_passed: pass,
        evidence_gate_reason: reason,
        no_pmu: req.no_pmu,
        baseline_status,
        profiler_status,
        pmc_contention,
    };
    let report = HeadlessCaptureReport {
        meta,
        target,
        summary,
        win32_etw: win32.clone(),
        advisor,
        baseline_diff,
        profiler,
    };
    Result::Ok((code, report))
}

fn counter_total(present: &CounterSet, key: &str, value: f64) -> anyhow::Result<u64> {
    if present.contains(key) {
        checked_raw_count(value).with_context(|| format!("cumulative {key}"))
    } else {
        Ok(0)
    }
}

pub fn map_pmu_diagnostics(
    d: &mut DiagnosticInput,
    r: &DerivedBaselineRates,
    c: &RawCumulativeCounters,
) {
    if d.no_pmu {
        return;
    }
    d.pipeline_stalls = r.pipeline_stalls;
    d.backend_queues6 = r.backend_queues6;
    for (name, value) in [
        ("pipeline.frontend_pct", r.pipeline_stalls.frontend_pct),
        (
            "pipeline.backend_lower_pct",
            r.pipeline_stalls.backend_lower_pct,
        ),
        (
            "pipeline.backend_upper_pct",
            r.pipeline_stalls.backend_upper_pct,
        ),
        ("pipeline.backend_ae_pct", r.pipeline_stalls.backend_ae_pct),
        ("pipeline.backend_af_pct", r.pipeline_stalls.backend_af_pct),
        (
            "pipeline.speculation_ops_pct",
            r.pipeline_stalls.speculation_ops_pct,
        ),
        (
            "pipeline.flush_slots_pct",
            r.pipeline_stalls.flush_slots_pct,
        ),
        (
            "pipeline.undispatched_slots_pct",
            r.pipeline_stalls.undispatched_slots_pct,
        ),
        (
            "backend_queues6.int_misc_pct",
            r.backend_queues6.int_misc_pct,
        ),
        ("backend_queues6.retire_pct", r.backend_queues6.retire_pct),
        ("backend_queues6.alu_pct", r.backend_queues6.alu_pct),
        (
            "backend_queues6.load_queue_pct",
            r.backend_queues6.load_queue_pct,
        ),
        (
            "backend_queues6.store_queue_pct",
            r.backend_queues6.store_queue_pct,
        ),
        (
            "backend_queues6.fp_sched_pct",
            r.backend_queues6.fp_sched_pct,
        ),
        ("backend_queues6.prf_pct", r.backend_queues6.prf_pct),
    ] {
        if value.is_some() {
            d.available_metrics.push(name.into());
        }
    }
    for (name, value, destination) in [
        ("dram_mpki", r.dram_mpki, &mut d.dram_mpki),
        ("dem_dram_mpki", r.dem_dram_mpki, &mut d.dem_dram_mpki),
        ("hwpf_dram_mpki", r.hwpf_dram_mpki, &mut d.hwpf_dram_mpki),
        ("l2_pf_dram_mpki", r.l2_pf_dram_mpki, &mut d.l2_pf_dram_mpki),
        ("l3_hit_mpki", r.l3_hit_mpki, &mut d.l3_hit_mpki),
        ("l2_dc_excl_mpki", r.l2_dc_excl_mpki, &mut d.l2_dc_excl_mpki),
        ("l2_ic_miss_mpki", r.l2_ic_miss_mpki, &mut d.l2_ic_miss_mpki),
        ("l1_ic_miss_mpki", r.l1_ic_miss_mpki, &mut d.l1_ic_miss_mpki),
        (
            "branch_miss_mpki",
            r.branch_miss_mpki,
            &mut d.branch_miss_mpki,
        ),
        ("branch_miss_pct", r.branch_miss_pct, &mut d.branch_miss_pct),
        ("l2_itlb_mpki", r.l2_itlb_mpki, &mut d.l2_itlb_mpki),
        ("l2_dtlb_mpki", r.l2_dtlb_mpki, &mut d.l2_dtlb_mpki),
        (
            "dc_cross_ccx_mpki",
            r.dc_cross_ccx_mpki,
            &mut d.dc_cross_ccx_mpki,
        ),
        (
            "locks_serial_mpki",
            r.locks_serial_mpki,
            &mut d.locks_serial_mpki,
        ),
        ("opcache_hit_pct", r.opcache_hit_pct, &mut d.opcache_hit_pct),
        (
            "stlf_interlock_mpki",
            r.stlf_interlock_mpki,
            &mut d.stlf_interlock_mpki,
        ),
        (
            "misal_access_mpki",
            r.misal_access_mpki,
            &mut d.misal_access_mpki,
        ),
    ] {
        if let Some(value) = value {
            *destination = value;
            d.available_metrics.push(name.into());
        }
    }
    if let Some(hit) = r.opcache_hit_pct {
        d.legacy_decode_pct = 100.0 - hit;
        d.available_metrics.push("legacy_decode_pct".into());
    }
    if c.has_all(&["l3_miss", "inst"]) {
        if let Some(value) = ratio(c.l3_miss as f64 * 1000.0, c.inst as f64) {
            d.l3_miss_mpki = value;
            d.available_metrics.push("l3_miss_mpki".into());
        }
    }
    if let (Some(l1), Some(l2)) = (r.l1_ic_miss_mpki, r.l2_ic_miss_mpki) {
        d.l2_ic_excl_mpki = (l1 - l2).max(0.0);
        d.available_metrics.push("l2_ic_excl_mpki".into());
    }
    if d.has_pack(MetricPack::ItlbFull)
        && c.has_all(&["l1_itlb_hit", "l1_itlb_miss_l2_hit", "l2_itlb_miss"])
    {
        let misses = c.l1_itlb_miss_l2_hit as f64 + c.l2_itlb_miss as f64;
        if let Some(value) = ratio(misses * 100.0, c.l1_itlb_hit as f64 + misses) {
            d.l1_itlb_miss_pct = value;
            d.available_metrics.push("l1_itlb_miss_pct".into());
        }
    }
    if d.has_pack(MetricPack::ExactRetiring) && c.has_all(&["ret_uops", "inst"]) {
        if let Some(value) = ratio(c.ret_uops as f64, c.inst as f64) {
            d.ret_uops_per_inst = value;
            d.available_metrics.push("ret_uops_per_inst".into());
        }
    }
}

fn finish_l3(row: &mut CcxL3Row, ghz: Option<f64>) {
    let hit = (row.has("l3_access") && row.has("l3_miss") && row.l3_miss <= row.l3_access)
        .then(|| {
            ratio(
                (row.l3_access - row.l3_miss).max(0.0) * 100.0,
                row.l3_access,
            )
        })
        .flatten();
    let cyc = (row.has("l3_lat") && row.has("l3_mtype"))
        .then(|| ratio(row.l3_lat * 16.0, row.l3_mtype))
        .flatten();
    let ns = cyc.zip(ghz).and_then(|(cyc, ghz)| ratio(cyc, ghz));
    row.hit_valid = hit.is_some();
    row.lat_cyc_valid = cyc.is_some();
    row.lat_ns_valid = ns.is_some();
    row.l3_hit_pct = hit.unwrap_or_default();
    row.lat_cyc = cyc.unwrap_or_default();
    row.lat_ns = ns.unwrap_or_default();
}

fn effective_ghz(c: &CoreCounters, base_mhz: f64) -> Option<f64> {
    c.has_all(&["aperf", "mperf"])
        .then(|| ratio(c.aperf * (base_mhz / 1000.0), c.mperf))
        .flatten()
}

fn finish_cpu(row: &mut CoreCsvRow, base_mhz: f64, elapsed: f64) {
    let c = &row.counters;
    let cyc = if c.has("aperf") {
        Some(c.aperf)
    } else if c.has("cycles") {
        Some(c.cycles)
    } else {
        None
    };
    let cyc_with_inst = cyc.filter(|_| c.has("inst"));
    let ipc = cyc_with_inst.and_then(|cyc| ratio(c.inst, cyc));
    let cpi = cyc_with_inst.and_then(|cyc| ratio(cyc, c.inst));
    let ghz = effective_ghz(c, base_mhz);
    let c0 = c
        .has("mperf")
        .then(|| ratio(c.mperf * 100.0, base_mhz * 1e6 * elapsed))
        .flatten()
        .map(|v| v.clamp(0.0, 100.0));
    row.valid = CoreMetricValidity {
        ipc: ipc.is_some(),
        actual_cpi: cpi.is_some(),
        eff_ghz: ghz.is_some(),
        c0_pct: c0.is_some(),
    };
    row.ipc = ipc.unwrap_or_default();
    row.actual_cpi = cpi.unwrap_or_default();
    row.eff_ghz = ghz.unwrap_or_default();
    row.c0_pct = c0.unwrap_or_default();
}

fn aggregate_cpu_rows(
    rows: &[&CoreCsvRow],
    ccx_id: Option<usize>,
    base_mhz: f64,
    elapsed: f64,
) -> CoreCsvAggregate {
    let Some((first, rest)) = rows.split_first() else {
        return CoreCsvAggregate::default();
    };
    let mut combined = (*first).clone();
    for row in rest {
        combined.counters.add_assign(&row.counters);
    }
    finish_cpu(&mut combined, base_mhz, elapsed);
    combined.valid.c0_pct = rows.iter().all(|r| r.valid.c0_pct);
    let c0_pct = if combined.valid.c0_pct {
        rows.iter().map(|r| r.c0_pct).sum::<f64>() / rows.len() as f64
    } else {
        0.0
    };
    CoreCsvAggregate {
        ccx_id,
        cpu_count: rows.len(),
        counters: combined.counters,
        ipc: combined.ipc,
        actual_cpi: combined.actual_cpi,
        eff_ghz: combined.eff_ghz,
        c0_pct,
        valid: combined.valid,
    }
}

fn selected_cpu_ids(req: &CaptureRequest) -> Option<BTreeSet<usize>> {
    if let Some(mask) = req.affinity_mask {
        return Some((0..64).filter(|i| mask & (1u64 << i) != 0).collect());
    }
    req.topology
        .as_ref()
        .map(|topology| topology.cpu_ids().collect())
}

fn os_window_matches(
    req: &CaptureRequest,
    interval_ms: u64,
    window_ms: Option<(u64, u64)>,
    elapsed_sec: f64,
) -> bool {
    req.win32_sample_count > 0
        && window_ms.is_some()
        && window_ms == req.win32_window_ms
        && req
            .win32_sample_count
            .checked_mul(interval_ms)
            .is_some_and(|ms| ms as f64 / 1000.0 == elapsed_sec)
}

fn valid_os_topology(req: &CaptureRequest) -> bool {
    let win32 = &req.win32_etw;
    if !win32
        .available_metrics
        .iter()
        .any(|name| name == "cpu_topology")
        || win32.cpu_topology.is_empty()
    {
        return false;
    }
    let ids: BTreeSet<_> = win32
        .cpu_topology
        .iter()
        .map(|cpu| cpu.logical_cpu as usize)
        .collect();
    let mut cores = BTreeMap::new();
    if ids.len() != win32.cpu_topology.len()
        || !win32.cpu_topology.iter().all(|cpu| {
            (0.0..=100.0).contains(&cpu.c0_pct)
                && cores
                    .insert(cpu.physical_core, cpu.ccx)
                    .is_none_or(|ccx| ccx == cpu.ccx)
                && req.topology.as_ref().is_none_or(|topology| {
                    topology.ccx_for_cpu(cpu.logical_cpu as usize) == Some(cpu.ccx as usize)
                })
        })
    {
        return false;
    }
    if let Some(expected) = selected_cpu_ids(req) {
        ids == expected
    } else {
        win32.logical_cpus == Some(ids.len())
    }
}

fn complete_cpu_topology(
    req: &CaptureRequest,
    rows: &[CoreCsvRow],
    os_aligned: bool,
) -> (Vec<DiagnosticCpu>, bool) {
    let mut physical = BTreeMap::new();
    let mut valid = true;
    for (idx, &(a, b)) in req.smt_pairs.iter().enumerate() {
        if a == b || physical.insert(a, idx).is_some() || physical.insert(b, idx).is_some() {
            valid = false;
        }
    }
    let os_complete = os_aligned && valid_os_topology(req);
    let expected = selected_cpu_ids(req).unwrap_or_default();
    let pairs_complete = valid
        && expected.iter().all(|id| physical.contains_key(id))
        && req.smt_pairs.iter().all(|&(a, b)| {
            req.topology
                .as_ref()
                .is_some_and(|t| t.ccx_for_cpu(a).is_some() && t.ccx_for_cpu(a) == t.ccx_for_cpu(b))
        });
    let mut topology = Vec::new();
    for row in rows.iter().filter(|row| row.valid.c0_pct) {
        let os = req
            .win32_etw
            .cpu_topology
            .iter()
            .find(|cpu| cpu.logical_cpu as usize == row.cpu_id);
        let core = if pairs_complete {
            physical
                .get(&row.cpu_id)
                .and_then(|id| u32::try_from(*id).ok())
        } else {
            os.filter(|_| os_complete).map(|cpu| cpu.physical_core)
        };
        let (Some(core), Ok(logical_cpu), Ok(ccx)) =
            (core, u32::try_from(row.cpu_id), u32::try_from(row.ccx_id))
        else {
            continue;
        };
        // DPC/IRQ are joined by logical ID, not by vector position.
        let os = os.filter(|cpu| os_complete && cpu.ccx == ccx);
        topology.push(DiagnosticCpu {
            logical_cpu,
            physical_core: core,
            ccx,
            c0_pct: row.c0_pct,
            dpc_pct: os.and_then(|cpu| cpu.dpc_pct),
            irq_pct: os.and_then(|cpu| cpu.irq_pct),
        });
    }
    let observed: BTreeSet<_> = topology
        .iter()
        .map(|cpu| cpu.logical_cpu as usize)
        .collect();
    let complete = (pairs_complete || os_complete) && !expected.is_empty() && observed == expected;
    (topology, complete)
}

fn collect_pmu<B: PmuBackend>(
    req: &CaptureRequest,
    plan: &PackPlan,
    coordinator: &mut PmuCoordinator<B>,
) -> anyhow::Result<CaptureWindow> {
    let topology = req
        .topology
        .clone()
        .context("PMU collection requires explicit CPU topology")?;
    let expected = selected_cpu_ids(req).context("PMU collection requires CPU coverage")?;
    anyhow::ensure!(
        !expected.is_empty()
            && expected
                .iter()
                .all(|&id| topology.ccx_for_cpu(id).is_some()),
        "invalid or empty requested CPU coverage"
    );
    let all_ids: BTreeSet<_> = topology.cpu_ids().collect();
    let interval_ms = req.effective_interval_ms()?;
    let duration_ms = req
        .duration_sec
        .checked_mul(1000)
        .context("capture duration overflows milliseconds")?;
    let mut core_rows: BTreeMap<usize, CoreCsvRow> = BTreeMap::new();
    let mut l3_rows: BTreeMap<usize, CcxL3Row> = BTreeMap::new();
    let mut l3_complete = true;
    let (mut elapsed_ms, mut measured_ms, mut sample_count) = (0u64, 0u64, 0u64);
    let mut window_start = None;
    let mut last_timestamp = None;
    let mut options = CsvSampleOptions {
        affinity_mask: req.affinity_mask,
        base_mhz: req.config.base_mhz,
        interval_sec: 1.0,
        topology,
    };
    coordinator.with_capture(|coordinator| {
        while elapsed_ms < duration_ms {
            let Some(sample) = coordinator.poll_sample()? else {
                break;
            };
            anyhow::ensure!(
                sample.effective_interval_ms() == interval_ms,
                "PMU sample interval differs from requested interval: {} ms observed, {interval_ms} ms requested",
                sample.effective_interval_ms()
            );
            let start = sample
                .timestamp_ms
                .checked_sub(interval_ms)
                .context("PMU sample end precedes interval start")?;
            let first = *window_start.get_or_insert(start);
            anyhow::ensure!(
                last_timestamp.is_none_or(|end| start >= end),
                "PMU sample intervals overlap or run backwards"
            );
            let span = sample
                .timestamp_ms
                .checked_sub(first)
                .context("PMU timestamp precedes capture start")?;
            if span > duration_ms {
                break;
            }
            last_timestamp = Some(sample.timestamp_ms);
            elapsed_ms = span;
            options.interval_sec = sample.effective_interval_sec();
            let Some(csv) = sample.raw_csv_core() else {
                continue;
            };
            let core = parse_report_core_csv(csv, &options)?;
            let ids: BTreeSet<_> = core.per_cpu.iter().map(|row| row.cpu_id).collect();
            anyhow::ensure!(
                ids == expected,
                "PMU logical CPU coverage does not match requested CPU set"
            );
            for row in core.per_cpu {
                if let Some(existing) = core_rows.get_mut(&row.cpu_id) {
                    existing.counters.add_assign(&row.counters);
                } else {
                    core_rows.insert(row.cpu_id, row);
                }
            }
            let ccx_ids: BTreeSet<_> = core.ccx_totals.iter().filter_map(|r| r.ccx_id).collect();
            // Uncore counts include every logical CPU on that CCX. A subset
            // of those CPUs cannot provide a matching denominator or clock.
            let full_ccxs: BTreeSet<_> = ccx_ids
                .iter()
                .copied()
                .filter(|&ccx| {
                    all_ids
                        .iter()
                        .filter(|&&id| options.topology.ccx_for_cpu(id) == Some(ccx))
                        .all(|id| expected.contains(id))
                })
                .collect();
            let l3 = sample
                .raw_csv_l3()
                .map(|csv| parse_report_l3_csv(csv, core.total.eff_ghz))
                .transpose()?;
            let rows: BTreeMap<_, _> = l3
                .into_iter()
                .flat_map(|parsed| parsed.per_ccx)
                .filter(|row| full_ccxs.contains(&row.ccx_id))
                .map(|row| (row.ccx_id, row))
                .collect();
            l3_complete &= rows.len() == ccx_ids.len();
            if sample_count == 0 {
                l3_rows = rows;
            } else {
                l3_rows.retain(|id, total| {
                    if let Some(row) = rows.get(id) {
                        total.add_assign(row);
                        true
                    } else {
                        false
                    }
                });
            }
            measured_ms += interval_ms;
            sample_count += 1;
        }
        Ok(())
    })?;
    let measured = measured_ms as f64 / 1000.0;
    let base_mhz = req.config.base_mhz;
    let mut per_cpu: Vec<_> = core_rows.into_values().collect();
    for row in &mut per_cpu {
        row.counters.validate_raw_counts()?;
        finish_cpu(row, base_mhz, measured);
    }
    let mut by_ccx: BTreeMap<usize, Vec<&CoreCsvRow>> = BTreeMap::new();
    for row in &per_cpu {
        by_ccx.entry(row.ccx_id).or_default().push(row);
    }
    let ccx_totals: Vec<_> = by_ccx
        .iter()
        .map(|(&id, rows)| aggregate_cpu_rows(rows, Some(id), base_mhz, measured))
        .collect();
    let total = aggregate_cpu_rows(
        &per_cpu.iter().collect::<Vec<_>>(),
        None,
        base_mhz,
        measured,
    );
    let core = ParsedCoreCsv {
        per_cpu,
        ccx_totals,
        total,
    };
    let totals = &core.total.counters;
    for (id, row) in &mut l3_rows {
        for (key, value) in [
            ("l3_access", row.l3_access),
            ("l3_miss", row.l3_miss),
            ("l3_lat", row.l3_lat),
            ("l3_mtype", row.l3_mtype),
        ] {
            if row.has(key) {
                checked_raw_count(value).with_context(|| format!("CCX {id} {key}"))?;
            }
        }
        let ghz = core
            .ccx_totals
            .iter()
            .find(|r| r.ccx_id == Some(*id))
            .and_then(|r| r.valid.eff_ghz.then_some(r.eff_ghz));
        finish_l3(row, ghz);
    }
    let per_ccx: Vec<_> = l3_rows.into_values().collect();
    let mut l3 = CcxL3Row::default();
    if l3_complete {
        if let Some((first, rest)) = per_ccx.split_first() {
            l3 = first.clone();
            for row in rest {
                l3.add_assign(row);
            }
            finish_l3(&mut l3, effective_ghz(totals, base_mhz));
        }
    }
    let parsed_l3 = ParsedL3Csv {
        per_ccx,
        total: l3.clone(),
    };
    let metrics = compute_core_metrics(
        totals,
        &req.config,
        &plan.effective_packs,
        Some(&l3),
        measured,
    );
    let mut observed = totals.present;
    observed.union_assign(l3.present);
    // Keep baseline/report provenance in its existing serialized string form.
    // Expand names only at the persistence boundary, not per counter/sample.
    let present = observed;
    let raw = RawCumulativeCounters {
        cpu_ids: core.per_cpu.iter().map(|row| row.cpu_id).collect(),
        base_mhz,
        inst: counter_total(&present, "inst", totals.inst)?,
        aperf: counter_total(&present, "aperf", totals.aperf)?,
        mperf: counter_total(&present, "mperf", totals.mperf)?,
        cycles: counter_total(&present, "cycles", totals.cycles)?,
        ret_uops: counter_total(&present, "ret_uops", totals.ret_uops)?,
        fe_queue_empty: counter_total(&present, "fe_queue_empty", totals.fe_queue_empty)?,
        be_stall_ae: counter_total(&present, "be_stall_ae", totals.be_stall_ae)?,
        be_stall_af: counter_total(&present, "be_stall_af", totals.be_stall_af)?,
        be_stall_af_all: counter_total(&present, "be_stall_af_all", totals.be_stall_af_all)?,
        be_retire: counter_total(&present, "be_retire", totals.be_retire)?,
        be_alu: counter_total(&present, "be_alu", totals.be_alu)?,
        be_int_agu: counter_total(&present, "be_int_agu", totals.be_int_agu)?,
        be_int_misc: counter_total(&present, "be_int_misc", totals.be_int_misc)?,
        be_load_queue: counter_total(&present, "be_load_queue", totals.be_load_queue)?,
        be_store_queue: counter_total(&present, "be_store_queue", totals.be_store_queue)?,
        be_fp_sched: counter_total(&present, "be_fp_sched", totals.be_fp_sched)?,
        be_prf: counter_total(&present, "be_prf", totals.be_prf)?,
        be_int_prf: counter_total(&present, "be_int_prf", totals.be_int_prf)?,
        l2_dc_hit: counter_total(&present, "l2_dc_hit", totals.l2_dc_hit)?,
        l2_ic_hit: counter_total(&present, "l2_ic_hit", totals.l2_ic_hit)?,
        dc_dem_l3: counter_total(&present, "dc_dem_l3", totals.dc_dem_l3)?,
        dc_dem_dram: counter_total(&present, "dc_dem_dram", totals.dc_dem_dram)?,
        dc_hwpf_l3: counter_total(&present, "dc_hwpf_l3", totals.dc_hwpf_l3)?,
        dc_hwpf_dram: counter_total(&present, "dc_hwpf_dram", totals.dc_hwpf_dram)?,
        l1_dc_access: counter_total(&present, "l1_dc_access", totals.l1_dc_access)?,
        l1_dc_miss: counter_total(&present, "l1_dc_miss", totals.l1_dc_miss)?,
        l2_dc_miss: counter_total(&present, "l2_dc_miss", totals.l2_dc_miss)?,
        l1_ic_miss: counter_total(&present, "l1_ic_miss", totals.l1_ic_miss)?,
        l2_ic_miss: counter_total(&present, "l2_ic_miss", totals.l2_ic_miss)?,
        l2_pf_l3: counter_total(&present, "l2_pf_l3", totals.l2_pf_l3)?,
        l2_pf_dram: counter_total(&present, "l2_pf_dram", totals.l2_pf_dram)?,
        branches: counter_total(&present, "branches", totals.branches)?,
        branch_miss: counter_total(&present, "branch_miss", totals.branch_miss)?,
        l1_itlb_hit: counter_total(&present, "l1_itlb_hit", totals.l1_itlb_hit)?,
        l1_itlb_miss_l2_hit: counter_total(
            &present,
            "l1_itlb_miss_l2_hit",
            totals.l1_itlb_miss_l2_hit,
        )?,
        l2_itlb_miss: counter_total(&present, "l2_itlb_miss", totals.l2_itlb_miss)?,
        l1_dtlb_miss_l2_hit: counter_total(
            &present,
            "l1_dtlb_miss_l2_hit",
            totals.l1_dtlb_miss_l2_hit,
        )?,
        l2_dtlb_miss: counter_total(&present, "l2_dtlb_miss", totals.l2_dtlb_miss)?,
        dc_cross_ccx: counter_total(&present, "dc_cross_ccx", totals.dc_cross_ccx)?,
        locks_serial: counter_total(&present, "locks_serial", totals.locks_serial)?,
        dec_uops: counter_total(&present, "dec_uops", totals.dec_uops)?,
        oc_uops: counter_total(&present, "oc_uops", totals.oc_uops)?,
        stlf_interlock: counter_total(&present, "stlf_interlock", totals.stlf_interlock)?,
        misal_access: counter_total(&present, "misal_access", totals.misal_access)?,
        l3_access: counter_total(&present, "l3_access", l3.l3_access)?,
        l3_miss: counter_total(&present, "l3_miss", l3.l3_miss)?,
        l3_lat: counter_total(&present, "l3_lat", l3.l3_lat)?,
        l3_mtype: counter_total(&present, "l3_mtype", l3.l3_mtype)?,
        present,
    };
    let stack = &metrics.cpi_stack;
    let available_metrics = [
        ("ipc", metrics.throughput.ipc_valid),
        ("actual_cpi", metrics.throughput.actual_cpi_valid),
        ("inst_per_sec", metrics.throughput.inst_per_sec_valid),
        ("cyc_per_sec", metrics.throughput.cyc_per_sec_valid),
        ("retiring_pct", metrics.retiring.valid),
        (
            "pipeline.frontend_pct",
            metrics.pipeline_stalls.frontend_pct.is_some(),
        ),
        (
            "pipeline.backend_lower_pct",
            metrics.pipeline_stalls.backend_lower_pct.is_some(),
        ),
        (
            "pipeline.backend_upper_pct",
            metrics.pipeline_stalls.backend_upper_pct.is_some(),
        ),
        (
            "pipeline.backend_ae_pct",
            metrics.pipeline_stalls.backend_ae_pct.is_some(),
        ),
        (
            "pipeline.backend_af_pct",
            metrics.pipeline_stalls.backend_af_pct.is_some(),
        ),
        (
            "pipeline.speculation_ops_pct",
            metrics.pipeline_stalls.speculation_ops_pct.is_some(),
        ),
        (
            "pipeline.flush_slots_pct",
            metrics.pipeline_stalls.flush_slots_pct.is_some(),
        ),
        (
            "pipeline.undispatched_slots_pct",
            metrics.pipeline_stalls.undispatched_slots_pct.is_some(),
        ),
        (
            "backend_queues6.retire_pct",
            metrics.backend_queues6.retire_pct.is_some(),
        ),
        (
            "backend_queues6.alu_pct",
            metrics.backend_queues6.alu_pct.is_some(),
        ),
        (
            "backend_queues6.int_misc_pct",
            metrics.backend_queues6.int_misc_pct.is_some(),
        ),
        (
            "backend_queues6.load_queue_pct",
            metrics.backend_queues6.load_queue_pct.is_some(),
        ),
        (
            "backend_queues6.store_queue_pct",
            metrics.backend_queues6.store_queue_pct.is_some(),
        ),
        (
            "backend_queues6.fp_sched_pct",
            metrics.backend_queues6.fp_sched_pct.is_some(),
        ),
        (
            "backend_queues6.prf_pct",
            metrics.backend_queues6.prf_pct.is_some(),
        ),
        ("eff_ghz", core.total.valid.eff_ghz),
        ("avg_c0_pct", core.total.valid.c0_pct),
        ("l3_hit_pct", l3.hit_valid),
        ("l3_lat_cyc", l3.lat_cyc_valid),
        ("l3_lat_ns", l3.lat_ns_valid),
        (
            "modeled_cpi",
            stack.modeled_complete || (stack.has_any_valid_tier() && stack.modeled_cpi > 0.0),
        ),
        (
            "ooo_hidden_cpi",
            stack.modeled_complete && metrics.throughput.actual_cpi_valid,
        ),
        ("tier_cpi.dram", stack.dram.valid),
        ("tier_cpi.l3_hit", stack.l3_hit.valid),
        ("tier_cpi.l2_dc", stack.l2_dc.valid),
        ("tier_cpi.l2_ic", stack.l2_ic.valid),
        ("tier_cpi.l2_ic_l3", stack.l2_ic_l3.valid),
        ("tier_cpi.branch", stack.branch.valid),
        ("tier_cpi.l2_dtlb", stack.l2_dtlb.valid),
        ("tier_cpi.l2_itlb", stack.l2_itlb.valid),
    ]
    .into_iter()
    .filter(|(_, valid)| *valid)
    .map(|(name, _)| MetricName::Borrowed(name))
    .collect();
    let summary = CaptureSummary {
        available_metrics,
        measurement_elapsed_sec: measured,
        ipc: metrics.throughput.ipc,
        actual_cpi: metrics.throughput.actual_cpi,
        retiring_pct: metrics.retiring.pct,
        retiring_exact: metrics.retiring.exact && metrics.retiring.valid,
        inst_per_sec: metrics.throughput.inst_per_sec,
        cyc_per_sec: metrics.throughput.cyc_per_sec,
        eff_ghz: core.total.eff_ghz,
        avg_c0_pct: core.total.c0_pct,
        l3_hit_pct: l3.hit_valid.then_some(l3.l3_hit_pct),
        l3_lat_cyc: l3.lat_cyc_valid.then_some(l3.lat_cyc),
        l3_lat_ns: l3.lat_ns_valid.then_some(l3.lat_ns),
        cpi_stack: metrics.cpi_stack,
        pipeline_stalls: metrics.pipeline_stalls,
        backend_queues6: metrics.backend_queues6,
        ccx_summary: summarize_ccx(&core, &parsed_l3),
        smt_pairs: aggregate_smt_pairs(&core.per_cpu, &req.smt_pairs),
        raw_cumulative_counters: raw,
    };
    let window_ms = window_start.zip(last_timestamp);
    let elapsed_sec = elapsed_ms as f64 / 1000.0;
    let os_aligned =
        measured_ms == elapsed_ms && os_window_matches(req, interval_ms, window_ms, elapsed_sec);
    let (cpu_topology, complete_topology) = complete_cpu_topology(req, &core.per_cpu, os_aligned);
    let ccx_latency = parsed_l3
        .per_ccx
        .iter()
        .filter(|row| row.lat_ns_valid)
        .filter_map(|row| {
            Some(DiagnosticCcxLatency {
                ccx: u32::try_from(row.ccx_id).ok()?,
                latency_ns: row.lat_ns,
            })
        })
        .collect();
    Ok(CaptureWindow {
        summary,
        sample_count,
        elapsed_sec,
        cpu_topology,
        complete_topology,
        ccx_latency,
        window_ms,
    })
}

fn build_profiler(
    samples: &[RawProfilerSample],
    resolver: &dyn SymbolResolver,
) -> anyhow::Result<ProfilerSummary> {
    let mut on_cpu: BTreeMap<String, ProfilerFunctionEntry> = BTreeMap::new();
    let mut off_cpu: BTreeMap<String, OffCpuWaitEntry> = BTreeMap::new();
    let mut wakers: BTreeMap<String, BTreeMap<String, f64>> = BTreeMap::new();
    let mut total_weight = 0u64;

    for sample in samples {
        let symbol = resolver.resolve(&sample.module, sample.rva);
        if let Some(blocked_ms) = sample.blocked_ms {
            if !blocked_ms.is_finite() || blocked_ms < 0.0 {
                continue;
            }
            if let Some(waker) = sample.waker.as_ref().filter(|w| !w.is_empty()) {
                let total = wakers
                    .entry(symbol.key.clone())
                    .or_default()
                    .entry(waker.clone())
                    .or_default();
                *total += blocked_ms;
                anyhow::ensure!(total.is_finite(), "Profiler waker duration overflow");
            }
            let entry = off_cpu
                .entry(symbol.key)
                .or_insert_with(|| OffCpuWaitEntry {
                    module: symbol.module,
                    name: symbol.name,
                    ..Default::default()
                });
            entry.blocked_ms += blocked_ms;
            anyhow::ensure!(
                entry.blocked_ms.is_finite(),
                "Profiler blocked duration overflow"
            );
            entry.wakes = entry
                .wakes
                .checked_add(1)
                .context("Profiler wake count overflow")?;
        } else {
            if sample.weight == 0 {
                continue;
            }
            let entry = on_cpu
                .entry(symbol.key)
                .or_insert_with(|| ProfilerFunctionEntry {
                    module: symbol.module,
                    name: symbol.name,
                    tier: symbol.tier,
                    ..Default::default()
                });
            total_weight = total_weight
                .checked_add(sample.weight)
                .context("Profiler sample weight overflow")?;
            entry.samples = entry
                .samples
                .checked_add(sample.weight)
                .context("Profiler function weight overflow")?;
        }
    }

    let percent_per_sample = if total_weight > 0 {
        100.0 / total_weight as f64
    } else {
        0.0
    };
    let mut on_cpu_top: Vec<_> = on_cpu.into_values().collect();
    for entry in &mut on_cpu_top {
        entry.self_pct = entry.samples as f64 * percent_per_sample;
    }
    on_cpu_top.sort_by_key(|entry| std::cmp::Reverse(entry.samples));

    let mut off_cpu_top: Vec<_> = off_cpu
        .into_iter()
        .map(|(key, mut entry)| {
            entry.top_waker = wakers.remove(&key).and_then(|counts| {
                counts
                    .into_iter()
                    .max_by(|a, b| a.1.total_cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
                    .map(|(name, _)| name)
            });
            entry
        })
        .collect();
    off_cpu_top.sort_by(|a, b| b.blocked_ms.total_cmp(&a.blocked_ms));
    Ok(ProfilerSummary {
        on_cpu_top,
        off_cpu_top,
    })
}
