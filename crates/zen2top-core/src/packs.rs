use anyhow::{anyhow, bail};
use serde::{Deserialize, Serialize};

/// Number of programmable Core PMC counters per hardware mux group on AMD Zen 2.
pub const CORE_PMC_SLOTS_PER_GROUP: u8 = 6;

/// AMD CPUID display family for Zen 1 / Zen 2 (`0x17`), where `PMCx043` mask `0x04`
/// (`dc_cross_ccx`) does not exist in silicon and is folded into L3 demand (`0x430243`).
pub const AMD_FAMILY_ZEN2: u32 = 0x17;

const ZEN2_LOCKS_ONLY_EVENTS: [&str; 1] = ["core/locks_serial=(0x430325)"];

/// Always-on fixed MSRs that do not consume programmable Core PMC slots.
pub const FREE_BASE_FIXED_MSRS: [&str; 3] = [
    "core/aperf=(aperf)",
    "core/mperf=(mperf)",
    "core/inst=(irperf)",
];

/// Always-on L3 uncore PMU events that do not consume Core PMC slots.
pub const FREE_BASE_L3_EVENTS: [&str; 4] = [
    "l3/l3_access=(0xFF0F00000040FF04)",
    "l3/l3_miss=(0xFF0F000000400104)",
    "l3/l3_lat=(0xFF0F000000400090)",
    "l3/l3_mtype=(0xFF0F000000401F9A)",
];

/// Atomic AMD Zen 2 Core PMC metric packs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum MetricPack {
    DcDemand,
    DcHwpf,
    L1L2Dc,
    L1L2Ic,
    L2Hwpf,
    Branches,
    ItlbFull,
    DtlbFull,
    CrossCcxLocks,
    OpCacheDecode,
    StlfSplits,
    ExactRetiring,
    PipelineStalls,
    BackendQueues6,
    DirectL2Hits,
}

struct PackDef {
    id: &'static str,
    display_name: &'static str,
    short_name: &'static str,
    events: &'static [&'static str],
}

impl MetricPack {
    const fn definition(self) -> PackDef {
        match self {
            Self::DcDemand => PackDef {
                id: "DcDemand",
                display_name: "D-Cache L3/DRAM Demand",
                short_name: "DC Demand",
                events: &["core/dc_dem_l3=(0x430243)", "core/dc_dem_dram=(0x430843)"],
            },
            Self::DcHwpf => PackDef {
                id: "DcHwpf",
                display_name: "D-Cache L1 HWPF L3/DRAM",
                short_name: "DC HWPF",
                events: &["core/dc_hwpf_l3=(0x43025A)", "core/dc_hwpf_dram=(0x43085A)"],
            },
            Self::L1L2Dc => PackDef {
                id: "L1L2Dc",
                display_name: "L1/L2 D-Cache Hierarchy & L1D Hit",
                short_name: "L1/L2 DC",
                events: &[
                    "core/l1_dc_access=(0x430729)",
                    "core/l1_dc_miss=(0x43C860)",
                    "core/l2_dc_miss=(0x430864)",
                ],
            },
            Self::L1L2Ic => PackDef {
                id: "L1L2Ic",
                display_name: "L1/L2 I-Cache Hierarchy",
                short_name: "L1/L2 IC",
                events: &["core/l1_ic_miss=(0x431060)", "core/l2_ic_miss=(0x430164)"],
            },
            Self::L2Hwpf => PackDef {
                id: "L2Hwpf",
                display_name: "L2 HWPF L3/DRAM",
                short_name: "L2 HWPF",
                events: &["core/l2_pf_l3=(0x431F71)", "core/l2_pf_dram=(0x431F72)"],
            },
            Self::Branches => PackDef {
                id: "Branches",
                display_name: "Branches & Mispredicts",
                short_name: "Branches",
                events: &["core/branches=(0x4300C2)", "core/branch_miss=(0x4300C3)"],
            },
            Self::ItlbFull => PackDef {
                id: "ItlbFull",
                display_name: "iTLB Full",
                short_name: "iTLB",
                events: &[
                    "core/l1_itlb_hit=(0x430794)",
                    "core/l1_itlb_miss_l2_hit=(0x430084)",
                    "core/l2_itlb_miss=(0x430785)",
                ],
            },
            Self::DtlbFull => PackDef {
                id: "DtlbFull",
                display_name: "dTLB Full",
                short_name: "dTLB",
                events: &[
                    "core/l1_dtlb_miss_l2_hit=(0x430F45)",
                    "core/l2_dtlb_miss=(0x43F045)",
                ],
            },
            Self::CrossCcxLocks => PackDef {
                id: "CrossCcxLocks",
                display_name: "Cross-CCX Fills & Serialized Locks",
                short_name: "CCX+Locks",
                events: &[
                    "core/dc_cross_ccx=(0x430443)",
                    "core/locks_serial=(0x430325)",
                ],
            },
            Self::OpCacheDecode => PackDef {
                id: "OpCacheDecode",
                display_name: "Op-Cache vs. Legacy Decode",
                short_name: "Op-Cache",
                events: &["core/dec_uops=(0x4301AA)", "core/oc_uops=(0x4302AA)"],
            },
            Self::StlfSplits => PackDef {
                id: "StlfSplits",
                display_name: "STLF Interlocks & Line Splits",
                short_name: "STLF+Splits",
                events: &[
                    "core/stlf_interlock=(0x430224)",
                    "core/misal_access=(0x430047)",
                ],
            },
            Self::ExactRetiring => PackDef {
                id: "ExactRetiring",
                display_name: "Exact Macro-Op Retiring",
                short_name: "Retiring",
                events: &["core/ret_uops=(0x4300C1)"],
            },
            Self::PipelineStalls => PackDef {
                id: "PipelineStalls",
                display_name: "Pipeline Stall Cycle Proxies",
                short_name: "Pipeline",
                // A9 is queue-empty cycles. AE/AF use CntMask=1 to ensure
                // at most one increment per cycle across their enabled subevents.
                // Matisse-specific PPR 56176 Rev 3.06, as reflected by Linux
                // amdzen2/other.json, defines AF bits 0..6. The earlier
                // Family 17h table differs; do not program AF bit 7.
                // AF/7F and AF/20 were validated on Ryzen 5 3600X using uProf
                // and dependent-load/NOP-window probes (docs/benchmarks).
                events: &[
                    "core/fe_queue_empty=(0x4300A9)",
                    "core/be_stall_ae=(0x0143FFAE)",
                    "core/be_stall_af_all=(0x01437FAF)",
                ],
            },
            Self::BackendQueues6 => PackDef {
                id: "BackendQueues6",
                display_name: "Backend Resource Stall Cycles",
                short_name: "Backend 6Q",
                events: &[
                    "core/be_retire=(0x014320AF)",
                    "core/be_int_agu=(0x01435FAF)",
                    "core/be_load_queue=(0x4302AE)",
                    "core/be_store_queue=(0x4304AE)",
                    "core/be_fp_sched=(0x4340AE)",
                    "core/be_int_prf=(0x014301AE)",
                ],
            },
            Self::DirectL2Hits => PackDef {
                id: "DirectL2Hits",
                display_name: "Direct L2 Hits (D Demand / I Requests)",
                short_name: "L2 Hits",
                events: &["core/l2_dc_hit=(0x430143)", "core/l2_ic_hit=(0x430664)"],
            },
        }
    }
}

impl MetricPack {
    /// All metric packs in canonical order.
    pub const ALL: [MetricPack; 15] = [
        Self::DcDemand,
        Self::DcHwpf,
        Self::L1L2Dc,
        Self::L1L2Ic,
        Self::L2Hwpf,
        Self::Branches,
        Self::ItlbFull,
        Self::DtlbFull,
        Self::CrossCcxLocks,
        Self::OpCacheDecode,
        Self::StlfSplits,
        Self::ExactRetiring,
        Self::PipelineStalls,
        Self::BackendQueues6,
        Self::DirectL2Hits,
    ];

    pub const fn canonical_index(self) -> usize {
        self as usize
    }
    pub const fn id_str(self) -> &'static str {
        self.definition().id
    }
    pub const fn display_name(self) -> &'static str {
        self.definition().display_name
    }
    pub const fn display_name_for_family(self, cpu_family: Option<u32>) -> &'static str {
        if matches!(
            (self, cpu_family),
            (Self::CrossCcxLocks, Some(AMD_FAMILY_ZEN2))
        ) {
            "Serialized Locks (Zen 2)"
        } else {
            self.definition().display_name
        }
    }
    pub const fn short_name(self) -> &'static str {
        self.definition().short_name
    }
    pub const fn slots(self) -> u8 {
        self.events().len() as u8
    }
    pub const fn slots_for_family(self, cpu_family: Option<u32>) -> u8 {
        self.events_for_family(cpu_family).len() as u8
    }
    pub const fn events(self) -> &'static [&'static str] {
        self.definition().events
    }
    pub const fn events_for_family(self, cpu_family: Option<u32>) -> &'static [&'static str] {
        if matches!(
            (self, cpu_family),
            (Self::CrossCcxLocks, Some(AMD_FAMILY_ZEN2))
        ) {
            &ZEN2_LOCKS_ONLY_EVENTS
        } else {
            self.definition().events
        }
    }
    pub fn hex_codes(self) -> Vec<&'static str> {
        self.events()
            .iter()
            .map(|event| event_hex_code(event))
            .collect()
    }

    /// Case-insensitive parser accepting canonical IDs, slugs, and common shorthand names.
    pub fn parse_name(input: &str) -> Option<Self> {
        let normalized = normalize_token(input);
        match normalized.as_str() {
            "branch" => Some(Self::Branches),
            "itlb" => Some(Self::ItlbFull),
            "dtlb" => Some(Self::DtlbFull),
            "ccxlocks" | "ccx" => Some(Self::CrossCcxLocks),
            "opcache" => Some(Self::OpCacheDecode),
            "stlf" => Some(Self::StlfSplits),
            "retiring" => Some(Self::ExactRetiring),
            "pipeline" => Some(Self::PipelineStalls),
            "backend6q" => Some(Self::BackendQueues6),
            _ => Self::ALL
                .into_iter()
                .find(|pack| pack.id_str().eq_ignore_ascii_case(&normalized)),
        }
    }
}

/// The canonical quick presets for `zen2top`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PresetId {
    Rtss,
    KitchenSink,
    Balanced,
    TlbOnly,
    MemCcxLab,
    MicroArch,
    Pipeline,
    Backend6q,
}

struct PresetDef {
    slug: &'static str,
    display_name: &'static str,
    packs: &'static [MetricPack],
}

impl PresetId {
    const fn definition(self) -> PresetDef {
        use MetricPack::*;
        match self {
            Self::Rtss => PresetDef {
                slug: "rtss",
                display_name: "RTSS Overlay",
                packs: &[
                    DcDemand,
                    DcHwpf,
                    L1L2Dc,
                    L1L2Ic,
                    L2Hwpf,
                    Branches,
                    ItlbFull,
                    DtlbFull,
                    OpCacheDecode,
                    ExactRetiring,
                    PipelineStalls,
                    BackendQueues6,
                    DirectL2Hits,
                ],
            },
            Self::KitchenSink => PresetDef {
                slug: "kitchen-sink",
                display_name: "Kitchen Sink",
                packs: &MetricPack::ALL,
            },
            Self::Balanced => PresetDef {
                slug: "balanced",
                display_name: "Balanced Daily",
                packs: &[DcDemand, L1L2Dc, L1L2Ic, Branches, DtlbFull, CrossCcxLocks],
            },
            Self::TlbOnly => PresetDef {
                slug: "tlb-only",
                display_name: "TLB-Only",
                packs: &[ItlbFull, DtlbFull, ExactRetiring],
            },
            Self::MemCcxLab => PresetDef {
                slug: "mem-ccx-lab",
                display_name: "Mem + CCX Lab",
                packs: &[DcDemand, DtlbFull, CrossCcxLocks],
            },
            Self::MicroArch => PresetDef {
                slug: "micro-arch",
                display_name: "Micro-Arch",
                packs: &[CrossCcxLocks, OpCacheDecode, StlfSplits],
            },
            Self::Pipeline => PresetDef {
                slug: "pipeline",
                display_name: "Pipeline",
                packs: &[OpCacheDecode, ExactRetiring, PipelineStalls],
            },
            Self::Backend6q => PresetDef {
                slug: "backend-6q",
                display_name: "Backend 6Q",
                packs: &[BackendQueues6],
            },
        }
    }
}

impl PresetId {
    pub const ALL: [PresetId; 8] = [
        Self::Rtss,
        Self::KitchenSink,
        Self::Balanced,
        Self::TlbOnly,
        Self::MemCcxLab,
        Self::MicroArch,
        Self::Pipeline,
        Self::Backend6q,
    ];
    pub const fn slug(self) -> &'static str {
        self.definition().slug
    }
    pub const fn display_name(self) -> &'static str {
        self.definition().display_name
    }
    pub const fn packs(self) -> &'static [MetricPack] {
        self.definition().packs
    }
    pub fn core_pmc_slots(self) -> u8 {
        self.plan().core_slots
    }
    pub fn mux_groups(self) -> u8 {
        self.plan().mux_groups
    }
    pub fn plan(self) -> PackPlan {
        pack_core_pmcs(self.packs()).expect("canonical preset contains a nonempty selection")
    }
}

/// Resolve a canonical preset slug or legacy alias into a `PresetId`.
pub fn resolve_preset(name: &str) -> Option<PresetId> {
    let name = name.trim().to_ascii_lowercase();
    let canonical = match name.as_str() {
        "all" => "kitchen-sink",
        "daily" => "balanced",
        "tlb" => "tlb-only",
        "mem-ccx" => "mem-ccx-lab",
        "uarch" => "micro-arch",
        _ => &name,
    };
    PresetId::ALL
        .into_iter()
        .find(|preset| preset.slug() == canonical)
}

/// Parse a comma-separated list of pack names into a deduplicated, canonically ordered `Vec<MetricPack>`.
pub fn resolve_packs_csv(csv: &str) -> anyhow::Result<Vec<MetricPack>> {
    let trimmed = csv.trim();
    if trimmed.is_empty() {
        bail!("pack list cannot be empty");
    }
    let mut selected = Vec::new();
    for raw in trimmed.split(',') {
        let token = raw.trim();
        if token.is_empty() {
            bail!("empty pack name in CSV list: '{csv}'");
        }
        let pack = MetricPack::parse_name(token)
            .ok_or_else(|| anyhow!("unknown metric pack: '{token}'"))?;
        selected.push(pack);
    }
    Ok(canonical_selection(&selected))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackedEvent {
    pub pack: MetricPack,
    pub metric: String,
    pub hex_code: String,
    pub auto_padded: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackBin {
    pub group: u8,
    pub used: u8,
    pub capacity: u8,
    pub auto_padded: bool,
    pub packs: Vec<MetricPack>,
    pub events: Vec<PackedEvent>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PackPlan {
    pub selected_packs: Vec<MetricPack>,
    pub effective_packs: Vec<MetricPack>,
    pub auto_padded_retiring: bool,
    pub requested_slots: u8,
    pub core_slots: u8,
    pub capacity_slots: u8,
    pub mux_groups: u8,
    pub duty_cycle_pct: f64,
    pub bins: Vec<PackBin>,
    pub core_events: Vec<String>,
    pub fixed_msrs: Vec<String>,
    pub l3_events: Vec<String>,
    pub metric_string: String,
    pub preset_slug: Option<String>,
    #[serde(default)]
    pub cpu_family: Option<u32>,
}

impl PackPlan {
    /// Returns `true` if `pack` is active in this plan (either explicitly selected or auto-padded).
    pub fn has(&self, pack: MetricPack) -> bool {
        self.effective_packs.contains(&pack)
    }
}

fn normalize_token(input: &str) -> String {
    input
        .trim()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn canonical_selection(selected: &[MetricPack]) -> Vec<MetricPack> {
    MetricPack::ALL
        .into_iter()
        .filter(|pack| selected.contains(pack))
        .collect()
}

fn event_hex_code(event: &str) -> &str {
    event
        .split_once("=(")
        .and_then(|(_, code)| code.strip_suffix(')'))
        .expect("canonical Core PMC event has an encoded hex code")
}

fn push_pack_to_bin(
    bin: &mut PackBin,
    pack: MetricPack,
    cpu_family: Option<u32>,
    auto_padded: bool,
) {
    bin.used += pack.slots_for_family(cpu_family);
    bin.auto_padded |= auto_padded;
    bin.packs.push(pack);
    for &metric in pack.events_for_family(cpu_family) {
        bin.events.push(PackedEvent {
            pack,
            metric: metric.to_string(),
            hex_code: event_hex_code(metric).to_string(),
            auto_padded,
        });
    }
}

/// Pack a non-empty set of `MetricPack`s into 6-slot Core PMC mux groups using First-Fit Decreasing.
pub fn pack_core_pmcs(selected: &[MetricPack]) -> anyhow::Result<PackPlan> {
    pack_core_pmcs_for_family(selected, None)
}

/// Pack a non-empty set of `MetricPack`s into 6-slot Core PMC mux groups, omitting
/// silicon-absent events for the given AMD CPUID `cpu_family` (e.g. `0x430443` on Family `0x17`).
pub fn pack_core_pmcs_for_family(
    selected: &[MetricPack],
    cpu_family: Option<u32>,
) -> anyhow::Result<PackPlan> {
    let selected_packs = canonical_selection(selected);
    if selected_packs.is_empty() {
        bail!("cannot build Core PMC pack plan from an empty pack selection");
    }

    let requested_slots: u8 = selected_packs
        .iter()
        .map(|p| p.slots_for_family(cpu_family))
        .sum();
    // Keep the dispatched and retired operation counters together. When
    // selected, all three pipeline packs occupy exactly one six-PMC group.
    // Treat that combination as one FFD item without changing pack identities.
    let coupled_ops = selected_packs.contains(&MetricPack::OpCacheDecode)
        && selected_packs.contains(&MetricPack::PipelineStalls);
    let coupled_l2 = selected_packs.contains(&MetricPack::DirectL2Hits);
    let mut ffd_order: Vec<Vec<MetricPack>> = Vec::new();
    let mut coupled = Vec::new();
    let mut l2_group = Vec::new();
    for &pack in &selected_packs {
        if coupled_ops
            && matches!(
                pack,
                MetricPack::OpCacheDecode | MetricPack::ExactRetiring | MetricPack::PipelineStalls
            )
        {
            coupled.push(pack);
        } else if coupled_l2
            && matches!(
                pack,
                MetricPack::DcDemand | MetricPack::L1L2Ic | MetricPack::DirectL2Hits
            )
        {
            l2_group.push(pack);
        } else {
            ffd_order.push(vec![pack]);
        }
    }
    if !coupled.is_empty() {
        ffd_order.push(coupled);
    }
    if !l2_group.is_empty() {
        ffd_order.push(l2_group);
    }
    let group_slots =
        |group: &[MetricPack]| -> u8 { group.iter().map(|p| p.slots_for_family(cpu_family)).sum() };
    ffd_order.sort_by(|a, b| {
        group_slots(b)
            .cmp(&group_slots(a))
            .then_with(|| a[0].canonical_index().cmp(&b[0].canonical_index()))
    });

    let mut bins: Vec<PackBin> = Vec::new();
    for group in ffd_order {
        let slots = group_slots(&group);
        if let Some(bin) = bins
            .iter_mut()
            .find(|b| b.used + slots <= CORE_PMC_SLOTS_PER_GROUP)
        {
            for pack in group {
                push_pack_to_bin(bin, pack, cpu_family, false);
            }
        } else {
            let mut bin = PackBin {
                group: (bins.len() + 1) as u8,
                used: 0,
                capacity: CORE_PMC_SLOTS_PER_GROUP,
                auto_padded: false,
                packs: Vec::new(),
                events: Vec::new(),
            };
            for pack in group {
                push_pack_to_bin(&mut bin, pack, cpu_family, false);
            }
            bins.push(bin);
        }
    }

    let mut auto_padded_retiring = false;
    if bins.len() > 1 && !selected_packs.contains(&MetricPack::ExactRetiring) {
        let last_idx = bins.len() - 1;
        for bin in &mut bins[..last_idx] {
            if bin.used == CORE_PMC_SLOTS_PER_GROUP - 1
                && (!coupled_ops || bin.packs.contains(&MetricPack::OpCacheDecode))
            {
                push_pack_to_bin(bin, MetricPack::ExactRetiring, cpu_family, true);
                auto_padded_retiring = true;
                break;
            }
        }
    }

    let mut effective_packs = selected_packs.clone();
    if auto_padded_retiring {
        effective_packs.push(MetricPack::ExactRetiring);
        effective_packs = canonical_selection(&effective_packs);
    }
    let core_slots: u8 = bins.iter().map(|b| b.used).sum();
    let mux_groups = bins.len() as u8;
    let capacity_slots = mux_groups * CORE_PMC_SLOTS_PER_GROUP;
    let duty_cycle_pct = 100.0 / f64::from(mux_groups);
    let core_events: Vec<String> = bins
        .iter()
        .flat_map(|b| b.events.iter().map(|e| e.metric.clone()))
        .collect();
    let fixed_msrs: Vec<String> = FREE_BASE_FIXED_MSRS
        .iter()
        .map(|&s| s.to_string())
        .collect();
    let l3_events: Vec<String> = FREE_BASE_L3_EVENTS.iter().map(|&s| s.to_string()).collect();
    let metric_string = fixed_msrs
        .iter()
        .chain(&core_events)
        .chain(&l3_events)
        .cloned()
        .collect::<Vec<_>>()
        .join(",");
    let preset_slug = PresetId::ALL
        .into_iter()
        .find(|p| p.packs() == selected_packs.as_slice())
        .map(|p| p.slug().to_string());

    Ok(PackPlan {
        selected_packs,
        effective_packs,
        auto_padded_retiring,
        requested_slots,
        core_slots,
        capacity_slots,
        mux_groups,
        duty_cycle_pct,
        bins,
        core_events,
        fixed_msrs,
        l3_events,
        metric_string,
        preset_slug,
        cpu_family,
    })
}
