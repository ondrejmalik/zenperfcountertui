use crate::diagnostics::{
    estimate_amdahl_gain, ActionScope, Confidence, DiagnosticInput, EstGain, Finding, HealthyCheck,
    RuleSignals, Severity, StallKind,
};
use crate::packs::MetricPack::{
    Branches, CrossCcxLocks, DcDemand, DcHwpf, DtlbFull, ItlbFull, L1L2Ic, L2Hwpf, OpCacheDecode,
    StlfSplits,
};
use ActionScope::{CodeBuild, CodeOs, HwBios, OsHw, OsTui};
use Confidence::{High, Med};
use Severity::{Hi, Info, Lo, Md};
use StallKind::{Flush, Mlp};
struct Spec {
    id: &'static str,
    category: &'static str,
    scope: ActionScope,
    confidence: Confidence,
    tab: u8,
    title: &'static str,
    why: &'static str,
    action: &'static str,
    cascade: &'static str,
}

const OC_WHY: &str =
    "A high legacy-decode share is consistent with OpCache misses or bypass; hot-code attribution requires profiling.";
const OC_ACT: &str = "Reduce loop unrolling/inlining bloat and align hot loop entries to 32/64-byte boundaries (PGO/BOLT).";
const OC_CAS: &str =
    "Legacy decode limits frontend uop supply and increases branch recovery latency.";
const LP_CAS: &str =
    "Falls back to 4 KiB pages, increasing L2 iTLB/dTLB walks and page-table traffic.";
const NO_PRIV: &str = "No SeLockMemoryPrivilege";

const LARGE_PRIV: Spec = Spec {
    id: "pmu.large_page_failure_root_cause",
    category: "TLB Translation",
    scope: OsTui,
    confidence: High,
    tab: 3,
    title: "Large-page backing unavailable: Missing SeLockMemoryPrivilege",
    why: "Requested 2 MiB backing was not observed and the token lacks Lock Pages in Memory; inspect the actual allocation error.",
    action: "Open secpol.msc -> Local Policies -> User Rights Assignment -> Lock Pages in Memory, add your account, and sign out/in.",
    cascade: LP_CAS,
};

const LARGE_FRAG: Spec = Spec {
    id: "pmu.large_page_failure_root_cause",
    category: "TLB Translation",
    scope: OsTui,
    confidence: High,
    tab: 3,
    title: "Large-page allocation failed despite granted privilege",
    why: "SeLockMemoryPrivilege is granted; fragmentation is one possible cause, but the allocation error is not known.",
    action: "Inspect allocation errors and available RAM before retrying.",
    cascade: LP_CAS,
};

const PE_ITLB: Spec = Spec {
    id: "pmu.pe_itlb_4k_modules",
    category: "TLB Translation",
    scope: OsTui,
    confidence: High,
    tab: 3,
    title: "4 KiB PE modules driving instruction TLB walks",
    why: "Candidate 4 KiB modules coexist with elevated iTLB misses; sampled attribution is unavailable.",
    action: "Enable IFEO UseLargePages (Tab 3) for hot candidate DLLs and relaunch the target.",
    cascade: "Frontend stalls on instruction fetch translation before decode can issue uops.",
};

const MI_SPILL: Spec = Spec {
    id: "pmu.mimalloc_spillover",
    category: "TLB Translation",
    scope: OsTui,
    confidence: High,
    tab: 4,
    title: "Mimalloc huge-page pool exhausted or spilling to 4 KiB OS arenas",
    why: "Observed OS arenas or low free huge-page headroom suggest possible reserve pressure; allocator attribution requires direct arena evidence.",
    action: "Increase MIMALLOC_RESERVE_HUGE_OS_PAGES to cover peak working set and relaunch.",
    cascade:
        "4 KiB heap pages fragment dTLB entries and increase page-walk latency on random loads.",
};

const CRT_DTLB: Spec = Spec {
    id: "pmu.crt_heap_dtlb",
    category: "TLB Translation",
    scope: OsTui,
    confidence: High,
    tab: 4,
    title: "Elevated L2 dTLB walks with a large 4 KiB working set",
    why: "A large working set and elevated L2 dTLB misses coexist; heap allocator attribution is unverified.",
    action: "Back the heap with 2 MiB large pages (e.g., mimalloc huge OS pages on Tab 4).",
    cascade: "Page walks serialize behind L2/L3 cache lookups and inflate effective load latency.",
};

const SMT: Spec = Spec {
    id: "pmu.smt_hot_contention",
    category: "SMT Contention",
    scope: OsTui,
    confidence: High,
    tab: 6,
    title: "Hot SMT sibling contention while spare physical cores sit idle",
    why: "Active threads share a physical Zen 2 core via SMT while idle physical cores exist.",
    action: "Pin hot threads to separate identified physical cores on Tab 6.",
    cascade:
        "SMT siblings split L1 caches, ROB entries, and execution ports, hurting tail latency.",
};

const CCX_SPREAD: Spec = Spec {
    id: "pmu.cross_ccx_spread",
    category: "L3 / Cross-CCX",
    scope: OsTui,
    confidence: High,
    tab: 6,
    title: "Active threads spread across both Zen 2 CCXs despite fitting in one",
    why: "Zen 2 splits L3 into two 16 MiB CCX slices; cross-CCX sharing traverses Infinity Fabric.",
    action: "Pin target process affinity to a single CCX so active threads share one L3 cache.",
    cascade: "Cross-CCX probes add ~90-cycle transfers and reduce effective L3 hit rate.",
};

const DRAM_Q: Spec = Spec {
    id: "pmu.dram_queueing_inflation",
    category: "Memory Bandwidth",
    scope: HwBios,
    confidence: High,
    tab: 2,
    title: "DRAM latency inflated by memory controller queueing",
    why: "Elevated measured L3-miss latency and DRAM traffic suggest possible queueing; latency attribution depends on the workload and calibration.",
    action: "Verify dual-channel 1:1 FCLK:MCLK, tighten DDR4 subtimings (tRFC/tFAW/tRRDS), or reduce background bandwidth.",
    cascade: "Queueing delays stretch every demand miss and starve the Zen 2 ROB of ready uops.",
};

const DEM_DRAM: Spec = Spec {
    id: "pmu.demand_dram_pointer_chase",
    category: "Memory Latency",
    scope: CodeBuild,
    confidence: High,
    tab: 2,
    title: "Demand-dominated DRAM misses (possible irregular access)",
    why: "Demand misses dominate measured DRAM traffic; the access pattern requires profiling to identify.",
    action: "Refactor hot structures to contiguous SoA/flat arrays, shrink node size, or add software prefetching.",
    cascade: "Dependent demand loads serialize on full DRAM latency and cap instruction-level parallelism.",
};

const BRANCH: Spec = Spec {
    id: "pmu.branch_mispredict_bound",
    category: "Branch Prediction",
    scope: CodeBuild,
    confidence: High,
    tab: 1,
    title: "High branch misprediction rate flushing the pipeline",
    why: "Unpredictable branches trigger ~17-cycle Zen 2 pipeline flushes and discard speculative work.",
    action: "Use branchless CMOV/SIMD selection, sort data before branching, or apply Profile-Guided Optimization (PGO).",
    cascade: "Frequent flushes waste frontend decode bandwidth and drain the reorder buffer.",
};

const ICACHE: Spec = Spec {
    id: "pmu.icache_capacity_pressure",
    category: "Frontend Code",
    scope: CodeBuild,
    confidence: High,
    tab: 2,
    title: "Instruction cache capacity pressure starving frontend fetch",
    why: "Hot code footprint exceeds L1i (32 KiB) and spills into L2/L3 instruction fetches (PMCx064 includes L1i hardware prefetches and speculative wrong-path fetches, so modeled I-cache CPI is an upper-bound fetch-pressure estimate rather than pure blocking stalls).",
    action: "Apply PGO/LLVM-BOLT hot-cold code splitting, trim excessive inlining, and mark cold error paths #[cold].",
    cascade: "Frontend fetch pressure waiting for instruction lines can starve decode and execution units.",
};

const CLOCK: Spec = Spec {
    id: "pmu.clock_throttling",
    category: "Clock / Power",
    scope: OsHw,
    confidence: High,
    tab: 1,
    title: "Effective CPU frequency below configured base under active load",
    why: "Measured effective frequency is below configured base despite active C0; the reason requires thermal and power evidence.",
    action: "Check CPU thermals, VRM/PPT limits, and Windows Power Plan maximum processor state.",
    cascade:
        "Lower clock frequency scales down instruction throughput linearly even at constant IPC.",
};

const MUX_DIFF: Spec = Spec {
    id: "pmu.hygiene_mux_mismatch",
    category: "Measurement Hygiene",
    scope: OsTui,
    confidence: High,
    tab: 1,
    title: "MUX DIFF: Baseline and live PMU mux group counts differ",
    why: "Comparing runs with different PMU multiplexing ratios introduces counter scaling bias.",
    action: "Match the active metric pack preset to the baseline before interpreting A/B deltas.",
    cascade: "Mismatched mux windows can fabricate or hide small CPI and MPKI shifts.",
};

const MUX_NOISE: Spec = Spec {
    id: "pmu.hygiene_small_delta_mux",
    category: "Measurement Hygiene",
    scope: OsTui,
    confidence: High,
    tab: 1,
    title: "Small A/B metric deltas within PMU multiplexing noise floor",
    why: "Sub-3% differences can be masked by time-sliced counter multiplexing error.",
    action: "Switch to a 0-mux (1 group) preset to verify small A/B optimizations cleanly.",
    cascade: "Noisy A/B deltas risk chasing measurement jitter instead of real wins.",
};

const CCX_BOUNCE: Spec = Spec {
    id: "uarch.cross_ccx_cache_bouncing",
    category: "Micro-Arch",
    scope: CodeOs,
    confidence: Med,
    tab: 1,
    title: "Cross-CCX cache-line bouncing across Infinity Fabric",
    why: "Cross-CCX fills are elevated; false sharing and shared atomics are possible causes that require attribution.",
    action: "Pad contended atomics to 64-byte cache lines or pin communicating threads to one CCX.",
    cascade: "Coherency probes stall loads/stores and consume Infinity Fabric bandwidth.",
};

const LOCKS: Spec = Spec {
    id: "uarch.serialized_lock_contention",
    category: "Micro-Arch",
    scope: CodeBuild,
    confidence: High,
    tab: 1,
    title: "Serialized atomic/lock instructions throttling execution",
    why: "Frequent LOCK-prefixed atomics drain the store buffer and serialize memory ordering.",
    action: "Batch atomic updates into thread-local accumulators, shard locks, or use read-mostly fast paths.",
    cascade: "Serialized memory fences stall out-of-order retirement and amplify contention.",
};

const OC_MASKED: Spec = Spec {
    id: "uarch.opcache_thrashing_masked",
    category: "Frontend Code",
    scope: CodeBuild,
    confidence: High,
    tab: 2,
    title: "High legacy decode share alongside possible DRAM stalls",
    why: OC_WHY,
    action: OC_ACT,
    cascade: OC_CAS,
};

const OC_THRASH: Spec = Spec {
    id: "uarch.opcache_thrashing",
    category: "Frontend Code",
    scope: CodeBuild,
    confidence: High,
    tab: 1,
    title: "High legacy x86 decode share (possible OpCache pressure)",
    why: OC_WHY,
    action: OC_ACT,
    cascade: OC_CAS,
};

const STLF: Spec = Spec {
    id: "uarch.stlf_interlocks",
    category: "Micro-Arch",
    scope: CodeBuild,
    confidence: High,
    tab: 1,
    title: "Store-to-Load Forwarding (STLF) interlocks stalling loads",
    why: "Loads partially overlap recent stores and must wait for the store to commit to L1d.",
    action: "Match load/store widths and alignments (avoid partial-register or byte-then-qword aliasing).",
    cascade: "Failed forwarding replays the load through L1d and blocks dependent instructions.",
};

const SPLITS: Spec = Spec {
    id: "uarch.cache_line_splits",
    category: "Micro-Arch",
    scope: CodeBuild,
    confidence: High,
    tab: 1,
    title: "Misaligned 64-byte cache-line splits consuming L1d ports",
    why: "Memory accesses straddle 64-byte cache-line boundaries, issuing two L1d ops per instruction.",
    action: "Align hot structs and SIMD buffers to 32/64 bytes (#[repr(align(64))]).",
    cascade: "Split accesses double L1d port pressure and increase load-store queue occupancy.",
};

struct RuleContext<'a> {
    input: &'a DiagnosticInput,
    findings: &'a mut Vec<Finding>,
}

type Obs<'a> = &'a [(&'static str, String)];

/// Queue-empty cycles are evidence of an empty frontend queue, not of which
/// instruction-side event caused it. Preserve legacy behavior without A9.
fn qualify_frontend_pressure(
    input: &DiagnosticInput,
    finding: &mut Finding,
    pressure_title: &str,
    supported_title: &str,
) {
    if !input.has_pack(crate::packs::MetricPack::PipelineStalls) {
        return;
    }
    let cpi = input.frontend_queue_empty_cpi();
    let evidence = if let Some(cpi) = cpi {
        let pct = input.pipeline_stalls.frontend_pct.expect("validated A9");
        finding
            .observed_metrics
            .push(("A9 queue empty".into(), format!("{pct:.1}%")));
        format!("A9 queue empty {pct:.1}% ({cpi:.3} cycles/inst)")
    } else {
        "A9 queue-empty evidence unavailable".into()
    };
    if input.frontend_bound_supported() {
        finding.title = supported_title.into();
        finding.cascade = format!(
            "{evidence}; queue-empty cycles coexist with the observed pressure, but A9 does not identify its cause."
        );
    } else {
        finding.title = pressure_title.into();
        finding.severity = Info;
        finding.confidence = Med;
        finding.impact = 0.0;
        finding.est_gain = EstGain::Qualitative {
            label: "Pressure investigation".into(),
            detail: "No demonstrated frontend throughput loss attributable to this source.".into(),
        };
        finding.cascade = format!(
            "{evidence}; insufficient evidence for the existing 0.20 CPI frontend verdict floor. Fetch/decode pressure need not limit execution."
        );
    }
}

impl RuleContext<'_> {
    fn emit(
        &mut self,
        spec: &Spec,
        severity: Severity,
        impact: f64,
        key_metric: String,
        est_gain: EstGain,
        observed: Obs<'_>,
    ) -> &mut Finding {
        self.findings.push(Finding {
            rule_id: spec.id.into(),
            category: spec.category.into(),
            severity,
            scope: spec.scope,
            confidence: spec.confidence,
            impact,
            jump_tab: spec.tab,
            title: spec.title.into(),
            key_metric,
            est_gain,
            why: spec.why.into(),
            action: spec.action.into(),
            cascade: spec.cascade.into(),
            observed_metrics: observed
                .iter()
                .map(|(x, y)| ((*x).into(), y.clone()))
                .collect(),
            ..Finding::default()
        });
        self.findings.last_mut().expect("pushed")
    }
    fn annotate_partial(&self, mut gain: EstGain) -> EstGain {
        if self.input.modeled_cpi_partial {
            if let EstGain::Numeric { detail, .. } = &mut gain {
                *detail = detail.replace("% visible overlap)", "% visible overlap, partial stack)");
            }
        }
        gain
    }

    fn am(
        &self,
        metric: &str,
        tier_cpi: f64,
        reduction: f64,
        kind: StallKind,
        assumption: &str,
    ) -> EstGain {
        if self
            .input
            .has_metrics(&["actual_cpi", "modeled_cpi", metric])
            && (0.25..10.0).contains(&self.input.actual_cpi)
            && self.input.modeled_cpi > 0.0
        {
            self.annotate_partial(estimate_amdahl_gain(
                self.input.actual_cpi,
                self.input.modeled_cpi,
                tier_cpi,
                reduction,
                kind,
                assumption,
            ))
        } else {
            self.q(
                "Gain unavailable",
                "Insufficient observed actual CPI, total modeled CPI, or tier evidence for a numeric estimate.",
            )
        }
    }

    fn metric_text(&self, metric: &str, value: f64) -> String {
        if self.input.has_metric(metric) {
            format!("{value:.2}")
        } else {
            "unavailable".into()
        }
    }

    fn tier_impact(&self, metric: &str, value: f64, floor: f64) -> f64 {
        if self.input.has_metric(metric) {
            value.max(floor)
        } else {
            floor
        }
    }

    fn opt(
        &self,
        source_metric: &str,
        tier_cpi: f64,
        reduction: f64,
        assumption: &str,
        label: &str,
        detail: &str,
    ) -> EstGain {
        if self
            .input
            .has_metrics(&["actual_cpi", "modeled_cpi", source_metric])
            && (0.25..10.0).contains(&self.input.actual_cpi)
            && self.input.modeled_cpi > 0.0
            && tier_cpi.is_finite()
            && tier_cpi > 0.0
        {
            self.annotate_partial(estimate_amdahl_gain(
                self.input.actual_cpi,
                self.input.modeled_cpi,
                tier_cpi,
                reduction,
                Mlp,
                assumption,
            ))
        } else {
            self.q(label, detail)
        }
    }
    fn q(&self, l: &str, d: &str) -> EstGain {
        EstGain::Qualitative {
            label: l.into(),
            detail: d.into(),
        }
    }
}

/// Evaluate all PMU Core/Cache/TLB and active Micro-Arch pack rules.
pub fn evaluate(
    input: &DiagnosticInput,
    findings: &mut Vec<Finding>,
    _: &mut Vec<HealthyCheck>,
    _: &mut RuleSignals,
) {
    if input.no_pmu {
        return;
    }
    let mut cx = RuleContext { input, findings };
    eval_tlb(&mut cx);
    eval_topo(&mut cx);
    eval_mem_clk(&mut cx);
    eval_uarch(&mut cx);
}

fn eval_tlb(cx: &mut RuleContext<'_>) {
    let (i, t) = (cx.input, &cx.input.tier_cpi);
    if !i.target_present {
        return;
    }
    let silent_fail_observed = i.has_metric("silent_ifeo_fail_dlls");
    let ifeo_enabled = i.has_metric("ifeo_enabled") && i.ifeo_enabled;
    let sil = silent_fail_observed && ifeo_enabled && !i.silent_ifeo_fail_dlls.is_empty();
    if i.has_metrics(&[
        "has_lock_memory_privilege",
        "target_huge_mib",
        "requested_huge_mib",
    ]) && (sil || (i.requested_huge_mib > 0.0 && i.target_huge_mib <= 0.0))
    {
        let (ok, req) = (i.has_lock_memory_privilege, i.requested_huge_mib);
        let r = if ok { LARGE_FRAG } else { LARGE_PRIV };
        let k = if ok {
            format!("{req:.0}M req, 0")
        } else {
            NO_PRIV.into()
        };
        let f = cx.emit(
            &r,
            Hi,
            0.25,
            k,
            EstGain::Qualitative {
                label: ("2 MiB page backing").into(),
                detail: ("Restores 2 MiB TLB coverage.").into(),
            },
            &[
                ("Priv", if ok { "granted" } else { "missing" }.into()),
                (
                    "Fail",
                    if silent_fail_observed {
                        i.silent_ifeo_fail_dlls.len().to_string()
                    } else {
                        "unavailable".into()
                    },
                ),
                ("Huge", format!("{:.0}/{req:.0}M", i.target_huge_mib)),
            ],
        );
        if !sil {
            f.jump_tab = 4;
        }
    }
    let itlb = i.l2_itlb_mpki >= 0.35 || i.l1_itlb_miss_pct >= 1.5;
    if i.has_metrics(&[
        "l2_itlb_mpki",
        "l1_itlb_miss_pct",
        "ifeo_enabled",
        "cand_4k_dlls",
    ]) && itlb
        && i.has_pack(ItlbFull)
        && !i.ifeo_enabled
        && !i.cand_4k_dlls.is_empty()
    {
        let (n, l2, l1) = (i.cand_4k_dlls.len(), i.l2_itlb_mpki, i.l1_itlb_miss_pct);
        let f = cx.emit(
            &PE_ITLB,
            if l2 >= 0.70 { Hi } else { Md },
            cx.tier_impact("tier_cpi.l2_itlb", t.l2_itlb, 0.10),
            format!("L2 {l2:.2} | L1 {l1:.1}%"),
            cx.am(
                "tier_cpi.l2_itlb",
                t.l2_itlb,
                0.85,
                Flush,
                "85% L2 iTLB cut",
            ),
            &[
                ("L2", format!("{l2:.2}")),
                ("L1%", format!("{l1:.1}")),
                ("4K", n.to_string()),
            ],
        );
        f.why = format!(
            "{n} candidate 4 KiB DLLs coexist with elevated iTLB misses; causality is unverified."
        );
        qualify_frontend_pressure(
            i,
            f,
            "Instruction TLB pressure alongside candidate 4 KiB PE modules",
            "Instruction TLB pressure alongside frontend queue starvation",
        );
    }
    let hp = i.mimalloc_huge_free_pct.filter(|p| super::valid_pct(*p));
    let arenas_known = i.has_metric("mimalloc_os_arenas");
    let spilling = arenas_known && i.mimalloc_os_arenas > 0;
    if spilling || hp.is_some_and(|p| p < 10.0) {
        let g = if i.has_pack(DtlbFull) {
            cx.am("tier_cpi.l2_dtlb", t.l2_dtlb, 0.80, Mlp, "80% L2 dTLB cut")
        } else {
            cx.q("dTLB / faults", "Eliminates 4 KiB OS arena spillover.")
        };
        let fr = hp.map_or_else(|| "unavailable".into(), |p| format!("{p:.1}%"));
        let arenas = if arenas_known {
            i.mimalloc_os_arenas.to_string()
        } else {
            "unavailable".into()
        };
        cx.emit(
            &MI_SPILL,
            if spilling { Hi } else { Md },
            cx.tier_impact("tier_cpi.l2_dtlb", t.l2_dtlb, 0.12),
            format!("OS={arenas} | free={fr}"),
            g,
            &[
                ("OS", arenas),
                ("Free%", fr),
                ("dTLB", cx.metric_text("l2_dtlb_mpki", i.l2_dtlb_mpki)),
            ],
        );
        return;
    }
    let crt = i.has_pack(DtlbFull)
        && hp.is_none()
        && i.has_metrics(&["target_huge_mib", "target_ws_mib", "l2_dtlb_mpki"])
        && i.target_huge_mib <= 0.0;
    if crt && i.l2_dtlb_mpki >= 0.50 && i.target_ws_mib >= 512.0 {
        let (d, w, h) = (i.l2_dtlb_mpki, i.target_ws_mib, i.target_huge_mib);
        cx.emit(
            &CRT_DTLB,
            if d >= 1.0 { Hi } else { Md },
            cx.tier_impact("tier_cpi.l2_dtlb", t.l2_dtlb, 0.10),
            format!("dTLB {d:.2} | WS {w:.0}M"),
            cx.am("tier_cpi.l2_dtlb", t.l2_dtlb, 0.80, Mlp, "80% L2 dTLB cut"),
            &[
                ("dTLB", format!("{d:.2}")),
                ("WS", format!("{w:.0}")),
                ("Huge", format!("{h:.0}")),
            ],
        );
    }
}

fn eval_topo(cx: &mut RuleContext<'_>) {
    let input = cx.input;
    if !input.complete_topology() {
        return;
    }
    let mut physical = std::collections::BTreeMap::<(u32, u32), Vec<f64>>::new();
    let mut ccx = std::collections::BTreeMap::<u32, (usize, usize)>::new();
    for cpu in &input.cpu_topology {
        physical
            .entry((cpu.ccx, cpu.physical_core))
            .or_default()
            .push(cpu.c0_pct);
        let counts = ccx.entry(cpu.ccx).or_default();
        counts.0 += usize::from(cpu.c0_pct >= 15.0);
        counts.1 += 1;
    }
    let hot = physical
        .values()
        .filter(|siblings| {
            siblings.len() == 2
                && siblings.iter().copied().fold(0.0, f64::max) >= 70.0
                && siblings.iter().copied().fold(100.0, f64::min) >= 15.0
        })
        .count();
    let spare = physical
        .values()
        .filter(|siblings| siblings.len() == 2 && siblings.iter().all(|c0| *c0 < 20.0))
        .count();
    // A spare core already rules out saturation.
    if hot > 0 && spare > 0 {
        cx.emit(
            &SMT,
            Md,
            0.14,
            format!("{hot} hot | {spare} spare"),
            EstGain::Qualitative {
                label: "1% lows / MLP".into(),
                detail: "May give hot threads dedicated core ports.".into(),
            },
            &[
                ("Hot pairs", hot.to_string()),
                ("Spare cores", spare.to_string()),
            ],
        );
    }
    let active = ccx.values().map(|(active, _)| *active).sum::<usize>();
    let spread = ccx.values().filter(|(active, _)| *active > 0).count() > 1;
    let fits = ccx.values().any(|(_, capacity)| *capacity >= active);
    let latencies: Vec<_> = input
        .ccx_latency
        .iter()
        .filter(|lat| {
            ccx.contains_key(&lat.ccx) && lat.latency_ns.is_finite() && lat.latency_ns > 0.0
        })
        .collect();
    let mut latency_ids = std::collections::BTreeSet::new();
    let skew = if latencies.len() == ccx.len()
        && latencies.len() >= 2
        && latencies.iter().all(|lat| latency_ids.insert(lat.ccx))
    {
        let min = latencies
            .iter()
            .map(|lat| lat.latency_ns)
            .fold(f64::INFINITY, f64::min);
        let max = latencies
            .iter()
            .map(|lat| lat.latency_ns)
            .fold(0.0, f64::max);
        Some((max - min) / min)
    } else {
        None
    };
    let low_hit = input.has_metric("l3_hit_pct") && input.l3_hit_pct < 80.0;
    if spread && fits && (low_hit || skew.is_some_and(|value| value >= 0.10)) {
        let hit = if input.has_metric("l3_hit_pct") {
            format!("{:.1}%", input.l3_hit_pct)
        } else {
            "unavailable".into()
        };
        let skew_text = skew.map_or_else(|| "unavailable".into(), |s| format!("{:.1}%", s * 100.0));
        cx.emit(
            &CCX_SPREAD,
            if low_hit && input.l3_hit_pct < 75.0 {
                Hi
            } else {
                Md
            },
            0.15,
            format!("{active} active CPUs across CCXs | L3 {hit}"),
            EstGain::Qualitative {
                label: "L3 latency / 1% lows".into(),
                detail: "Test whether consolidating communicating threads improves locality."
                    .into(),
            },
            &[
                ("Active logical CPUs", active.to_string()),
                ("L3 hit", hit),
                ("Latency skew", skew_text),
            ],
        );
    }
}

fn eval_mem_clk(cx: &mut RuleContext<'_>) {
    let (i, t) = (cx.input, &cx.input.tier_cpi);
    let hw = i.hwpf_dram_mpki + i.l2_pf_dram_mpki;
    let prefetch_complete = i.has_pack(DcHwpf)
        && i.has_pack(L2Hwpf)
        && i.has_metrics(&["hwpf_dram_mpki", "l2_pf_dram_mpki"]);
    if i.has_metrics(&["l3_lat_ns", "dram_mpki"]) && i.has_pack(DcDemand) {
        let l = &i.config.latencies;
        let calibrated = i.config.calibrated
            && i.has_metric("eff_ghz")
            && i.eff_ghz > 0.0
            && l.dram_fallback.is_finite()
            && l.l3_hit.is_finite()
            && l.dram_fallback > l.l3_hit;
        let trig = if calibrated {
            ((l.dram_fallback - l.l3_hit) / i.eff_ghz).max(25.0) * 1.25
        } else {
            70.0
        };
        if i.l3_lat_ns >= trig && (i.dram_mpki >= 3.0 || (prefetch_complete && hw >= 1.5)) {
            let f = cx.emit(
                &DRAM_Q,
                Hi,
                cx.tier_impact("tier_cpi.dram", t.dram, 0.20),
                format!(
                    "L3 {:.1}ns (trig {trig:.1}) | DRAM {:.2}",
                    i.l3_lat_ns, i.dram_mpki
                ),
                cx.am(
                    "tier_cpi.dram",
                    t.dram,
                    0.15,
                    Mlp,
                    "15% DRAM cut via timings",
                ),
                &[
                    ("L3 ns", format!("{:.1}", i.l3_lat_ns)),
                    ("DRAM", format!("{:.2}", i.dram_mpki)),
                    (
                        "HWPF",
                        if prefetch_complete {
                            format!("{hw:.2}")
                        } else {
                            "unavailable".into()
                        },
                    ),
                ],
            );
            f.confidence = if calibrated { Med } else { Confidence::Low };
        }
    }
    if i.has_pack(DcDemand) && prefetch_complete && i.has_metric("dem_dram_mpki") {
        let sh = i.dem_dram_mpki / (i.dem_dram_mpki + hw).max(0.01);
        if i.dem_dram_mpki >= 1.5 && sh >= 0.65 {
            cx.emit(
                &DEM_DRAM,
                if i.dem_dram_mpki >= 2.2 { Hi } else { Md },
                cx.tier_impact("tier_cpi.dram", t.dram, 0.18),
                format!("Dem {:.2} ({:.0}%)", i.dem_dram_mpki, sh * 100.0),
                cx.am("tier_cpi.dram", t.dram, 0.50, Mlp, "50% demand DRAM cut"),
                &[
                    ("Dem", format!("{:.2}", i.dem_dram_mpki)),
                    ("HWPF", format!("{hw:.2}")),
                    ("Share%", format!("{:.0}", sh * 100.0)),
                ],
            );
        }
    }
    if i.has_metrics(&["branch_miss_mpki", "branch_miss_pct"])
        && i.has_pack(Branches)
        && i.branch_miss_mpki >= 5.0
        && i.branch_miss_pct >= 3.5
    {
        let (x, p) = (i.branch_miss_mpki, i.branch_miss_pct);
        cx.emit(
            &BRANCH,
            if x >= 7.0 { Hi } else { Md },
            cx.tier_impact("tier_cpi.branch", t.branch, 0.15),
            format!("{x:.2} MPKI ({p:.2}%)"),
            cx.am(
                "tier_cpi.branch",
                t.branch,
                0.35,
                Flush,
                "35% branch mispredict cut",
            ),
            &[
                ("BrMPKI", format!("{x:.2}")),
                ("Br%", format!("{p:.2}")),
                ("BrCPI", cx.metric_text("tier_cpi.branch", t.branch)),
            ],
        );
    }
    if i.has_metrics(&["l2_ic_miss_mpki", "l1_ic_miss_mpki"])
        && i.has_pack(L1L2Ic)
        && (i.l2_ic_miss_mpki >= 2.5 || i.l1_ic_miss_mpki >= 15.0)
    {
        let (l2, l1) = (i.l2_ic_miss_mpki, i.l1_ic_miss_mpki);
        let (ic_metric, ic_cpi) = match (
            i.has_metric("tier_cpi.l2_ic"),
            i.has_metric("tier_cpi.l2_ic_l3"),
        ) {
            (true, true) => ("tier_cpi.l2_ic_l3", t.l2_ic + t.l2_ic_l3),
            (true, false) => ("tier_cpi.l2_ic", t.l2_ic),
            (false, true) => ("tier_cpi.l2_ic_l3", t.l2_ic_l3),
            (false, false) => ("tier_cpi.l2_ic", t.l2_ic),
        };
        let f = cx.emit(
            &ICACHE,
            if l2 >= 3.5 { Hi } else { Md },
            cx.tier_impact(ic_metric, ic_cpi, 0.12),
            format!("L2 {l2:.2} | L1 {l1:.1}"),
            cx.am(
                ic_metric,
                ic_cpi,
                0.35,
                Mlp,
                "35% L1/L2 IC fetch cut (upper bound; incl. L1i PF)",
            ),
            &[
                ("L2IC", format!("{l2:.2}")),
                ("L1IC", format!("{l1:.1}")),
                ("ICCPI", cx.metric_text(ic_metric, ic_cpi)),
            ],
        );
        if i.has_pack(crate::packs::MetricPack::PipelineStalls) {
            f.why = "Elevated instruction-cache request misses indicate fetch pressure; PMCx064 includes prefetch and speculative fetches, so modeled CPI cannot establish a blocking stall or code footprint attribution.".into();
        }
        qualify_frontend_pressure(
            i,
            f,
            "Instruction cache capacity pressure",
            "Instruction cache pressure alongside frontend queue starvation",
        );
    }
    let base = i.config.base_mhz / 1000.0;
    if i.has_metrics(&["eff_ghz", "avg_c0_pct"])
        && i.eff_ghz > 0.1
        && base.is_finite()
        && base > 0.0
        && i.avg_c0_pct >= 25.0
        && i.eff_ghz < base * 0.98
    {
        let pct = ((base / i.eff_ghz) - 1.0).max(0.0) * 100.0;
        cx.emit(
            &CLOCK,
            Hi,
            (pct / 100.0).max(0.15),
            format!("{:.2} vs {base:.2} GHz", i.eff_ghz),
            EstGain::Clock {
                pct,
                detail: format!("+{pct:.1}% restoring {base:.2} GHz"),
            },
            &[
                ("Eff", format!("{:.2}", i.eff_ghz)),
                ("Base", format!("{base:.2}")),
                ("C0%", format!("{:.1}", i.avg_c0_pct)),
            ],
        );
    }
    if let Some(diff) = &i.baseline_diff {
        if let Some(reason) = diff
            .mux_diff_reason
            .as_ref()
            .filter(|_| diff.mux_diff_warning)
        {
            cx.emit(
                &MUX_DIFF,
                Hi,
                0.05,
                reason.clone(),
                EstGain::Qualitative {
                    label: "A/B accuracy".into(),
                    detail: "Prevents mux skew in A/B comparisons.".into(),
                },
                &[("Comparison", reason.clone())],
            );
        } else if let Some(reason) = diff
            .small_delta_reason
            .as_ref()
            .filter(|_| diff.small_delta_mux_warning && !diff.mux_diff_warning)
        {
            cx.emit(
                &MUX_NOISE,
                Lo,
                0.02,
                reason.clone(),
                EstGain::Qualitative {
                    label: "A/B accuracy".into(),
                    detail: "Re-measuring at 1x isolates sub-3% shifts.".into(),
                },
                &[("Comparison", reason.clone())],
            );
        }
    } else if let Some(bm) = i
        .baseline_mux_groups
        .filter(|bm| *bm > 0 && i.mux_groups > 0)
    {
        if i.mux_groups != bm {
            cx.emit(
                &MUX_DIFF,
                Hi,
                0.05,
                format!("{}x vs {bm}x mux", i.mux_groups),
                EstGain::Qualitative {
                    label: ("A/B accuracy").into(),
                    detail: ("Prevents mux skew in A/B comparisons.").into(),
                },
                &[("Live", i.mux_groups.to_string()), ("Base", bm.to_string())],
            );
        } else if i.mux_groups >= 2 {
            if let Some(bi) = i
                .baseline_ipc
                .filter(|&b| b.is_finite() && b > 0.0 && i.has_metric("ipc"))
            {
                let d = ((i.ipc - bi) / bi * 100.0).abs();
                if d < 3.0 {
                    cx.emit(
                        &MUX_NOISE,
                        Lo,
                        0.02,
                        format!("|dIPC| {d:.2}% @ {}x", i.mux_groups),
                        EstGain::Qualitative {
                            label: ("A/B accuracy").into(),
                            detail: ("Re-measuring at 1x isolates sub-3% shifts.").into(),
                        },
                        &[
                            ("IPC", format!("{:.3}", i.ipc)),
                            ("Base", format!("{bi:.3}")),
                            ("Mux", i.mux_groups.to_string()),
                        ],
                    );
                }
            }
        }
    }
}

fn eval_uarch(cx: &mut RuleContext<'_>) {
    let i = cx.input;
    if i.has_pack(CrossCcxLocks) {
        let has_ccx = i.has_metric("dc_cross_ccx_mpki");
        let has_locks = i.has_metric("locks_serial_mpki");
        if has_ccx && i.dc_cross_ccx_mpki >= 0.8 {
            let ccx = i.dc_cross_ccx_mpki;
            let c = (ccx / 1000.0) * i.config.latencies.cross_ccx;
            cx.emit(
                &CCX_BOUNCE,
                if ccx >= 2.0 { Hi } else { Md },
                c.max(0.12),
                format!("{ccx:.2} MPKI (~{c:.2} CPI)"),
                cx.opt(
                    "dc_cross_ccx_mpki",
                    c,
                    0.70,
                    "70% cross-CCX cut",
                    "Coherency",
                    "Avoids ~90c fills.",
                ),
                &[
                    ("CCX", format!("{ccx:.2}")),
                    ("Estimated CPI", format!("{c:.2}")),
                ],
            );
        }
        if has_locks {
            let both = has_ccx && i.locks_serial_mpki >= 0.5 && i.dc_cross_ccx_mpki >= 0.5;
            if both || i.locks_serial_mpki >= 1.0 {
                let (key_metric, obs): (String, Vec<(&'static str, String)>) = if has_ccx {
                    (
                        format!(
                            "Locks {:.2} | CCX {:.2}",
                            i.locks_serial_mpki, i.dc_cross_ccx_mpki
                        ),
                        vec![
                            ("Locks", format!("{:.2}", i.locks_serial_mpki)),
                            ("Cross-CCX", format!("{:.2}", i.dc_cross_ccx_mpki)),
                        ],
                    )
                } else {
                    (
                        format!("Locks {:.2} MPKI", i.locks_serial_mpki),
                        vec![("Locks", format!("{:.2}", i.locks_serial_mpki))],
                    )
                };
                cx.emit(
                    &LOCKS,
                    if both { Hi } else { Md },
                    0.14,
                    key_metric,
                    EstGain::Qualitative {
                        label: ("IPC / scaling").into(),
                        detail: ("Reduces store-buffer drains and lock stalls.").into(),
                    },
                    &obs,
                );
            }
        }
    }
    if i.has_pack(OpCacheDecode) && i.has_metric("opcache_hit_pct") {
        let oc = i.opcache_hit_pct;
        let leg = if i.has_metric("legacy_decode_pct") {
            i.legacy_decode_pct
        } else {
            100.0 - oc
        };
        if leg >= 30.0 {
            const G: [(&str, &str); 2] = [
                (
                    "~0% until DRAM fixed",
                    "DRAM stalls may mask decode pressure.",
                ),
                ("FE dispatch width", "Restores 8-wide OpCache."),
            ];
            let msk = i.has_metrics(&["l3_miss_mpki", "l3_lat_ns", "ipc"])
                && i.l3_miss_mpki >= 3.0
                && i.l3_lat_ns >= 65.0
                && i.ipc < 1.25;
            let (r, s, m) = if msk {
                (OC_MASKED, Info, 0.04)
            } else {
                (OC_THRASH, if leg >= 45.0 { Hi } else { Md }, 0.14)
            };
            let (gl, gd) = G[usize::from(!msk)];
            let f = cx.emit(
                &r,
                s,
                m,
                format!("Legacy {leg:.1}% | Hit {oc:.1}%"),
                EstGain::Qualitative {
                    label: (gl).into(),
                    detail: (gd).into(),
                },
                &[
                    ("Leg%", format!("{leg:.1}")),
                    ("OC%", format!("{oc:.1}")),
                    ("L3", cx.metric_text("l3_miss_mpki", i.l3_miss_mpki)),
                ],
            );
            qualify_frontend_pressure(
                i,
                f,
                "High legacy decode share (possible OpCache pressure)",
                "High legacy decode share alongside frontend queue starvation",
            );
        }
    }
    if i.has_pack(StlfSplits) {
        if i.has_metric("stlf_interlock_mpki") && i.stlf_interlock_mpki >= 3.0 {
            let c = (i.stlf_interlock_mpki / 1000.0) * i.config.latencies.stlf_penalty;
            cx.emit(
                &STLF,
                Md,
                c.max(0.10),
                format!("{:.2} MPKI (~{c:.2} CPI)", i.stlf_interlock_mpki),
                cx.opt(
                    "stlf_interlock_mpki",
                    c,
                    0.60,
                    "60% STLF cut",
                    "LSU latency",
                    "Avoids ~12.5c replay.",
                ),
                &[
                    ("STLF", format!("{:.2}", i.stlf_interlock_mpki)),
                    ("Estimated CPI", format!("{c:.2}")),
                ],
            );
        }
        if i.has_metric("misal_access_mpki") && i.misal_access_mpki >= 10.0 {
            let s = if i.misal_access_mpki >= 20.0 { Md } else { Lo };
            cx.emit(
                &SPLITS,
                s,
                0.08,
                format!("{:.1} MPKI misaligned", i.misal_access_mpki),
                EstGain::Qualitative {
                    label: ("L1d ports / LSQ").into(),
                    detail: ("Halves load/store port occupancy.").into(),
                },
                &[("Misal", format!("{:.1}", i.misal_access_mpki))],
            );
        }
    }
}
