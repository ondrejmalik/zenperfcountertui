use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

/// Maps logical CPU IDs to CCX IDs on AMD Zen 2 topologies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CcxTopology {
    cpu_to_ccx: BTreeMap<usize, usize>,
}

impl CcxTopology {
    /// Default Ryzen 5 3600X topology: 12 logical CPUs (0..=5 -> CCX0, 6..=11 -> CCX1).
    pub fn zen2_ryzen_3600x() -> Self {
        let pairs: Vec<(usize, usize)> = (0..12).map(|cpu| (cpu, usize::from(cpu >= 6))).collect();
        Self::from_cpu_ccx_pairs(&pairs)
    }

    pub fn from_cpu_ccx_pairs(pairs: &[(usize, usize)]) -> Self {
        Self {
            cpu_to_ccx: pairs.iter().copied().collect(),
        }
    }

    pub fn ccx_for_cpu(&self, cpu_id: usize) -> Option<usize> {
        self.cpu_to_ccx.get(&cpu_id).copied()
    }

    /// Logical CPUs represented by the topology, in increasing identity order.
    pub fn cpu_ids(&self) -> impl Iterator<Item = usize> + '_ {
        self.cpu_to_ccx.keys().copied()
    }
}

impl Default for CcxTopology {
    fn default() -> Self {
        Self::zen2_ryzen_3600x()
    }
}

/// Parsing and metric derivation options for `report_core.csv`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CsvSampleOptions {
    pub affinity_mask: Option<u64>,
    pub base_mhz: f64,
    pub interval_sec: f64,
    pub topology: CcxTopology,
}

impl Default for CsvSampleOptions {
    fn default() -> Self {
        Self {
            affinity_mask: None,
            base_mhz: 3800.0,
            interval_sec: 1.0,
            topology: CcxTopology::zen2_ryzen_3600x(),
        }
    }
}

/// Canonical hardware counter identity. Discriminants index the availability bitset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CounterId {
    Aperf,
    BranchMiss,
    Branches,
    Cycles,
    DcCrossCcx,
    DcDemDram,
    DcDemL3,
    DcHwpfDram,
    DcHwpfL3,
    DecUops,
    Inst,
    L1DcAccess,
    L1DcMiss,
    L1DtlbMissL2Hit,
    L1IcMiss,
    L1ItlbHit,
    L1ItlbMissL2Hit,
    L2DcMiss,
    L2DtlbMiss,
    L2IcMiss,
    L2ItlbMiss,
    L2PfDram,
    L2PfL3,
    L3Access,
    L3Lat,
    L3Miss,
    L3Mtype,
    LocksSerial,
    MisalAccess,
    Mperf,
    OcUops,
    RetUops,
    StlfInterlock,
    FeQueueEmpty,
    BeStallAe,
    BeStallAf,
    BeRetire,
    BeAlu,
    BeLoadQueue,
    BeStoreQueue,
    BeFpSched,
    BePrf,
    L2DcHit,
    L2IcHit,
    BeIntMisc,
    BeStallAfAll,
    BeIntAgu,
    BeIntPrf,
}

impl CounterId {
    // Alphabetical order preserves the previous serialized BTreeSet order.
    const ALL: [Self; 48] = [
        Self::Aperf,
        Self::BeAlu,
        Self::BeFpSched,
        Self::BeIntAgu,
        Self::BeIntMisc,
        Self::BeIntPrf,
        Self::BeLoadQueue,
        Self::BePrf,
        Self::BeRetire,
        Self::BeStallAe,
        Self::BeStallAf,
        Self::BeStallAfAll,
        Self::BeStoreQueue,
        Self::BranchMiss,
        Self::Branches,
        Self::Cycles,
        Self::DcCrossCcx,
        Self::DcDemDram,
        Self::DcDemL3,
        Self::DcHwpfDram,
        Self::DcHwpfL3,
        Self::DecUops,
        Self::FeQueueEmpty,
        Self::Inst,
        Self::L1DcAccess,
        Self::L1DcMiss,
        Self::L1DtlbMissL2Hit,
        Self::L1IcMiss,
        Self::L1ItlbHit,
        Self::L1ItlbMissL2Hit,
        Self::L2DcHit,
        Self::L2DcMiss,
        Self::L2DtlbMiss,
        Self::L2IcHit,
        Self::L2IcMiss,
        Self::L2ItlbMiss,
        Self::L2PfDram,
        Self::L2PfL3,
        Self::L3Access,
        Self::L3Lat,
        Self::L3Miss,
        Self::L3Mtype,
        Self::LocksSerial,
        Self::MisalAccess,
        Self::Mperf,
        Self::OcUops,
        Self::RetUops,
        Self::StlfInterlock,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Aperf => "aperf",
            Self::BranchMiss => "branch_miss",
            Self::Branches => "branches",
            Self::Cycles => "cycles",
            Self::DcCrossCcx => "dc_cross_ccx",
            Self::DcDemDram => "dc_dem_dram",
            Self::DcDemL3 => "dc_dem_l3",
            Self::DcHwpfDram => "dc_hwpf_dram",
            Self::DcHwpfL3 => "dc_hwpf_l3",
            Self::DecUops => "dec_uops",
            Self::Inst => "inst",
            Self::L1DcAccess => "l1_dc_access",
            Self::L1DcMiss => "l1_dc_miss",
            Self::L1DtlbMissL2Hit => "l1_dtlb_miss_l2_hit",
            Self::L1IcMiss => "l1_ic_miss",
            Self::L1ItlbHit => "l1_itlb_hit",
            Self::L1ItlbMissL2Hit => "l1_itlb_miss_l2_hit",
            Self::L2DcMiss => "l2_dc_miss",
            Self::L2DtlbMiss => "l2_dtlb_miss",
            Self::L2IcMiss => "l2_ic_miss",
            Self::L2ItlbMiss => "l2_itlb_miss",
            Self::L2PfDram => "l2_pf_dram",
            Self::L2PfL3 => "l2_pf_l3",
            Self::L3Access => "l3_access",
            Self::L3Lat => "l3_lat",
            Self::L3Miss => "l3_miss",
            Self::L3Mtype => "l3_mtype",
            Self::LocksSerial => "locks_serial",
            Self::MisalAccess => "misal_access",
            Self::Mperf => "mperf",
            Self::OcUops => "oc_uops",
            Self::RetUops => "ret_uops",
            Self::StlfInterlock => "stlf_interlock",
            Self::FeQueueEmpty => "fe_queue_empty",
            Self::BeStallAe => "be_stall_ae",
            Self::BeStallAf => "be_stall_af",
            Self::BeStallAfAll => "be_stall_af_all",
            Self::BeRetire => "be_retire",
            Self::BeAlu => "be_alu",
            Self::BeIntAgu => "be_int_agu",
            Self::BeLoadQueue => "be_load_queue",
            Self::BeStoreQueue => "be_store_queue",
            Self::BeFpSched => "be_fp_sched",
            Self::BePrf => "be_prf",
            Self::BeIntPrf => "be_int_prf",
            Self::L2DcHit => "l2_dc_hit",
            Self::L2IcHit => "l2_ic_hit",
            Self::BeIntMisc => "be_int_misc",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "aperf" => Some(Self::Aperf),
            "branch_miss" => Some(Self::BranchMiss),
            "branches" => Some(Self::Branches),
            "cycles" => Some(Self::Cycles),
            "dc_cross_ccx" => Some(Self::DcCrossCcx),
            "dc_dem_dram" => Some(Self::DcDemDram),
            "dc_dem_l3" => Some(Self::DcDemL3),
            "dc_hwpf_dram" => Some(Self::DcHwpfDram),
            "dc_hwpf_l3" => Some(Self::DcHwpfL3),
            "dec_uops" => Some(Self::DecUops),
            "inst" => Some(Self::Inst),
            "l1_dc_access" => Some(Self::L1DcAccess),
            "l1_dc_miss" => Some(Self::L1DcMiss),
            "l1_dtlb_miss_l2_hit" => Some(Self::L1DtlbMissL2Hit),
            "l1_ic_miss" => Some(Self::L1IcMiss),
            "l1_itlb_hit" => Some(Self::L1ItlbHit),
            "l1_itlb_miss_l2_hit" => Some(Self::L1ItlbMissL2Hit),
            "l2_dc_miss" => Some(Self::L2DcMiss),
            "l2_dtlb_miss" => Some(Self::L2DtlbMiss),
            "l2_ic_miss" => Some(Self::L2IcMiss),
            "l2_itlb_miss" => Some(Self::L2ItlbMiss),
            "l2_pf_dram" => Some(Self::L2PfDram),
            "l2_pf_l3" => Some(Self::L2PfL3),
            "l3_access" => Some(Self::L3Access),
            "l3_lat" => Some(Self::L3Lat),
            "l3_miss" => Some(Self::L3Miss),
            "l3_mtype" => Some(Self::L3Mtype),
            "locks_serial" => Some(Self::LocksSerial),
            "misal_access" => Some(Self::MisalAccess),
            "mperf" => Some(Self::Mperf),
            "oc_uops" => Some(Self::OcUops),
            "ret_uops" => Some(Self::RetUops),
            "stlf_interlock" => Some(Self::StlfInterlock),
            "fe_queue_empty" => Some(Self::FeQueueEmpty),
            "be_stall_ae" => Some(Self::BeStallAe),
            "be_stall_af" => Some(Self::BeStallAf),
            "be_stall_af_all" => Some(Self::BeStallAfAll),
            "be_retire" => Some(Self::BeRetire),
            "be_alu" => Some(Self::BeAlu),
            "be_int_agu" => Some(Self::BeIntAgu),
            "be_load_queue" => Some(Self::BeLoadQueue),
            "be_store_queue" => Some(Self::BeStoreQueue),
            "be_fp_sched" => Some(Self::BeFpSched),
            "be_prf" => Some(Self::BePrf),
            "be_int_prf" => Some(Self::BeIntPrf),
            "l2_dc_hit" => Some(Self::L2DcHit),
            "l2_ic_hit" => Some(Self::L2IcHit),
            "be_int_misc" => Some(Self::BeIntMisc),
            _ => None,
        }
    }

    const fn is_l3(self) -> bool {
        matches!(
            self,
            Self::L3Access | Self::L3Miss | Self::L3Lat | Self::L3Mtype
        )
    }

    const fn bit(self) -> u64 {
        1 << self as u32
    }
}

/// A set of observed canonical counters. Serialized as a sorted array of names,
/// never as implementation-specific bit positions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CounterSet(u64);

impl CounterSet {
    pub fn contains(&self, name: &str) -> bool {
        CounterId::from_name(name).is_some_and(|id| self.contains_counter(id))
    }

    #[inline]
    pub const fn contains_counter(self, id: CounterId) -> bool {
        self.0 & id.bit() != 0
    }

    pub fn insert_counter(&mut self, id: CounterId) -> bool {
        let was_present = self.contains_counter(id);
        self.0 |= id.bit();
        !was_present
    }

    pub fn remove_counter(&mut self, id: CounterId) {
        self.0 &= !id.bit();
    }

    pub fn intersect_assign(&mut self, other: Self) {
        self.0 &= other.0;
    }

    pub fn union_assign(&mut self, other: Self) {
        self.0 |= other.0;
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub const fn len(self) -> usize {
        self.0.count_ones() as usize
    }

    pub fn names(self) -> impl Iterator<Item = &'static str> {
        CounterId::ALL
            .into_iter()
            .filter(move |&id| self.contains_counter(id))
            .map(CounterId::name)
    }
}

impl FromIterator<CounterId> for CounterSet {
    fn from_iter<T: IntoIterator<Item = CounterId>>(iter: T) -> Self {
        let mut set = Self::default();
        for id in iter {
            set.insert_counter(id);
        }
        set
    }
}

impl Serialize for CounterSet {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.collect_seq(self.names())
    }
}

impl<'de> Deserialize<'de> for CounterSet {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        let names = Vec::<String>::deserialize(deserializer)?;
        let mut set = Self::default();
        for name in names {
            let id = CounterId::from_name(&name)
                .ok_or_else(|| serde::de::Error::custom(format!("unknown counter name: {name}")))?;
            set.insert_counter(id);
        }
        Ok(set)
    }
}

/// Shared Core PMC and fixed MSR counters for per-CPU rows and aggregates.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CoreCounters {
    /// Canonical counter names measured in every constituent row/window.
    #[serde(default)]
    pub present: CounterSet,
    pub inst: f64,
    pub aperf: f64,
    pub mperf: f64,
    pub cycles: f64,
    pub ret_uops: f64,
    pub dc_dem_l3: f64,
    pub dc_dem_dram: f64,
    pub dc_hwpf_l3: f64,
    pub dc_hwpf_dram: f64,
    #[serde(default)]
    pub l1_dc_access: f64,
    pub l1_dc_miss: f64,
    pub l2_dc_miss: f64,
    pub l1_ic_miss: f64,
    pub l2_ic_miss: f64,
    pub l2_pf_l3: f64,
    pub l2_pf_dram: f64,
    pub branches: f64,
    pub branch_miss: f64,
    pub l1_itlb_hit: f64,
    pub l1_itlb_miss_l2_hit: f64,
    pub l2_itlb_miss: f64,
    pub l1_dtlb_miss_l2_hit: f64,
    pub l2_dtlb_miss: f64,
    pub dc_cross_ccx: f64,
    pub locks_serial: f64,
    pub dec_uops: f64,
    pub oc_uops: f64,
    pub stlf_interlock: f64,
    pub misal_access: f64,
    #[serde(default)]
    pub fe_queue_empty: f64,
    #[serde(default)]
    pub be_stall_ae: f64,
    #[serde(default)]
    pub be_stall_af: f64,
    #[serde(default)]
    pub be_stall_af_all: f64,
    #[serde(default)]
    pub be_retire: f64,
    #[serde(default)]
    pub be_alu: f64,
    #[serde(default)]
    pub be_int_agu: f64,
    #[serde(default)]
    pub be_load_queue: f64,
    #[serde(default)]
    pub be_store_queue: f64,
    #[serde(default)]
    pub be_fp_sched: f64,
    #[serde(default)]
    pub be_prf: f64,
    #[serde(default)]
    pub be_int_prf: f64,
    #[serde(default)]
    pub l2_dc_hit: f64,
    #[serde(default)]
    pub l2_ic_hit: f64,
    #[serde(default)]
    pub be_int_misc: f64,
}

impl CoreCounters {
    pub fn has(&self, key: &str) -> bool {
        self.present.contains(key)
    }

    #[inline]
    pub fn has_counter(&self, id: CounterId) -> bool {
        self.present.contains_counter(id)
    }

    pub fn has_all(&self, keys: &[&str]) -> bool {
        keys.iter().all(|key| self.has(key))
    }

    /// Reject aggregates whose counts cannot be persisted without loss.
    pub fn validate_raw_counts(&self) -> Result<()> {
        for (id, value) in [
            (CounterId::Inst, self.inst),
            (CounterId::Aperf, self.aperf),
            (CounterId::Mperf, self.mperf),
            (CounterId::Cycles, self.cycles),
            (CounterId::RetUops, self.ret_uops),
            (CounterId::DcDemL3, self.dc_dem_l3),
            (CounterId::DcDemDram, self.dc_dem_dram),
            (CounterId::DcHwpfL3, self.dc_hwpf_l3),
            (CounterId::DcHwpfDram, self.dc_hwpf_dram),
            (CounterId::L1DcAccess, self.l1_dc_access),
            (CounterId::L1DcMiss, self.l1_dc_miss),
            (CounterId::L2DcMiss, self.l2_dc_miss),
            (CounterId::L1IcMiss, self.l1_ic_miss),
            (CounterId::L2IcMiss, self.l2_ic_miss),
            (CounterId::L2PfL3, self.l2_pf_l3),
            (CounterId::L2PfDram, self.l2_pf_dram),
            (CounterId::Branches, self.branches),
            (CounterId::BranchMiss, self.branch_miss),
            (CounterId::L1ItlbHit, self.l1_itlb_hit),
            (CounterId::L1ItlbMissL2Hit, self.l1_itlb_miss_l2_hit),
            (CounterId::L2ItlbMiss, self.l2_itlb_miss),
            (CounterId::L1DtlbMissL2Hit, self.l1_dtlb_miss_l2_hit),
            (CounterId::L2DtlbMiss, self.l2_dtlb_miss),
            (CounterId::DcCrossCcx, self.dc_cross_ccx),
            (CounterId::LocksSerial, self.locks_serial),
            (CounterId::DecUops, self.dec_uops),
            (CounterId::OcUops, self.oc_uops),
            (CounterId::StlfInterlock, self.stlf_interlock),
            (CounterId::MisalAccess, self.misal_access),
            (CounterId::FeQueueEmpty, self.fe_queue_empty),
            (CounterId::BeStallAe, self.be_stall_ae),
            (CounterId::BeStallAf, self.be_stall_af),
            (CounterId::BeStallAfAll, self.be_stall_af_all),
            (CounterId::BeRetire, self.be_retire),
            (CounterId::BeAlu, self.be_alu),
            (CounterId::BeIntAgu, self.be_int_agu),
            (CounterId::BeLoadQueue, self.be_load_queue),
            (CounterId::BeStoreQueue, self.be_store_queue),
            (CounterId::BeFpSched, self.be_fp_sched),
            (CounterId::BePrf, self.be_prf),
            (CounterId::BeIntPrf, self.be_int_prf),
            (CounterId::L2DcHit, self.l2_dc_hit),
            (CounterId::L2IcHit, self.l2_ic_hit),
            (CounterId::BeIntMisc, self.be_int_misc),
        ] {
            if self.has_counter(id) {
                checked_raw_count(value).map_err(|err| anyhow::anyhow!("{}: {err}", id.name()))?;
            }
        }
        Ok(())
    }

    /// Accumulates all counter fields from `other` into `self`.
    pub fn add_assign(&mut self, o: &Self) {
        self.present.intersect_assign(o.present);
        self.inst += o.inst;
        self.aperf += o.aperf;
        self.mperf += o.mperf;
        self.cycles += o.cycles;
        self.ret_uops += o.ret_uops;
        self.dc_dem_l3 += o.dc_dem_l3;
        self.dc_dem_dram += o.dc_dem_dram;
        self.dc_hwpf_l3 += o.dc_hwpf_l3;
        self.dc_hwpf_dram += o.dc_hwpf_dram;
        self.l1_dc_access += o.l1_dc_access;
        self.l1_dc_miss += o.l1_dc_miss;
        self.l2_dc_miss += o.l2_dc_miss;
        self.l1_ic_miss += o.l1_ic_miss;
        self.l2_ic_miss += o.l2_ic_miss;
        self.l2_pf_l3 += o.l2_pf_l3;
        self.l2_pf_dram += o.l2_pf_dram;
        self.branches += o.branches;
        self.branch_miss += o.branch_miss;
        self.l1_itlb_hit += o.l1_itlb_hit;
        self.l1_itlb_miss_l2_hit += o.l1_itlb_miss_l2_hit;
        self.l2_itlb_miss += o.l2_itlb_miss;
        self.l1_dtlb_miss_l2_hit += o.l1_dtlb_miss_l2_hit;
        self.l2_dtlb_miss += o.l2_dtlb_miss;
        self.dc_cross_ccx += o.dc_cross_ccx;
        self.locks_serial += o.locks_serial;
        self.dec_uops += o.dec_uops;
        self.oc_uops += o.oc_uops;
        self.stlf_interlock += o.stlf_interlock;
        self.misal_access += o.misal_access;
        self.fe_queue_empty += o.fe_queue_empty;
        self.be_stall_ae += o.be_stall_ae;
        self.be_stall_af += o.be_stall_af;
        self.be_stall_af_all += o.be_stall_af_all;
        self.be_retire += o.be_retire;
        self.be_alu += o.be_alu;
        self.be_int_agu += o.be_int_agu;
        self.be_load_queue += o.be_load_queue;
        self.be_store_queue += o.be_store_queue;
        self.be_fp_sched += o.be_fp_sched;
        self.be_prf += o.be_prf;
        self.be_int_prf += o.be_int_prf;
        self.l2_dc_hit += o.l2_dc_hit;
        self.l2_ic_hit += o.l2_ic_hit;
        self.be_int_misc += o.be_int_misc;
    }

    fn canonical_key(key: &str) -> Option<CounterId> {
        Some(match key {
            "irperf" => CounterId::Inst,
            "0x4300c1" => CounterId::RetUops,
            "0x430243" => CounterId::DcDemL3,
            "0x430843" => CounterId::DcDemDram,
            "0x43025a" => CounterId::DcHwpfL3,
            "0x43085a" => CounterId::DcHwpfDram,
            "0x430729" => CounterId::L1DcAccess,
            "0x43c860" => CounterId::L1DcMiss,
            "0x430864" => CounterId::L2DcMiss,
            "0x431060" => CounterId::L1IcMiss,
            "0x430164" => CounterId::L2IcMiss,
            "0x431f71" => CounterId::L2PfL3,
            "0x431f72" => CounterId::L2PfDram,
            "0x4300c2" => CounterId::Branches,
            "0x4300c3" => CounterId::BranchMiss,
            "0x430794" => CounterId::L1ItlbHit,
            "0x430084" => CounterId::L1ItlbMissL2Hit,
            "0x430785" => CounterId::L2ItlbMiss,
            "0x430f45" => CounterId::L1DtlbMissL2Hit,
            "0x43f045" => CounterId::L2DtlbMiss,
            "0x430443" => CounterId::DcCrossCcx,
            "0x430325" => CounterId::LocksSerial,
            "0x4301aa" => CounterId::DecUops,
            "0x4302aa" => CounterId::OcUops,
            "0x430224" => CounterId::StlfInterlock,
            "0x430047" => CounterId::MisalAccess,
            "0x4300a9" => CounterId::FeQueueEmpty,
            "0x0143ffae" => CounterId::BeStallAe,
            "0x014308af" => CounterId::BeStallAf,
            "0x01437faf" => CounterId::BeStallAfAll,
            "0x014320af" => CounterId::BeRetire,
            "0x01435faf" => CounterId::BeIntAgu,
            "0x014301ae" => CounterId::BeIntPrf,
            "0x4308ae" => CounterId::BeIntMisc,
            "0x4308af" => CounterId::BeAlu,
            "0x4302ae" => CounterId::BeLoadQueue,
            "0x4304ae" => CounterId::BeStoreQueue,
            "0x4340ae" => CounterId::BeFpSched,
            "0x014321ae" => CounterId::BePrf,
            "0x430143" => CounterId::L2DcHit,
            "0x430664" => CounterId::L2IcHit,
            _ => return CounterId::from_name(key).filter(|id| !id.is_l3()),
        })
    }

    fn apply_key(&mut self, key: CounterId, v: f64) {
        match key {
            CounterId::Inst => self.inst = v,
            CounterId::Aperf => self.aperf = v,
            CounterId::Mperf => self.mperf = v,
            CounterId::Cycles => self.cycles = v,
            CounterId::RetUops => self.ret_uops = v,
            CounterId::DcDemL3 => self.dc_dem_l3 = v,
            CounterId::DcDemDram => self.dc_dem_dram = v,
            CounterId::DcHwpfL3 => self.dc_hwpf_l3 = v,
            CounterId::DcHwpfDram => self.dc_hwpf_dram = v,
            CounterId::L1DcAccess => self.l1_dc_access = v,
            CounterId::L1DcMiss => self.l1_dc_miss = v,
            CounterId::L2DcMiss => self.l2_dc_miss = v,
            CounterId::L1IcMiss => self.l1_ic_miss = v,
            CounterId::L2IcMiss => self.l2_ic_miss = v,
            CounterId::L2PfL3 => self.l2_pf_l3 = v,
            CounterId::L2PfDram => self.l2_pf_dram = v,
            CounterId::Branches => self.branches = v,
            CounterId::BranchMiss => self.branch_miss = v,
            CounterId::L1ItlbHit => self.l1_itlb_hit = v,
            CounterId::L1ItlbMissL2Hit => self.l1_itlb_miss_l2_hit = v,
            CounterId::L2ItlbMiss => self.l2_itlb_miss = v,
            CounterId::L1DtlbMissL2Hit => self.l1_dtlb_miss_l2_hit = v,
            CounterId::L2DtlbMiss => self.l2_dtlb_miss = v,
            CounterId::DcCrossCcx => self.dc_cross_ccx = v,
            CounterId::LocksSerial => self.locks_serial = v,
            CounterId::DecUops => self.dec_uops = v,
            CounterId::OcUops => self.oc_uops = v,
            CounterId::StlfInterlock => self.stlf_interlock = v,
            CounterId::MisalAccess => self.misal_access = v,
            CounterId::FeQueueEmpty => self.fe_queue_empty = v,
            CounterId::BeStallAe => self.be_stall_ae = v,
            CounterId::BeStallAf => self.be_stall_af = v,
            CounterId::BeStallAfAll => self.be_stall_af_all = v,
            CounterId::BeRetire => self.be_retire = v,
            CounterId::BeAlu => self.be_alu = v,
            CounterId::BeIntAgu => self.be_int_agu = v,
            CounterId::BeLoadQueue => self.be_load_queue = v,
            CounterId::BeStoreQueue => self.be_store_queue = v,
            CounterId::BeFpSched => self.be_fp_sched = v,
            CounterId::BePrf => self.be_prf = v,
            CounterId::BeIntPrf => self.be_int_prf = v,
            CounterId::L2DcHit => self.l2_dc_hit = v,
            CounterId::L2IcHit => self.l2_ic_hit = v,
            CounterId::BeIntMisc => self.be_int_misc = v,
            _ => unreachable!("validated core counter key"),
        }
    }
}

/// Parsed per-logical-CPU counters and derived free-base metrics.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CoreCsvRow {
    pub cpu_id: usize,
    pub ccx_id: usize,
    #[serde(flatten)]
    pub counters: CoreCounters,
    pub ipc: f64,
    pub actual_cpi: f64,
    pub eff_ghz: f64,
    pub c0_pct: f64,
    #[serde(default)]
    pub valid: CoreMetricValidity,
}

/// Aggregated core counters for a single CCX or across all included CPUs.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CoreCsvAggregate {
    pub ccx_id: Option<usize>,
    pub cpu_count: usize,
    #[serde(flatten)]
    pub counters: CoreCounters,
    pub ipc: f64,
    pub actual_cpi: f64,
    pub eff_ghz: f64,
    pub c0_pct: f64,
    #[serde(default)]
    pub valid: CoreMetricValidity,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoreMetricValidity {
    pub ipc: bool,
    pub actual_cpi: bool,
    pub eff_ghz: bool,
    pub c0_pct: bool,
}

/// Complete parsed result for a `report_core.csv` sample.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ParsedCoreCsv {
    pub per_cpu: Vec<CoreCsvRow>,
    pub ccx_totals: Vec<CoreCsvAggregate>,
    pub total: CoreCsvAggregate,
}

/// Parsed per-CCX (or total) L3 uncore counters and derived metrics.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CcxL3Row {
    #[serde(default)]
    pub present: CounterSet,
    #[serde(default)]
    pub hit_valid: bool,
    #[serde(default)]
    pub lat_cyc_valid: bool,
    #[serde(default)]
    pub lat_ns_valid: bool,
    pub ccx_id: usize,
    pub l3_access: f64,
    pub l3_miss: f64,
    pub l3_lat: f64,
    pub l3_mtype: f64,
    pub l3_hit_pct: f64,
    pub lat_cyc: f64,
    pub lat_ns: f64,
}

impl CcxL3Row {
    pub fn has(&self, key: &str) -> bool {
        self.present.contains(key)
    }

    #[inline]
    pub fn has_counter(&self, id: CounterId) -> bool {
        self.present.contains_counter(id)
    }

    /// Accumulate raw counts, retaining only shared observations. Recompute derived metrics afterward.
    pub fn add_assign(&mut self, row: &Self) {
        self.present.intersect_assign(row.present);
        self.l3_access += row.l3_access;
        self.l3_miss += row.l3_miss;
        self.l3_lat += row.l3_lat;
        self.l3_mtype += row.l3_mtype;
    }
}

/// Complete parsed result for a `report_l3.csv` sample.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ParsedL3Csv {
    pub per_ccx: Vec<CcxL3Row>,
    pub total: CcxL3Row,
}

/// A ratio is available only with a finite, nonnegative numerator and positive denominator.
#[inline]
pub fn checked_ratio(num: f64, den: f64) -> Option<f64> {
    if num.is_finite() && num >= 0.0 && den.is_finite() && den > 0.0 {
        let value = num / den;
        return value.is_finite().then_some(value);
    }
    None
}

const RAW_COUNT_LIMIT: u64 = 1 << 53;

/// Raw baseline counts use u64, while live aggregation uses f64. Restrict
/// the shared domain to exact integers below 2^53 so neither conversion nor
/// an accumulated counter silently rounds to another integer.
pub fn checked_raw_count(value: f64) -> Result<u64> {
    if !valid_raw_count(value) {
        bail!("counter is outside the exact raw-count domain: {value}");
    }
    Ok(value as u64)
}

#[inline]
pub(crate) fn valid_raw_count(value: f64) -> bool {
    // Within this range every integer fits i64 and round-trips exactly in f64.
    // The range check also excludes non-finite values before conversion.
    (0.0..RAW_COUNT_LIMIT as f64).contains(&value) && (value as i64) as f64 == value
}

fn parse_counter(cell: &str) -> Result<f64> {
    // Parse the decimal representation exactly before converting to f64.
    // Scientific notation and trailing decimal zeros are accepted, but a
    // fractional count must not become an integer through f64 rounding.
    let clean = cell.trim();
    // Ordinary integer counters dominate real captures. Keep the exact
    // decimal/scientific fallback for all other representations.
    if let Ok(count) = clean.parse::<u64>() {
        if count >= RAW_COUNT_LIMIT {
            bail!("raw counter exceeds exact integer range: {cell}");
        }
        return Ok(count as f64);
    }
    let clean = clean.strip_prefix('+').unwrap_or(clean);
    let (mantissa, exponent) = match clean.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (mantissa, exponent.parse::<i32>()?),
        None => (clean, 0),
    };
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    if whole.is_empty() && fraction.is_empty() {
        bail!("invalid raw counter: {cell}");
    }
    // Track the first 16 significant digits and trailing zeros separately.
    // A large mantissa can still represent an exact count after scaling.
    let mut significant_len = 0usize;
    let mut trailing_zeros = 0usize;
    let mut prefix = 0u64;
    for digit in whole.bytes().chain(fraction.bytes()) {
        if !digit.is_ascii_digit() {
            bail!("invalid raw counter: {cell}");
        }
        if significant_len == 0 && digit == b'0' {
            continue;
        }
        significant_len += 1;
        if significant_len <= 16 {
            prefix = prefix * 10 + u64::from(digit - b'0');
        }
        if digit == b'0' {
            trailing_zeros += 1;
        } else {
            trailing_zeros = 0;
        }
    }
    if significant_len == 0 {
        return Ok(0.0);
    }
    let scale = i64::from(exponent) - fraction.len() as i64;
    let count = if scale < 0 {
        let remove = usize::try_from(-scale)?;
        if remove > trailing_zeros {
            bail!("fractional raw counter: {cell}");
        }
        let retained = significant_len - remove;
        if retained > 16 {
            bail!("raw counter exceeds exact integer range: {cell}");
        }
        prefix / 10u64.pow((significant_len.min(16) - retained) as u32)
    } else {
        let zeros = usize::try_from(scale)?;
        if significant_len > 16 || zeros > 16 - significant_len {
            bail!("raw counter exceeds exact integer range: {cell}");
        }
        prefix * 10u64.pow(zeros as u32)
    };
    if count >= RAW_COUNT_LIMIT {
        bail!("raw counter exceeds exact integer range: {cell}");
    }
    Ok(count as f64)
}

fn parse_id_token(cell: &str, prefixes: &[&str]) -> Result<usize> {
    let clean = cell.trim();
    let token = prefixes
        .iter()
        .find_map(|prefix| {
            let head = clean.get(..prefix.len())?;
            head.eq_ignore_ascii_case(prefix)
                .then(|| &clean[prefix.len()..])
        })
        .map(str::trim)
        .unwrap_or(clean);
    if token.is_empty() || !token.bytes().all(|b| b.is_ascii_digit()) {
        bail!("invalid row identity: {cell}");
    }
    Ok(token.parse()?)
}

/// Borrow ordinary scalar cells, reusing the caller's field buffer. Only
/// doubled quotes need an owned, unescaped value.
fn cells<'a>(line: &'a str, fields: &mut Vec<Cow<'a, str>>) -> Result<()> {
    fields.clear();
    if !line.contains('"') {
        fields.extend(line.split(',').map(Cow::Borrowed));
        return Ok(());
    }

    let mut rest = line;
    loop {
        let (field, next) = if let Some(quoted) = rest.trim_start().strip_prefix('"') {
            let mut remaining = quoted;
            let mut decoded: Option<String> = None;
            let (value, suffix) = loop {
                let Some(end) = remaining.find('"') else {
                    bail!("unterminated CSV quote");
                };
                let (part, tail) = remaining.split_at(end);
                if let Some(next) = tail[1..].strip_prefix('"') {
                    let field = decoded.get_or_insert_with(String::new);
                    field.push_str(part);
                    field.push('"');
                    remaining = next;
                } else {
                    let value = if let Some(mut field) = decoded {
                        field.push_str(part);
                        Cow::Owned(field)
                    } else {
                        Cow::Borrowed(part)
                    };
                    break (value, tail[1..].trim_start());
                }
            };
            let next = if suffix.is_empty() {
                None
            } else {
                Some(
                    suffix
                        .strip_prefix(',')
                        .ok_or_else(|| anyhow::anyhow!("unexpected text after CSV quote"))?,
                )
            };
            (value, next)
        } else {
            let (field, next) = match rest.split_once(',') {
                Some((field, next)) => (field, Some(next)),
                None => (rest, None),
            };
            if field.contains('"') {
                bail!("unexpected quote in CSV field");
            }
            (Cow::Borrowed(field), next)
        };
        fields.push(field);
        let Some(next) = next else { break };
        rest = next;
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Column {
    Identity,
    Counter(CounterId),
}

struct Headers {
    columns: Vec<Column>,
    present: CounterSet,
}

fn csv_lines(csv: &str) -> impl Iterator<Item = &str> {
    csv.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
}

fn parse_headers(
    line: &str,
    namespace: &str,
    canonical: impl Fn(&str) -> Option<Column>,
) -> Result<Headers> {
    let mut seen = CounterSet::default();
    let mut seen_identity = false;
    let mut fields = Vec::new();
    cells(line, &mut fields)?;
    let columns = fields
        .iter()
        .map(|raw| {
            let raw = raw.trim();
            let clean = if raw.bytes().any(|b| b.is_ascii_uppercase()) {
                Cow::Owned(raw.to_ascii_lowercase())
            } else {
                Cow::Borrowed(raw)
            };
            let (header, qualified) = if let Some((prefix, rest)) = clean.split_once('/') {
                if prefix != namespace || rest.contains('/') {
                    bail!("wrong CSV event namespace: {raw}");
                }
                (rest, true)
            } else {
                (clean.as_ref(), false)
            };
            let (key, assigned) = match header.split_once('=') {
                Some((lhs, rhs)) => {
                    let lhs = lhs.trim();
                    let rhs = rhs.trim();
                    let rhs = if rhs.starts_with('(') {
                        rhs.strip_prefix('(')
                            .and_then(|v| v.strip_suffix(')'))
                            .ok_or_else(|| anyhow::anyhow!("malformed explicit event: {raw}"))?
                    } else {
                        rhs
                    };
                    let Some(right) = canonical(rhs.trim()) else {
                        bail!("unknown explicit counter identity: {raw}");
                    };
                    if canonical(lhs).is_some_and(|left| left != right) {
                        bail!("conflicting counter aliases: {raw}");
                    }
                    if lhs.is_empty() {
                        bail!("empty event alias: {raw}");
                    }
                    (right, true)
                }
                None => (
                    canonical(header)
                        .ok_or_else(|| anyhow::anyhow!("unknown CSV header: {raw}"))?,
                    false,
                ),
            };
            match key {
                Column::Identity => {
                    if qualified || assigned {
                        bail!("row identity is not an event: {raw}");
                    }
                    if std::mem::replace(&mut seen_identity, true) {
                        bail!("duplicate CSV row identity");
                    }
                }
                Column::Counter(id) if !seen.insert_counter(id) => {
                    bail!("duplicate CSV header: {}", id.name())
                }
                Column::Counter(_) => {}
            }
            Ok(key)
        })
        .collect::<Result<Vec<_>>>()?;
    if !seen_identity {
        bail!("missing CSV row identity");
    }
    Ok(Headers {
        columns,
        present: seen,
    })
}

fn included_by_mask(cpu_id: usize, mask: Option<u64>) -> bool {
    mask.is_none_or(|m| cpu_id < 64 && ((m >> cpu_id) & 1) != 0)
}

fn derive_core_metrics(
    c: &CoreCounters,
    base_mhz: f64,
    interval_sec: f64,
) -> (f64, f64, f64, f64, CoreMetricValidity) {
    let cycles = if c.has_counter(CounterId::Aperf) {
        Some(c.aperf)
    } else if c.has_counter(CounterId::Cycles) {
        Some(c.cycles)
    } else {
        None
    };
    let cycles_with_inst = cycles.filter(|_| c.has_counter(CounterId::Inst));
    let ipc = cycles_with_inst.and_then(|cyc| checked_ratio(c.inst, cyc));
    let cpi = cycles_with_inst.and_then(|cyc| checked_ratio(cyc, c.inst));
    let ghz = (c.has_counter(CounterId::Aperf) && c.has_counter(CounterId::Mperf))
        .then(|| checked_ratio(c.aperf, c.mperf))
        .flatten()
        .and_then(|ratio| checked_ratio(ratio * base_mhz, 1000.0));
    let c0 = c
        .has_counter(CounterId::Mperf)
        .then(|| checked_ratio(c.mperf, base_mhz * 1e6 * interval_sec))
        .flatten()
        .map(|v| (v * 100.0).clamp(0.0, 100.0));
    (
        ipc.unwrap_or_default(),
        cpi.unwrap_or_default(),
        ghz.unwrap_or_default(),
        c0.unwrap_or_default(),
        CoreMetricValidity {
            ipc: ipc.is_some(),
            actual_cpi: cpi.is_some(),
            eff_ghz: ghz.is_some(),
            c0_pct: c0.is_some(),
        },
    )
}

fn aggregate_rows(ccx_id: Option<usize>, rows: &[&CoreCsvRow], base_mhz: f64) -> CoreCsvAggregate {
    let mut agg = CoreCsvAggregate {
        ccx_id,
        cpu_count: rows.len(),
        ..Default::default()
    };
    if let Some((first, rest)) = rows.split_first() {
        agg.counters = first.counters.clone();
        for row in rest {
            agg.counters.add_assign(&row.counters);
        }
        let (ipc, actual_cpi, eff_ghz, _, mut valid) =
            derive_core_metrics(&agg.counters, base_mhz, 1.0);
        agg.ipc = ipc;
        agg.actual_cpi = actual_cpi;
        agg.eff_ghz = eff_ghz;
        valid.c0_pct = rows.iter().all(|r| r.valid.c0_pct);
        if valid.c0_pct {
            agg.c0_pct = rows.iter().map(|r| r.c0_pct).sum::<f64>() / rows.len() as f64;
        }
        agg.valid = valid;
    }
    agg
}

/// Parse a core sample, rejecting ambiguous identities and malformed measured values.
pub fn parse_report_core_csv(csv: &str, opts: &CsvSampleOptions) -> Result<ParsedCoreCsv> {
    if !opts.base_mhz.is_finite()
        || opts.base_mhz <= 0.0
        || !opts.interval_sec.is_finite()
        || opts.interval_sec <= 0.0
    {
        bail!("invalid core sample clock or interval");
    }
    let mut lines = csv_lines(csv);
    let Some(header) = lines.next() else {
        bail!("report_core.csv missing header");
    };
    let headers = parse_headers(header, "core", |key| match key {
        "cpu" | "core" | "cpu_id" | "core_id" | "logical_cpu" => Some(Column::Identity),
        _ => CoreCounters::canonical_key(key).map(Column::Counter),
    })?;
    if !headers.present.contains_counter(CounterId::Inst)
        || !headers.present.contains_counter(CounterId::Mperf)
        || !(headers.present.contains_counter(CounterId::Aperf)
            || headers.present.contains_counter(CounterId::Cycles))
    {
        bail!("core CSV missing required fixed counter");
    }
    let mut per_cpu = Vec::new();
    let mut seen = BTreeSet::new();
    let mut fields = Vec::with_capacity(headers.columns.len());
    for line in lines {
        cells(line, &mut fields)?;
        if fields.len() != headers.columns.len() {
            bail!("invalid core CSV row width");
        }
        let mut row = CoreCsvRow {
            counters: CoreCounters {
                present: headers.present,
                ..Default::default()
            },
            ..Default::default()
        };
        for (&key, cell) in headers.columns.iter().zip(&fields) {
            match key {
                Column::Identity => {
                    row.cpu_id = parse_id_token(cell, &["logical cpu ", "core ", "cpu "])?
                }
                Column::Counter(id) => row.counters.apply_key(id, parse_counter(cell)?),
            }
        }
        if !seen.insert(row.cpu_id) {
            bail!("duplicate logical CPU {}", row.cpu_id);
        }
        if !included_by_mask(row.cpu_id, opts.affinity_mask) {
            continue;
        }
        let Some(ccx_id) = opts.topology.ccx_for_cpu(row.cpu_id) else {
            bail!("unknown logical CPU {}", row.cpu_id);
        };
        row.ccx_id = ccx_id;
        // A contradictory observed pair cannot become usable when added to a
        // different CPU or sample with a compensating count. Keep its raw
        // values for inspection but exclude both from usable counter coverage.
        if row.counters.has_counter(CounterId::Branches)
            && row.counters.has_counter(CounterId::BranchMiss)
            && row.counters.branch_miss > row.counters.branches
        {
            row.counters.present.remove_counter(CounterId::Branches);
            row.counters.present.remove_counter(CounterId::BranchMiss);
        }
        // Pipeline counters are mux-scaled estimates. Preserve measured
        // raw-count coverage here; ratio validity belongs to the selected
        // CPU/CCX/system (and smoothing window) after summing counts. A noisy
        // estimate on one CPU must not erase the machine-wide observation.
        (row.ipc, row.actual_cpi, row.eff_ghz, row.c0_pct, row.valid) =
            derive_core_metrics(&row.counters, opts.base_mhz, opts.interval_sec);
        per_cpu.push(row);
    }
    if per_cpu.is_empty() {
        bail!("core CSV has no included CPU rows");
    }
    let mut by_ccx: BTreeMap<usize, Vec<&CoreCsvRow>> = BTreeMap::new();
    for r in &per_cpu {
        by_ccx.entry(r.ccx_id).or_default().push(r);
    }
    let ccx_totals = by_ccx
        .into_iter()
        .map(|(id, rows)| aggregate_rows(Some(id), &rows, opts.base_mhz))
        .collect();
    let all_refs: Vec<&CoreCsvRow> = per_cpu.iter().collect();
    let total = aggregate_rows(None, &all_refs, opts.base_mhz);
    total.counters.validate_raw_counts()?;
    Ok(ParsedCoreCsv {
        per_cpu,
        ccx_totals,
        total,
    })
}

/// Re-aggregates a subset of logical CPU rows from a parsed core sample (e.g. a single
/// logical CPU, one physical core's SMT pair, or one CCX) into a fresh `CoreCsvAggregate`.
/// Sets `ccx_id` when all matched rows belong to the same CCX so callers can scope L3 metrics.
pub fn aggregate_filtered_core_rows(
    parsed: &ParsedCoreCsv,
    base_mhz: f64,
    mut predicate: impl FnMut(&CoreCsvRow) -> bool,
) -> Option<CoreCsvAggregate> {
    let rows: Vec<&CoreCsvRow> = parsed.per_cpu.iter().filter(|r| predicate(r)).collect();
    if rows.is_empty() {
        return None;
    }
    let ccx_id = rows
        .first()
        .map(|r| r.ccx_id)
        .filter(|&first| rows.iter().all(|r| r.ccx_id == first));
    Some(aggregate_rows(ccx_id, &rows, base_mhz))
}

/// Returns a filtered clone of `ParsedCoreCsv` containing only rows matching `predicate`,
/// with `ccx_totals` and `total` recomputed for baseline and cumulative attribution.
pub fn filter_parsed_core(
    parsed: &ParsedCoreCsv,
    base_mhz: f64,
    mut predicate: impl FnMut(&CoreCsvRow) -> bool,
) -> Option<ParsedCoreCsv> {
    let per_cpu: Vec<CoreCsvRow> = parsed
        .per_cpu
        .iter()
        .filter(|r| predicate(r))
        .cloned()
        .collect();
    if per_cpu.is_empty() {
        return None;
    }
    let mut by_ccx: BTreeMap<usize, Vec<&CoreCsvRow>> = BTreeMap::new();
    for r in &per_cpu {
        by_ccx.entry(r.ccx_id).or_default().push(r);
    }
    let ccx_totals = by_ccx
        .into_iter()
        .map(|(id, rows)| aggregate_rows(Some(id), &rows, base_mhz))
        .collect();
    let all_refs: Vec<&CoreCsvRow> = per_cpu.iter().collect();
    let total = aggregate_rows(None, &all_refs, base_mhz);
    Some(ParsedCoreCsv {
        per_cpu,
        ccx_totals,
        total,
    })
}

/// Returns a filtered clone of `ParsedL3Csv` scoped to a single CCX when `ccx_id` is present.
pub fn filter_parsed_l3_ccx(
    parsed: &ParsedL3Csv,
    ccx_id: usize,
    eff_ghz: f64,
) -> Option<ParsedL3Csv> {
    let mut row = parsed.per_ccx.iter().find(|r| r.ccx_id == ccx_id)?.clone();
    finalize_l3_row(&mut row, eff_ghz);
    Some(ParsedL3Csv {
        per_ccx: vec![row.clone()],
        total: row,
    })
}

fn finalize_l3_row(row: &mut CcxL3Row, eff_ghz: f64) {
    let hit = (row.has_counter(CounterId::L3Access)
        && row.has_counter(CounterId::L3Miss)
        && row.l3_miss <= row.l3_access)
        .then(|| checked_ratio(row.l3_access - row.l3_miss, row.l3_access))
        .flatten();
    let lat = (row.has_counter(CounterId::L3Lat) && row.has_counter(CounterId::L3Mtype))
        .then(|| checked_ratio(row.l3_lat * 16.0, row.l3_mtype))
        .flatten();
    let ns = lat.and_then(|v| checked_ratio(v, eff_ghz));
    row.l3_hit_pct = hit.unwrap_or_default() * 100.0;
    row.lat_cyc = lat.unwrap_or_default();
    row.lat_ns = ns.unwrap_or_default();
    row.hit_valid = hit.is_some();
    row.lat_cyc_valid = lat.is_some();
    row.lat_ns_valid = ns.is_some();
}

/// Parse a CCX L3 sample. Missing optional counter columns stay unavailable.
pub fn parse_report_l3_csv(csv: &str, eff_ghz: f64) -> Result<ParsedL3Csv> {
    let mut lines = csv_lines(csv);
    let Some(header) = lines.next() else {
        bail!("report_l3.csv missing header");
    };
    let headers = parse_headers(header, "l3", |key| {
        Some(match key {
            "ccx" | "ccx_id" | "l3" | "socket_ccx" => Column::Identity,
            "0xff0f00000040ff04" => Column::Counter(CounterId::L3Access),
            "0xff0f000000400104" => Column::Counter(CounterId::L3Miss),
            "0xff0f000000400090" => Column::Counter(CounterId::L3Lat),
            "0xff0f000000401f9a" => Column::Counter(CounterId::L3Mtype),
            _ => {
                return CounterId::from_name(key)
                    .filter(|id| id.is_l3())
                    .map(Column::Counter)
            }
        })
    })?;
    if headers.present.is_empty() {
        bail!("L3 CSV missing counters");
    }
    let mut per_ccx = Vec::new();
    let mut seen = BTreeSet::new();
    let mut total = CcxL3Row::default();
    let mut fields = Vec::with_capacity(headers.columns.len());
    for line in lines {
        cells(line, &mut fields)?;
        if fields.len() != headers.columns.len() {
            bail!("invalid L3 CSV row width");
        }
        let mut row = CcxL3Row {
            present: headers.present,
            ..Default::default()
        };
        for (&key, cell) in headers.columns.iter().zip(&fields) {
            let Column::Counter(id) = key else {
                row.ccx_id = parse_id_token(cell, &["ccx "])?;
                continue;
            };
            let value = parse_counter(cell)?;
            match id {
                CounterId::L3Access => row.l3_access = value,
                CounterId::L3Miss => row.l3_miss = value,
                CounterId::L3Lat => row.l3_lat = value,
                CounterId::L3Mtype => row.l3_mtype = value,
                _ => unreachable!("validated L3 header"),
            }
        }
        if !seen.insert(row.ccx_id) {
            bail!("duplicate CCX {}", row.ccx_id);
        }
        if row.has_counter(CounterId::L3Access)
            && row.has_counter(CounterId::L3Miss)
            && row.l3_miss > row.l3_access
        {
            row.present.remove_counter(CounterId::L3Access);
            row.present.remove_counter(CounterId::L3Miss);
        }
        finalize_l3_row(&mut row, eff_ghz);
        if per_ccx.is_empty() {
            total.present = row.present;
        }
        total.add_assign(&row);
        per_ccx.push(row);
    }
    if per_ccx.is_empty() {
        bail!("L3 CSV has no rows");
    }
    for value in [total.l3_access, total.l3_miss, total.l3_lat, total.l3_mtype] {
        checked_raw_count(value)?;
    }
    finalize_l3_row(&mut total, eff_ghz);
    Ok(ParsedL3Csv { per_ccx, total })
}

/// Aggregates a non-empty chronological slice of `(ParsedCoreCsv, interval_sec)` windows
/// by summing raw per-CPU counters over the contiguous suffix matching the newest sample's
/// logical CPU coverage, then re-deriving all core ratios from the summed counts.
pub fn merge_core_samples(
    samples: &[(&ParsedCoreCsv, f64)],
    base_mhz: f64,
) -> Option<(ParsedCoreCsv, f64)> {
    let mut output = ParsedCoreCsv::default();
    let elapsed = merge_core_samples_into(samples, base_mhz, &mut output)?;
    Some((output, elapsed))
}

/// Reuse the output vectors across smoothing passes. On failure the output
/// is scratch only and must not be published.
pub fn merge_core_samples_into(
    samples: &[(&ParsedCoreCsv, f64)],
    base_mhz: f64,
    output: &mut ParsedCoreCsv,
) -> Option<f64> {
    let (latest, latest_sec) = *samples.last()?;
    if !base_mhz.is_finite() || base_mhz <= 0.0 || !latest_sec.is_finite() || latest_sec <= 0.0 {
        return None;
    }
    if samples.len() == 1 {
        output.per_cpu.clone_from(&latest.per_cpu);
        output.ccx_totals.clone_from(&latest.ccx_totals);
        output.total.clone_from(&latest.total);
        return Some(latest_sec);
    }

    let latest_ids: BTreeSet<(usize, usize)> = latest
        .per_cpu
        .iter()
        .map(|r| (r.cpu_id, r.ccx_id))
        .collect();
    let mut start_idx = samples.len() - 1;
    while start_idx > 0 {
        let (prev, prev_sec) = samples[start_idx - 1];
        if !prev_sec.is_finite() || prev_sec <= 0.0 {
            break;
        }
        let same_scope = prev.per_cpu.len() == latest_ids.len()
            && prev
                .per_cpu
                .iter()
                .all(|r| latest_ids.contains(&(r.cpu_id, r.ccx_id)));
        if !same_scope {
            break;
        }
        start_idx -= 1;
    }

    let window = &samples[start_idx..];
    if window.len() == 1 {
        output.per_cpu.clone_from(&latest.per_cpu);
        output.ccx_totals.clone_from(&latest.ccx_totals);
        output.total.clone_from(&latest.total);
        return Some(latest_sec);
    }

    let total_interval_sec: f64 = window.iter().map(|(_, sec)| *sec).sum();
    if !total_interval_sec.is_finite() || total_interval_sec <= 0.0 {
        return None;
    }

    output.per_cpu.clone_from(&latest.per_cpu);
    let per_cpu = &mut output.per_cpu;
    for (sample, _) in &window[..window.len() - 1] {
        for dst in per_cpu.iter_mut() {
            if let Some(src) = sample.per_cpu.iter().find(|r| r.cpu_id == dst.cpu_id) {
                dst.counters.add_assign(&src.counters);
            }
        }
    }
    for row in per_cpu.iter_mut() {
        (row.ipc, row.actual_cpi, row.eff_ghz, row.c0_pct, row.valid) =
            derive_core_metrics(&row.counters, base_mhz, total_interval_sec);
    }

    let mut by_ccx: BTreeMap<usize, Vec<&CoreCsvRow>> = BTreeMap::new();
    for r in per_cpu.iter() {
        by_ccx.entry(r.ccx_id).or_default().push(r);
    }
    output.ccx_totals.clear();
    output.ccx_totals.extend(
        by_ccx
            .into_iter()
            .map(|(id, rows)| aggregate_rows(Some(id), &rows, base_mhz)),
    );
    let all_refs: Vec<&CoreCsvRow> = per_cpu.iter().collect();
    let total = aggregate_rows(None, &all_refs, base_mhz);
    total.counters.validate_raw_counts().ok()?;
    output.total = total;
    Some(total_interval_sec)
}

/// Aggregates a non-empty chronological slice of `ParsedL3Csv` windows by summing raw
/// per-CCX counters over the contiguous suffix matching the newest sample's CCX coverage,
/// then re-deriving hit % and cycle/nanosecond latencies from the summed counts.
pub fn merge_l3_samples(samples: &[&ParsedL3Csv], eff_ghz: f64) -> Option<ParsedL3Csv> {
    let mut output = ParsedL3Csv::default();
    merge_l3_samples_into(samples, eff_ghz, &mut output)?;
    Some(output)
}

/// Reuse the output buffer; callers publish it only on success.
pub fn merge_l3_samples_into(
    samples: &[&ParsedL3Csv],
    eff_ghz: f64,
    output: &mut ParsedL3Csv,
) -> Option<()> {
    let latest = *samples.last()?;
    if samples.len() == 1 {
        output.per_ccx.clone_from(&latest.per_ccx);
        output.total.clone_from(&latest.total);
        for row in &mut output.per_ccx {
            finalize_l3_row(row, eff_ghz);
        }
        finalize_l3_row(&mut output.total, eff_ghz);
        return Some(());
    }

    let latest_ccxs: BTreeSet<usize> = latest.per_ccx.iter().map(|r| r.ccx_id).collect();
    let mut start_idx = samples.len() - 1;
    while start_idx > 0 {
        let prev = samples[start_idx - 1];
        let same_scope = prev.per_ccx.len() == latest_ccxs.len()
            && prev.per_ccx.iter().all(|r| latest_ccxs.contains(&r.ccx_id));
        if !same_scope {
            break;
        }
        start_idx -= 1;
    }

    let window = &samples[start_idx..];
    output.per_ccx.clone_from(&latest.per_ccx);
    let per_ccx = &mut output.per_ccx;
    for sample in &window[..window.len() - 1] {
        for dst in per_ccx.iter_mut() {
            if let Some(src) = sample.per_ccx.iter().find(|r| r.ccx_id == dst.ccx_id) {
                dst.add_assign(src);
            }
        }
    }
    let mut total = CcxL3Row::default();
    for (idx, row) in per_ccx.iter_mut().enumerate() {
        finalize_l3_row(row, eff_ghz);
        if idx == 0 {
            total.present = row.present;
        }
        total.add_assign(row);
    }
    for value in [total.l3_access, total.l3_miss, total.l3_lat, total.l3_mtype] {
        checked_raw_count(value).ok()?;
    }
    finalize_l3_row(&mut total, eff_ghz);
    output.total = total;
    Some(())
}

#[cfg(test)]
mod merge_tests {
    use super::*;

    #[test]
    fn merge_core_and_l3_samples_use_counter_weighted_sums_not_ratio_means() {
        let opts = CsvSampleOptions {
            base_mhz: 4000.0,
            interval_sec: 0.25,
            topology: CcxTopology::zen2_ryzen_3600x(),
            affinity_mask: Some(0b1),
        };
        // Sample 1: 1M inst, 1M aperf (IPC = 1.0), 1M mperf (4.0 GHz), 10k dc_dem_dram (10.0 MPKI)
        let csv1 = "cpu,inst,aperf,mperf,dc_dem_dram\n0,1000000,1000000,1000000,10000\n";
        // Sample 2: 9M inst, 3M aperf (IPC = 3.0), 3M mperf (4.0 GHz), 0 dc_dem_dram (0.0 MPKI)
        let csv2 = "cpu,inst,aperf,mperf,dc_dem_dram\n0,9000000,3000000,3000000,0\n";
        let s1 = parse_report_core_csv(csv1, &opts).unwrap();
        let s2 = parse_report_core_csv(csv2, &opts).unwrap();

        let (merged, total_sec) = merge_core_samples(&[(&s1, 0.25), (&s2, 0.25)], 4000.0).unwrap();
        assert!((total_sec - 0.50).abs() < 1e-12);
        // Weighted IPC = (1M + 9M) / (1M + 3M) = 2.5 (NOT unweighted mean (1.0 + 3.0)/2 = 2.0)
        assert!((merged.total.ipc - 2.5).abs() < 1e-9);
        assert!((merged.total.actual_cpi - 0.4).abs() < 1e-9);
        assert_eq!(merged.total.counters.inst, 10_000_000.0);
        assert_eq!(merged.total.counters.dc_dem_dram, 10_000.0);
        let mut scratch = ParsedCoreCsv::default();
        let inputs = [(&s1, 0.25), (&s2, 0.25)];
        assert_eq!(
            merge_core_samples_into(&inputs, 4000.0, &mut scratch),
            Some(total_sec)
        );
        assert_eq!(scratch, merged);
        let cpu_ptr = scratch.per_cpu.as_ptr();
        let ccx_ptr = scratch.ccx_totals.as_ptr();
        assert_eq!(
            merge_core_samples_into(&inputs, 4000.0, &mut scratch),
            Some(total_sec)
        );
        assert_eq!(scratch, merged);
        assert_eq!(scratch.per_cpu.as_ptr(), cpu_ptr);
        assert_eq!(scratch.ccx_totals.as_ptr(), ccx_ptr);
        assert_eq!(
            merge_core_samples_into(&[(&s2, 0.25)], 4000.0, &mut scratch),
            Some(0.25)
        );
        assert_eq!(scratch, s2);

        // L3 Sample 1: 100 access, 50 miss (50% hit), lat=100, mtype=40 (40 cyc)
        // L3 Sample 2: 900 access, 50 miss (94.44% hit), lat=100, mtype=160 (10 cyc)
        let l3_1 = parse_report_l3_csv(
            "ccx,l3_access,l3_miss,l3_lat,l3_mtype\n0,100,50,100,40\n",
            4.0,
        )
        .unwrap();
        let l3_2 = parse_report_l3_csv(
            "ccx,l3_access,l3_miss,l3_lat,l3_mtype\n0,900,50,100,160\n",
            4.0,
        )
        .unwrap();
        let l3_merged = merge_l3_samples(&[&l3_1, &l3_2], merged.total.eff_ghz).unwrap();
        // Weighted hit = (1000 - 100) / 1000 = 90% (NOT unweighted mean 72.22%)
        assert!((l3_merged.total.l3_hit_pct - 90.0).abs() < 1e-9);
        // Weighted lat = (200 * 16) / 200 = 16.0 cyc -> 4.0 ns @ 4.0 GHz
        assert!((l3_merged.total.lat_cyc - 16.0).abs() < 1e-9);
        assert!((l3_merged.total.lat_ns - 4.0).abs() < 1e-9);
        let mut scratch = ParsedL3Csv::default();
        let inputs = [&l3_1, &l3_2];
        assert_eq!(merge_l3_samples_into(&inputs, 4.0, &mut scratch), Some(()));
        assert_eq!(scratch, l3_merged);
        let ptr = scratch.per_ccx.as_ptr();
        assert_eq!(merge_l3_samples_into(&inputs, 4.0, &mut scratch), Some(()));
        assert_eq!(scratch.per_ccx.as_ptr(), ptr);
        assert_eq!(scratch, l3_merged);
    }
}
