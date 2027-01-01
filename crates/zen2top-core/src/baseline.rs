use crate::csv_parser::{checked_ratio, checked_raw_count, CoreCounters, CounterSet};
use crate::diagnostics::MetricName;
use crate::metrics::{
    compute_backend_queues6, compute_pipeline_stalls, BackendQueues6, PipelineStalls,
};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

use crate::packs::{pack_core_pmcs, pack_core_pmcs_for_family, MetricPack, AMD_FAMILY_ZEN2};

/// Default AMD Zen 2 nominal base clock used when a baseline payload omits `base_mhz`.
pub const DEFAULT_BASE_MHZ: f64 = 3800.0;

/// Raw cumulative hardware counter totals for a baseline window.
///
/// All derived rates are computed strictly from these cumulative totals
/// (never unweighted averages of per-sample ratios).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RawCumulativeCounters {
    /// Counters actually observed throughout this measurement window. Legacy payloads without
    /// provenance deliberately leave this empty: a serialized zero cannot prove observation.
    pub present: CounterSet,
    /// Exact logical CPUs included in every constituent core sample.
    /// Older snapshots without identity provenance are not comparable.
    pub cpu_ids: BTreeSet<usize>,
    pub inst: u64,
    pub aperf: u64,
    pub mperf: u64,
    pub cycles: u64,
    pub ret_uops: u64,
    pub l3_access: u64,
    pub l3_miss: u64,
    pub l3_lat: u64,
    pub l3_mtype: u64,
    pub dc_dem_l3: u64,
    pub dc_dem_dram: u64,
    pub dc_hwpf_l3: u64,
    pub dc_hwpf_dram: u64,
    pub l1_dc_access: u64,
    pub l1_dc_miss: u64,
    pub l2_dc_miss: u64,
    pub l1_ic_miss: u64,
    pub l2_ic_miss: u64,
    pub l2_pf_l3: u64,
    pub l2_pf_dram: u64,
    pub branches: u64,
    pub branch_miss: u64,
    pub l1_itlb_hit: u64,
    pub l1_itlb_miss_l2_hit: u64,
    pub l2_itlb_miss: u64,
    pub l1_dtlb_miss_l2_hit: u64,
    pub l2_dtlb_miss: u64,
    pub dc_cross_ccx: u64,
    pub locks_serial: u64,
    pub dec_uops: u64,
    pub oc_uops: u64,
    pub stlf_interlock: u64,
    pub misal_access: u64,
    pub fe_queue_empty: u64,
    pub be_stall_ae: u64,
    pub be_stall_af: u64,
    pub be_stall_af_all: u64,
    pub be_retire: u64,
    pub be_alu: u64,
    pub be_int_agu: u64,
    pub be_load_queue: u64,
    pub be_store_queue: u64,
    pub be_fp_sched: u64,
    pub be_prf: u64,
    pub be_int_prf: u64,
    pub l2_dc_hit: u64,
    pub l2_ic_hit: u64,
    pub be_int_misc: u64,
    pub base_mhz: f64,
}

impl Default for RawCumulativeCounters {
    fn default() -> Self {
        Self {
            present: CounterSet::default(),
            cpu_ids: BTreeSet::new(),
            inst: 0,
            aperf: 0,
            mperf: 0,
            cycles: 0,
            ret_uops: 0,
            l3_access: 0,
            l3_miss: 0,
            l3_lat: 0,
            l3_mtype: 0,
            dc_dem_l3: 0,
            dc_dem_dram: 0,
            dc_hwpf_l3: 0,
            dc_hwpf_dram: 0,
            l1_dc_access: 0,
            l1_dc_miss: 0,
            l2_dc_miss: 0,
            l1_ic_miss: 0,
            l2_ic_miss: 0,
            l2_pf_l3: 0,
            l2_pf_dram: 0,
            branches: 0,
            branch_miss: 0,
            l1_itlb_hit: 0,
            l1_itlb_miss_l2_hit: 0,
            l2_itlb_miss: 0,
            l1_dtlb_miss_l2_hit: 0,
            l2_dtlb_miss: 0,
            dc_cross_ccx: 0,
            locks_serial: 0,
            dec_uops: 0,
            oc_uops: 0,
            stlf_interlock: 0,
            misal_access: 0,
            fe_queue_empty: 0,
            be_stall_ae: 0,
            be_stall_af: 0,
            be_stall_af_all: 0,
            be_retire: 0,
            be_alu: 0,
            be_int_agu: 0,
            be_load_queue: 0,
            be_store_queue: 0,
            be_fp_sched: 0,
            be_prf: 0,
            be_int_prf: 0,
            l2_dc_hit: 0,
            l2_ic_hit: 0,
            be_int_misc: 0,
            base_mhz: DEFAULT_BASE_MHZ,
        }
    }
}

/// Rates derived strictly from cumulative raw counter totals.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct DerivedBaselineRates {
    pub available: BTreeSet<MetricName>,
    pub ipc: f64,
    pub actual_cpi: f64,
    pub eff_ghz: f64,
    pub l3_hit_pct: f64,
    pub l3_lat_cyc: f64,
    pub l3_lat_ns: f64,
    pub dram_mpki: Option<f64>,
    pub dem_dram_mpki: Option<f64>,
    pub hwpf_dram_mpki: Option<f64>,
    pub l3_hit_mpki: Option<f64>,
    pub l2_dc_excl_mpki: Option<f64>,
    #[serde(default)]
    pub l1_dc_hit_pct: Option<f64>,
    #[serde(default)]
    pub l2_dc_hit_pct: Option<f64>,
    #[serde(default)]
    pub l2_ic_hit_pct: Option<f64>,
    pub l2_ic_miss_mpki: Option<f64>,
    pub l1_ic_miss_mpki: Option<f64>,
    pub l2_pf_dram_mpki: Option<f64>,
    pub branch_miss_mpki: Option<f64>,
    pub branch_miss_pct: Option<f64>,
    pub l2_itlb_mpki: Option<f64>,
    pub l2_dtlb_mpki: Option<f64>,
    pub dc_cross_ccx_mpki: Option<f64>,
    pub locks_serial_mpki: Option<f64>,
    pub opcache_hit_pct: Option<f64>,
    pub stlf_interlock_mpki: Option<f64>,
    pub misal_access_mpki: Option<f64>,
    pub retiring_pct: Option<f64>,
    /// Direct observed hit traffic. Keep the legacy estimate separately so
    /// old and new captures are never silently compared as the same event.
    #[serde(default)]
    pub l2_dc_hit_mpki: Option<f64>,
    #[serde(default)]
    pub l2_ic_hit_mpki: Option<f64>,
    /// Share of observed demand DC fills sourced from L2 (not all L2 requests).
    #[serde(default)]
    pub l2_dc_demand_hit_pct: Option<f64>,
    #[serde(default)]
    pub pipeline_stalls: PipelineStalls,
    #[serde(default)]
    pub backend_queues6: BackendQueues6,
}

impl DerivedBaselineRates {
    pub fn has(&self, name: &str) -> bool {
        self.available.contains(name)
    }

    // A composite is available only when all of its selected constituents are observed.
    fn dram_mpki_for_packs(&self, packs: &[MetricPack]) -> Option<f64> {
        if !packs.contains(&MetricPack::DcDemand) {
            return None;
        }
        let mut total = self.dem_dram_mpki?;
        if packs.contains(&MetricPack::DcHwpf) {
            total += self.hwpf_dram_mpki?;
        }
        if packs.contains(&MetricPack::L2Hwpf) {
            total += self.l2_pf_dram_mpki?;
        }
        Some(total)
    }
}

impl RawCumulativeCounters {
    pub fn has(&self, name: &str) -> bool {
        self.present.contains(name)
    }

    pub fn has_all(&self, names: &[&str]) -> bool {
        names.iter().all(|name| self.has(name))
    }

    /// Validate every explicitly observed raw count against the CSV parser's exact f64 domain.
    /// Absent legacy fields are deliberately ignored; their default zero is not an observation.
    fn validate_raw_counts(&self) -> Result<()> {
        let values = [
            ("inst", self.inst),
            ("aperf", self.aperf),
            ("mperf", self.mperf),
            ("cycles", self.cycles),
            ("ret_uops", self.ret_uops),
            ("l3_access", self.l3_access),
            ("l3_miss", self.l3_miss),
            ("l3_lat", self.l3_lat),
            ("l3_mtype", self.l3_mtype),
            ("dc_dem_l3", self.dc_dem_l3),
            ("dc_dem_dram", self.dc_dem_dram),
            ("dc_hwpf_l3", self.dc_hwpf_l3),
            ("dc_hwpf_dram", self.dc_hwpf_dram),
            ("l1_dc_access", self.l1_dc_access),
            ("l1_dc_miss", self.l1_dc_miss),
            ("l2_dc_miss", self.l2_dc_miss),
            ("l1_ic_miss", self.l1_ic_miss),
            ("l2_ic_miss", self.l2_ic_miss),
            ("l2_pf_l3", self.l2_pf_l3),
            ("l2_pf_dram", self.l2_pf_dram),
            ("branches", self.branches),
            ("branch_miss", self.branch_miss),
            ("l1_itlb_hit", self.l1_itlb_hit),
            ("l1_itlb_miss_l2_hit", self.l1_itlb_miss_l2_hit),
            ("l2_itlb_miss", self.l2_itlb_miss),
            ("l1_dtlb_miss_l2_hit", self.l1_dtlb_miss_l2_hit),
            ("l2_dtlb_miss", self.l2_dtlb_miss),
            ("dc_cross_ccx", self.dc_cross_ccx),
            ("locks_serial", self.locks_serial),
            ("dec_uops", self.dec_uops),
            ("oc_uops", self.oc_uops),
            ("stlf_interlock", self.stlf_interlock),
            ("misal_access", self.misal_access),
            ("fe_queue_empty", self.fe_queue_empty),
            ("be_stall_ae", self.be_stall_ae),
            ("be_stall_af", self.be_stall_af),
            ("be_stall_af_all", self.be_stall_af_all),
            ("be_retire", self.be_retire),
            ("be_alu", self.be_alu),
            ("be_int_agu", self.be_int_agu),
            ("be_load_queue", self.be_load_queue),
            ("be_store_queue", self.be_store_queue),
            ("be_fp_sched", self.be_fp_sched),
            ("be_prf", self.be_prf),
            ("be_int_prf", self.be_int_prf),
            ("l2_dc_hit", self.l2_dc_hit),
            ("l2_ic_hit", self.l2_ic_hit),
            ("be_int_misc", self.be_int_misc),
        ];

        for name in self.present.names() {
            let Some((_, value)) = values.iter().find(|(field, _)| *field == name) else {
                return Err(anyhow::anyhow!("Unknown present raw counter: {name}"));
            };
            // The 2^53 boundary is exactly representable; every u64 at or above it remains
            // at or above the limit after conversion, so the shared CSV validator is safe here.
            checked_raw_count(*value as f64).map_err(|error| {
                anyhow::anyhow!(
                    "Raw baseline counter {name} is outside the exact numeric range: {error}"
                )
            })?;
        }

        Ok(())
    }

    pub fn effective_cycles(&self) -> Option<u64> {
        if self.has("aperf") {
            Some(self.aperf)
        } else if self.has("cycles") {
            Some(self.cycles)
        } else {
            None
        }
    }

    fn ratio(&self, required: &[&str], numerator: f64, denominator: f64) -> Option<f64> {
        self.has_all(required)
            .then(|| checked_ratio(numerator, denominator))
            .flatten()
    }

    fn mpki(&self, required: &[&str], events: u64) -> Option<f64> {
        self.has("inst")
            .then(|| self.ratio(required, events as f64 * 1000.0, self.inst as f64))
            .flatten()
    }

    /// Rates derived from complete, comparable raw observations. Pack selection alone does not
    /// establish collection. Numeric free-base fields must be interpreted alongside availability.
    pub fn derived_rates(&self, enabled_packs: &[MetricPack]) -> DerivedBaselineRates {
        if self.validate_raw_counts().is_err() {
            return DerivedBaselineRates::default();
        }

        let has_pack = |pack: MetricPack| enabled_packs.contains(&pack);
        let cycles = self.effective_cycles().map(|v| v as f64);
        let inst = self.has("inst").then_some(self.inst as f64);
        let ipc = inst.zip(cycles).and_then(|(i, c)| checked_ratio(i, c));
        let actual_cpi = inst.zip(cycles).and_then(|(i, c)| checked_ratio(c, i));
        let eff_ghz = self
            .ratio(
                &["aperf", "mperf"],
                self.aperf as f64 * self.base_mhz / 1000.0,
                self.mperf as f64,
            )
            .filter(|_| self.base_mhz.is_finite() && self.base_mhz > 0.0);
        let l3_hit_pct = (self.l3_miss <= self.l3_access)
            .then(|| {
                self.ratio(
                    &["l3_access", "l3_miss"],
                    (self.l3_access - self.l3_miss) as f64 * 100.0,
                    self.l3_access as f64,
                )
            })
            .flatten();
        let l3_lat_cyc = self.ratio(
            &["l3_lat", "l3_mtype"],
            self.l3_lat as f64 * 16.0,
            self.l3_mtype as f64,
        );
        let l3_lat_ns = l3_lat_cyc
            .zip(eff_ghz)
            .and_then(|(cycles, ghz)| checked_ratio(cycles, ghz));
        let mpki = |pack, key, count| has_pack(pack).then(|| self.mpki(&[key], count)).flatten();
        let dem_dram_mpki = mpki(MetricPack::DcDemand, "dc_dem_dram", self.dc_dem_dram);
        let hwpf_dram_mpki = mpki(MetricPack::DcHwpf, "dc_hwpf_dram", self.dc_hwpf_dram);
        let l2_pf_dram_mpki = mpki(MetricPack::L2Hwpf, "l2_pf_dram", self.l2_pf_dram);
        let mut available = BTreeSet::new();
        for (name, value) in [
            ("ipc", ipc),
            ("actual_cpi", actual_cpi),
            ("eff_ghz", eff_ghz),
            ("l3_hit_pct", l3_hit_pct),
            ("l3_lat_cyc", l3_lat_cyc),
            ("l3_lat_ns", l3_lat_ns),
        ] {
            if value.is_some() {
                available.insert(name.into());
            }
        }
        let pipeline_counters = CoreCounters {
            present: self.present,
            aperf: self.aperf as f64,
            cycles: self.cycles as f64,
            dec_uops: self.dec_uops as f64,
            oc_uops: self.oc_uops as f64,
            ret_uops: self.ret_uops as f64,
            fe_queue_empty: self.fe_queue_empty as f64,
            be_stall_ae: self.be_stall_ae as f64,
            be_stall_af: self.be_stall_af as f64,
            be_retire: self.be_retire as f64,
            be_stall_af_all: self.be_stall_af_all as f64,
            be_int_misc: self.be_int_misc as f64,
            be_alu: self.be_alu as f64,
            be_int_agu: self.be_int_agu as f64,
            be_load_queue: self.be_load_queue as f64,
            be_store_queue: self.be_store_queue as f64,
            be_fp_sched: self.be_fp_sched as f64,
            be_prf: self.be_prf as f64,
            be_int_prf: self.be_int_prf as f64,
            ..CoreCounters::default()
        };
        let mut rates = DerivedBaselineRates {
            available,
            ipc: ipc.unwrap_or_default(),
            actual_cpi: actual_cpi.unwrap_or_default(),
            eff_ghz: eff_ghz.unwrap_or_default(),
            l3_hit_pct: l3_hit_pct.unwrap_or_default(),
            l3_lat_cyc: l3_lat_cyc.unwrap_or_default(),
            l3_lat_ns: l3_lat_ns.unwrap_or_default(),
            dram_mpki: None,
            dem_dram_mpki,
            hwpf_dram_mpki,
            l2_pf_dram_mpki,
            l3_hit_mpki: mpki(MetricPack::DcDemand, "dc_dem_l3", self.dc_dem_l3),
            l2_dc_excl_mpki: has_pack(MetricPack::L1L2Dc)
                .then(|| {
                    self.mpki(
                        &["l1_dc_miss", "l2_dc_miss"],
                        self.l1_dc_miss.saturating_sub(self.l2_dc_miss),
                    )
                })
                .flatten(),
            l1_dc_hit_pct: has_pack(MetricPack::L1L2Dc)
                .then(|| {
                    self.ratio(
                        &["l1_dc_access", "l1_dc_miss"],
                        self.l1_dc_miss as f64 * 100.0,
                        self.l1_dc_access as f64,
                    )
                    .map(|miss| (100.0 - miss).clamp(0.0, 100.0))
                })
                .flatten(),
            l2_dc_hit_pct: has_pack(MetricPack::L1L2Dc)
                .then(|| {
                    self.ratio(
                        &["l1_dc_miss", "l2_dc_miss"],
                        self.l2_dc_miss as f64 * 100.0,
                        self.l1_dc_miss as f64,
                    )
                    .map(|miss| (100.0 - miss).clamp(0.0, 100.0))
                })
                .flatten(),
            l2_ic_hit_pct: has_pack(MetricPack::L1L2Ic)
                .then(|| {
                    if has_pack(MetricPack::DirectL2Hits) && self.has("l2_ic_hit") {
                        return self.ratio(
                            &["l2_ic_hit", "l2_ic_miss"],
                            self.l2_ic_hit as f64 * 100.0,
                            self.l2_ic_hit as f64 + self.l2_ic_miss as f64,
                        );
                    }
                    self.ratio(
                        &["l1_ic_miss", "l2_ic_miss"],
                        self.l2_ic_miss as f64 * 100.0,
                        self.l1_ic_miss as f64,
                    )
                    .map(|miss| (100.0 - miss).clamp(0.0, 100.0))
                })
                .flatten(),
            l2_ic_miss_mpki: mpki(MetricPack::L1L2Ic, "l2_ic_miss", self.l2_ic_miss),
            l1_ic_miss_mpki: mpki(MetricPack::L1L2Ic, "l1_ic_miss", self.l1_ic_miss),
            branch_miss_mpki: mpki(MetricPack::Branches, "branch_miss", self.branch_miss),
            branch_miss_pct: (has_pack(MetricPack::Branches) && self.branch_miss <= self.branches)
                .then(|| {
                    self.ratio(
                        &["branches", "branch_miss"],
                        self.branch_miss as f64 * 100.0,
                        self.branches as f64,
                    )
                })
                .flatten(),
            l2_itlb_mpki: mpki(MetricPack::ItlbFull, "l2_itlb_miss", self.l2_itlb_miss),
            l2_dtlb_mpki: mpki(MetricPack::DtlbFull, "l2_dtlb_miss", self.l2_dtlb_miss),
            dc_cross_ccx_mpki: mpki(MetricPack::CrossCcxLocks, "dc_cross_ccx", self.dc_cross_ccx),
            locks_serial_mpki: mpki(MetricPack::CrossCcxLocks, "locks_serial", self.locks_serial),
            opcache_hit_pct: has_pack(MetricPack::OpCacheDecode)
                .then(|| {
                    self.ratio(
                        &["oc_uops", "dec_uops"],
                        self.oc_uops as f64 * 100.0,
                        self.oc_uops as f64 + self.dec_uops as f64,
                    )
                })
                .flatten(),
            stlf_interlock_mpki: mpki(
                MetricPack::StlfSplits,
                "stlf_interlock",
                self.stlf_interlock,
            ),
            misal_access_mpki: mpki(MetricPack::StlfSplits, "misal_access", self.misal_access),
            retiring_pct: has_pack(MetricPack::ExactRetiring)
                .then(|| {
                    cycles
                        .and_then(|c| {
                            self.ratio(&["ret_uops"], self.ret_uops as f64 * 100.0, 6.0 * c)
                        })
                        .map(|v| v.clamp(0.0, 100.0))
                })
                .flatten(),
            l2_dc_hit_mpki: mpki(MetricPack::DirectL2Hits, "l2_dc_hit", self.l2_dc_hit),
            l2_ic_hit_mpki: mpki(MetricPack::DirectL2Hits, "l2_ic_hit", self.l2_ic_hit),
            l2_dc_demand_hit_pct: (has_pack(MetricPack::DirectL2Hits)
                && has_pack(MetricPack::DcDemand))
            .then(|| {
                self.ratio(
                    &["l2_dc_hit", "dc_dem_l3", "dc_dem_dram"],
                    self.l2_dc_hit as f64 * 100.0,
                    self.l2_dc_hit as f64 + self.dc_dem_l3 as f64 + self.dc_dem_dram as f64,
                )
            })
            .flatten(),
            pipeline_stalls: if has_pack(MetricPack::PipelineStalls) {
                let mut stalls = compute_pipeline_stalls(&pipeline_counters);
                if !has_pack(MetricPack::OpCacheDecode) || !has_pack(MetricPack::ExactRetiring) {
                    stalls.speculation_ops_pct = None;
                    stalls.flush_slots_pct = None;
                    stalls.undispatched_slots_pct = None;
                }
                stalls
            } else {
                PipelineStalls::default()
            },
            backend_queues6: if has_pack(MetricPack::BackendQueues6) {
                compute_backend_queues6(&pipeline_counters)
            } else {
                BackendQueues6::default()
            },
        };
        rates.dram_mpki = rates.dram_mpki_for_packs(enabled_packs);
        rates
    }
}

/// Serializable baseline snapshot capturing metadata, active packs, and raw cumulative counters.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BaselineSnapshot {
    pub name: String,
    pub timestamp_utc: String,
    pub elapsed_sec: f64,
    pub sample_count: u64,
    pub target_name: Option<String>,
    pub affinity_mask: Option<u64>,
    pub enabled_packs: Vec<MetricPack>,
    pub core_pmc_slots: u8,
    pub mux_groups: u8,
    pub ifeo_summary: String,
    pub note: String,
    pub counters: RawCumulativeCounters,
}

impl BaselineSnapshot {
    /// Validate explicit plan metadata; zero fields in an in-memory legacy snapshot
    /// are unspecified. An empty pack list cannot establish a PMU plan.
    fn validated_plan(&self) -> Result<Option<(u8, u8)>> {
        if self.enabled_packs.is_empty() {
            anyhow::ensure!(
                self.core_pmc_slots == 0 && self.mux_groups == 0,
                "Baseline has plan metadata without enabled packs"
            );
            return Ok(None);
        }
        let canonical = pack_core_pmcs(&self.enabled_packs)?;
        let zen2 = pack_core_pmcs_for_family(&self.enabled_packs, Some(AMD_FAMILY_ZEN2))?;
        let matches_plan = |plan: &crate::packs::PackPlan| {
            (self.core_pmc_slots == 0 || self.core_pmc_slots == plan.core_slots)
                && (self.mux_groups == 0 || self.mux_groups == plan.mux_groups)
        };
        if matches_plan(&canonical) {
            Ok(Some((canonical.core_slots, canonical.mux_groups)))
        } else if matches_plan(&zen2) {
            Ok(Some((zen2.core_slots, zen2.mux_groups)))
        } else {
            anyhow::bail!("Baseline core_pmc_slots or mux_groups do not match enabled packs");
        }
    }

    pub fn is_measured(&self) -> bool {
        self.counters.validate_raw_counts().is_ok()
            && self.sample_count > 0
            && !self.counters.cpu_ids.is_empty()
            && self.affinity_mask.is_none_or(|mask| {
                self.counters
                    .cpu_ids
                    .iter()
                    .all(|&id| id < 64 && mask & (1u64 << id) != 0)
            })
            && self.elapsed_sec.is_finite()
            && self.elapsed_sec > 0.0
            && self.counters.has("inst")
            && self
                .counters
                .effective_cycles()
                .is_some_and(|cycles| cycles > 0)
    }

    /// A matching requested affinity alone does not establish equal CPU coverage.
    pub fn same_cpu_scope(&self, other: &Self) -> bool {
        self.affinity_mask == other.affinity_mask
            && !self.counters.cpu_ids.is_empty()
            && self.counters.cpu_ids == other.counters.cpu_ids
    }
}

/// Serializes a `BaselineSnapshot` to pretty-printed JSON.
pub fn serialize_baseline_json(snapshot: &BaselineSnapshot) -> Result<String> {
    let mut snapshot = snapshot.clone();
    snapshot.counters.validate_raw_counts()?;
    if let Some((slots, groups)) = snapshot.validated_plan()? {
        snapshot.core_pmc_slots = slots;
        snapshot.mux_groups = groups;
    }
    Ok(serde_json::to_string_pretty(&snapshot)?)
}

/// Deserializes a `BaselineSnapshot` from JSON, preserving backwards compatibility for
/// partial payloads via `#[serde(default)]` and backfilling `core_pmc_slots` / `mux_groups`.
pub fn deserialize_baseline_json(input: &str) -> Result<BaselineSnapshot> {
    let mut snapshot: BaselineSnapshot = serde_json::from_str(input)?;
    let payload: serde_json::Value = serde_json::from_str(input)?;
    if !snapshot.counters.present.is_empty() {
        let fields = serde_json::to_value(&snapshot.counters)?;
        for name in snapshot.counters.present.names() {
            anyhow::ensure!(
                fields
                    .get(name)
                    .and_then(serde_json::Value::as_u64)
                    .is_some()
                    && payload
                        .get("counters")
                        .and_then(|c| c.get(name))
                        .and_then(serde_json::Value::as_u64)
                        .is_some(),
                "Baseline claims measured counter {name} without an explicit valid value"
            );
        }
    }
    snapshot.counters.validate_raw_counts()?;
    if let Some((slots, groups)) = snapshot.validated_plan()? {
        anyhow::ensure!(
            payload.get("core_pmc_slots").is_none() || snapshot.core_pmc_slots == slots,
            "Baseline core_pmc_slots does not match enabled packs"
        );
        anyhow::ensure!(
            payload.get("mux_groups").is_none() || snapshot.mux_groups == groups,
            "Baseline mux_groups does not match enabled packs"
        );
        snapshot.core_pmc_slots = slots;
        snapshot.mux_groups = groups;
    }
    Ok(snapshot)
}

/// Percentage delta for a single compared metric.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BaselineMetricDelta {
    pub key: String,
    pub label: String,
    pub baseline: f64,
    pub current: f64,
    pub delta_pct: Option<f64>,
    pub absolute_delta: f64,
}

/// Comparison result between a saved baseline and a current snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BaselineDiff {
    pub baseline_name: String,
    pub mux_diff_warning: bool,
    pub mux_diff_reason: Option<String>,
    pub small_delta_mux_warning: bool,
    pub small_delta_reason: Option<String>,
    pub deltas: Vec<BaselineMetricDelta>,
    pub skipped_metrics: Vec<String>,
}

fn delta_pct(baseline: f64, current: f64) -> Option<f64> {
    if baseline == 0.0 {
        return None;
    }
    let delta = (current - baseline) / baseline * 100.0;
    delta.is_finite().then_some(delta)
}

fn metric_delta(key: &str, label: &str, baseline: f64, current: f64) -> BaselineMetricDelta {
    BaselineMetricDelta {
        key: key.to_owned(),
        label: label.to_owned(),
        baseline,
        current,
        delta_pct: delta_pct(baseline, current),
        absolute_delta: current - baseline,
    }
}

/// Compares two baseline snapshots across Free Base metrics and the intersection of active packs.
pub fn compare_baselines(baseline: &BaselineSnapshot, current: &BaselineSnapshot) -> BaselineDiff {
    let b = baseline.counters.derived_rates(&baseline.enabled_packs);
    let c = current.counters.derived_rates(&current.enabled_packs);
    // Compare the same constituents for composite DRAM, even when enabled packs differ.
    let shared_packs: Vec<_> = baseline
        .enabled_packs
        .iter()
        .copied()
        .filter(|pack| current.enabled_packs.contains(pack))
        .collect();
    let same_cycle_source = baseline.counters.has("aperf") == current.counters.has("aperf");
    let baseline_plan = baseline.validated_plan();
    let current_plan = current.validated_plan();
    let comparable = baseline.is_measured()
        && current.is_measured()
        && baseline.same_cpu_scope(current)
        && baseline_plan.is_ok()
        && current_plan.is_ok();

    let mut deltas = Vec::with_capacity(24);
    let mut skipped_metrics = Vec::new();

    for (key, label, bv, cv) in [
        ("ipc", "IPC", b.ipc, c.ipc),
        ("actual_cpi", "Actual CPI", b.actual_cpi, c.actual_cpi),
        ("eff_ghz", "Effective GHz", b.eff_ghz, c.eff_ghz),
        ("l3_hit_pct", "L3 Hit %", b.l3_hit_pct, c.l3_hit_pct),
        ("l3_lat_cyc", "L3 Latency (cyc)", b.l3_lat_cyc, c.l3_lat_cyc),
        ("l3_lat_ns", "L3 Latency (ns)", b.l3_lat_ns, c.l3_lat_ns),
    ] {
        if comparable
            && b.has(key)
            && c.has(key)
            && (!matches!(key, "ipc" | "actual_cpi") || same_cycle_source)
        {
            deltas.push(metric_delta(key, label, bv, cv));
        } else {
            skipped_metrics.push(key.to_owned());
        }
    }

    for (key, label, bv, cv) in [
        (
            "dram_mpki",
            "DRAM MPKI (shared packs)",
            b.dram_mpki_for_packs(&shared_packs),
            c.dram_mpki_for_packs(&shared_packs),
        ),
        (
            "dem_dram_mpki",
            "Demand DRAM MPKI",
            b.dem_dram_mpki,
            c.dem_dram_mpki,
        ),
        (
            "hwpf_dram_mpki",
            "HWPF DRAM MPKI",
            b.hwpf_dram_mpki,
            c.hwpf_dram_mpki,
        ),
        ("l3_hit_mpki", "L3 Hit MPKI", b.l3_hit_mpki, c.l3_hit_mpki),
        (
            "l2_dc_excl_mpki",
            "L2 D-Cache Excl MPKI",
            b.l2_dc_excl_mpki,
            c.l2_dc_excl_mpki,
        ),
        (
            "l1_dc_hit_pct",
            "L1 D-Cache Hit %",
            b.l1_dc_hit_pct,
            c.l1_dc_hit_pct,
        ),
        (
            "l2_ic_miss_mpki",
            "L2 I-Cache Miss MPKI",
            b.l2_ic_miss_mpki,
            c.l2_ic_miss_mpki,
        ),
        (
            "l1_ic_miss_mpki",
            "L1 I-Cache Miss MPKI",
            b.l1_ic_miss_mpki,
            c.l1_ic_miss_mpki,
        ),
        (
            "l2_pf_dram_mpki",
            "L2 HWPF DRAM MPKI",
            b.l2_pf_dram_mpki,
            c.l2_pf_dram_mpki,
        ),
        (
            "branch_miss_mpki",
            "Branch Miss MPKI",
            b.branch_miss_mpki,
            c.branch_miss_mpki,
        ),
        (
            "branch_miss_pct",
            "Branch Miss %",
            b.branch_miss_pct,
            c.branch_miss_pct,
        ),
        (
            "l2_itlb_mpki",
            "L2 iTLB Miss MPKI",
            b.l2_itlb_mpki,
            c.l2_itlb_mpki,
        ),
        (
            "l2_dtlb_mpki",
            "L2 dTLB Miss MPKI",
            b.l2_dtlb_mpki,
            c.l2_dtlb_mpki,
        ),
        (
            "dc_cross_ccx_mpki",
            "Cross-CCX Fill MPKI",
            b.dc_cross_ccx_mpki,
            c.dc_cross_ccx_mpki,
        ),
        (
            "locks_serial_mpki",
            "Serialized Locks MPKI",
            b.locks_serial_mpki,
            c.locks_serial_mpki,
        ),
        (
            "opcache_hit_pct",
            "Op-Cache Hit %",
            b.opcache_hit_pct,
            c.opcache_hit_pct,
        ),
        (
            "stlf_interlock_mpki",
            "STLF Interlock MPKI",
            b.stlf_interlock_mpki,
            c.stlf_interlock_mpki,
        ),
        (
            "misal_access_mpki",
            "Misaligned Access MPKI",
            b.misal_access_mpki,
            c.misal_access_mpki,
        ),
        ("retiring_pct", "Retiring %", b.retiring_pct, c.retiring_pct),
        (
            "l2_dc_hit_mpki",
            "Direct Demand L2 Data Hit MPKI",
            b.l2_dc_hit_mpki,
            c.l2_dc_hit_mpki,
        ),
        (
            "l2_ic_hit_mpki",
            "Direct L2 Instruction Hit MPKI",
            b.l2_ic_hit_mpki,
            c.l2_ic_hit_mpki,
        ),
        (
            "l2_dc_demand_hit_pct",
            "Demand Data Fill from L2 %",
            b.l2_dc_demand_hit_pct,
            c.l2_dc_demand_hit_pct,
        ),
        (
            "pipeline.frontend_pct",
            "FE Queue Empty Cycles %",
            b.pipeline_stalls.frontend_pct,
            c.pipeline_stalls.frontend_pct,
        ),
        (
            "pipeline.backend_lower_pct",
            "BE Observed Stall Lower Bound %",
            b.pipeline_stalls.backend_lower_pct,
            c.pipeline_stalls.backend_lower_pct,
        ),
        (
            "pipeline.backend_upper_pct",
            "BE Observed Stall Upper Bound %",
            b.pipeline_stalls.backend_upper_pct,
            c.pipeline_stalls.backend_upper_pct,
        ),
        (
            "pipeline.backend_ae_pct",
            "AE Resource Stall Cycles %",
            b.pipeline_stalls.backend_ae_pct,
            c.pipeline_stalls.backend_ae_pct,
        ),
        (
            "pipeline.backend_af_pct",
            "AF ALU Stall Cycles %",
            b.pipeline_stalls.backend_af_pct,
            c.pipeline_stalls.backend_af_pct,
        ),
        (
            "pipeline.speculation_ops_pct",
            "Dispatched Op Excess %",
            b.pipeline_stalls.speculation_ops_pct,
            c.pipeline_stalls.speculation_ops_pct,
        ),
        (
            "pipeline.flush_slots_pct",
            "Estimated Flush Slots %",
            b.pipeline_stalls.flush_slots_pct,
            c.pipeline_stalls.flush_slots_pct,
        ),
        (
            "pipeline.undispatched_slots_pct",
            "Undispatched Slots %",
            b.pipeline_stalls.undispatched_slots_pct,
            c.pipeline_stalls.undispatched_slots_pct,
        ),
        (
            "backend_queues6.int_misc_pct",
            "INT Misc Stall Cycles %",
            b.backend_queues6.int_misc_pct,
            c.backend_queues6.int_misc_pct,
        ),
        (
            "backend_queues6.alu_pct",
            "ALU Token Stall Cycles %",
            b.backend_queues6.alu_pct,
            c.backend_queues6.alu_pct,
        ),
        (
            "backend_queues6.load_queue_pct",
            "Load Queue Stall Cycles %",
            b.backend_queues6.load_queue_pct,
            c.backend_queues6.load_queue_pct,
        ),
        (
            "backend_queues6.store_queue_pct",
            "Store Queue Stall Cycles %",
            b.backend_queues6.store_queue_pct,
            c.backend_queues6.store_queue_pct,
        ),
        (
            "backend_queues6.fp_sched_pct",
            "FP Scheduler Stall Cycles %",
            b.backend_queues6.fp_sched_pct,
            c.backend_queues6.fp_sched_pct,
        ),
        (
            "backend_queues6.prf_pct",
            "PRF Stall Cycles %",
            b.backend_queues6.prf_pct,
            c.backend_queues6.prf_pct,
        ),
    ] {
        let cycle_metric = key == "retiring_pct"
            || (key.starts_with("pipeline.") && key != "pipeline.speculation_ops_pct")
            || key.starts_with("backend_queues6.");
        match (bv, cv) {
            (Some(bv), Some(cv)) if comparable && (!cycle_metric || same_cycle_source) => {
                deltas.push(metric_delta(key, label, bv, cv))
            }
            (None, None) => {}
            _ => skipped_metrics.push(key.to_string()),
        }
    }

    let mut mux_diff_reason = None;
    let mut small_delta_reason = None;
    if comparable {
        if let (Ok(Some((_, bg))), Ok(Some((_, cg)))) = (baseline_plan, current_plan) {
            if bg != cg {
                mux_diff_reason = Some(format!(
                    "MUX DIFF: baseline used {bg} mux group(s) vs current {cg} mux group(s)"
                ));
            } else if cg >= 2 {
                let affected: Vec<_> = deltas
                    .iter()
                    .filter_map(|delta| {
                        delta
                            .delta_pct
                            .filter(|pct| pct.abs() < 3.0)
                            .map(|pct| format!("{} ({pct:+.2}%)", delta.label))
                    })
                    .collect();
                if !affected.is_empty() {
                    small_delta_reason = Some(format!(
                        "Deltas below 3.0% noise floor with {cg} mux groups: {}",
                        affected.join(", ")
                    ));
                }
            }
        }
    }

    BaselineDiff {
        baseline_name: baseline.name.clone(),
        mux_diff_warning: mux_diff_reason.is_some(),
        mux_diff_reason,
        small_delta_mux_warning: small_delta_reason.is_some(),
        small_delta_reason,
        deltas,
        skipped_metrics,
    }
}
