use zen2top_core::diagnostics::{
    estimate_amdahl_gain, ActionScope, Confidence, DiagnosticEngine, DiagnosticInput, EstGain,
    Finding, HealthyCheck, RuleEvaluator, RuleSignals, Severity, StallKind, TierCpiSummary,
};
use zen2top_core::packs::PresetId;

fn set_cpu_activity(input: &mut DiagnosticInput, activity: &[f64]) {
    use zen2top_core::diagnostics::DiagnosticCpu;
    // Explicit synthetic topology: consecutive pairs on each half of this fixture.
    input.cpu_topology = activity
        .iter()
        .enumerate()
        .map(|(id, c0)| DiagnosticCpu {
            logical_cpu: id as u32,
            physical_core: (id / 2) as u32,
            ccx: u32::from(id >= activity.len().div_ceil(2)),
            c0_pct: *c0,
            dpc_pct: None,
            irq_pct: None,
        })
        .collect();
    input.config.logical_cpus = activity.len();
    if !input.has_metric("cpu_topology") {
        input.available_metrics.push("cpu_topology".into());
    }
}

fn active_base_input() -> DiagnosticInput {
    DiagnosticInput {
        enabled_packs: PresetId::Balanced.packs().to_vec(),
        available_metrics: [
            "avg_c0_pct",
            "inst_per_sec",
            "ipc",
            "actual_cpi",
            "modeled_cpi",
            "retiring_pct",
            "tier_cpi.dram",
        ]
        .into_iter()
        .map(std::borrow::Cow::Borrowed)
        .collect(),
        no_pmu: false,
        mux_groups: 2,
        sample_count: 15,
        avg_c0_pct: 65.0,
        inst_per_sec: 4.0e9,
        ipc: 1.5,
        actual_cpi: 0.67,
        modeled_cpi: 0.60,
        retiring_pct: 32.0,
        ..DiagnosticInput::default()
    }
}

#[test]
fn metric_names_borrow_on_live_path_and_keep_string_schema() {
    let input = DiagnosticInput {
        available_metrics: vec!["ipc".into(), "future_metric".into()],
        ..DiagnosticInput::default()
    };
    let cloned = input.clone();
    assert!(matches!(
        &cloned.available_metrics[0],
        std::borrow::Cow::Borrowed("ipc")
    ));
    let encoded = serde_json::to_value(&input).unwrap();
    assert_eq!(
        encoded["available_metrics"],
        serde_json::json!(["ipc", "future_metric"])
    );
    let mut decoded: DiagnosticInput = serde_json::from_value(encoded).unwrap();
    assert_eq!(decoded.available_metrics, input.available_metrics);
    assert!(decoded.has_metric("ipc"), "measured zero is valid");
    assert!(
        !decoded.has_metric("actual_cpi"),
        "absent zero is not measured"
    );
    assert!(
        !decoded.has_metric("future_metric"),
        "unknown name is not evidence"
    );
    decoded.ipc = f64::NAN;
    assert!(
        !decoded.has_metric("ipc"),
        "invalid observations remain unavailable"
    );
}

fn selected_pmu_finding(
    _input: &DiagnosticInput,
    findings: &mut Vec<Finding>,
    _healthy: &mut Vec<HealthyCheck>,
    _signals: &mut RuleSignals,
) {
    findings.push(Finding {
        rule_id: "pmu.demand_dram_pointer_chase".into(),
        category: "Memory Latency".into(),
        severity: Severity::Hi,
        title: "Demand DRAM pointer chase".into(),
        key_metric: "stale key metric 99.0".into(),
        why: "Static rule explanation, not a measurement".into(),
        observed_metrics: vec![("DRAM MPKI".into(), "12.0".into())],
        ..Finding::default()
    });
}

fn equal_why_findings(
    _input: &DiagnosticInput,
    findings: &mut Vec<Finding>,
    _healthy: &mut Vec<HealthyCheck>,
    _signals: &mut RuleSignals,
) {
    for (title, mpki, impact) in [
        ("Lower impact candidate", "10.0 DRAM MPKI", 10.0),
        ("Selected higher impact candidate", "20.0 DRAM MPKI", 20.0),
    ] {
        findings.push(Finding {
            rule_id: "pmu.demand_dram_pointer_chase".into(),
            severity: Severity::Hi,
            impact,
            title: title.into(),
            key_metric: mpki.into(),
            why: "same static explanation".into(),
            observed_metrics: vec![("DRAM MPKI".into(), mpki.into())],
            ..Finding::default()
        });
    }
}

#[test]
fn evidence_gate_blocks_insufficient_samples_and_idle_load() {
    let mut low_samples = active_base_input();
    low_samples.sample_count = 9;
    let r1 = DiagnosticEngine::evaluate(&low_samples);
    assert!(!r1.ready);
    assert!(!r1.evidence_gate_passed);
    assert_eq!(r1.verdict_id, "insufficient_data");
    assert_eq!(r1.verdict_label, "Insufficient Data");
    assert!(r1.findings.is_empty());
    assert!(!r1.proof.is_empty());
    assert!(r1.proof.contains("Retiring ~32.0% (estimated)"));

    let mut unavailable_retiring = low_samples.clone();
    unavailable_retiring
        .available_metrics
        .retain(|metric| metric != "retiring_pct");
    let unavailable = DiagnosticEngine::evaluate(&unavailable_retiring);
    assert!(unavailable.proof.contains("Retiring unavailable"));

    let mut idle = active_base_input();
    idle.avg_c0_pct = 4.0;
    idle.inst_per_sec = 0.5e9;
    let r2 = DiagnosticEngine::evaluate(&idle);
    assert!(!r2.ready);
    assert!(!r2.evidence_gate_passed);
    assert_eq!(r2.verdict_id, "insufficient_data");
    assert!(r2.findings.is_empty());
    assert!(r2.proof.contains("Retiring ~32.0% (estimated)"));
}

#[test]
fn duration_evidence_gate_requires_count_and_measured_time() {
    let mut input = active_base_input();
    input.sample_count = 100;
    for (period, required) in [(500, 5.0), (1000, 10.0)] {
        let short = DiagnosticEngine::evaluate_with_duration(&input, required - 0.01, period);
        assert!(!short.evidence_gate_passed);
        assert!(short.findings.is_empty());
        assert!(short.evidence_gate_reason.contains("100 samples"));
        assert!(
            DiagnosticEngine::evaluate_with_duration(&input, required, period).evidence_gate_passed
        );
        assert!(
            !DiagnosticEngine::evaluate_with_duration(&input, f64::NAN, period)
                .evidence_gate_passed
        );
    }
    input.config.advisor.min_samples = 20;
    assert!(!DiagnosticEngine::evaluate_with_duration(&input, 5.0, 500).evidence_gate_passed);
    assert!(DiagnosticEngine::evaluate_with_duration(&input, 10.0, 500).evidence_gate_passed);
    input.sample_count = 19;
    assert!(!DiagnosticEngine::evaluate_with_duration(&input, 30.0, 500).evidence_gate_passed);
}

#[test]
fn estimate_amdahl_gain_requires_valid_cpi_and_clamps_visibility_and_floor() {
    let zero = estimate_amdahl_gain(0.0, 0.0, 0.5, 0.5, StallKind::Flush, "zero actual");
    assert!(matches!(zero, EstGain::Qualitative { .. }));
    let zero_modeled = estimate_amdahl_gain(1.0, 0.0, 0.5, 0.5, StallKind::Flush, "zero modeled");
    assert!(matches!(zero_modeled, EstGain::Qualitative { .. }));
    let below_floor = estimate_amdahl_gain(0.20, 1.0, 0.5, 0.5, StallKind::Flush, "below floor");
    assert!(matches!(below_floor, EstGain::Qualitative { .. }));

    let visible = estimate_amdahl_gain(1.0, 4.0, 0.5, 0.5, StallKind::Flush, "visibility");
    match visible {
        EstGain::Numeric { vis_ratio, .. } => assert_eq!(vis_ratio, 0.25),
        other => panic!("expected Numeric, got {other:?}"),
    }

    let negligible = estimate_amdahl_gain(1.0, 4.0, 0.0, 0.5, StallKind::Flush, "negligible tier");
    match negligible {
        EstGain::Numeric {
            low_pct,
            high_pct,
            vis_ratio,
            detail,
        } => {
            assert_eq!(low_pct, 0.0);
            assert_eq!(high_pct, 0.0);
            assert_eq!(vis_ratio, 0.25);
            assert!(detail.contains("25% visible overlap"));
        }
        other => panic!("expected Numeric negligible-tier gain, got {other:?}"),
    }

    // Extreme stall reduction must clamp new_cpi at >= 0.25 (max gain on 0.50 CPI is +100%).
    let clamped = estimate_amdahl_gain(0.50, 0.50, 2.0, 1.0, StallKind::Flush, "clamped");
    match clamped {
        EstGain::Numeric {
            low_pct, high_pct, ..
        } => {
            assert!((high_pct - 100.0).abs() < 1e-6);
            assert!(low_pct <= high_pct);
            assert!(low_pct.is_finite() && high_pct.is_finite());
        }
        other => panic!("expected Numeric, got {other:?}"),
    }

    let flush = estimate_amdahl_gain(1.20, 1.50, 0.40, 0.50, StallKind::Flush, "flush");
    let mlp = estimate_amdahl_gain(1.20, 1.50, 0.40, 0.50, StallKind::Mlp, "mlp");
    match (flush, mlp) {
        (
            EstGain::Numeric {
                low_pct: f_lo,
                high_pct: f_hi,
                ..
            },
            EstGain::Numeric {
                low_pct: m_lo,
                high_pct: m_hi,
                ..
            },
        ) => {
            assert!(f_lo > m_lo);
            assert!((f_hi - m_hi).abs() < 1e-6);
        }
        other => panic!("expected Numeric pair, got {other:?}"),
    }
}

#[test]
fn data_dependency_ilp_exclusion_verdict_emits_code_build_only_finding() {
    let mut input = active_base_input();
    input.ipc = 0.78;
    input.actual_cpi = 1.28;
    input.modeled_cpi = 0.45;
    input.retiring_pct = 15.5;
    input.tier_cpi = TierCpiSummary::default();
    input.enabled_packs = zen2top_core::packs::MetricPack::ALL.to_vec();
    input.available_metrics = [
        "avg_c0_pct",
        "inst_per_sec",
        "ipc",
        "actual_cpi",
        "modeled_cpi",
        "retiring_pct",
        "eff_ghz",
        "l3_hit_pct",
        "l3_lat_ns",
        "l3_miss_mpki",
        "dem_dram_mpki",
        "hwpf_dram_mpki",
        "l2_pf_dram_mpki",
        "dram_mpki",
        "l2_itlb_mpki",
        "l1_itlb_miss_pct",
        "l2_dtlb_mpki",
        "branch_miss_mpki",
        "branch_miss_pct",
        "l2_ic_miss_mpki",
        "l1_ic_miss_mpki",
        "dc_cross_ccx_mpki",
        "locks_serial_mpki",
        "opcache_hit_pct",
        "legacy_decode_pct",
        "stlf_interlock_mpki",
        "misal_access_mpki",
        "tier_cpi.dram",
        "tier_cpi.l3_hit",
        "tier_cpi.branch",
        "tier_cpi.l2_ic",
        "tier_cpi.l2_itlb",
        "tier_cpi.l2_dtlb",
        "has_lock_memory_privilege",
        "requested_huge_mib",
        "target_huge_mib",
        "target_ws_mib",
        "ifeo_enabled",
        "cand_4k_dlls",
        "mimalloc_os_arenas",
        "tier_cpi.l2_dc",
        "l2_dc_excl_mpki",
        "hard_page_faults_per_sec",
        "avail_phys_pct",
        "ctx_sw_per_sec",
        "sync_wait_pct",
        "cpu_sys_pct",
        "noisy_neighbors",
        "priority_class",
    ]
    .into_iter()
    .map(std::borrow::Cow::Borrowed)
    .collect();
    input.l3_hit_pct = 95.0;
    input.l3_lat_ns = 30.0;
    input.opcache_hit_pct = 100.0;
    input.eff_ghz = 3.8;
    input.avail_phys_pct = 50.0;
    input.priority_class = "NORMAL".into();
    input.ecoqos_active = Some(false);
    input.gpu_3d_pct = Some(20.0);
    set_cpu_activity(&mut input, &[50.0, 0.0, 50.0, 0.0]);
    for cpu in &mut input.cpu_topology {
        cpu.dpc_pct = Some(0.0);
        cpu.irq_pct = Some(0.0);
    }
    let mut incomplete = input.clone();
    incomplete.enabled_packs = vec![zen2top_core::packs::MetricPack::Branches];
    assert_ne!(
        DiagnosticEngine::evaluate(&incomplete).verdict_id,
        "data_dependency_ilp_bound"
    );
    incomplete = input.clone();
    incomplete
        .available_metrics
        .retain(|m| m != "locks_serial_mpki");
    assert_ne!(
        DiagnosticEngine::evaluate(&incomplete).verdict_id,
        "data_dependency_ilp_bound"
    );

    let report = DiagnosticEngine::evaluate(&input);
    assert!(report.ready);
    assert!(report.evidence_gate_passed);
    assert_eq!(report.verdict_id, "data_dependency_ilp_bound");
    assert_eq!(report.verdict_label, "Data-Dependency / ILP-Bound");
    assert!(report.proof.contains("0.78"));
    assert!(report.proof.contains("Retiring ~15.5% (estimated)"));
    assert_eq!(report.findings.len(), 1);

    let f = &report.findings[0];
    assert!(f.is_primary_anchor);
    assert_eq!(f.scope, ActionScope::CodeBuild);
    assert_eq!(f.scope.label(), "[Code / Build]");
    assert!(f.jump_tab >= 1 && f.jump_tab <= 8);
    assert!(
        !f.action.to_ascii_lowercase().contains("registry")
            && !f.action.to_ascii_lowercase().contains("power plan")
    );

    let mut zero_modeled = input.clone();
    zero_modeled.modeled_cpi = 0.0;
    assert_eq!(
        DiagnosticEngine::evaluate(&zero_modeled).verdict_id,
        "data_dependency_ilp_bound",
        "an observed zero modeled CPI is valid when the complete evidence set is present"
    );

    // Zen 2 Family 0x17 omits silicon-absent 0x430443 (`dc_cross_ccx_mpki`): ILP exclusion must
    // still fire when all valid Zen 2 exclusion checks pass, while rejecting elevated cross-CCX
    // fills when the counter IS present.
    let mut zen2_no_cross_ccx = input.clone();
    zen2_no_cross_ccx
        .available_metrics
        .retain(|metric| metric != "dc_cross_ccx_mpki");
    zen2_no_cross_ccx.dc_cross_ccx_mpki = 0.0;
    let zen2_report = DiagnosticEngine::evaluate(&zen2_no_cross_ccx);
    assert_eq!(
        zen2_report.verdict_id, "data_dependency_ilp_bound",
        "absent silicon-omitted dc_cross_ccx_mpki on Zen 2 must not block ILP exclusion"
    );
    assert!(
        zen2_report.proof.contains("Cross-CCX fills unavailable"),
        "proof should note when cross-CCX fills are unavailable: {}",
        zen2_report.proof
    );

    let mut high_cross_ccx = input.clone();
    high_cross_ccx.dc_cross_ccx_mpki = 0.6;
    assert_ne!(
        DiagnosticEngine::evaluate(&high_cross_ccx).verdict_id,
        "data_dependency_ilp_bound",
        "when dc_cross_ccx_mpki IS measured and >= 0.5, ILP exclusion must not fire"
    );

    let mut unavailable_modeled = input.clone();
    unavailable_modeled
        .available_metrics
        .retain(|metric| metric != "modeled_cpi");
    assert_ne!(
        DiagnosticEngine::evaluate(&unavailable_modeled).verdict_id,
        "data_dependency_ilp_bound",
        "an unavailable modeled CPI must not qualify"
    );

    let mut negative_modeled = input.clone();
    negative_modeled.modeled_cpi = -0.01;
    assert_ne!(
        DiagnosticEngine::evaluate(&negative_modeled).verdict_id,
        "data_dependency_ilp_bound",
        "a negative modeled CPI must not qualify"
    );

    let mut positive_infinite_modeled = input.clone();
    positive_infinite_modeled.modeled_cpi = f64::INFINITY;
    assert_ne!(
        DiagnosticEngine::evaluate(&positive_infinite_modeled).verdict_id,
        "data_dependency_ilp_bound",
        "a positive-infinite modeled CPI must not qualify"
    );

    let mut negative_infinite_modeled = input.clone();
    negative_infinite_modeled.modeled_cpi = f64::NEG_INFINITY;
    assert_ne!(
        DiagnosticEngine::evaluate(&negative_infinite_modeled).verdict_id,
        "data_dependency_ilp_bound",
        "a negative-infinite modeled CPI must not qualify"
    );

    let mut invalid_modeled = input;
    invalid_modeled.modeled_cpi = f64::NAN;
    assert_ne!(
        DiagnosticEngine::evaluate(&invalid_modeled).verdict_id,
        "data_dependency_ilp_bound",
        "a non-finite modeled CPI must not qualify"
    );
}

fn high_ipc_input() -> DiagnosticInput {
    let mut input = active_base_input();
    input.enabled_packs = zen2top_core::packs::MetricPack::ALL.to_vec();
    input.available_metrics.extend(
        [
            "ooo_hidden_cpi",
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
            "l3_hit_pct",
            "l3_lat_ns",
            "l3_lat_cyc",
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
        ]
        .into_iter()
        .map(std::borrow::Cow::Borrowed),
    );
    input.ipc = 3.047;
    input.actual_cpi = 1.0 / input.ipc;
    input.retiring_pct = 52.0;
    input.retiring_exact = true;
    input.l3_hit_pct = 95.0;
    input.l3_lat_ns = 30.0;
    input.l3_lat_cyc = 120.0;
    input.opcache_hit_pct = 98.1;
    input.legacy_decode_pct = 1.9;
    input.branch_miss_mpki = 1.0;
    input.branch_miss_pct = 1.0;
    input.l2_dc_excl_mpki = 1.0;
    input.tier_cpi = TierCpiSummary {
        l2_dc: 0.012,
        l3_hit: 0.039,
        branch: 0.017,
        ..TierCpiSummary::default()
    };
    input.modeled_cpi = 0.068;
    input
}

fn overlapping_memory_input() -> DiagnosticInput {
    let mut input = high_ipc_input();
    input.l2_dc_excl_mpki = 84.86;
    input.tier_cpi.l2_dc = input.l2_dc_excl_mpki * 12.0 / 1000.0;
    input.tier_cpi.l3_hit = 0.063;
    input.modeled_cpi = input.tier_cpi.l2_dc + input.tier_cpi.l3_hit + input.tier_cpi.branch;
    input.ooo_hidden_cpi = input.modeled_cpi - input.actual_cpi;
    input
}

#[test]
fn high_ipc_low_modeled_miss_cost_suggests_execution_without_claiming_ports() {
    let report = DiagnosticEngine::evaluate(&high_ipc_input());
    assert_eq!(report.verdict_id, "core_execution_bound");
    assert!(report.proof.contains("IPC 3.05"));
    assert!(report.proof.contains("Retiring 52.0%"));
    assert!(report
        .proof
        .contains("execution ports and unmeasured stalls are not directly observed"));
    assert!(report.proof.contains("cross-CCX fills unavailable"));
    assert_eq!(report.findings.len(), 1);
    let finding = &report.findings[0];
    assert!(finding.is_primary_anchor);
    assert!(finding.title.starts_with("Primary Hypothesis:"));
    assert_eq!(finding.scope, ActionScope::CodeBuild);
    assert_eq!(finding.confidence, Confidence::Med);
    assert!(matches!(finding.est_gain, EstGain::Qualitative { .. }));
}

#[test]
fn high_ipc_with_overlapping_memory_cost_does_not_claim_compute_only_or_saturation() {
    let input = overlapping_memory_input();
    let report = DiagnosticEngine::evaluate(&input);
    assert_eq!(report.verdict_id, "core_execution_memory_overlap");
    assert!(report.proof.contains("84.86 MPKI"));
    assert!(report.proof.contains("0.770 CPI (overlap estimate)"));
    assert!(report
        .proof
        .contains("cannot establish memory saturation or a compute-only ceiling"));
    assert!(report.findings[0].is_primary_anchor);

    let mut queueing = input;
    queueing.l3_lat_ns = 100.0;
    queueing.dram_mpki = 5.0;
    queueing.dem_dram_mpki = 5.0;
    queueing.tier_cpi.dram = 1.0;
    queueing.modeled_cpi += 1.0;
    queueing.ooo_hidden_cpi += 1.0;
    assert_eq!(
        DiagnosticEngine::evaluate(&queueing).verdict_id,
        "memory_bandwidth_queueing"
    );
}

#[test]
fn execution_inference_rejects_missing_inconsistent_or_competing_evidence() {
    for mut input in [high_ipc_input(), overlapping_memory_input()] {
        for missing in [
            "tier_cpi.l2_ic_l3",
            "locks_serial_mpki",
            "ooo_hidden_cpi",
            "hwpf_dram_mpki",
            "l2_dc_excl_mpki",
            "stlf_interlock_mpki",
        ] {
            let mut incomplete = input.clone();
            incomplete
                .available_metrics
                .retain(|metric| metric != missing);
            assert_eq!(
                DiagnosticEngine::evaluate(&incomplete).verdict_id,
                "core_execution_partial_evidence",
                "missing {missing}"
            );
        }
        let mut partial = input.clone();
        partial.modeled_cpi_partial = true;
        assert_eq!(
            DiagnosticEngine::evaluate(&partial).verdict_id,
            "core_execution_partial_evidence"
        );
        let mut estimated = input.clone();
        estimated.retiring_exact = false;
        assert_eq!(
            DiagnosticEngine::evaluate(&estimated).verdict_id,
            "core_execution_partial_evidence"
        );
        let mut inconsistent = input.clone();
        inconsistent.ooo_hidden_cpi += 0.1;
        assert!(!DiagnosticEngine::evaluate(&inconsistent)
            .verdict_id
            .starts_with("core_execution"));
        input.branch_miss_mpki = 20.0;
        input.branch_miss_pct = 15.0;
        input.tier_cpi.branch = 0.34;
        assert_eq!(
            DiagnosticEngine::evaluate(&input).verdict_id,
            "branch_mispredict_bound"
        );
    }
}

#[test]
fn missing_l3_evidence_exposes_configured_latency_fallback() {
    let mut input = overlapping_memory_input();
    input
        .available_metrics
        .retain(|metric| !matches!(metric.as_ref(), "l3_lat_ns" | "l3_lat_cyc" | "l3_hit_pct"));
    let report = DiagnosticEngine::evaluate(&input);
    assert_eq!(report.verdict_id, "core_execution_memory_overlap");
    assert!(report.proof.contains("configured latency fallback"));
    assert!(report.proof.contains("L3 hit rate unavailable"));
    assert!(report.proof.contains("L3 latency in ns unavailable"));
    assert!(report.findings[0].title.starts_with("Primary Hypothesis:"));

    // Even when the flag is set, a zero latency cannot supply live DRAM latency.
    let mut input = high_ipc_input();
    input.l3_lat_cyc = 0.0;
    let report = DiagnosticEngine::evaluate(&input);
    assert_eq!(report.verdict_id, "core_execution_bound");
    assert!(report.proof.contains("configured latency fallback"));

    let mut input = high_ipc_input();
    input.l3_lat_ns = 90.0;
    assert!(!DiagnosticEngine::evaluate(&input)
        .verdict_id
        .starts_with("core_execution"));
    input.l3_lat_ns = 30.0;
    input.l3_hit_pct = 60.0;
    assert!(!DiagnosticEngine::evaluate(&input)
        .verdict_id
        .starts_with("core_execution"));
}

#[test]
fn balanced_and_micro_arch_partial_presets_offer_qualified_next_capture() {
    let mut balanced = high_ipc_input();
    balanced.enabled_packs = PresetId::Balanced.packs().to_vec();
    balanced.modeled_cpi_partial = true;
    balanced.retiring_exact = false;
    balanced.retiring_pct = 58.4;
    balanced.available_metrics.retain(|metric| {
        !matches!(
            metric.as_ref(),
            "ooo_hidden_cpi"
                | "opcache_hit_pct"
                | "legacy_decode_pct"
                | "stlf_interlock_mpki"
                | "misal_access_mpki"
                | "tier_cpi.l2_itlb"
        )
    });
    let report = DiagnosticEngine::evaluate(&balanced);
    assert_eq!(report.verdict_id, "core_execution_partial_evidence");
    assert!(report.proof.contains("branch misses 1.00 MPKI"));
    assert!(report.proof.contains("coverage is incomplete"));
    assert!(report.proof.contains("estimated from IPC"));
    assert_eq!(report.findings[0].confidence, Confidence::Low);
    assert!(report.findings[0].action.contains("Kitchen Sink"));

    let mut micro_arch = high_ipc_input();
    micro_arch.enabled_packs = PresetId::MicroArch.packs().to_vec();
    micro_arch.modeled_cpi_partial = true;
    micro_arch.retiring_exact = false;
    micro_arch.retiring_pct = 58.4;
    micro_arch.available_metrics.retain(|metric| {
        matches!(
            metric.as_ref(),
            "avg_c0_pct"
                | "inst_per_sec"
                | "ipc"
                | "actual_cpi"
                | "retiring_pct"
                | "opcache_hit_pct"
                | "legacy_decode_pct"
                | "stlf_interlock_mpki"
                | "misal_access_mpki"
                | "locks_serial_mpki"
        )
    });
    let report = DiagnosticEngine::evaluate(&micro_arch);
    assert_eq!(report.verdict_id, "core_execution_partial_evidence");
    assert!(report.proof.contains("op-cache hit 98.1%"));
    assert!(!report.proof.contains("branch misses"));
    micro_arch
        .available_metrics
        .retain(|metric| metric != "opcache_hit_pct");
    assert_eq!(
        DiagnosticEngine::evaluate(&micro_arch).verdict_id,
        "no_bottleneck_identified"
    );
    micro_arch.sample_count = 9;
    let gated = DiagnosticEngine::evaluate(&micro_arch);
    assert_eq!(gated.verdict_id, "insufficient_data");
    assert!(gated.evidence_gate_reason.contains("longer active window"));
    assert!(gated.findings.is_empty());
}

#[test]
fn no_orphan_verdict_invariant_gpu_thresholds_and_rule_hook() {
    let mut mem = active_base_input();
    mem.tier_cpi.dram = 0.65;
    mem.priority_class = "IDLE".into();
    mem.available_metrics.push("priority_class".into());
    let mem_report = DiagnosticEngine::evaluate(&mem);
    assert_eq!(mem_report.verdict_id, "memory_latency_bound");
    assert_eq!(mem_report.verdict_label, "Memory Latency Bound");
    assert!(!mem_report.proof.is_empty());
    assert!(mem_report
        .proof
        .contains("modeled, not direct stall attribution"));
    assert!(mem_report.proof.contains("Retiring ~32.0% (estimated)"));
    assert!(!mem_report.findings.is_empty());
    assert!(mem_report.findings[0].is_primary_anchor);
    assert_eq!(
        mem_report.findings[0].rule_id,
        "anchor.memory_latency_bound"
    );
    assert_eq!(
        mem_report
            .findings
            .iter()
            .filter(|f| f.is_primary_anchor)
            .count(),
        1
    );
    assert!(mem_report.findings[0].jump_tab >= 1 && mem_report.findings[0].jump_tab <= 8);

    // GPU-Bound requires >=97% GPU 3D AND <75% hottest CPU C0, and also never emits an orphan verdict.
    let mut gpu = active_base_input();
    gpu.gpu_3d_pct = Some(98.0);
    set_cpu_activity(&mut gpu, &[70.0, 20.0]);
    let gpu_report = DiagnosticEngine::evaluate(&gpu);
    assert!(gpu_report.gpu_bound);
    assert_eq!(gpu_report.verdict_id, "gpu_bound");
    assert!(!gpu_report.findings.is_empty());
    assert!(gpu_report.findings[0].is_primary_anchor);
    assert!(gpu_report.proof.contains("GPU 3D 98.0%"));
    assert!(gpu_report.proof.contains("Retiring ~32.0% (estimated)"));

    set_cpu_activity(&mut gpu, &[75.0, 20.0]);
    let non_gpu = DiagnosticEngine::evaluate(&gpu);
    assert!(!non_gpu.gpu_bound);

    fn custom_rule(
        _input: &DiagnosticInput,
        findings: &mut Vec<Finding>,
        healthy: &mut Vec<HealthyCheck>,
        signals: &mut RuleSignals,
    ) {
        signals.preferred_verdict_id = Some("tlb_translation_bound".to_string());
        signals.preferred_proof = Some("Custom hook proof: unrelated DRAM 99.0 MPKI".to_string());
        signals.preferred_winning_stall = Some("Preferred stall: 99.0 MPKI".to_string());
        findings.push(Finding {
            rule_id: "pmu.dtlb_pressure".to_string(),
            category: "TLB".to_string(),
            is_primary_anchor: true,
            severity: Severity::Hi,
            scope: ActionScope::CodeOs,
            confidence: Confidence::High,
            impact: 88.0,
            title: "High L2 dTLB Walk Rate".to_string(),
            key_metric: "4.2 MPKI".to_string(),
            jump_tab: 4,
            observed_metrics: vec![("L2 dTLB".into(), "4.2 MPKI".to_string())],
            ..Finding::default()
        });
        healthy.push(HealthyCheck {
            rule_id: "pmu.branch_ok".to_string(),
            label: "Branch Prediction".to_string(),
            observed_summary: "0.8 MPKI".to_string(),
        });
    }

    let hooked = DiagnosticEngine::evaluate_with_rules(&active_base_input(), &[custom_rule]);
    assert_eq!(hooked.verdict_id, "tlb_translation_bound");
    assert_eq!(hooked.verdict_label, "TLB Translation Bound");
    assert!(hooked
        .proof
        .contains("Selected finding \"High L2 dTLB Walk Rate\""));
    assert!(hooked.proof.contains("L2 dTLB: 4.2 MPKI"));
    assert!(!hooked.proof.contains("99.0 MPKI"));
    assert_eq!(hooked.winning_stall_line, "L2 dTLB: 4.2 MPKI");
    assert!(!hooked.winning_stall_line.contains("99.0 MPKI"));
    assert!(hooked.proof.contains("Retiring ~32.0% (estimated)"));
    assert_eq!(hooked.findings.len(), 1);
    assert_eq!(hooked.findings[0].rule_id, "pmu.dtlb_pressure");
    assert!(hooked.findings[0].why.is_empty());
    assert!(hooked.findings[0].is_primary_anchor);
    assert_eq!(hooked.verified_healthy.len(), 1);
}

#[test]
fn preferred_verdict_uses_the_primary_anchor_from_the_callback_that_sets_it() {
    fn earlier_dram_rule(
        _input: &DiagnosticInput,
        findings: &mut Vec<Finding>,
        _healthy: &mut Vec<HealthyCheck>,
        signals: &mut RuleSignals,
    ) {
        signals.preferred_verdict_id = Some("memory_latency_bound".into());
        signals.preferred_verdict_label = Some("Earlier DRAM verdict".into());
        signals.preferred_proof = Some("Earlier callback proof: DRAM 12.0 MPKI".into());
        signals.preferred_winning_stall = Some("Earlier callback stall: DRAM 12.0 MPKI".into());
        findings.push(Finding {
            rule_id: "pmu.demand_dram_pointer_chase".into(),
            is_primary_anchor: true,
            severity: Severity::Hi,
            title: "Earlier DRAM anchor".into(),
            why: "Earlier callback proof: DRAM 12.0 MPKI".into(),
            key_metric: "12.0 DRAM MPKI".into(),
            observed_metrics: vec![("DRAM MPKI".into(), "12.0".into())],
            ..Finding::default()
        });
    }

    fn later_branch_rule(
        _input: &DiagnosticInput,
        findings: &mut Vec<Finding>,
        _healthy: &mut Vec<HealthyCheck>,
        signals: &mut RuleSignals,
    ) {
        signals.preferred_verdict_id = Some("branch_mispredict_bound".into());
        signals.preferred_verdict_label = Some("Branch Mispredict Bound".into());
        signals.preferred_proof = Some("Later callback proof: Branch MPKI 7.1".into());
        signals.preferred_winning_stall = Some("Preferred stall: unrelated 99.0 MPKI".into());
        findings.push(Finding {
            rule_id: "pmu.branch_mispredict_bound".into(),
            is_primary_anchor: false,
            severity: Severity::Hi,
            title: "Later branch anchor".into(),
            why: "Later callback proof: Branch MPKI 7.1".into(),
            key_metric: "7.1 branch MPKI".into(),
            observed_metrics: vec![("Branch MPKI".into(), "7.1".into())],
            ..Finding::default()
        });
    }

    let report = DiagnosticEngine::evaluate_with_rules(
        &active_base_input(),
        &[earlier_dram_rule, later_branch_rule],
    );

    assert_eq!(report.verdict_id, "branch_mispredict_bound");
    assert_eq!(report.verdict_label, "Branch Mispredict Bound");
    let anchors: Vec<_> = report
        .findings
        .iter()
        .filter(|finding| finding.is_primary_anchor)
        .collect();
    assert_eq!(anchors.len(), 1);
    assert_eq!(anchors[0].rule_id, "pmu.branch_mispredict_bound");
    assert_eq!(anchors[0].title, "Later branch anchor");
    assert!(report
        .proof
        .contains("Selected finding \"Later branch anchor\""));
    assert!(report.proof.contains("Branch MPKI: 7.1"));
    assert!(report.proof.contains("Retiring ~32.0% (estimated)"));
    assert!(!report.proof.contains("Earlier DRAM"));
    assert!(!report.proof.contains("12.0"));
    assert!(!report.proof.contains("Later callback proof"));
    assert_eq!(report.winning_stall_line, "Branch MPKI: 7.1");
    assert!(!report.winning_stall_line.contains("12.0"));
    assert!(!report.winning_stall_line.contains("99.0"));
}

#[test]
fn preferred_verdict_uses_a_unique_exact_match_even_when_not_primary() {
    fn exact_and_compatible_extension_findings(
        _input: &DiagnosticInput,
        findings: &mut Vec<Finding>,
        _healthy: &mut Vec<HealthyCheck>,
        signals: &mut RuleSignals,
    ) {
        signals.preferred_verdict_id = Some("branch_mispredict_bound".into());
        signals.preferred_proof = Some("Exact branch identity proof".into());
        signals.preferred_winning_stall = Some("Untrusted preferred stall: 99.0 MPKI".into());
        findings.push(Finding {
            rule_id: "pmu.branch_mispredict_bound".into(),
            is_primary_anchor: false,
            severity: Severity::Hi,
            title: "Exact non-primary branch finding".into(),
            why: "Exact branch identity proof".into(),
            key_metric: "7.1 branch MPKI".into(),
            observed_metrics: vec![("Branch MPKI".into(), "7.1".into())],
            ..Finding::default()
        });
        findings.push(Finding {
            rule_id: "custom.branch_extension".into(),
            is_primary_anchor: true,
            severity: Severity::Hi,
            title: "Compatible custom primary extension".into(),
            why: String::new(),
            key_metric: "8.2 branch MPKI".into(),
            observed_metrics: vec![("Branch MPKI".into(), "8.2".into())],
            ..Finding::default()
        });
    }

    let keep_candidates: RuleEvaluator = |_input, _findings, _healthy, _signals| {};

    let report = DiagnosticEngine::evaluate_with_rules(
        &active_base_input(),
        &[exact_and_compatible_extension_findings, keep_candidates],
    );

    assert_eq!(report.verdict_id, "branch_mispredict_bound");
    assert_eq!(report.winning_stall_line, "Branch MPKI: 7.1");
    let anchors: Vec<_> = report
        .findings
        .iter()
        .filter(|finding| finding.is_primary_anchor)
        .collect();
    assert_eq!(anchors.len(), 1);
    assert_eq!(anchors[0].title, "Exact non-primary branch finding");
    assert!(report
        .proof
        .contains("Selected finding \"Exact non-primary branch finding\""));
    assert!(report.proof.contains("Branch MPKI: 7.1"));
    assert!(!report.proof.contains("8.2"));
    assert!(!report.proof.contains("99.0"));
}

#[test]
fn preferred_verdict_rejects_a_primary_with_a_mismatched_explanation() {
    fn mismatched_branch(
        _input: &DiagnosticInput,
        findings: &mut Vec<Finding>,
        _healthy: &mut Vec<HealthyCheck>,
        signals: &mut RuleSignals,
    ) {
        signals.preferred_verdict_id = Some("branch_mispredict_bound".into());
        signals.preferred_proof = Some("Requested branch evidence: 7.1 MPKI".into());
        findings.push(Finding {
            rule_id: "pmu.branch_mispredict_bound".into(),
            is_primary_anchor: true,
            severity: Severity::Hi,
            title: "Unrelated branch evidence".into(),
            why: "Different branch explanation".into(),
            observed_metrics: vec![("Branch MPKI".into(), "8.2".into())],
            ..Finding::default()
        });
    }

    fn mismatched_extension(
        input: &DiagnosticInput,
        findings: &mut Vec<Finding>,
        healthy: &mut Vec<HealthyCheck>,
        signals: &mut RuleSignals,
    ) {
        mismatched_branch(input, findings, healthy, signals);
        findings[0].rule_id = "custom.branch_evidence".into();
    }

    use zen2top_core::diagnostics::RuleEvaluator;

    for rule in [mismatched_branch as RuleEvaluator, mismatched_extension] {
        let report = DiagnosticEngine::evaluate_with_rules(&active_base_input(), &[rule]);

        assert_eq!(report.verdict_id, "branch_mispredict_bound");
        assert_eq!(report.findings[0].rule_id, "anchor.branch_mispredict_bound");
        assert!(!report.findings[1].is_primary_anchor);
        assert!(report.proof.contains("no unique callback-local finding"));
        assert!(!report.proof.contains("8.2"));
        assert_eq!(
            report.winning_stall_line,
            "Winning stall evidence unavailable"
        );
    }
}

#[test]
fn preferred_verdict_revalidates_the_finding_after_callback_mutation() {
    fn select_branch(
        _input: &DiagnosticInput,
        findings: &mut Vec<Finding>,
        _healthy: &mut Vec<HealthyCheck>,
        signals: &mut RuleSignals,
    ) {
        signals.preferred_verdict_id = Some("branch_mispredict_bound".into());
        signals.preferred_proof = Some("Selected branch evidence".into());
        findings.push(Finding {
            rule_id: "pmu.branch_mispredict_bound".into(),
            severity: Severity::Hi,
            title: "Selected branch finding".into(),
            why: "Selected branch evidence".into(),
            observed_metrics: vec![("Branch MPKI".into(), "7.1".into())],
            ..Finding::default()
        });
        findings.push(Finding {
            rule_id: "pmu.demand_dram_pointer_chase".into(),
            severity: Severity::Hi,
            title: "Unrelated DRAM finding".into(),
            observed_metrics: vec![("DRAM MPKI".into(), "12.0".into())],
            ..Finding::default()
        });
    }

    let swap_findings: RuleEvaluator = |_input, findings, _healthy, _signals| {
        findings.swap(0, 1);
    };

    let replace_selected: RuleEvaluator = |_input, findings, _healthy, _signals| {
        findings[0] = findings[1].clone();
    };

    let reordered = DiagnosticEngine::evaluate_with_rules(
        &active_base_input(),
        &[select_branch, swap_findings],
    );
    assert_eq!(reordered.findings[0].rule_id, "pmu.branch_mispredict_bound");
    assert!(reordered.findings[0].is_primary_anchor);
    assert!(reordered.proof.contains("Branch MPKI: 7.1"));
    assert_eq!(reordered.winning_stall_line, "Branch MPKI: 7.1");

    let replaced = DiagnosticEngine::evaluate_with_rules(
        &active_base_input(),
        &[select_branch, replace_selected],
    );
    assert_eq!(
        replaced.findings[0].rule_id,
        "anchor.branch_mispredict_bound"
    );
    assert!(replaced.findings[1..]
        .iter()
        .all(|finding| !finding.is_primary_anchor));
    assert!(replaced.proof.contains("no unique callback-local finding"));
    assert!(!replaced.proof.contains("12.0"));
    assert_eq!(
        replaced.winning_stall_line,
        "Winning stall evidence unavailable"
    );
}

#[test]
fn preferred_verdict_refuses_multiple_exact_matches_from_one_callback() {
    fn duplicate_exact_findings(
        _input: &DiagnosticInput,
        findings: &mut Vec<Finding>,
        _healthy: &mut Vec<HealthyCheck>,
        signals: &mut RuleSignals,
    ) {
        signals.preferred_verdict_id = Some("branch_mispredict_bound".into());
        signals.preferred_proof = Some("Duplicate branch identity proof".into());
        signals.preferred_winning_stall = Some("Untrusted duplicate stall: 99.0 MPKI".into());
        for (title, metric) in [
            ("First exact branch candidate", "7.1 branch MPKI"),
            ("Second exact branch candidate", "8.2 branch MPKI"),
        ] {
            findings.push(Finding {
                rule_id: "pmu.branch_mispredict_bound".into(),
                is_primary_anchor: false,
                severity: Severity::Hi,
                title: title.into(),
                why: "Duplicate branch identity proof".into(),
                key_metric: metric.into(),
                observed_metrics: vec![("Branch MPKI".into(), metric.into())],
                ..Finding::default()
            });
        }
    }

    let report =
        DiagnosticEngine::evaluate_with_rules(&active_base_input(), &[duplicate_exact_findings]);

    assert_eq!(report.verdict_id, "branch_mispredict_bound");
    assert_eq!(
        report.winning_stall_line,
        "Winning stall evidence unavailable"
    );
    assert!(report.proof.contains("no unique callback-local finding"));
    assert!(!report.proof.contains("7.1"));
    assert!(!report.proof.contains("8.2"));
    assert!(!report.proof.contains("99.0"));
    assert_eq!(
        report
            .findings
            .iter()
            .filter(|finding| finding.is_primary_anchor)
            .count(),
        1
    );
    assert_eq!(report.findings[0].rule_id, "anchor.branch_mispredict_bound");
}

#[test]
fn preferred_verdict_refuses_ambiguous_anchors_across_callbacks_and_keeps_fallback_honest() {
    fn first_branch_rule(
        _input: &DiagnosticInput,
        findings: &mut Vec<Finding>,
        _healthy: &mut Vec<HealthyCheck>,
        signals: &mut RuleSignals,
    ) {
        signals.preferred_verdict_id = Some("branch_mispredict_bound".into());
        signals.preferred_proof = Some("Ambiguous branch callback proof".into());
        signals.preferred_winning_stall = Some("Earlier callback stall: 7.1 branch MPKI".into());
        findings.push(Finding {
            rule_id: "pmu.branch_mispredict_bound".into(),
            is_primary_anchor: true,
            severity: Severity::Hi,
            title: "First branch candidate".into(),
            why: "Ambiguous branch callback proof".into(),
            key_metric: "7.1 branch MPKI".into(),
            observed_metrics: vec![("Branch MPKI".into(), "7.1".into())],
            ..Finding::default()
        });
    }

    fn second_branch_rule(
        _input: &DiagnosticInput,
        findings: &mut Vec<Finding>,
        _healthy: &mut Vec<HealthyCheck>,
        signals: &mut RuleSignals,
    ) {
        // Repeating the same preferred signal still leaves two compatible candidates.
        signals.preferred_verdict_id = Some("branch_mispredict_bound".into());
        signals.preferred_proof = Some("Ambiguous branch callback proof".into());
        signals.preferred_winning_stall = Some("Later callback stall: 8.2 branch MPKI".into());
        findings.push(Finding {
            rule_id: "pmu.branch_mispredict_bound".into(),
            is_primary_anchor: true,
            severity: Severity::Hi,
            title: "Second branch candidate".into(),
            why: "Ambiguous branch callback proof".into(),
            key_metric: "8.2 branch MPKI".into(),
            observed_metrics: vec![("Branch MPKI".into(), "8.2".into())],
            ..Finding::default()
        });
    }

    let report = DiagnosticEngine::evaluate_with_rules(
        &active_base_input(),
        &[first_branch_rule, second_branch_rule],
    );

    assert_eq!(report.verdict_id, "branch_mispredict_bound");
    assert_eq!(
        report.winning_stall_line,
        "Winning stall evidence unavailable"
    );
    assert!(!report.winning_stall_line.contains("Earlier callback stall"));
    assert!(!report.winning_stall_line.contains("Later callback stall"));
    assert!(!report.winning_stall_line.contains("7.1"));
    assert!(!report.winning_stall_line.contains("8.2"));
    let anchors: Vec<_> = report
        .findings
        .iter()
        .filter(|finding| finding.is_primary_anchor)
        .collect();
    assert_eq!(anchors.len(), 1);
    assert_eq!(anchors[0].rule_id, "anchor.branch_mispredict_bound");
    assert!(report.proof.contains("no unique callback-local finding"));
    assert!(!report.proof.contains("7.1"));
    assert!(!report.proof.contains("8.2"));
}

#[test]
fn preferred_verdict_refuses_existing_finding_mutated_into_second_exact_candidate() {
    let select_branch: RuleEvaluator = |_input, findings, _healthy, signals| {
        signals.preferred_verdict_id = Some("branch_mispredict_bound".into());
        signals.preferred_proof = Some("Selected branch evidence".into());
        signals.preferred_winning_stall = Some("Untrusted stall: 99.0 MPKI".into());
        findings.push(Finding {
            rule_id: "pmu.branch_mispredict_bound".into(),
            severity: Severity::Hi,
            title: "Selected branch finding".into(),
            why: "Selected branch evidence".into(),
            observed_metrics: vec![("Branch MPKI".into(), "7.1".into())],
            ..Finding::default()
        });
        findings.push(Finding {
            rule_id: "pmu.demand_dram_pointer_chase".into(),
            severity: Severity::Hi,
            title: "Previously unrelated finding".into(),
            why: "Unrelated DRAM evidence".into(),
            observed_metrics: vec![("DRAM MPKI".into(), "12.0".into())],
            ..Finding::default()
        });
    };

    let mutate_existing: RuleEvaluator = |_input, findings, _healthy, _signals| {
        let second = &mut findings[1];
        second.rule_id = "pmu.branch_mispredict_bound".into();
        second.title = "Mutated second branch candidate".into();
        second.why = "Selected branch evidence".into();
        second.key_metric = "8.2 branch MPKI".into();
        second.observed_metrics = vec![("Branch MPKI".into(), "8.2".into())];
    };

    let report = DiagnosticEngine::evaluate_with_rules(
        &active_base_input(),
        &[select_branch, mutate_existing],
    );

    assert_eq!(report.verdict_id, "branch_mispredict_bound");
    assert_eq!(
        report.winning_stall_line,
        "Winning stall evidence unavailable"
    );
    assert!(report.proof.contains("no unique callback-local finding"));
    for metric in ["7.1", "8.2", "99.0"] {
        assert!(!report.proof.contains(metric));
        assert!(!report.winning_stall_line.contains(metric));
    }
    assert_eq!(
        report
            .findings
            .iter()
            .filter(|finding| finding.is_primary_anchor)
            .count(),
        1
    );
    assert_eq!(report.findings[0].rule_id, "anchor.branch_mispredict_bound");
    assert!(report.findings[1..]
        .iter()
        .all(|finding| !finding.is_primary_anchor));
}

#[test]
fn selected_pmu_finding_proof_uses_observations_and_preserves_exact_zero_retiring() {
    let mut input = active_base_input();
    input.tier_cpi.dram = 0.65;
    input.retiring_pct = 0.0;
    input.retiring_exact = true;

    let report = DiagnosticEngine::evaluate_with_rules(&input, &[selected_pmu_finding]);

    assert_eq!(report.verdict_id, "memory_latency_bound");
    assert_eq!(report.findings.len(), 1);
    assert!(report.findings[0].is_primary_anchor);
    assert_eq!(report.findings[0].rule_id, "pmu.demand_dram_pointer_chase");
    assert_eq!(report.winning_stall_line, "DRAM MPKI: 12.0");
    assert!(report
        .proof
        .contains("Selected finding \"Demand DRAM pointer chase\""));
    assert!(report.proof.contains("DRAM MPKI: 12.0"));
    assert!(report.proof.contains("Retiring 0.0% (exact)"));
    assert!(!report.proof.contains("99.0"));
    assert!(!report.proof.contains("Static rule explanation"));
}

#[test]
fn selected_win32_finding_proof_uses_observed_metrics_and_marks_retiring_unavailable() {
    let mut input = active_base_input();
    input.no_pmu = true;
    input.hard_page_faults_per_sec = 25.0;
    input.avail_phys_pct = 4.2;
    input
        .available_metrics
        .extend(["hard_page_faults_per_sec".into(), "avail_phys_pct".into()]);
    input
        .available_metrics
        .retain(|metric| metric != "retiring_pct");

    let report = DiagnosticEngine::evaluate(&input);

    assert_eq!(report.verdict_id, "win32_hard_page_faults");
    assert_eq!(report.findings[0].rule_id, "win32.hard_page_faults");
    assert!(report.findings[0].is_primary_anchor);
    assert!(report
        .proof
        .contains("Selected finding \"Hard Page Faults / Critical Physical RAM Pressure\""));
    assert!(report.proof.contains("25.0 hard faults/s"));
    assert!(report.proof.contains("4.2% available RAM"));
    assert!(report.proof.contains("Retiring unavailable"));
}

#[test]
fn equal_why_findings_keep_the_exact_selected_identity_and_evidence() {
    let mut input = active_base_input();
    input.tier_cpi.dram = 0.65;

    let report = DiagnosticEngine::evaluate_with_rules(&input, &[equal_why_findings]);

    assert_eq!(report.verdict_id, "memory_latency_bound");
    let selected = report
        .findings
        .iter()
        .find(|finding| finding.is_primary_anchor)
        .expect("the selected finding remains the primary anchor");
    assert_eq!(selected.title, "Selected higher impact candidate");
    assert_eq!(selected.key_metric, "20.0 DRAM MPKI");
    assert!(report
        .proof
        .contains("Selected finding \"Selected higher impact candidate\""));
    assert!(report.proof.contains("20.0 DRAM MPKI"));
    assert!(!report.proof.contains("10.0 DRAM MPKI"));
    assert!(!report.proof.contains("same static explanation"));
}
#[test]
fn configured_thresholds_cannot_weaken_hard_floors_or_invent_activity() {
    let mut input = active_base_input();
    input.config.advisor.min_samples = 0;
    input.config.advisor.min_avg_c0_pct = 0.0;
    input.config.advisor.min_inst_per_sec = 0.0;
    input.sample_count = 9;
    assert!(!DiagnosticEngine::evaluate(&input).ready);
    input.sample_count = 10;
    input.avg_c0_pct = 9.9;
    input.inst_per_sec = 1.49e9;
    assert!(!DiagnosticEngine::evaluate(&input).ready);
    input.avg_c0_pct = 80.0;
    input.available_metrics.retain(|m| m != "avg_c0_pct");
    assert!(!DiagnosticEngine::evaluate(&input).ready);
    input.available_metrics.push("avg_c0_pct".into());
    input.avg_c0_pct = f64::NAN;
    assert!(!DiagnosticEngine::evaluate(&input).ready);
}

#[test]
fn gpu_headroom_requires_measured_cpu_coverage() {
    let mut input = active_base_input();
    input.gpu_3d_pct = Some(98.0);
    input.core_c0_pct = vec![20.0, 30.0];
    assert!(!DiagnosticEngine::evaluate(&input).gpu_bound);
    set_cpu_activity(&mut input, &[20.0, 30.0]);
    assert!(DiagnosticEngine::evaluate(&input).gpu_bound);
    input.cpu_topology[1].logical_cpu = input.cpu_topology[0].logical_cpu;
    assert!(!DiagnosticEngine::evaluate(&input).gpu_bound);
}
