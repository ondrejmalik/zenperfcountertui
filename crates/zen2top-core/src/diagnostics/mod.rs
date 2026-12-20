use serde::{Deserialize, Serialize};
use std::borrow::Cow;

use crate::baseline::BaselineDiff;
use crate::config::Zen2Config;
use crate::metrics::{BackendQueues6, PipelineStalls};
use crate::packs::MetricPack;

pub mod pmu_rules;
pub mod win32_rules;

/// Static metric identifiers borrow their spelling on the live path. Owned names
/// remain supported for deserialized reports and external callers.
pub type MetricName = Cow<'static, str>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Default)]
pub enum Severity {
    Hi,
    Md,
    Lo,
    #[default]
    Info,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ActionScope {
    #[default]
    OsTui,
    HwBios,
    CodeBuild,
    CodeOs,
    OsHw,
    HwCode,
}

impl ActionScope {
    pub const fn label(self) -> &'static str {
        match self {
            Self::OsTui => "[OS / TUI]",
            Self::HwBios => "[HW / BIOS]",
            Self::CodeBuild => "[Code / Build]",
            Self::CodeOs => "[Code / OS]",
            Self::OsHw => "[OS / HW]",
            Self::HwCode => "[HW / Code]",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Confidence {
    High,
    #[default]
    Med,
    Low,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum StallKind {
    Flush,
    #[default]
    Mlp,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum EstGain {
    Numeric {
        low_pct: f64,
        high_pct: f64,
        vis_ratio: f64,
        detail: String,
    },
    Clock {
        pct: f64,
        detail: String,
    },
    Qualitative {
        label: String,
        detail: String,
    },
}

impl Default for EstGain {
    fn default() -> Self {
        Self::Qualitative {
            label: "--".to_string(),
            detail: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Finding {
    pub rule_id: String,
    pub category: String,
    pub is_primary_anchor: bool,
    pub severity: Severity,
    pub scope: ActionScope,
    pub confidence: Confidence,
    pub impact: f64,
    pub title: String,
    pub key_metric: String,
    pub est_gain: EstGain,
    pub why: String,
    pub action: String,
    pub cascade: String,
    pub jump_tab: u8,
    pub observed_metrics: Vec<(MetricName, String)>,
    pub profiler_note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct HealthyCheck {
    pub rule_id: String,
    pub label: String,
    pub observed_summary: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct TierCpiSummary {
    pub dram: f64,
    pub l3_hit: f64,
    pub l2_dc: f64,
    pub l2_ic: f64,
    pub l2_ic_l3: f64,
    pub branch: f64,
    pub l2_dtlb: f64,
    pub l2_itlb: f64,
}

/// Identified logical CPU and its measured activity in the diagnostic window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiagnosticCpu {
    pub logical_cpu: u32,
    pub physical_core: u32,
    pub ccx: u32,
    pub c0_pct: f64,
    pub dpc_pct: Option<f64>,
    pub irq_pct: Option<f64>,
}

impl DiagnosticCpu {
    fn valid_interrupts(&self) -> Option<(f64, f64)> {
        let dpc = self.dpc_pct.filter(|p| valid_pct(*p))?;
        let irq = self.irq_pct.filter(|p| valid_pct(*p))?;
        (dpc + irq <= 100.0).then_some((dpc, irq))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiagnosticCcxLatency {
    pub ccx: u32,
    pub latency_ns: f64,
}

/// Complete rolling-window snapshot consumed by `DiagnosticEngine`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct DiagnosticInput {
    pub config: Zen2Config,
    /// Names of measured fields (including measured zeros); omitted fields are unavailable.
    /// "cpu_topology" means the topology covers the complete relevant CPU set.
    pub available_metrics: Vec<MetricName>,
    pub cpu_topology: Vec<DiagnosticCpu>,
    pub ccx_latency: Vec<DiagnosticCcxLatency>,
    pub enabled_packs: Vec<MetricPack>,
    pub no_pmu: bool,
    pub mux_groups: u8,
    pub sample_count: u64,
    pub avg_c0_pct: f64,
    pub inst_per_sec: f64,
    pub ipc: f64,
    pub actual_cpi: f64,
    pub modeled_cpi: f64,
    /// `true` when `modeled_cpi` comes from a partial pack preset (some CPI stack tiers disabled).
    pub modeled_cpi_partial: bool,
    pub ooo_hidden_cpi: f64,
    pub retiring_pct: f64,
    pub retiring_exact: bool,
    pub eff_ghz: f64,
    pub tier_cpi: TierCpiSummary,
    pub pipeline_stalls: PipelineStalls,
    pub backend_queues6: BackendQueues6,
    pub dram_mpki: f64,
    pub dem_dram_mpki: f64,
    pub hwpf_dram_mpki: f64,
    pub l2_pf_dram_mpki: f64,
    pub l3_hit_mpki: f64,
    pub l3_miss_mpki: f64,
    pub l3_hit_pct: f64,
    pub l3_lat_ns: f64,
    pub l3_lat_cyc: f64,
    pub l2_ic_miss_mpki: f64,
    pub l2_ic_excl_mpki: f64,
    pub l1_ic_miss_mpki: f64,
    pub l2_dc_excl_mpki: f64,
    pub branch_miss_mpki: f64,
    pub branch_miss_pct: f64,
    pub l2_itlb_mpki: f64,
    pub l1_itlb_miss_pct: f64,
    pub l2_dtlb_mpki: f64,
    pub dc_cross_ccx_mpki: f64,
    pub locks_serial_mpki: f64,
    pub opcache_hit_pct: f64,
    pub legacy_decode_pct: f64,
    pub stlf_interlock_mpki: f64,
    pub misal_access_mpki: f64,
    pub ret_uops_per_inst: f64,
    pub dis_mops_per_inst: f64,
    pub core_c0_pct: Vec<f64>,
    pub core_dpc_pct: Vec<f64>,
    pub core_irq_pct: Vec<f64>,
    pub ccx_lat_ns: Vec<f64>,
    pub gpu_3d_pct: Option<f64>,
    pub hard_page_faults_per_sec: f64,
    pub soft_page_faults_per_sec: f64,
    pub cpu_usr_pct: f64,
    pub cpu_sys_pct: f64,
    pub avail_phys_pct: f64,
    pub commit_pct: f64,
    pub ctx_sw_per_sec: f64,
    pub sync_wait_pct: f64,
    pub top_wait_reason: String,
    pub priority_class: String,
    pub ecoqos_active: Option<bool>,
    pub has_lock_memory_privilege: bool,
    pub target_present: bool,
    pub target_pid: Option<u32>,
    pub target_name: Option<String>,
    pub target_ws_mib: f64,
    pub target_huge_mib: f64,
    pub requested_huge_mib: f64,
    pub ifeo_enabled: bool,
    pub silent_ifeo_fail_dlls: Vec<String>,
    pub cand_4k_dlls: Vec<String>,
    pub mimalloc_os_arenas: usize,
    pub mimalloc_huge_free_pct: Option<f64>,
    pub composed_flip_pct: Option<f64>,
    pub jit_exec_4k_mib: f64,
    pub image_large_2m_pct: f64,
    pub disk_read_mb_s: f64,
    pub disk_read_iops: f64,
    pub frametime_spikes: u64,
    pub noisy_neighbors: Vec<(String, u32, f64)>,
    /// Canonical comparison evidence, when a complete baseline comparison is available.
    pub baseline_diff: Option<BaselineDiff>,
    /// Legacy IPC-only evidence for callers without a complete comparison.
    pub baseline_mux_groups: Option<u8>,
    pub baseline_ipc: Option<f64>,
    pub top_on_cpu_fn: Option<String>,
    pub top_off_cpu_wait: Option<String>,
}

impl DiagnosticInput {
    // Reuse the existing frontend verdict floor (0.20 CPI), expressed in
    // observed queue-empty cycles per retired instruction. A9 is not a
    // cause-attributed stall counter and the floor is a diagnostic heuristic.
    fn frontend_queue_empty_cpi(&self) -> Option<f64> {
        if !self.has_metrics(&["pipeline.frontend_pct", "actual_cpi"]) || self.actual_cpi <= 0.0 {
            return None;
        }
        self.pipeline_stalls
            .frontend_pct
            .map(|pct| pct * self.actual_cpi / 100.0)
    }

    fn frontend_bound_supported(&self) -> bool {
        !self.has_pack(MetricPack::PipelineStalls)
            || self
                .frontend_queue_empty_cpi()
                .is_some_and(|cpi| cpi >= 0.20)
    }

    pub fn has_pack(&self, pack: MetricPack) -> bool {
        !self.no_pmu && self.enabled_packs.contains(&pack)
    }
    pub fn has_metric(&self, name: &str) -> bool {
        if !self.available_metrics.iter().any(|metric| metric == name) {
            return false;
        }
        if (name.starts_with("pipeline.") && !self.has_pack(MetricPack::PipelineStalls))
            || (name.starts_with("backend_queues6.") && !self.has_pack(MetricPack::BackendQueues6))
        {
            return false;
        }
        if matches!(
            name,
            "pipeline.flush_slots_pct" | "pipeline.undispatched_slots_pct"
        ) && (!self.has_pack(MetricPack::OpCacheDecode)
            || !self.has_pack(MetricPack::ExactRetiring))
        {
            return false;
        }
        let value = match name {
            "pipeline.frontend_pct" => self.pipeline_stalls.frontend_pct.unwrap_or(f64::NAN),
            "pipeline.backend_lower_pct" => {
                self.pipeline_stalls.backend_lower_pct.unwrap_or(f64::NAN)
            }
            "pipeline.backend_upper_pct" => {
                self.pipeline_stalls.backend_upper_pct.unwrap_or(f64::NAN)
            }
            "pipeline.backend_ae_pct" => self.pipeline_stalls.backend_ae_pct.unwrap_or(f64::NAN),
            "pipeline.backend_af_pct" => self.pipeline_stalls.backend_af_pct.unwrap_or(f64::NAN),
            "pipeline.speculation_ops_pct" => {
                self.pipeline_stalls.speculation_ops_pct.unwrap_or(f64::NAN)
            }
            "pipeline.flush_slots_pct" => self.pipeline_stalls.flush_slots_pct.unwrap_or(f64::NAN),
            "pipeline.undispatched_slots_pct" => self
                .pipeline_stalls
                .undispatched_slots_pct
                .unwrap_or(f64::NAN),
            "backend_queues6.retire_pct" => self.backend_queues6.retire_pct.unwrap_or(f64::NAN),
            "backend_queues6.int_misc_pct" => self.backend_queues6.int_misc_pct.unwrap_or(f64::NAN),
            "backend_queues6.alu_pct" => self.backend_queues6.alu_pct.unwrap_or(f64::NAN),
            "backend_queues6.load_queue_pct" => {
                self.backend_queues6.load_queue_pct.unwrap_or(f64::NAN)
            }
            "backend_queues6.store_queue_pct" => {
                self.backend_queues6.store_queue_pct.unwrap_or(f64::NAN)
            }
            "backend_queues6.fp_sched_pct" => self.backend_queues6.fp_sched_pct.unwrap_or(f64::NAN),
            "backend_queues6.prf_pct" => self.backend_queues6.prf_pct.unwrap_or(f64::NAN),
            "avg_c0_pct" => self.avg_c0_pct,
            "inst_per_sec" => self.inst_per_sec,
            "ipc" => self.ipc,
            "actual_cpi" => self.actual_cpi,
            "modeled_cpi" => self.modeled_cpi,
            "ooo_hidden_cpi" => self.ooo_hidden_cpi,
            "retiring_pct" => self.retiring_pct,
            "eff_ghz" => self.eff_ghz,
            "dram_mpki" => self.dram_mpki,
            "dem_dram_mpki" => self.dem_dram_mpki,
            "hwpf_dram_mpki" => self.hwpf_dram_mpki,
            "l2_pf_dram_mpki" => self.l2_pf_dram_mpki,
            "l3_hit_mpki" => self.l3_hit_mpki,
            "l3_miss_mpki" => self.l3_miss_mpki,
            "l3_hit_pct" => self.l3_hit_pct,
            "l3_lat_ns" => self.l3_lat_ns,
            "l3_lat_cyc" => self.l3_lat_cyc,
            "l2_ic_miss_mpki" => self.l2_ic_miss_mpki,
            "l2_ic_excl_mpki" => self.l2_ic_excl_mpki,
            "l1_ic_miss_mpki" => self.l1_ic_miss_mpki,
            "l2_dc_excl_mpki" => self.l2_dc_excl_mpki,
            "branch_miss_mpki" => self.branch_miss_mpki,
            "branch_miss_pct" => self.branch_miss_pct,
            "l2_itlb_mpki" => self.l2_itlb_mpki,
            "l1_itlb_miss_pct" => self.l1_itlb_miss_pct,
            "l2_dtlb_mpki" => self.l2_dtlb_mpki,
            "dc_cross_ccx_mpki" => self.dc_cross_ccx_mpki,
            "locks_serial_mpki" => self.locks_serial_mpki,
            "opcache_hit_pct" => self.opcache_hit_pct,
            "legacy_decode_pct" => self.legacy_decode_pct,
            "stlf_interlock_mpki" => self.stlf_interlock_mpki,
            "misal_access_mpki" => self.misal_access_mpki,
            "ret_uops_per_inst" => self.ret_uops_per_inst,
            "dis_mops_per_inst" => self.dis_mops_per_inst,
            "hard_page_faults_per_sec" => self.hard_page_faults_per_sec,
            "soft_page_faults_per_sec" => self.soft_page_faults_per_sec,
            "cpu_usr_pct" => self.cpu_usr_pct,
            "cpu_sys_pct" => self.cpu_sys_pct,
            "avail_phys_pct" => self.avail_phys_pct,
            "commit_pct" => self.commit_pct,
            "ctx_sw_per_sec" => self.ctx_sw_per_sec,
            "sync_wait_pct" => self.sync_wait_pct,
            "target_ws_mib" => self.target_ws_mib,
            "target_huge_mib" => self.target_huge_mib,
            "requested_huge_mib" => self.requested_huge_mib,
            "jit_exec_4k_mib" => self.jit_exec_4k_mib,
            "image_large_2m_pct" => self.image_large_2m_pct,
            "disk_read_mb_s" => self.disk_read_mb_s,
            "disk_read_iops" => self.disk_read_iops,
            "tier_cpi.dram" => self.tier_cpi.dram,
            "tier_cpi.l3_hit" => self.tier_cpi.l3_hit,
            "tier_cpi.l2_dc" => self.tier_cpi.l2_dc,
            "tier_cpi.l2_ic" => self.tier_cpi.l2_ic,
            "tier_cpi.l2_ic_l3" => self.tier_cpi.l2_ic_l3,
            "tier_cpi.branch" => self.tier_cpi.branch,
            "tier_cpi.l2_dtlb" => self.tier_cpi.l2_dtlb,
            "tier_cpi.l2_itlb" => self.tier_cpi.l2_itlb,
            "cpu_topology"
            | "noisy_neighbors"
            | "priority_class"
            | "ifeo_enabled"
            | "cand_4k_dlls"
            | "mimalloc_os_arenas"
            | "has_lock_memory_privilege"
            | "frametime_spikes"
            | "top_wait_reason"
            | "logical_cpus"
            | "silent_ifeo_fail_dlls"
            | "target_present" => return true,
            _ => return false,
        };
        value.is_finite() && value >= 0.0 && (!name.ends_with("_pct") || value <= 100.0)
    }

    pub fn has_metrics(&self, names: &[&str]) -> bool {
        names.iter().all(|name| self.has_metric(name))
    }

    pub fn complete_topology(&self) -> bool {
        if !self.has_metric("cpu_topology") || self.cpu_topology.is_empty() {
            return false;
        }
        let mut ids = std::collections::BTreeSet::new();
        self.cpu_topology
            .iter()
            .all(|cpu| ids.insert(cpu.logical_cpu) && valid_pct(cpu.c0_pct))
    }

    pub fn hottest_cpu_c0(&self) -> Option<f64> {
        if !self.complete_topology() {
            return None;
        }
        self.cpu_topology
            .iter()
            .map(|cpu| cpu.c0_pct)
            .reduce(f64::max)
    }
}

pub(super) fn valid_pct(value: f64) -> bool {
    value.is_finite() && (0.0..=100.0).contains(&value)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct DiagnosticReport {
    pub ready: bool,
    pub evidence_gate_passed: bool,
    pub evidence_gate_reason: String,
    pub verdict_id: String,
    pub verdict_label: String,
    pub proof: String,
    pub winning_stall_line: String,
    pub gpu_bound: bool,
    pub findings: Vec<Finding>,
    pub verified_healthy: Vec<HealthyCheck>,
    pub inactive_rules: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct RuleSignals {
    pub gpu_bound: bool,
    pub preferred_verdict_id: Option<String>,
    pub preferred_verdict_label: Option<String>,
    pub preferred_winning_stall: Option<String>,
    pub preferred_proof: Option<String>,
}

pub type RuleEvaluator =
    fn(&DiagnosticInput, &mut Vec<Finding>, &mut Vec<HealthyCheck>, &mut RuleSignals);

/// Estimate Amdahl IPC gain from actual CPI, total modeled CPI, and a valid modeled tier CPI.
/// The visible-overlap ratio is clamped to [0.25, 1.0], and resulting CPI never falls below 0.25.
pub fn estimate_amdahl_gain(
    actual_cpi: f64,
    modeled_cpi: f64,
    tier_cpi: f64,
    reduction_frac: f64,
    kind: StallKind,
    assumption: &str,
) -> EstGain {
    if !actual_cpi.is_finite()
        || !modeled_cpi.is_finite()
        || !tier_cpi.is_finite()
        || !reduction_frac.is_finite()
        || actual_cpi < 0.25
        || modeled_cpi <= 0.0
        || tier_cpi < 0.0
        || reduction_frac <= 0.0
    {
        return EstGain::Qualitative {
            label: "Gain unavailable".into(),
            detail: "Invalid CPI evidence, modeled tier, or reduction fraction.".into(),
        };
    }
    let vis_ratio = (actual_cpi / modeled_cpi).clamp(0.25, 1.0);
    if tier_cpi <= 0.0001 {
        let vis_pct = (vis_ratio * 100.0).round() as u32;
        return EstGain::Numeric {
            low_pct: 0.0,
            high_pct: 0.0,
            vis_ratio,
            detail: format!(
                "<0.5% IPC ({assumption}; negligible stall tier; {vis_pct}% visible overlap)"
            ),
        };
    }
    let delta_raw = tier_cpi * reduction_frac.min(1.0);
    let delta_low = match kind {
        StallKind::Flush => delta_raw * vis_ratio.min(0.90),
        StallKind::Mlp => delta_raw * (vis_ratio * 0.80).min(0.75),
    };
    let new_cpi_low = (actual_cpi - delta_low).max(0.25);
    let new_cpi_high = (actual_cpi - delta_raw).max(0.25);
    let low_pct = ((actual_cpi / new_cpi_low) - 1.0).max(0.0) * 100.0;
    let high_pct = (((actual_cpi / new_cpi_high) - 1.0).max(0.0) * 100.0).max(low_pct);
    let vis_pct = (vis_ratio * 100.0).round() as u32;
    let detail = if high_pct < 0.5 {
        format!("<0.5% IPC ({assumption} on {actual_cpi:.2} CPI; {vis_pct}% visible overlap)")
    } else {
        format!("+{low_pct:.1}% to +{high_pct:.1}% IPC ({assumption} on {actual_cpi:.2} CPI; {vis_pct}% visible overlap)")
    };
    EstGain::Numeric {
        low_pct,
        high_pct,
        vis_ratio,
        detail,
    }
}

pub struct DiagnosticEngine;

impl DiagnosticEngine {
    pub fn evaluate(input: &DiagnosticInput) -> DiagnosticReport {
        const DEFAULT_RULES: &[RuleEvaluator] =
            &[pmu_rules::evaluate, win32_rules::evaluate_win32_rules];
        Self::evaluate_with_rules(input, DEFAULT_RULES)
    }

    /// Apply the historical sampling cadence as a minimum measured evidence
    /// duration, independently of the actual number of observations.
    pub fn evaluate_with_duration(
        input: &DiagnosticInput,
        measured_sec: f64,
        reference_interval_ms: u64,
    ) -> DiagnosticReport {
        const DEFAULT_RULES: &[RuleEvaluator] =
            &[pmu_rules::evaluate, win32_rules::evaluate_win32_rules];
        Self::evaluate_inner(
            input,
            DEFAULT_RULES,
            Some((measured_sec, reference_interval_ms)),
        )
    }

    pub fn evaluate_with_rules(
        input: &DiagnosticInput,
        rules: &[RuleEvaluator],
    ) -> DiagnosticReport {
        Self::evaluate_inner(input, rules, None)
    }

    fn evaluate_inner(
        input: &DiagnosticInput,
        rules: &[RuleEvaluator],
        duration_gate: Option<(f64, u64)>,
    ) -> DiagnosticReport {
        let inactive_rules = compute_inactive_rules(input);
        let min_samples = input.config.advisor.min_samples.max(10);
        if input.sample_count < min_samples {
            let reason = format!(
                "Collecting baseline evidence ({}/{min_samples} samples); capture a longer active window.",
                input.sample_count
            );
            return DiagnosticReport {
                evidence_gate_reason: reason.clone(),
                verdict_id: "insufficient_data".into(),
                verdict_label: "Insufficient Data".into(),
                proof: append_retiring_status(
                    format!(
                        "Waiting for {min_samples} samples ({}/{min_samples}).",
                        input.sample_count
                    ),
                    input,
                ),
                winning_stall_line: reason,
                inactive_rules,
                ..DiagnosticReport::default()
            };
        }
        if let Some((measured_sec, reference_interval_ms)) = duration_gate {
            let required_sec = min_samples as f64 * reference_interval_ms as f64 / 1000.0;
            if !measured_sec.is_finite() || measured_sec < required_sec {
                let reason = format!(
                    "Collecting baseline evidence ({measured_sec:.3}/{required_sec:.3} s measured, {} samples); capture a longer active window.",
                    input.sample_count
                );
                return DiagnosticReport {
                    evidence_gate_reason: reason.clone(),
                    verdict_id: "insufficient_data".into(),
                    verdict_label: "Insufficient Data".into(),
                    proof: append_retiring_status(reason.clone(), input),
                    winning_stall_line: reason,
                    inactive_rules,
                    ..DiagnosticReport::default()
                };
            }
        }
        let (min_c0, min_inst) = (
            input.config.advisor.min_avg_c0_pct.max(10.0),
            input.config.advisor.min_inst_per_sec.max(1.5e9),
        );
        let active_c0 = input.has_metric("avg_c0_pct") && input.avg_c0_pct >= min_c0;
        let active_instructions =
            !input.no_pmu && input.has_metric("inst_per_sec") && input.inst_per_sec >= min_inst;
        if !active_c0 && !active_instructions {
            let reason = format!("No measured active load (requires C0 >= {min_c0:.1}% or instruction rate >= {min_inst:.0}/s).");
            return DiagnosticReport {
                evidence_gate_reason: reason.clone(),
                verdict_id: "insufficient_data".into(),
                verdict_label: "Insufficient Data".into(),
                proof: append_retiring_status(reason, input),
                winning_stall_line: "Workload mostly idle".into(),
                inactive_rules,
                ..DiagnosticReport::default()
            };
        }

        let (mut findings, mut verified_healthy, mut signals) =
            (Vec::new(), Vec::new(), RuleSignals::default());
        let mut preferred_finding = None;
        for rule in rules {
            let first_new_finding = findings.len();
            let previous_preferred_candidates = if preferred_finding.is_some() {
                signals
                    .preferred_verdict_id
                    .as_deref()
                    .zip(signals.preferred_proof.as_deref())
                    .map(|(id, proof)| preferred_candidate_keys(&findings, id, proof))
            } else {
                None
            };
            let previous_verdict_id = signals.preferred_verdict_id.clone();
            let previous_proof = signals.preferred_proof.clone();
            let previous_label = signals.preferred_verdict_label.clone();
            let previous_stall = signals.preferred_winning_stall.clone();
            rule(input, &mut findings, &mut verified_healthy, &mut signals);
            let preferred_signal_changed = signals.preferred_verdict_id != previous_verdict_id
                || signals.preferred_proof != previous_proof;
            if preferred_signal_changed {
                // These optional strings belong to the previous preferred signal unless this
                // callback supplied replacements alongside its new verdict/proof.
                if signals.preferred_verdict_id != previous_verdict_id
                    && signals.preferred_verdict_label == previous_label
                {
                    signals.preferred_verdict_label = None;
                }
                if signals.preferred_winning_stall == previous_stall {
                    signals.preferred_winning_stall = None;
                }
                preferred_finding = match (
                    signals.preferred_verdict_id.as_deref(),
                    signals.preferred_proof.as_deref(),
                ) {
                    (Some(id), Some(proof)) if !proof.trim().is_empty() => {
                        preferred_finding_from_callback(&findings, first_new_finding, id, proof)
                            .map(|index| findings[index].clone())
                    }
                    _ => None,
                };
            } else if let (Some(selected), Some(id), Some(proof)) = (
                preferred_finding.as_ref(),
                signals.preferred_verdict_id.as_deref(),
                signals.preferred_proof.as_deref(),
            ) {
                // Callbacks can reorder or replace existing entries. Preserve the
                // prior evidence only while no new exact or extension candidate appears.
                // Compare candidate multiplicities so in-place mutations are covered too.
                let current_candidates = preferred_candidate_keys(&findings, id, proof);
                let has_new_candidate =
                    previous_preferred_candidates
                        .as_deref()
                        .is_some_and(|previous| {
                            has_new_preferred_candidate(previous, &current_candidates)
                        });
                if has_new_candidate || unique_finding_index(&findings, selected).is_none() {
                    preferred_finding = None;
                }
            }
        }
        let preferred_finding = preferred_finding
            .as_ref()
            .and_then(|finding| unique_finding_index(&findings, finding));
        let gpu_bound = findings.iter().any(|f| f.rule_id == "win32.gpu_bound");
        let (verdict_id, verdict_label, winning_stall_line, proof, selected_finding) =
            resolve_verdict(
                input,
                &findings,
                &verified_healthy,
                &signals,
                gpu_bound,
                preferred_finding,
            );
        let needs_anchor = !matches!(
            verdict_id.as_str(),
            "win32_only_clear" | "insufficient_data" | "no_bottleneck_identified"
        );
        let matching = if needs_anchor {
            selected_finding.filter(|index| *index < findings.len())
        } else {
            None
        };
        let proof = matching.map_or_else(
            || append_retiring_status(proof, input),
            |index| selected_finding_proof(&findings[index], input),
        );
        for (index, finding) in findings.iter_mut().enumerate() {
            finding.is_primary_anchor = matching == Some(index);
        }
        if needs_anchor && matching.is_none() {
            findings.push(build_primary_anchor(
                input,
                &verdict_id,
                &verdict_label,
                &proof,
            ));
        }
        findings.sort_by(|a, b| {
            b.is_primary_anchor
                .cmp(&a.is_primary_anchor)
                .then_with(|| a.severity.cmp(&b.severity))
                .then_with(|| b.impact.total_cmp(&a.impact))
        });
        attach_profiler_notes(input, &mut findings);
        DiagnosticReport {
            ready: true,
            evidence_gate_passed: true,
            evidence_gate_reason: String::new(),
            verdict_id,
            verdict_label,
            proof,
            winning_stall_line,
            gpu_bound,
            findings,
            verified_healthy,
            inactive_rules,
        }
    }
}

fn compute_inactive_rules(input: &DiagnosticInput) -> Vec<String> {
    if input.no_pmu {
        return vec!["Hardware PMCs (No-PMU: Win32 OS rules active)".into()];
    }
    let mut out = Vec::new();
    if !input.has_pack(MetricPack::DcDemand) {
        out.push("DRAM/L3".into());
    } else if !input.has_pack(MetricPack::DcHwpf) {
        out.push("Dem/HWPF".into());
    }
    for (p, name) in [
        (MetricPack::L1L2Dc, "L1/L2 DC"),
        (MetricPack::Branches, "Branches"),
        (MetricPack::L1L2Ic, "I-Cache"),
        (MetricPack::ItlbFull, "iTLB"),
        (MetricPack::DtlbFull, "dTLB"),
        (MetricPack::CrossCcxLocks, "CCX/Locks"),
        (MetricPack::OpCacheDecode, "Op-Cache"),
        (MetricPack::StlfSplits, "STLF/Splits"),
    ] {
        if !input.has_pack(p) {
            out.push(name.into());
        }
    }
    out
}

fn win32_verdict_id(rule_id: &str) -> &'static str {
    match rule_id {
        "win32.gpu_bound" => "gpu_bound",
        "win32.dpc_irq_collision" => "win32_dpc_irq_collision",
        "win32.noisy_neighbor" => "win32_noisy_neighbor",
        "win32.priority_ecoqos" => "win32_priority_ecoqos",
        "win32.hard_page_faults" => "win32_hard_page_faults",
        "win32.ctx_sw_lock_storm" => "win32_ctx_sw_lock_storm",
        "win32.composed_flip" => "win32_composed_flip",
        "win32.jit_4k_itlb_residual" => "win32_jit_4k_itlb_residual",
        "win32.disk_io_stall" => "win32_disk_io_stall",
        "win32.frametime_spike_correlator" => "win32_frametime_spikes",
        _ => "win32_os_bottleneck",
    }
}

struct VerdictMeta {
    label: &'static str,
    scope: ActionScope,
    category: &'static str,
    jump_tab: u8,
    action: &'static str,
}

fn verdict_meta(verdict_id: &str) -> VerdictMeta {
    match verdict_id {
        "clock_throttling" => VerdictMeta { label: "Low effective CPU frequency", scope: ActionScope::OsHw, category: "Clock / Power", jump_tab: 1, action: "Check measured clock behavior, temperature and power limits." },
        "gpu_bound" => VerdictMeta { label: "GPU-Bound (CPU Headroom Available)", scope: ActionScope::OsTui, category: "GPU Saturation", jump_tab: 1, action: "Lower render resolution/upscaling or shader quality; Re-measure CPU and GPU frame timings after reducing GPU load." },
        "memory_latency_bound" => VerdictMeta { label: "Memory Latency Bound", scope: ActionScope::HwCode, category: "Memory Latency", jump_tab: 3, action: "Improve spatial locality, pack hot structs to 64B lines, or tighten DDR4 timings/FCLK." },
        "memory_bandwidth_queueing" => VerdictMeta { label: "Memory Bandwidth / Queueing", scope: ActionScope::HwBios, category: "Memory Bandwidth", jump_tab: 3, action: "Tighten DDR4 timings/FCLK or shrink streaming footprints to relieve memory controller queueing." },
        "l3_capacity_or_cross_ccx" => VerdictMeta { label: "L3 Capacity / Cross-CCX", scope: ActionScope::CodeOs, category: "L3 / Cross-CCX", jump_tab: 3, action: "Inspect cache misses and workload placement; test changes to locality." },
        "micro_arch_contention" => VerdictMeta { label: "Micro-Arch / Contention Bound", scope: ActionScope::CodeBuild, category: "Micro-Arch", jump_tab: 1, action: "Reduce false sharing, serialized locks, STLF mismatches, or 64B cache-line splits." },
        "frontend_code_bound" => VerdictMeta { label: "Frontend Code Bound", scope: ActionScope::CodeBuild, category: "Frontend Code", jump_tab: 3, action: "Apply PGO/llvm-bolt hot-cold splitting to fit hot loops inside 32 KiB L1i and 4K Op-Cache." },
        "branch_mispredict_bound" => VerdictMeta { label: "Branch Mispredict Bound", scope: ActionScope::CodeBuild, category: "Branch Prediction", jump_tab: 1, action: "Replace unpredictable branches with branchless CMOV/SIMD or apply PGO." },
        "tlb_translation_bound" => VerdictMeta { label: "TLB Translation Bound", scope: ActionScope::CodeOs, category: "TLB Translation", jump_tab: 4, action: "Back hot PE DLLs and heap arenas with 2 MiB large pages (Tab 4 / Tab 5)." },
        "smt_contention_bound" => VerdictMeta { label: "SMT Contention Bound", scope: ActionScope::OsTui, category: "SMT Contention", jump_tab: 7, action: "Clear hot thread affinity off occupied SMT sibling pairs onto idle physical cores." },
        "data_dependency_ilp_bound" => VerdictMeta { label: "Data-Dependency / ILP-Bound", scope: ActionScope::CodeBuild, category: "Core Execution / ILP", jump_tab: 8, action: "Break serial dependency chains: unroll accumulators, use contiguous arrays, enable PGO/LTO/AVX2. OS tweaks will not fix serial dependency latency." },
        "core_execution_bound" => VerdictMeta { label: "Possible Core Execution Bound", scope: ActionScope::CodeBuild, category: "Core Execution", jump_tab: 8, action: "Inspect hot-loop assembly, instruction dependencies, SIMD width and execution throughput; compare cycles per unit of work in an A/B run." },
        "core_execution_memory_overlap" => VerdictMeta { label: "Core Execution / Memory Overlap (Unresolved)", scope: ActionScope::CodeBuild, category: "Core Execution / Memory Overlap", jump_tab: 8, action: "Compare hot-loop instruction mix and cycles per unit of work at different working-set sizes; narrow PMU packs to memory traffic and latency, or use static assembly throughput analysis." },
        "core_execution_partial_evidence" => VerdictMeta { label: "Possible Core Execution Limit (Partial Evidence)", scope: ActionScope::CodeBuild, category: "Core Execution", jump_tab: 8, action: "Capture Kitchen Sink for wider PMU coverage and exact retiring, then narrow to the relevant packs; inspect hot-loop assembly and compare cycles per unit of work." },
        "win32_dpc_irq_collision" => VerdictMeta { label: "Win32 DPC/IRQ Collision", scope: ActionScope::OsTui, category: "Interrupts & DPC", jump_tab: 7, action: "Move driver MSI-X affinity off hot workload cores or pin workload away from CPU0." },
        "win32_noisy_neighbor" => VerdictMeta { label: "Win32 Background CPU Contention", scope: ActionScope::OsTui, category: "Background Contention", jump_tab: 7, action: "Pause or lower priority of competing background processes." },
        "win32_priority_ecoqos" => VerdictMeta { label: "Win32 Priority / EcoQoS Throttling", scope: ActionScope::OsTui, category: "Scheduling & QoS", jump_tab: 7, action: "Disable Efficiency Mode (EcoQoS) and restore Normal or Above Normal priority." },
        "win32_hard_page_faults" => VerdictMeta { label: "Win32 Memory Pressure / Hard Page Faults", scope: ActionScope::OsHw, category: "Memory Pressure", jump_tab: 5, action: "Close memory-heavy apps or add physical RAM to stop disk paging." },
        "win32_ctx_sw_lock_storm" => VerdictMeta { label: "Win32 Scheduler / Lock Contention", scope: ActionScope::CodeOs, category: "Scheduler & Locks", jump_tab: 7, action: "Reduce oversubscribed worker threads or shard contended locks." },
        "win32_composed_flip" => VerdictMeta { label: "Win32 DWM Composed Flip Overhead", scope: ActionScope::OsTui, category: "Display Presentation", jump_tab: 7, action: "Switch to Flip Model / Independent Flip and disable hooking overlays." },
        "win32_jit_4k_itlb_residual" => VerdictMeta { label: "Win32 4K JIT iTLB Residual", scope: ActionScope::CodeOs, category: "JIT / iTLB", jump_tab: 4, action: "Enable large-page JIT code-cache support in the runtime." },
        "win32_disk_io_stall" => VerdictMeta { label: "Win32 Storage I/O Activity", scope: ActionScope::OsHw, category: "Storage I/O", jump_tab: 5, action: "Move assets/pagefile to fast NVMe SSD and warm caches." },
        "win32_frametime_spikes" => VerdictMeta { label: "Win32 Frametime Spikes", scope: ActionScope::OsTui, category: "Frame Pacing", jump_tab: 7, action: "Inspect timestamp-aligned events before attributing spikes." },
        "win32_os_bottleneck" => VerdictMeta { label: "Win32 OS Bottleneck", scope: ActionScope::OsTui, category: "Win32 OS", jump_tab: 6, action: "Inspect top Win32 OS bottleneck findings." },
        "win32_only_clear" => VerdictMeta { label: "Win32 OS Diagnostics Clear", scope: ActionScope::OsTui, category: "Win32 OS", jump_tab: 6, action: "No Win32 OS bottleneck detected." },
        _ => VerdictMeta { label: "Insufficient Data", scope: ActionScope::OsTui, category: "Evidence Gate", jump_tab: 6, action: "Wait for >= 10 active samples." },
    }
}

fn finding_verdict(finding: &Finding) -> Option<&'static str> {
    Some(match finding.rule_id.as_str() {
        "pmu.dram_queueing_inflation" => "memory_bandwidth_queueing",
        "pmu.demand_dram_pointer_chase" => "memory_latency_bound",
        "pmu.branch_mispredict_bound" => "branch_mispredict_bound",
        "pmu.icache_capacity_pressure" | "uarch.opcache_thrashing" => "frontend_code_bound",
        "pmu.cross_ccx_spread" => "l3_capacity_or_cross_ccx",
        "pmu.large_page_failure_root_cause"
        | "pmu.pe_itlb_4k_modules"
        | "pmu.mimalloc_spillover"
        | "pmu.crt_heap_dtlb" => "tlb_translation_bound",
        "pmu.smt_hot_contention" => "smt_contention_bound",
        "pmu.clock_throttling" => "clock_throttling",
        "uarch.cross_ccx_cache_bouncing"
        | "uarch.serialized_lock_contention"
        | "uarch.stlf_interlocks"
        | "uarch.cache_line_splits" => "micro_arch_contention",
        id if id.starts_with("win32.") => win32_verdict_id(id),
        _ => return None,
    })
}

fn retiring_status(input: &DiagnosticInput) -> String {
    if !input.has_metric("retiring_pct") {
        return "Retiring unavailable".into();
    }

    let (approximation, qualifier) = if input.retiring_exact {
        ("", "exact")
    } else {
        ("~", "estimated")
    };
    format!(
        "Retiring {approximation}{:.1}% ({qualifier})",
        input.retiring_pct
    )
}

fn append_retiring_status(proof: String, input: &DiagnosticInput) -> String {
    format!("{proof}; {}", retiring_status(input))
}

fn selected_finding_evidence(finding: &Finding) -> String {
    let observed = finding
        .observed_metrics
        .iter()
        .filter_map(|(name, value)| {
            let name = name.trim();
            let value = value.trim();
            (!name.is_empty() && !value.is_empty() && !value.eq_ignore_ascii_case("unavailable"))
                .then(|| format!("{name}: {value}"))
        })
        .collect::<Vec<_>>();
    let evidence = if observed.is_empty() {
        let key_metric = finding.key_metric.trim();
        if key_metric.is_empty() || key_metric.eq_ignore_ascii_case("unavailable") {
            "no observed winning metric available".into()
        } else {
            format!("key metric: {key_metric}")
        }
    } else {
        observed.join(" | ")
    };
    evidence
}

fn selected_finding_proof(finding: &Finding, input: &DiagnosticInput) -> String {
    format!(
        "Selected finding \"{}\": Observed: {}; {}",
        finding.title,
        selected_finding_evidence(finding),
        retiring_status(input)
    )
}

fn is_exact_preferred_finding(finding: &Finding, verdict_id: &str, proof: &str) -> bool {
    finding_verdict(finding) == Some(verdict_id)
        && finding.why == proof
        && matches!(finding.severity, Severity::Hi | Severity::Md)
}

fn is_compatible_preferred_extension(finding: &Finding, proof: &str) -> bool {
    finding.is_primary_anchor
        && finding_verdict(finding).is_none()
        && (finding.why.is_empty() || finding.why == proof)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PreferredCandidateKind {
    Exact,
    Extension,
}

fn preferred_candidate_keys(
    findings: &[Finding],
    verdict_id: &str,
    proof: &str,
) -> Vec<(PreferredCandidateKind, String)> {
    findings
        .iter()
        .filter_map(|finding| {
            if is_exact_preferred_finding(finding, verdict_id, proof) {
                Some((PreferredCandidateKind::Exact, finding.rule_id.clone()))
            } else if is_compatible_preferred_extension(finding, proof) {
                Some((PreferredCandidateKind::Extension, finding.rule_id.clone()))
            } else {
                None
            }
        })
        .collect()
}

fn has_new_preferred_candidate(
    previous: &[(PreferredCandidateKind, String)],
    current: &[(PreferredCandidateKind, String)],
) -> bool {
    // Multiplicity matters: two findings with the same rule id are still ambiguous.
    let mut unmatched_previous = previous.to_vec();
    current.iter().any(|candidate| {
        if let Some(index) = unmatched_previous
            .iter()
            .position(|previous| previous == candidate)
        {
            unmatched_previous.swap_remove(index);
            false
        } else {
            true
        }
    })
}

fn preferred_finding_from_callback(
    findings: &[Finding],
    first_new_finding: usize,
    verdict_id: &str,
    proof: &str,
) -> Option<usize> {
    let candidates = findings.iter().enumerate().skip(first_new_finding);
    // Prefer a unique exact match. Two exact matches are ambiguous even when
    // only one is marked primary.
    let mut exact = candidates
        .clone()
        .filter(|(_, finding)| is_exact_preferred_finding(finding, verdict_id, proof));
    if let Some((index, _)) = exact.next() {
        return exact.next().is_none().then_some(index);
    }

    // Custom RuleEvaluator extensions may use an unmapped rule id and omit why.
    let mut extensions =
        candidates.filter(|(_, finding)| is_compatible_preferred_extension(finding, proof));
    let (index, _) = extensions.next()?;
    extensions.next().is_none().then_some(index)
}

fn unique_finding_index(findings: &[Finding], selected: &Finding) -> Option<usize> {
    let mut matching = findings
        .iter()
        .enumerate()
        .filter(|(_, finding)| *finding == selected);
    let (index, _) = matching.next()?;
    matching.next().is_none().then_some(index)
}

fn resolve_verdict(
    input: &DiagnosticInput,
    findings: &[Finding],
    healthy: &[HealthyCheck],
    signals: &RuleSignals,
    gpu_bound: bool,
    preferred_finding: Option<usize>,
) -> (String, String, String, String, Option<usize>) {
    if gpu_bound {
        if let Some(index) = findings.iter().position(|f| f.rule_id == "win32.gpu_bound") {
            let finding = &findings[index];
            return (
                "gpu_bound".into(),
                verdict_meta("gpu_bound").label.into(),
                selected_finding_evidence(finding),
                String::new(),
                Some(index),
            );
        }
    }
    if let (Some(id), Some(proof)) = (&signals.preferred_verdict_id, &signals.preferred_proof) {
        if !proof.trim().is_empty()
            && (id != "frontend_code_bound" || input.frontend_bound_supported())
        {
            let label = signals
                .preferred_verdict_label
                .clone()
                .unwrap_or_else(|| verdict_meta(id).label.into());
            let selected_finding = preferred_finding.filter(|index| *index < findings.len());
            // A free-form stall string has no finding identity and cannot be
            // reported as measured evidence when callback-local selection failed.
            let stall = selected_finding
                .map(|index| selected_finding_evidence(&findings[index]))
                .unwrap_or_else(|| "Winning stall evidence unavailable".into());
            let proof = if selected_finding.is_some() {
                String::new()
            } else {
                "Preferred verdict evidence unavailable: no unique callback-local finding".into()
            };
            return (id.clone(), label, stall, proof, selected_finding);
        }
    }
    if !input.no_pmu {
        if let Some((id, proof)) = high_ipc_execution_regime(input, findings) {
            return (
                id.into(),
                verdict_meta(id).label.into(),
                proof.clone(),
                proof,
                None,
            );
        }
        let t = &input.tier_cpi;
        let (ic_metric, ic_cpi) = match (
            input.has_metric("tier_cpi.l2_ic"),
            input.has_metric("tier_cpi.l2_ic_l3"),
        ) {
            (true, true) => ("tier_cpi.l2_ic_l3", t.l2_ic + t.l2_ic_l3),
            (true, false) => ("tier_cpi.l2_ic", t.l2_ic),
            (false, true) => ("tier_cpi.l2_ic_l3", t.l2_ic_l3),
            (false, false) => ("tier_cpi.l2_ic", t.l2_ic),
        };
        let dominant = [
            (
                "memory_latency_bound",
                "tier_cpi.dram",
                MetricPack::DcDemand,
                t.dram,
                0.35,
                "Modeled DRAM latency",
            ),
            (
                "l3_capacity_or_cross_ccx",
                "tier_cpi.l3_hit",
                MetricPack::DcDemand,
                t.l3_hit,
                0.25,
                "Modeled L3 latency",
            ),
            (
                "tlb_translation_bound",
                "tier_cpi.l2_dtlb",
                MetricPack::DtlbFull,
                t.l2_dtlb,
                0.20,
                "Modeled dTLB stalls",
            ),
            (
                "tlb_translation_bound",
                "tier_cpi.l2_itlb",
                MetricPack::ItlbFull,
                t.l2_itlb,
                0.20,
                "Modeled iTLB stalls",
            ),
            (
                "branch_mispredict_bound",
                "tier_cpi.branch",
                MetricPack::Branches,
                t.branch,
                0.20,
                "Modeled branch stalls",
            ),
            (
                "frontend_code_bound",
                ic_metric,
                MetricPack::L1L2Ic,
                ic_cpi,
                0.20,
                "Modeled instruction-cache stalls",
            ),
        ]
        .into_iter()
        .filter(|(_, name, pack, value, threshold, _)| {
            input.has_pack(*pack)
                && input.has_metric(name)
                && value >= threshold
                && (!matches!(*pack, MetricPack::L1L2Ic | MetricPack::ItlbFull)
                    || input.frontend_bound_supported())
        })
        .max_by(|a, b| a.3.total_cmp(&b.3));
        if let Some((id, _, _, cpi, _, description)) = dominant {
            let matching = findings
                .iter()
                .enumerate()
                .filter(|(_, finding)| {
                    matches!(finding.severity, Severity::Hi | Severity::Md)
                        && (finding_verdict(finding) == Some(id)
                            || (id == "memory_latency_bound"
                                && finding_verdict(finding) == Some("memory_bandwidth_queueing")))
                })
                .min_by(|(_, a), (_, b)| {
                    let rank =
                        |f: &Finding| usize::from(f.rule_id == "pmu.dram_queueing_inflation");
                    rank(b)
                        .cmp(&rank(a))
                        .then_with(|| a.severity.cmp(&b.severity))
                        .then_with(|| b.impact.total_cmp(&a.impact))
                });
            if let Some((index, finding)) = matching {
                let selected = finding_verdict(finding).expect("matching");
                return (
                    selected.into(),
                    verdict_meta(selected).label.into(),
                    selected_finding_evidence(finding),
                    String::new(),
                    Some(index),
                );
            }
            let proof =
                format!("{description}: {cpi:.2} CPI (modeled, not direct stall attribution)");
            return (
                id.into(),
                verdict_meta(id).label.into(),
                proof.clone(),
                proof,
                None,
            );
        }
        if ilp_exclusion(input, findings, healthy) {
            let coverage = if input.has_metric("dc_cross_ccx_mpki") {
                ""
            } else {
                " Cross-CCX fills unavailable on this CPU family."
            };
            let proof = format!("IPC {:.2} (< 1.10), and measured competing stall indicators below thresholds suggest a core execution/ILP ceiling; dependency chains are not directly observed.{coverage}", input.ipc);
            return (
                "data_dependency_ilp_bound".into(),
                verdict_meta("data_dependency_ilp_bound").label.into(),
                "Low IPC and Retiring with no measured dominant stall".into(),
                proof,
                None,
            );
        }
    }
    let top = findings
        .iter()
        .enumerate()
        .filter(|(_, finding)| {
            matches!(finding.severity, Severity::Hi | Severity::Md)
                && finding_verdict(finding).is_some()
                && (finding_verdict(finding) != Some("frontend_code_bound")
                    || input.frontend_bound_supported())
        })
        .min_by(|(_, a), (_, b)| {
            a.severity
                .cmp(&b.severity)
                .then_with(|| b.impact.total_cmp(&a.impact))
        });
    if let Some((index, top)) = top {
        let id = finding_verdict(top).expect("filtered");
        return (
            id.into(),
            verdict_meta(id).label.into(),
            selected_finding_evidence(top),
            String::new(),
            Some(index),
        );
    }
    if let Some(proof) = partial_execution_hint(input, findings) {
        let id = "core_execution_partial_evidence";
        return (
            id.into(),
            verdict_meta(id).label.into(),
            proof.clone(),
            proof,
            None,
        );
    }
    let (id, label) = if input.no_pmu {
        ("win32_only_clear", "No Win32 bottleneck identified")
    } else {
        ("no_bottleneck_identified", "No bottleneck identified")
    };
    (
        id.into(),
        label.into(),
        "No supported dominant bottleneck".into(),
        "Available evidence does not establish a dominant bottleneck; unavailable metrics are not healthy observations.".into(),
        None,
    )
}

/// Shared coverage gate for the full execution hypothesis and partial evidence hint.
fn execution_coverage_complete(input: &DiagnosticInput) -> bool {
    use MetricPack::*;
    let required_packs = [
        DcDemand,
        DcHwpf,
        L2Hwpf,
        L1L2Dc,
        L1L2Ic,
        Branches,
        ItlbFull,
        DtlbFull,
        CrossCcxLocks,
        OpCacheDecode,
        StlfSplits,
        ExactRetiring,
    ];
    let required_metrics = [
        "ipc",
        "actual_cpi",
        "retiring_pct",
        "modeled_cpi",
        "ooo_hidden_cpi",
        "tier_cpi.dram",
        "tier_cpi.l3_hit",
        "tier_cpi.l2_dc",
        "tier_cpi.l2_ic",
        "tier_cpi.l2_ic_l3",
        "tier_cpi.branch",
        "tier_cpi.l2_dtlb",
        "tier_cpi.l2_itlb",
        "dram_mpki",
        "dem_dram_mpki",
        "hwpf_dram_mpki",
        "l2_pf_dram_mpki",
        "l2_dc_excl_mpki",
        "branch_miss_mpki",
        "branch_miss_pct",
        "l2_ic_miss_mpki",
        "l1_ic_miss_mpki",
        "l2_itlb_mpki",
        "l2_dtlb_mpki",
        "locks_serial_mpki",
        "opcache_hit_pct",
        "legacy_decode_pct",
        "stlf_interlock_mpki",
        "misal_access_mpki",
    ];
    required_packs.into_iter().all(|pack| input.has_pack(pack))
        && input.has_metrics(&required_metrics)
        && !input.modeled_cpi_partial
        && input.retiring_exact
}

fn execution_l3_evidence(input: &DiagnosticInput) -> String {
    let hit = if input.has_metric("l3_hit_pct") {
        format!("L3 hit {:.1}%", input.l3_hit_pct)
    } else {
        "L3 hit rate unavailable".into()
    };
    let latency = if input.has_metric("l3_lat_ns") && input.l3_lat_ns > 0.0 {
        format!("measured L3 latency {:.1} ns", input.l3_lat_ns)
    } else {
        "L3 latency in ns unavailable".into()
    };
    let fallback = if input.has_metric("l3_lat_cyc") && input.l3_lat_cyc > 0.0 {
        ""
    } else {
        "; live L3 latency in cycles unavailable, any modeled DRAM CPI uses the configured latency fallback"
    };
    format!("{hit}; {latency}{fallback}")
}

/// Distinguish low modeled miss cost from substantial overlapped memory traffic.
/// Neither regime measures execution ports or the fraction of cycles stalled.
fn high_ipc_execution_regime(
    input: &DiagnosticInput,
    findings: &[Finding],
) -> Option<(&'static str, String)> {
    // Estimated retiring is derived from IPC and cannot independently support this inference.
    // Do not exclude a competing anomaly, even when its modeled CPI is small.
    if !execution_coverage_complete(input)
        || input.ipc < 2.5
        || input.actual_cpi <= 0.0
        || (input.ipc * input.actual_cpi - 1.0).abs() > 0.05
        || !(0.0..65.0).contains(&input.retiring_pct)
        || input.retiring_pct == 0.0
        || input.branch_miss_mpki >= 5.0
        || input.branch_miss_pct >= 3.5
        || input.l2_ic_miss_mpki >= 2.5
        || input.l1_ic_miss_mpki >= 15.0
        || input.l2_itlb_mpki >= 0.35
        || input.l2_dtlb_mpki >= 0.5
        || input.legacy_decode_pct >= 30.0
        || input.opcache_hit_pct <= 70.0
        || (input.opcache_hit_pct + input.legacy_decode_pct - 100.0).abs() >= 0.1
        || input.locks_serial_mpki >= 0.5
        || input.stlf_interlock_mpki >= 3.0
        || input.misal_access_mpki >= 10.0
        || (input.has_metric("l3_lat_ns") && input.l3_lat_ns >= 65.0)
        || (input.has_metric("l3_hit_pct") && input.l3_hit_pct < 80.0)
        || (input.has_metric("dc_cross_ccx_mpki") && input.dc_cross_ccx_mpki >= 0.5)
        || findings
            .iter()
            .any(|f| !f.rule_id.starts_with("pmu.hygiene_"))
    {
        return None;
    }
    let t = &input.tier_cpi;
    let frontend = t.branch + t.l2_ic + t.l2_ic_l3 + t.l2_itlb;
    let memory = t.l2_dc + t.l3_hit + t.dram + t.l2_dtlb;
    let actual = input.actual_cpi;
    let modeled = input.modeled_cpi;
    let hidden = input.ooo_hidden_cpi;
    // All constituents must reconcile; a default or partial zero is not evidence.
    if (frontend + memory - modeled).abs() > 0.01
        || ((modeled - actual).max(0.0) - hidden).abs() > 0.01
        || frontend > actual * 0.25
        || t.l2_dtlb > actual * 0.25
    {
        return None;
    }
    let coverage = if input.has_metric("dc_cross_ccx_mpki") {
        ""
    } else {
        "; cross-CCX fills unavailable"
    };
    let evidence = format!(
        "IPC {:.2}, actual {:.3} CPI, modeled fetch/branch/iTLB {:.3} CPI, memory {:.3} CPI, L2 data-hit traffic {:.2} MPKI{coverage}; {}",
        input.ipc, actual, frontend, memory, input.l2_dc_excl_mpki, execution_l3_evidence(input)
    );
    if modeled <= actual * 0.5 && input.dram_mpki < 1.5 {
        Some((
            "core_execution_bound",
            format!("{evidence}; modeled miss costs are low relative to actual CPI. Core execution or L1-hit throughput may be limiting; execution ports and unmeasured stalls are not directly observed."),
        ))
    } else if hidden >= actual && memory >= actual * 2.0 {
        // The modeled CPI exceeding actual CPI proves overlap within the latency model,
        // not zero exposed memory cost or saturation of a particular resource.
        Some((
            "core_execution_memory_overlap",
            format!("{evidence}; modeled minus actual is {hidden:.3} CPI (overlap estimate). Memory/MLP pressure and core execution are both plausible; overlap alone cannot establish memory saturation or a compute-only ceiling."),
        ))
    } else {
        None
    }
}

/// With partial presets, report only the observed frontend indicators. In particular,
/// an estimated retiring percentage and absent memory counters cannot exclude memory stalls.
fn partial_execution_hint(input: &DiagnosticInput, findings: &[Finding]) -> Option<String> {
    use MetricPack::*;
    if input.no_pmu
        || !input.has_metrics(&["ipc", "actual_cpi", "retiring_pct"])
        || input.ipc < 2.5
        || input.actual_cpi <= 0.0
        || (input.ipc * input.actual_cpi - 1.0).abs() > 0.05
        || !(0.0..65.0).contains(&input.retiring_pct)
        || input.retiring_pct == 0.0
        || findings
            .iter()
            .any(|f| !f.rule_id.starts_with("pmu.hygiene_"))
    {
        return None;
    }
    // A single measured elevated metric blocks the suggestion even if its coupled
    // counter is unavailable and therefore the normal anomaly rule could not fire.
    if [
        ("branch_miss_mpki", input.branch_miss_mpki, 5.0),
        ("branch_miss_pct", input.branch_miss_pct, 3.5),
        ("l2_ic_miss_mpki", input.l2_ic_miss_mpki, 2.5),
        ("l1_ic_miss_mpki", input.l1_ic_miss_mpki, 15.0),
        ("legacy_decode_pct", input.legacy_decode_pct, 30.0),
        ("l2_itlb_mpki", input.l2_itlb_mpki, 0.35),
        ("l2_dtlb_mpki", input.l2_dtlb_mpki, 0.5),
        ("locks_serial_mpki", input.locks_serial_mpki, 0.5),
        ("dc_cross_ccx_mpki", input.dc_cross_ccx_mpki, 0.5),
        ("stlf_interlock_mpki", input.stlf_interlock_mpki, 3.0),
        ("misal_access_mpki", input.misal_access_mpki, 10.0),
        ("dram_mpki", input.dram_mpki, 3.0),
        ("l3_lat_ns", input.l3_lat_ns, 65.0),
    ]
    .into_iter()
    .any(|(metric, value, limit)| input.has_metric(metric) && value >= limit)
        || (input.has_metric("opcache_hit_pct") && input.opcache_hit_pct <= 70.0)
        || (input.has_metric("l3_hit_pct") && input.l3_hit_pct < 80.0)
    {
        return None;
    }
    let mut observed = Vec::new();
    if input.has_pack(Branches) && input.has_metrics(&["branch_miss_mpki", "branch_miss_pct"]) {
        observed.push(format!(
            "branch misses {:.2} MPKI ({:.2}%)",
            input.branch_miss_mpki, input.branch_miss_pct
        ));
    }
    if input.has_pack(L1L2Ic) && input.has_metrics(&["l1_ic_miss_mpki", "l2_ic_miss_mpki"]) {
        observed.push(format!(
            "L1I/L2I misses {:.2}/{:.2} MPKI",
            input.l1_ic_miss_mpki, input.l2_ic_miss_mpki
        ));
    }
    if input.has_pack(OpCacheDecode)
        && input.has_metrics(&["opcache_hit_pct", "legacy_decode_pct"])
        && (input.opcache_hit_pct + input.legacy_decode_pct - 100.0).abs() < 0.1
    {
        observed.push(format!("op-cache hit {:.1}%", input.opcache_hit_pct));
    }
    if observed.is_empty() {
        return None;
    }
    if execution_coverage_complete(input) {
        return None;
    }
    let estimated = if input.retiring_exact {
        ""
    } else {
        " Retiring is estimated from IPC and supplies no independent slot evidence."
    };
    Some(format!("IPC {:.2}; observed {} below anomaly thresholds. Counter coverage is incomplete; memory/MLP or execution throughput could limit performance, and execution ports are not measured.{estimated} {}.", input.ipc, observed.join(", "), execution_l3_evidence(input)))
}

fn ilp_exclusion(input: &DiagnosticInput, findings: &[Finding], healthy: &[HealthyCheck]) -> bool {
    use MetricPack::*;
    let required_packs = [
        DcDemand,
        DcHwpf,
        L2Hwpf,
        L1L2Dc,
        L1L2Ic,
        Branches,
        ItlbFull,
        DtlbFull,
        CrossCcxLocks,
        OpCacheDecode,
        StlfSplits,
    ];
    let required_metrics = [
        "ipc",
        "actual_cpi",
        "modeled_cpi",
        "retiring_pct",
        "eff_ghz",
        "l3_miss_mpki",
        "dram_mpki",
        "dem_dram_mpki",
        "hwpf_dram_mpki",
        "l2_pf_dram_mpki",
        "l3_hit_pct",
        "l3_lat_ns",
        "l2_dc_excl_mpki",
        "l2_ic_miss_mpki",
        "l1_ic_miss_mpki",
        "branch_miss_mpki",
        "branch_miss_pct",
        "l2_itlb_mpki",
        "l1_itlb_miss_pct",
        "l2_dtlb_mpki",
        "locks_serial_mpki",
        "opcache_hit_pct",
        "legacy_decode_pct",
        "stlf_interlock_mpki",
        "misal_access_mpki",
        "tier_cpi.dram",
        "tier_cpi.l3_hit",
        "tier_cpi.l2_dc",
        "tier_cpi.l2_ic",
        "tier_cpi.branch",
        "tier_cpi.l2_dtlb",
        "tier_cpi.l2_itlb",
        "hard_page_faults_per_sec",
        "avail_phys_pct",
        "ctx_sw_per_sec",
        "sync_wait_pct",
        "cpu_sys_pct",
        "noisy_neighbors",
        "priority_class",
    ];
    required_packs.into_iter().all(|pack| input.has_pack(pack))
        && input.has_metrics(&required_metrics)
        && input.complete_topology()
        && input.cpu_topology.iter().all(|cpu| {
            cpu.valid_interrupts()
                .is_some_and(|(dpc, irq)| cpu.c0_pct < 60.0 || dpc + irq < 5.0)
        })
        && [
            "win32.gpu_bound",
            "win32.noisy_neighbor",
            "win32.priority_ecoqos",
            "win32.hard_page_faults",
            "win32.ctx_sw_lock_storm",
        ]
        .iter()
        .all(|id| healthy.iter().any(|check| check.rule_id == *id))
        && input.gpu_3d_pct.is_some_and(valid_pct)
        && input.ecoqos_active.is_some()
        && !input.priority_class.trim().is_empty()
        && input.ipc > 0.0
        && input.ipc < 1.1
        && input.actual_cpi >= 0.25
        && (input.actual_cpi * input.ipc - 1.0).abs() <= 0.05
        && input.retiring_pct > 0.0
        && input.retiring_pct < 22.0
        && input.modeled_cpi < 0.85
        && input.eff_ghz > 0.0
        && input.eff_ghz >= input.config.base_mhz / 1000.0 * 0.98
        && input.cpu_sys_pct < 10.0
        && input.l3_miss_mpki < 3.0
        && input.tier_cpi.l2_dtlb + input.tier_cpi.l2_itlb < 0.20
        && input.tier_cpi.l2_dc < 0.20
        && input.dram_mpki < 3.0
        && input.l3_hit_pct >= 80.0
        && input.l3_lat_ns < 65.0
        && input.l2_dc_excl_mpki < 5.0
        && input.l2_ic_miss_mpki < 2.5
        && input.l1_ic_miss_mpki < 15.0
        && input.branch_miss_mpki < 5.0
        && input.branch_miss_pct < 3.5
        && input.l2_itlb_mpki < 0.35
        && input.l1_itlb_miss_pct < 1.5
        && input.l2_dtlb_mpki < 0.50
        && (!input.has_metric("dc_cross_ccx_mpki") || input.dc_cross_ccx_mpki < 0.5)
        && input.locks_serial_mpki < 0.5
        && input.legacy_decode_pct < 30.0
        && input.opcache_hit_pct > 70.0
        && (input.legacy_decode_pct + input.opcache_hit_pct - 100.0).abs() < 0.1
        && input.stlf_interlock_mpki < 3.0
        && input.misal_access_mpki < 10.0
        && findings
            .iter()
            .all(|f| f.rule_id.starts_with("pmu.hygiene_"))
}

fn build_primary_anchor(
    input: &DiagnosticInput,
    verdict_id: &str,
    verdict_label: &str,
    proof: &str,
) -> Finding {
    let meta = verdict_meta(verdict_id);
    let is_ilp = verdict_id == "data_dependency_ilp_bound";
    let is_execution = matches!(
        verdict_id,
        "core_execution_bound"
            | "core_execution_memory_overlap"
            | "core_execution_partial_evidence"
    );
    Finding {
        rule_id: if is_ilp { "exclusion.data_dependency_ilp".into() } else { format!("anchor.{verdict_id}") },
        category: meta.category.into(),
        is_primary_anchor: true,
        severity: Severity::Md,
        scope: meta.scope,
        confidence: if verdict_id == "core_execution_partial_evidence" { Confidence::Low } else { Confidence::Med },
        impact: if is_ilp { (1.1 - input.ipc).max(0.1) * 100.0 } else { 0.0 },
        title: if is_ilp { "Possible Core Execution / ILP Ceiling".into() } else if is_execution { format!("Primary Hypothesis: {verdict_label}") } else { format!("Primary Bottleneck: {verdict_label}") },
        key_metric: proof.into(),
        est_gain: EstGain::Qualitative { label: if is_ilp { "Code ILP" } else if is_execution { "Cycles / work" } else { "Regime" }.into(), detail: proof.into() },
        why: proof.into(),
        action: meta.action.into(),
        cascade: if is_ilp { "Inspect hot code to determine whether serial dependencies or execution-port throughput limit IPC." } else if is_execution { "Compare instruction throughput and memory traffic per unit of useful work to isolate execution, cache throughput or latency; gains are not established by this capture." } else { "Enable additional PMU packs or inspect Tab 8 stack samples for deeper root-cause attribution." }.into(),
        jump_tab: meta.jump_tab,
        observed_metrics: vec![("Evidence".into(), proof.into())],
        profiler_note: None,
    }
}

fn attach_profiler_notes(input: &DiagnosticInput, findings: &mut [Finding]) {
    let on_cpu = input
        .top_on_cpu_fn
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let off_cpu = input
        .top_off_cpu_wait
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if on_cpu.is_none() && off_cpu.is_none() {
        return;
    }
    for f in findings {
        if f.profiler_note.is_some() {
            continue;
        }
        let note = match f.rule_id.as_str() {
            "win32.ctx_sw_lock_storm" | "win32.hard_page_faults" => off_cpu,
            "win32.disk_io_stall" | "win32.frametime_spike_correlator" => off_cpu.or(on_cpu),
            id if id == "win32.jit_4k_itlb_residual"
                || id.starts_with("pmu.")
                || id.starts_with("uarch.")
                || id.starts_with("anchor.")
                || id.starts_with("exclusion.") =>
            {
                on_cpu
            }
            _ => None,
        };
        if let Some(text) = note {
            f.profiler_note = Some(format!(
                "Window-wide profiler context (not causal attribution): {text}"
            ));
        }
    }
}
