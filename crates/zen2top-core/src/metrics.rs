//! Pure Zen 2 metric math: throughput, 6-wide Retiring %, the Exclusive CPI Stack,
//! bounded time-series ring buffers, and CCX / SMT-sibling aggregation (`AGENTS.md` §3.3, §3.4).
//!
//! The CPI stack is additive time, never normalized to 100%, and stalls are never subtracted
//! from Actual CPI; the gap between modeled and actual CPI is reported as `hidden_ooo_mlp`.

use std::collections::{BTreeMap, VecDeque};

use serde::{Deserialize, Serialize};

use crate::config::{LatencyConfig, Zen2Config};
use crate::csv_parser::{
    checked_ratio, valid_raw_count, CcxL3Row, CoreCounters, CoreCsvRow, CounterId, ParsedCoreCsv,
    ParsedL3Csv,
};
use crate::diagnostics::TierCpiSummary;
use crate::packs::MetricPack;

/// Zen 2 retires at most 6 macro-ops per cycle.
pub const ZEN2_RETIRE_WIDTH: f64 = 6.0;
/// A logical CPU at or above this C0% counts as actively running a thread.
pub const SMT_ACTIVE_C0_PCT: f64 = 15.0;
/// A logical CPU below this C0% counts as idle.
pub const SMT_IDLE_C0_PCT: f64 = 2.0;

fn observed_count(c: &CoreCounters, key: CounterId, value: f64) -> Option<f64> {
    (c.has_counter(key) && valid_raw_count(value)).then_some(value)
}

/// Cycles used for CPI/IPC. A measured zero or invalid APERF is not an absent counter.
pub fn effective_cycles(c: &CoreCounters) -> Option<f64> {
    if c.has_counter(CounterId::Aperf) {
        valid_raw_count(c.aperf).then_some(c.aperf)
    } else {
        observed_count(c, CounterId::Cycles, c.cycles)
    }
}

/// Live throughput paired with efficiency so thread-count drops cannot masquerade as IPC gains.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Throughput {
    pub inst_per_sec: f64,
    pub cyc_per_sec: f64,
    pub ipc: f64,
    pub actual_cpi: f64,
    pub inst_per_sec_valid: bool,
    pub cyc_per_sec_valid: bool,
    pub ipc_valid: bool,
    pub actual_cpi_valid: bool,
}

/// Derives `Inst/s`, `Cyc/s`, IPC and Actual CPI from one sample window of `interval_sec`.
pub fn compute_throughput(c: &CoreCounters, interval_sec: f64) -> Throughput {
    throughput_from_counts(
        observed_count(c, CounterId::Inst, c.inst),
        effective_cycles(c),
        interval_sec,
    )
}

fn throughput_from_counts(inst: Option<f64>, cyc: Option<f64>, interval_sec: f64) -> Throughput {
    let ips = inst.and_then(|v| checked_ratio(v, interval_sec));
    let cps = cyc.and_then(|v| checked_ratio(v, interval_sec));
    let ipc = inst.zip(cyc).and_then(|(i, c)| checked_ratio(i, c));
    let cpi = inst.zip(cyc).and_then(|(i, c)| checked_ratio(c, i));
    Throughput {
        inst_per_sec: ips.unwrap_or_default(),
        cyc_per_sec: cps.unwrap_or_default(),
        ipc: ipc.unwrap_or_default(),
        actual_cpi: cpi.unwrap_or_default(),
        inst_per_sec_valid: ips.is_some(),
        cyc_per_sec_valid: cps.is_some(),
        ipc_valid: ipc.is_some(),
        actual_cpi_valid: cpi.is_some(),
    }
}

/// 6-wide Retiring %; `exact == false` means the value is an estimate (`Ret ~XX%`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Retiring {
    pub pct: f64,
    pub exact: bool,
    pub valid: bool,
}

/// Exact `ret_uops / (6 * cycles)` when `ExactRetiring` (`0x4300C1`) is active, otherwise
/// `IPC * uops_per_inst / 6` (zero extra PMCs). Both are clamped to `0..=100`.
pub fn compute_retiring(c: &CoreCounters, uops_per_inst: f64, exact_active: bool) -> Retiring {
    let cyc = effective_cycles(c);
    retiring_from_counts(c, cyc, uops_per_inst, exact_active, || {
        observed_count(c, CounterId::Inst, c.inst)
            .zip(cyc)
            .and_then(|(inst, cycles)| checked_ratio(inst, cycles))
    })
}

fn retiring_from_counts(
    c: &CoreCounters,
    cyc: Option<f64>,
    uops_per_inst: f64,
    exact_active: bool,
    ipc: impl FnOnce() -> Option<f64>,
) -> Retiring {
    let exact = exact_active && c.has_counter(CounterId::RetUops);
    let ratio = if exact {
        valid_raw_count(c.ret_uops)
            .then_some(c.ret_uops)
            .zip(cyc)
            .and_then(|(ops, cycles)| checked_ratio(ops, ZEN2_RETIRE_WIDTH * cycles))
    } else if uops_per_inst.is_finite() && uops_per_inst > 0.0 {
        ipc().and_then(|ipc| checked_ratio(ipc * uops_per_inst, ZEN2_RETIRE_WIDTH))
    } else {
        None
    };
    Retiring {
        pct: ratio.unwrap_or_default().clamp(0.0, 1.0) * 100.0,
        exact: exact && ratio.is_some(),
        valid: ratio.is_some(),
    }
}

/// One stack tier: events per kilo-instruction, assumed latency, and `mpki / 1000 * latency`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct TierStall {
    pub mpki: f64,
    pub latency_cyc: f64,
    pub cpi: f64,
    pub valid: bool,
}

fn tier(events: Option<f64>, inst: f64, latency_cyc: f64) -> TierStall {
    if !latency_cyc.is_finite() || latency_cyc <= 0.0 {
        return TierStall::default();
    }
    let Some(events) = events else {
        return TierStall::default();
    };
    // Both counts have already been validated as exact integers below 2^53;
    // inst is positive, so MPKI cannot overflow or have a zero denominator.
    let mpki = events.max(0.0) * 1000.0 / inst;
    let cpi = mpki / 1000.0 * latency_cyc;
    if !cpi.is_finite() {
        return TierStall::default();
    }
    TierStall {
        mpki,
        latency_cyc,
        cpi,
        valid: true,
    }
}

/// Two-line Exclusive CPI Stack: Actual CPI (line 1) vs. modeled Flush + MLP tiers (line 2).
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct CpiStack {
    pub actual_cpi: f64,
    /// Flush group: pipeline restarts (branch mispredicts, iTLB walks).
    pub branch: TierStall,
    /// Fetch group: modeled instruction-cache fetch pressure (incl. L1i HWPF / wrong-path).
    pub l2_ic: TierStall,
    /// L2 instruction misses priced at assumed L3 latency, not observed L3 instruction hits.
    pub l2_ic_l3: TierStall,
    pub l2_itlb: TierStall,
    /// MLP group: back-end misses the out-of-order core can overlap.
    pub l2_dc: TierStall,
    /// Demand data refills from other caches, including LLC/peer cache on Zen 2.
    pub l3_hit: TierStall,
    pub dram: TierStall,
    pub l2_dtlb: TierStall,
    pub flush_cpi: f64,
    #[serde(default)]
    pub fetch_cpi: f64,
    pub mlp_cpi: f64,
    pub modeled_cpi: f64,
    /// `max(0, modeled - actual)`: aggregate model excess, not measured per-tier hidden cycles.
    pub hidden_ooo_mlp: f64,
    /// `true` when the DRAM tier used the live measured `l3_lat` instead of the config fallback.
    pub dram_latency_live: bool,
    /// All modeled constituent tiers were observed.
    pub modeled_complete: bool,
    pub actual_cpi_valid: bool,
}

impl CpiStack {
    /// Returns `true` when at least one modeled stall tier is valid.
    pub fn has_any_valid_tier(&self) -> bool {
        self.branch.valid
            || self.l2_ic.valid
            || self.l2_ic_l3.valid
            || self.l2_itlb.valid
            || self.l2_dc.valid
            || self.l3_hit.valid
            || self.dram.valid
            || self.l2_dtlb.valid
    }
}

impl From<&CpiStack> for TierCpiSummary {
    fn from(s: &CpiStack) -> Self {
        Self {
            dram: s.dram.cpi,
            l3_hit: s.l3_hit.cpi,
            l2_dc: s.l2_dc.cpi,
            l2_ic: s.l2_ic.cpi,
            l2_ic_l3: s.l2_ic_l3.cpi,
            branch: s.branch.cpi,
            l2_dtlb: s.l2_dtlb.cpi,
            l2_itlb: s.l2_itlb.cpi,
        }
    }
}

/// Builds the Exclusive CPI Stack, preferring observed L2-hit events and falling
/// back to the legacy clamped L1-minus-L2 estimate when those events are absent.
/// The DRAM tier uses
/// `live_dram_lat_cyc` when it is finite and positive, else `lat.dram_fallback`.
pub fn compute_cpi_stack(
    c: &CoreCounters,
    lat: &LatencyConfig,
    live_dram_lat_cyc: Option<f64>,
) -> CpiStack {
    let inst = observed_count(c, CounterId::Inst, c.inst);
    let actual_cpi = effective_cycles(c)
        .zip(inst)
        .and_then(|(cycles, inst)| checked_ratio(cycles, inst));
    compute_selected_cpi_stack(c, lat, live_dram_lat_cyc, inst, actual_cpi, |_| true)
}

fn compute_selected_cpi_stack(
    c: &CoreCounters,
    lat: &LatencyConfig,
    live_dram_lat_cyc: Option<f64>,
    inst: Option<f64>,
    actual_cpi: Option<f64>,
    active: impl Fn(MetricPack) -> bool,
) -> CpiStack {
    use MetricPack::*;
    let Some(inst) = inst.filter(|v| *v > 0.0) else {
        return CpiStack::default();
    };
    let live = live_dram_lat_cyc.filter(|l| l.is_finite() && *l > 0.0);
    let single_tier = |pack, key, events, latency| {
        if active(pack) {
            tier(observed_count(c, key, events), inst, latency)
        } else {
            TierStall::default()
        }
    };
    let exclusive_tier = |pack, l1_key, l1, l2_key, l2| {
        if active(pack) {
            let events = observed_count(c, l1_key, l1)
                .zip(observed_count(c, l2_key, l2))
                .map(|(l1, l2)| l1 - l2);
            tier(events, inst, lat.l2_hit)
        } else {
            TierStall::default()
        }
    };
    let branch = single_tier(
        Branches,
        CounterId::BranchMiss,
        c.branch_miss,
        lat.branch_mispredict,
    );
    let l2_ic = if active(DirectL2Hits) && c.has_counter(CounterId::L2IcHit) {
        single_tier(DirectL2Hits, CounterId::L2IcHit, c.l2_ic_hit, lat.l2_hit)
    } else {
        exclusive_tier(
            L1L2Ic,
            CounterId::L1IcMiss,
            c.l1_ic_miss,
            CounterId::L2IcMiss,
            c.l2_ic_miss,
        )
    };
    let l2_ic_l3 = single_tier(L1L2Ic, CounterId::L2IcMiss, c.l2_ic_miss, lat.l3_hit);
    let l2_itlb = single_tier(
        ItlbFull,
        CounterId::L2ItlbMiss,
        c.l2_itlb_miss,
        lat.l2_itlb_walk,
    );
    let l2_dc = if active(DirectL2Hits) && c.has_counter(CounterId::L2DcHit) {
        single_tier(DirectL2Hits, CounterId::L2DcHit, c.l2_dc_hit, lat.l2_hit)
    } else {
        exclusive_tier(
            L1L2Dc,
            CounterId::L1DcMiss,
            c.l1_dc_miss,
            CounterId::L2DcMiss,
            c.l2_dc_miss,
        )
    };
    let l3_hit = single_tier(DcDemand, CounterId::DcDemL3, c.dc_dem_l3, lat.l3_hit);
    let dram = single_tier(
        DcDemand,
        CounterId::DcDemDram,
        c.dc_dem_dram,
        live.unwrap_or(lat.dram_fallback),
    );
    let l2_dtlb = single_tier(
        DtlbFull,
        CounterId::L2DtlbMiss,
        c.l2_dtlb_miss,
        lat.l2_dtlb_walk,
    );
    let flush_cpi = branch.cpi + l2_itlb.cpi;
    let fetch_cpi = l2_ic.cpi + l2_ic_l3.cpi;
    let mlp_cpi = l2_dc.cpi + l3_hit.cpi + dram.cpi + l2_dtlb.cpi;
    let modeled_cpi = flush_cpi + fetch_cpi + mlp_cpi;
    let modeled_complete = branch.valid
        && l2_ic.valid
        && l2_ic_l3.valid
        && l2_itlb.valid
        && l2_dc.valid
        && l3_hit.valid
        && dram.valid
        && l2_dtlb.valid
        && modeled_cpi.is_finite();
    let finite_or_zero = |value: f64| if value.is_finite() { value } else { 0.0 };
    CpiStack {
        actual_cpi: actual_cpi.unwrap_or_default(),
        branch,
        l2_ic,
        l2_ic_l3,
        l2_itlb,
        l2_dc,
        l3_hit,
        dram,
        l2_dtlb,
        flush_cpi: finite_or_zero(flush_cpi),
        fetch_cpi: finite_or_zero(fetch_cpi),
        mlp_cpi: finite_or_zero(mlp_cpi),
        modeled_cpi: finite_or_zero(modeled_cpi),
        hidden_ooo_mlp: if let Some(actual) = actual_cpi.filter(|_| modeled_complete) {
            (modeled_cpi - actual).max(0.0)
        } else {
            0.0
        },
        dram_latency_live: dram.valid && live.is_some(),
        modeled_complete,
        actual_cpi_valid: actual_cpi.is_some(),
    }
}

/// Time constant (seconds) for the opposing stall stack's 5-second rolling-average ghost ticks.
pub const STALL_GHOST_TAU_SEC: f64 = 5.0;
/// Continuous low-demand hold (seconds) required before stepping down to a tighter CPI gear.
pub const STALL_GEAR_STEP_DOWN_HOLD_SEC: f64 = 3.0;

/// User-controlled scale lock for the linear absolute-CPI stall stack.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum StallGearLock {
    #[default]
    Auto,
    Lock1c,
    Lock2_5c,
    Lock4c,
}

impl StallGearLock {
    /// Cycles through Auto -> 1.0c -> 2.5c -> 4.0c -> Auto for TUI Overview (`g`).
    pub const fn cycle_tui(self) -> Self {
        match self {
            Self::Auto => Self::Lock1c,
            Self::Lock1c => Self::Lock2_5c,
            Self::Lock2_5c => Self::Lock4c,
            Self::Lock4c => Self::Auto,
        }
    }

    pub const fn ceiling(self) -> Option<f64> {
        match self {
            Self::Auto => None,
            Self::Lock1c => Some(1.0),
            Self::Lock2_5c => Some(2.5),
            Self::Lock4c => Some(4.0),
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Lock1c => "Locked 1.0c",
            Self::Lock2_5c => "Locked 2.5c",
            Self::Lock4c => "Locked 4.0c",
        }
    }
}

/// Live derived state for Opposing Bookends rendering across TUI, RTSS, and TrafficMonitor.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct StallStackDynamics {
    /// Active 2-gear ceiling (`1.0` or `2.5`, or locked value) for RTSS and TrafficMonitor.
    pub gear_ceiling_2: f64,
    /// Active 3-gear ceiling (`1.0`, `2.5`, or `4.0`) for TUI Overview (or locked value).
    pub gear_ceiling_tui: f64,
    /// `max(fetch_cpi + data_cpi, tlb_cpi + br_cpi)` driving gear selection.
    pub demand_cpi: f64,
    pub clipped_2: bool,
    pub clipped_tui: bool,
    /// 5-second time-weighted EMA of `fetch_cpi` (`l2_ic + l2_ic_l3`).
    pub fetch_ghost_cpi: Option<f64>,
    /// 5-second time-weighted EMA of `data_cpi` (`l2_dc + l3_hit + dram`).
    pub data_ghost_cpi: Option<f64>,
    pub valid: bool,
}

impl Default for StallStackDynamics {
    fn default() -> Self {
        Self {
            gear_ceiling_2: 2.5,
            gear_ceiling_tui: 2.5,
            demand_cpi: 0.0,
            clipped_2: false,
            clipped_tui: false,
            fetch_ghost_cpi: None,
            data_ghost_cpi: None,
            valid: false,
        }
    }
}

impl StallStackDynamics {
    /// Effective full-scale span for 2-gear surfaces; expands proportionally if clipped so
    /// opposing FETCH and DATA stacks never overlap.
    pub fn effective_span_2(&self) -> f64 {
        self.gear_ceiling_2.max(self.demand_cpi).max(0.01)
    }

    /// Effective full-scale span for TUI Overview; expands proportionally if clipped so
    /// opposing FETCH and DATA stacks never overlap.
    pub fn effective_span_tui(&self) -> f64 {
        self.gear_ceiling_tui.max(self.demand_cpi).max(0.01)
    }
}

/// Stateful hysteresis gear selector and 5-second EMA ghost-tick tracker for the stall stack.
#[derive(Debug, Clone)]
pub struct StallStackTracker {
    gear_2: f64,
    below_2_sec: f64,
    gear_3: f64,
    below_3_sec: f64,
    lock: StallGearLock,
    fetch_ghost: Option<f64>,
    data_ghost: Option<f64>,
}

impl Default for StallStackTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl StallStackTracker {
    pub fn new() -> Self {
        Self {
            gear_2: 1.0,
            below_2_sec: 0.0,
            gear_3: 1.0,
            below_3_sec: 0.0,
            lock: StallGearLock::Auto,
            fetch_ghost: None,
            data_ghost: None,
        }
    }

    pub fn set_lock(&mut self, lock: StallGearLock) {
        self.lock = lock;
    }

    pub fn lock(&self) -> StallGearLock {
        self.lock
    }

    /// Resets auto-gear timers and 5-second ghost EMAs while preserving any manual lock.
    pub fn reset(&mut self) {
        self.gear_2 = 1.0;
        self.below_2_sec = 0.0;
        self.gear_3 = 1.0;
        self.below_3_sec = 0.0;
        self.fetch_ghost = None;
        self.data_ghost = None;
    }

    fn stack_groups(stack: &CpiStack) -> (Option<f64>, Option<f64>, f64) {
        let fetch = (stack.l2_ic.valid || stack.l2_ic_l3.valid).then(|| {
            (if stack.l2_ic.valid {
                stack.l2_ic.cpi.max(0.0)
            } else {
                0.0
            }) + (if stack.l2_ic_l3.valid {
                stack.l2_ic_l3.cpi.max(0.0)
            } else {
                0.0
            })
        });
        let data = (stack.l2_dc.valid || stack.l3_hit.valid || stack.dram.valid).then(|| {
            (if stack.l2_dc.valid {
                stack.l2_dc.cpi.max(0.0)
            } else {
                0.0
            }) + (if stack.l3_hit.valid {
                stack.l3_hit.cpi.max(0.0)
            } else {
                0.0
            }) + (if stack.dram.valid {
                stack.dram.cpi.max(0.0)
            } else {
                0.0
            })
        });
        let tlb = (if stack.l2_itlb.valid {
            stack.l2_itlb.cpi.max(0.0)
        } else {
            0.0
        }) + (if stack.l2_dtlb.valid {
            stack.l2_dtlb.cpi.max(0.0)
        } else {
            0.0
        });
        let br = if stack.branch.valid {
            stack.branch.cpi.max(0.0)
        } else {
            0.0
        };
        let demand = (fetch.unwrap_or(0.0) + data.unwrap_or(0.0)).max(tlb + br);
        (fetch, data, if demand.is_finite() { demand } else { 0.0 })
    }

    /// Evaluates current gear/ghost dynamics without advancing timers or EMAs.
    pub fn snapshot(&self, stack: &CpiStack) -> StallStackDynamics {
        let valid = stack.has_any_valid_tier();
        let (_, _, demand_cpi) = Self::stack_groups(stack);
        let gear_ceiling_2 = match self.lock {
            StallGearLock::Lock1c => 1.0,
            StallGearLock::Lock2_5c => 2.5,
            StallGearLock::Lock4c => 4.0,
            StallGearLock::Auto => self.gear_2,
        };
        let gear_ceiling_tui = self.lock.ceiling().unwrap_or(self.gear_3);
        StallStackDynamics {
            gear_ceiling_2,
            gear_ceiling_tui,
            demand_cpi: if valid { demand_cpi } else { 0.0 },
            clipped_2: valid && demand_cpi > gear_ceiling_2,
            clipped_tui: valid && demand_cpi > gear_ceiling_tui,
            fetch_ghost_cpi: valid.then_some(self.fetch_ghost).flatten(),
            data_ghost_cpi: valid.then_some(self.data_ghost).flatten(),
            valid,
        }
    }

    /// Advances hysteresis gear timers and 5-second ghost EMAs on a fresh PMU sample.
    pub fn update(&mut self, stack: &CpiStack, dt_sec: f64) -> StallStackDynamics {
        if !stack.has_any_valid_tier() {
            return self.snapshot(stack);
        }
        let dt = if dt_sec.is_finite() && dt_sec > 0.0 {
            dt_sec.clamp(0.05, 2.0)
        } else {
            0.5
        };
        let (fetch, data, demand) = Self::stack_groups(stack);

        // 2-Gear auto hysteresis (RTSS / TrafficMonitor): 1.0c (fast) <-> 2.5c (default).
        if self.gear_2 <= 1.0 {
            if demand > 0.92 {
                self.gear_2 = 2.5;
                self.below_2_sec = 0.0;
            }
        } else if demand < 0.70 {
            self.below_2_sec += dt;
            if self.below_2_sec >= STALL_GEAR_STEP_DOWN_HOLD_SEC {
                self.gear_2 = 1.0;
                self.below_2_sec = 0.0;
            }
        } else {
            self.below_2_sec = 0.0;
        }

        // 3-Gear auto hysteresis (TUI): 1.0c <-> 2.5c <-> 4.0c.
        if demand > 2.35 {
            self.gear_3 = 4.0;
            self.below_3_sec = 0.0;
        } else if self.gear_3 <= 1.0 {
            if demand > 0.85 {
                self.gear_3 = 2.5;
                self.below_3_sec = 0.0;
            }
        } else if self.gear_3 <= 2.5 {
            if demand < 0.65 {
                self.below_3_sec += dt;
                if self.below_3_sec >= STALL_GEAR_STEP_DOWN_HOLD_SEC {
                    self.gear_3 = 1.0;
                    self.below_3_sec = 0.0;
                }
            } else {
                self.below_3_sec = 0.0;
            }
        } else if demand < 1.95 {
            self.below_3_sec += dt;
            if self.below_3_sec >= STALL_GEAR_STEP_DOWN_HOLD_SEC {
                self.gear_3 = if demand < 0.65 { 1.0 } else { 2.5 };
                self.below_3_sec = 0.0;
            }
        } else {
            self.below_3_sec = 0.0;
        }

        // 5-second time-weighted EMA ghost ticks (seeded on first valid observation).
        let alpha = 1.0 - (-dt / STALL_GHOST_TAU_SEC).exp();
        if let Some(f) = fetch {
            self.fetch_ghost = Some(match self.fetch_ghost {
                Some(prev) => prev + alpha * (f - prev),
                None => f,
            });
        }
        if let Some(d) = data {
            self.data_ghost = Some(match self.data_ghost {
                Some(prev) => prev + alpha * (d - prev),
                None => d,
            });
        }

        self.snapshot(stack)
    }
}

/// Independent Zen 2 pipeline cycle and operation proxies, plus a six-wide
/// operation-count budget. Cycle proxies cannot partition undispatched slots
/// into exclusive frontend/backend causes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct PipelineStalls {
    /// Cycles with an empty micro-op queue (A9), relative to measured cycles.
    pub frontend_pct: Option<f64>,
    /// Maximum of the observed AE/FF and AF/7F event unions, if scope is comparable.
    pub backend_lower_pct: Option<f64>,
    /// Sum capped at 100%; the overlap is unknown. This bounds only the
    /// union of observed event families, not all backend stall cycles.
    pub backend_upper_pct: Option<f64>,
    pub backend_ae_pct: Option<f64>,
    pub backend_af_pct: Option<f64>,
    /// Dispatched minus retired ops, divided by dispatched ops. This is
    /// an operation-count proxy; it is not mispredicted cycles or slot loss.
    pub speculation_ops_pct: Option<f64>,
    /// Dispatched minus retired ops, relative to six slots per measured cycle.
    /// This is a count-derived estimate, not directly measured flush slots.
    #[serde(default)]
    pub flush_slots_pct: Option<f64>,
    /// Unused dispatch capacity, relative to six slots per measured cycle.
    #[serde(default)]
    pub undispatched_slots_pct: Option<f64>,
}

/// Independent fractions of cycles in which a dispatch group stalls on a
/// selected resource. These are not queue occupancy or exclusive shares.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct BackendQueues6 {
    /// Matisse AF/20 retire-token stall cycles; not occupancy.
    pub retire_pct: Option<f64>,
    /// Integer scheduler miscellaneous resource stalls, not occupancy.
    pub int_misc_pct: Option<f64>,
    /// Combined AF/5F integer scheduler / AGU stall cycles; not occupancy.
    pub alu_pct: Option<f64>,
    pub load_queue_pct: Option<f64>,
    pub store_queue_pct: Option<f64>,
    pub fp_sched_pct: Option<f64>,
    /// Integer physical register file unavailable (AE/01).
    pub prf_pct: Option<f64>,
}

fn stall_cycle_pct(c: &CoreCounters, id: CounterId, count: f64) -> Option<f64> {
    observed_count(c, id, count)
        .zip(effective_cycles(c))
        // Validate the ratio of sums for the requested scope/window.
        // Mux scaling can make a short-window estimate exceed APERF.
        // Do not silently clamp it to an apparent 100% stall.
        .filter(|(count, cycles)| count <= cycles)
        .and_then(|(count, cycles)| checked_ratio(count * 100.0, cycles))
}

/// Compute pipeline proxies for a single consistently scoped measurement.
/// The plan couples AE/AF and, when selected, AA decoder/op-cache with C1.
/// APERF or the existing cycles fallback is the measured denominator;
/// hardware/thread scope and multiplex scaling can still affect estimates.
pub fn compute_pipeline_stalls(c: &CoreCounters) -> PipelineStalls {
    let frontend_pct = stall_cycle_pct(c, CounterId::FeQueueEmpty, c.fe_queue_empty);
    let backend_ae_pct = stall_cycle_pct(c, CounterId::BeStallAe, c.be_stall_ae);
    let backend_af_pct = stall_cycle_pct(c, CounterId::BeStallAfAll, c.be_stall_af_all);
    let bounds = backend_ae_pct.zip(backend_af_pct);
    let ops = observed_count(c, CounterId::DecUops, c.dec_uops)
        .zip(observed_count(c, CounterId::OcUops, c.oc_uops))
        .zip(observed_count(c, CounterId::RetUops, c.ret_uops))
        .map(|((decoder, opcache), retired)| (decoder + opcache, retired))
        .filter(|(dispatched, retired)| dispatched.is_finite() && dispatched >= retired);
    // Counts can differ because operations cross the sample boundary or C1
    // includes assists. A negative excess is not a measured zero.
    let speculation_ops_pct = ops.and_then(|(dispatched, retired)| {
        checked_ratio((dispatched - retired) * 100.0, dispatched)
    });
    let slot_budget = ops
        .zip(effective_cycles(c))
        .and_then(|((dispatched, retired), cycles)| {
            let capacity = ZEN2_RETIRE_WIDTH * cycles;
            // Validate at the requested aggregate scope, never clamp an
            // inconsistent operation count into an apparent measured share.
            if !capacity.is_finite() || capacity <= 0.0 || dispatched > capacity {
                return None;
            }
            Some((
                (dispatched - retired) / capacity * 100.0,
                (capacity - dispatched) / capacity * 100.0,
            ))
        });
    PipelineStalls {
        frontend_pct,
        backend_lower_pct: bounds.map(|(ae, af)| ae.max(af)),
        backend_upper_pct: bounds.map(|(ae, af)| (ae + af).min(100.0)),
        backend_ae_pct,
        backend_af_pct,
        speculation_ops_pct,
        flush_slots_pct: slot_budget.map(|(flush, _)| flush),
        undispatched_slots_pct: slot_budget.map(|(_, undispatched)| undispatched),
    }
}

pub fn compute_backend_queues6(c: &CoreCounters) -> BackendQueues6 {
    BackendQueues6 {
        retire_pct: stall_cycle_pct(c, CounterId::BeRetire, c.be_retire),
        int_misc_pct: stall_cycle_pct(c, CounterId::BeIntMisc, c.be_int_misc),
        alu_pct: stall_cycle_pct(c, CounterId::BeIntAgu, c.be_int_agu),
        load_queue_pct: stall_cycle_pct(c, CounterId::BeLoadQueue, c.be_load_queue),
        store_queue_pct: stall_cycle_pct(c, CounterId::BeStoreQueue, c.be_store_queue),
        fp_sched_pct: stall_cycle_pct(c, CounterId::BeFpSched, c.be_fp_sched),
        prf_pct: stall_cycle_pct(c, CounterId::BeIntPrf, c.be_int_prf),
    }
}

/// All per-sample core metrics for one aggregate window.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct CoreMetrics {
    pub throughput: Throughput,
    pub retiring: Retiring,
    pub cpi_stack: CpiStack,
    #[serde(default)]
    pub pipeline_stalls: PipelineStalls,
    #[serde(default)]
    pub backend_queues6: BackendQueues6,
}

/// Computes throughput, Retiring % and the CPI stack from counters, config and active packs.
pub fn compute_core_metrics(
    c: &CoreCounters,
    cfg: &Zen2Config,
    packs: &[MetricPack],
    l3: Option<&CcxL3Row>,
    interval_sec: f64,
) -> CoreMetrics {
    let inst = observed_count(c, CounterId::Inst, c.inst);
    let cycles = effective_cycles(c);
    let throughput = throughput_from_counts(inst, cycles, interval_sec);
    let active_packs = packs
        .iter()
        .fold(0u16, |mask, pack| mask | (1 << pack.canonical_index()));
    let active = |pack: MetricPack| active_packs & (1 << pack.canonical_index()) != 0;
    CoreMetrics {
        throughput,
        retiring: retiring_from_counts(
            c,
            cycles,
            cfg.retiring.uops_per_inst,
            active(MetricPack::ExactRetiring),
            || throughput.ipc_valid.then_some(throughput.ipc),
        ),
        cpi_stack: compute_selected_cpi_stack(
            c,
            &cfg.latencies,
            l3.filter(|r| r.lat_cyc_valid).map(|r| r.lat_cyc),
            inst,
            throughput.actual_cpi_valid.then_some(throughput.actual_cpi),
            active,
        ),
        pipeline_stalls: if active(MetricPack::PipelineStalls) {
            let mut stalls = compute_pipeline_stalls(c);
            if !active(MetricPack::OpCacheDecode) || !active(MetricPack::ExactRetiring) {
                stalls.speculation_ops_pct = None;
                stalls.flush_slots_pct = None;
                stalls.undispatched_slots_pct = None;
            }
            stalls
        } else {
            PipelineStalls::default()
        },
        backend_queues6: if active(MetricPack::BackendQueues6) {
            compute_backend_queues6(c)
        } else {
            BackendQueues6::default()
        },
    }
}

/// Fixed-capacity time-series buffer; the oldest sample is evicted once full.
#[derive(Debug, Clone, PartialEq)]
pub struct RingBuffer {
    cap: usize,
    data: VecDeque<Option<f64>>,
}

impl RingBuffer {
    /// Creates a buffer holding at most `cap` samples (minimum 1).
    pub fn new(cap: usize) -> Self {
        let cap = cap.max(1);
        Self {
            cap,
            data: VecDeque::with_capacity(cap),
        }
    }

    /// Appends a sample; invalid observations are gaps, not zero measurements.
    pub fn push(&mut self, v: f64) {
        self.push_observation(Some(v));
    }

    pub fn push_observation(&mut self, v: Option<f64>) {
        if self.data.len() == self.cap {
            self.data.pop_front();
        }
        self.data.push_back(v.filter(|v| v.is_finite()));
    }

    pub fn len(&self) -> usize {
        self.data.len()
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    pub fn capacity(&self) -> usize {
        self.cap
    }

    pub fn latest(&self) -> Option<f64> {
        self.data.back().copied().flatten()
    }

    /// Last real observation and its age in sample positions. This never
    /// inserts a repeated observation or changes any gaps in the history.
    pub fn latest_with_age(&self, max_gap_samples: usize) -> Option<(f64, usize)> {
        self.data
            .iter()
            .rev()
            .take(max_gap_samples.saturating_add(1))
            .enumerate()
            .find_map(|(age, value)| value.map(|v| (v, age)))
    }

    pub fn mean(&self) -> Option<f64> {
        let mut sum = 0.0;
        let mut count = 0usize;
        for v in self.data.iter().copied().flatten() {
            if v.is_finite() {
                sum += v;
                count += 1;
            }
        }
        (count > 0).then_some(sum / count as f64)
    }

    /// Iterates oldest to newest.
    pub fn iter(&self) -> impl Iterator<Item = Option<f64>> + '_ {
        self.data.iter().copied()
    }

    pub fn to_vec(&self) -> Vec<Option<f64>> {
        self.iter().collect()
    }

    pub fn clear(&mut self) {
        self.data.clear();
    }
}

/// Rolling plot history for headline, cache, TLB, micro-arch, and OS metrics.
#[derive(Debug, Clone, PartialEq)]
pub struct MetricHistory {
    pub ipc: RingBuffer,
    pub inst_per_sec: RingBuffer,
    pub retiring_pct: RingBuffer,
    pub actual_cpi: RingBuffer,
    pub modeled_cpi: RingBuffer,
    pub dram_mpki: RingBuffer,
    pub l3_lat_ns: RingBuffer,
    pub l2_itlb_mpki: RingBuffer,
    pub l2_dtlb_mpki: RingBuffer,
    pub page_faults_per_sec: RingBuffer,
    pub frametime_ms: RingBuffer,
    pub dc_cross_ccx_mpki: RingBuffer,
    pub locks_serial_mpki: RingBuffer,
    pub stlf_interlock_mpki: RingBuffer,
    pub misal_access_mpki: RingBuffer,
    pub legacy_decode_pct: RingBuffer,
    pub opcache_hit_pct: RingBuffer,
    overview: BTreeMap<&'static str, RingBuffer>,
    overview_samples: usize,
}

impl MetricHistory {
    pub fn new(cap: usize) -> Self {
        Self {
            ipc: RingBuffer::new(cap),
            inst_per_sec: RingBuffer::new(cap),
            retiring_pct: RingBuffer::new(cap),
            actual_cpi: RingBuffer::new(cap),
            modeled_cpi: RingBuffer::new(cap),
            dram_mpki: RingBuffer::new(cap),
            l3_lat_ns: RingBuffer::new(cap),
            l2_itlb_mpki: RingBuffer::new(cap),
            l2_dtlb_mpki: RingBuffer::new(cap),
            page_faults_per_sec: RingBuffer::new(cap),
            frametime_ms: RingBuffer::new(cap),
            dc_cross_ccx_mpki: RingBuffer::new(cap),
            locks_serial_mpki: RingBuffer::new(cap),
            stlf_interlock_mpki: RingBuffer::new(cap),
            misal_access_mpki: RingBuffer::new(cap),
            legacy_decode_pct: RingBuffer::new(cap),
            opcache_hit_pct: RingBuffer::new(cap),
            overview: BTreeMap::new(),
            overview_samples: 0,
        }
    }

    /// Records one snapshot of independently keyed metrics, using stable keys across samples.
    /// Missing keys and non-finite observations become gaps; new keys receive prior gaps.
    /// If a key occurs more than once in a snapshot, its last observation wins.
    pub fn push_overview(&mut self, observations: &[(&'static str, Option<f64>)]) {
        let cap = self.ipc.capacity();
        self.overview_samples = self.overview_samples.saturating_add(1).min(cap);
        let samples = self.overview_samples;
        for history in self.overview.values_mut() {
            history.push_observation(None);
        }
        for &(key, value) in observations {
            let history = self.overview.entry(key).or_insert_with(|| {
                let mut history = RingBuffer::new(cap);
                history.data.resize(samples, None);
                history
            });
            if let Some(latest) = history.data.back_mut() {
                *latest = value.filter(|v| v.is_finite());
            }
        }
    }

    pub fn overview(&self, key: &str) -> Option<&RingBuffer> {
        self.overview.get(key)
    }

    pub fn push(&mut self, m: &CoreMetrics) {
        self.ipc
            .push_observation(m.throughput.ipc_valid.then_some(m.throughput.ipc));
        self.inst_per_sec.push_observation(
            m.throughput
                .inst_per_sec_valid
                .then_some(m.throughput.inst_per_sec),
        );
        self.retiring_pct
            .push_observation(m.retiring.valid.then_some(m.retiring.pct));
        self.actual_cpi.push_observation(
            m.cpi_stack
                .actual_cpi_valid
                .then_some(m.cpi_stack.actual_cpi),
        );
        self.modeled_cpi.push_observation(
            m.cpi_stack
                .modeled_complete
                .then_some(m.cpi_stack.modeled_cpi),
        );
        let stack = &m.cpi_stack;
        self.dram_mpki
            .push_observation(stack.dram.valid.then_some(stack.dram.mpki));
        self.l2_itlb_mpki
            .push_observation(stack.l2_itlb.valid.then_some(stack.l2_itlb.mpki));
        self.l2_dtlb_mpki
            .push_observation(stack.l2_dtlb.valid.then_some(stack.l2_dtlb.mpki));
    }

    /// Appends extended live series (L3 latency and micro-arch metrics) aligned with one PMU sample.
    pub fn push_pmu_extended(
        &mut self,
        l3_lat_ns: Option<f64>,
        counters: &CoreCounters,
        active_packs: &[MetricPack],
    ) {
        self.l3_lat_ns.push_observation(l3_lat_ns);
        let inst = observed_count(counters, CounterId::Inst, counters.inst).filter(|v| *v > 0.0);
        let mpki = |pack: MetricPack, id: CounterId, val: f64| {
            if !active_packs.contains(&pack) {
                return None;
            }
            observed_count(counters, id, val)
                .zip(inst)
                .and_then(|(v, i)| checked_ratio(v * 1000.0, i))
        };
        self.dc_cross_ccx_mpki.push_observation(mpki(
            MetricPack::CrossCcxLocks,
            CounterId::DcCrossCcx,
            counters.dc_cross_ccx,
        ));
        self.locks_serial_mpki.push_observation(mpki(
            MetricPack::CrossCcxLocks,
            CounterId::LocksSerial,
            counters.locks_serial,
        ));
        self.stlf_interlock_mpki.push_observation(mpki(
            MetricPack::StlfSplits,
            CounterId::StlfInterlock,
            counters.stlf_interlock,
        ));
        self.misal_access_mpki.push_observation(mpki(
            MetricPack::StlfSplits,
            CounterId::MisalAccess,
            counters.misal_access,
        ));
        let (opcache_hit, legacy_decode) = if active_packs.contains(&MetricPack::OpCacheDecode) {
            let oc = observed_count(counters, CounterId::OcUops, counters.oc_uops);
            let dec = observed_count(counters, CounterId::DecUops, counters.dec_uops);
            match oc
                .zip(dec)
                .and_then(|(o, d)| checked_ratio(o * 100.0, o + d))
            {
                Some(hit) => (
                    Some(hit.clamp(0.0, 100.0)),
                    Some((100.0 - hit).clamp(0.0, 100.0)),
                ),
                None => (None, None),
            }
        } else {
            (None, None)
        };
        self.opcache_hit_pct.push_observation(opcache_hit);
        self.legacy_decode_pct.push_observation(legacy_decode);
    }
}

/// Activity classification of one physical core's two SMT siblings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SmtPairState {
    /// Both siblings `>= 15%` C0 (shown as `⇄`).
    BothActive,
    /// At most one sibling is active (1T-style `│`).
    SingleThread,
    /// Both siblings `< 2%` C0.
    BothIdle,
    /// At least one sibling was not observed.
    Unavailable,
}

/// Classifies a sibling pair from their C0% values.
pub fn classify_smt_pair(c0_a: f64, c0_b: f64) -> SmtPairState {
    if !(0.0..=100.0).contains(&c0_a) || !(0.0..=100.0).contains(&c0_b) {
        SmtPairState::Unavailable
    } else if c0_a >= SMT_ACTIVE_C0_PCT && c0_b >= SMT_ACTIVE_C0_PCT {
        SmtPairState::BothActive
    } else if c0_a < SMT_IDLE_C0_PCT && c0_b < SMT_IDLE_C0_PCT {
        SmtPairState::BothIdle
    } else {
        SmtPairState::SingleThread
    }
}

/// Per-physical-core sibling summary (`P0 1.42(88%) │ idle`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SmtPair {
    pub core_index: usize,
    pub cpu_a: usize,
    pub cpu_b: usize,
    pub c0_a: Option<f64>,
    pub c0_b: Option<f64>,
    pub ipc_a: Option<f64>,
    pub ipc_b: Option<f64>,
    pub state: SmtPairState,
}

impl SmtPair {
    pub fn idle_a(&self) -> bool {
        self.c0_a.is_some_and(|v| v < SMT_IDLE_C0_PCT)
    }

    pub fn idle_b(&self) -> bool {
        self.c0_b.is_some_and(|v| v < SMT_IDLE_C0_PCT)
    }
}

/// Joins discovered sibling `pairs` (logical CPU ids) with parsed per-CPU rows; CPUs without a
/// row (e.g. excluded by the affinity mask) remain unavailable.
pub fn aggregate_smt_pairs(rows: &[CoreCsvRow], pairs: &[(usize, usize)]) -> Vec<SmtPair> {
    let find = |cpu: usize| {
        let mut matches = rows.iter().filter(|r| r.cpu_id == cpu);
        let row = matches.next()?;
        matches.next().is_none().then_some(row)
    };
    let mut uses = std::collections::BTreeMap::new();
    for &(a, b) in pairs {
        *uses.entry(a).or_insert(0usize) += 1;
        *uses.entry(b).or_insert(0usize) += 1;
    }
    let read = |row: Option<&CoreCsvRow>| {
        row.map_or((None, None), |r| {
            (
                (r.valid.c0_pct && (0.0..=100.0).contains(&r.c0_pct)).then_some(r.c0_pct),
                (r.valid.ipc && r.ipc.is_finite() && r.ipc >= 0.0).then_some(r.ipc),
            )
        })
    };
    pairs
        .iter()
        .enumerate()
        .map(|(core_index, &(cpu_a, cpu_b))| {
            let (a, b) = (find(cpu_a), find(cpu_b));
            let pair_valid = uses.get(&cpu_a) == Some(&1)
                && uses.get(&cpu_b) == Some(&1)
                && a.zip(b).is_none_or(|(a, b)| a.ccx_id == b.ccx_id);
            let ((c0_a, ipc_a), (c0_b, ipc_b)) = if pair_valid {
                (read(a), read(b))
            } else {
                ((None, None), (None, None))
            };
            SmtPair {
                core_index,
                cpu_a,
                cpu_b,
                c0_a,
                c0_b,
                ipc_a,
                ipc_b,
                state: c0_a
                    .zip(c0_b)
                    .map_or(SmtPairState::Unavailable, |(a, b)| classify_smt_pair(a, b)),
            }
        })
        .collect()
}

/// CCX0 / CCX1 strip row: IPC, GHz, L3 Hit %, L3 latency and DRAM MPKI.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct CcxSummary {
    pub ccx_id: usize,
    pub cpu_count: usize,
    pub ipc: Option<f64>,
    pub eff_ghz: Option<f64>,
    pub c0_pct: Option<f64>,
    pub l3_hit_pct: Option<f64>,
    pub l3_lat_cyc: Option<f64>,
    pub l3_lat_ns: Option<f64>,
    /// Measured demand DRAM fills per kilo-instruction (not a changing composite).
    pub dram_mpki: Option<f64>,
}

/// Joins per-CCX core aggregates with available L3 observations by CCX identity.
pub fn summarize_ccx(core: &ParsedCoreCsv, l3: &ParsedL3Csv) -> Vec<CcxSummary> {
    core.ccx_totals
        .iter()
        .filter_map(|a| {
            let ccx_id = a.ccx_id?;
            let l3_row = l3.per_ccx.iter().find(|r| r.ccx_id == ccx_id);
            let c = &a.counters;
            let eff_ghz = a.valid.eff_ghz.then_some(a.eff_ghz);
            let l3_lat_cyc = l3_row.filter(|r| r.lat_cyc_valid).map(|r| r.lat_cyc);
            Some(CcxSummary {
                ccx_id,
                cpu_count: a.cpu_count,
                ipc: a.valid.ipc.then_some(a.ipc),
                eff_ghz,
                c0_pct: a.valid.c0_pct.then_some(a.c0_pct),
                l3_hit_pct: l3_row.filter(|r| r.hit_valid).map(|r| r.l3_hit_pct),
                l3_lat_cyc,
                l3_lat_ns: l3_lat_cyc
                    .zip(eff_ghz)
                    .and_then(|(cycles, ghz)| checked_ratio(cycles, ghz)),
                dram_mpki: observed_count(c, CounterId::Inst, c.inst)
                    .zip(observed_count(c, CounterId::DcDemDram, c.dc_dem_dram))
                    .and_then(|(inst, events)| checked_ratio(events * 1000.0, inst)),
            })
        })
        .collect()
}
