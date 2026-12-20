use zen2top_core::diagnostics::{DiagnosticEngine, DiagnosticInput, EstGain, Severity};
use zen2top_core::packs::{MetricPack, PresetId};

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

fn base_win32_input() -> DiagnosticInput {
    DiagnosticInput {
        enabled_packs: PresetId::Balanced.packs().to_vec(),
        available_metrics: vec!["avg_c0_pct".into()],
        no_pmu: true,
        sample_count: 12,
        avg_c0_pct: 55.0,
        inst_per_sec: 3.0e9,
        ipc: 1.4,
        actual_cpi: 0.71,
        modeled_cpi: 0.50,
        retiring_pct: 28.0,
        ..DiagnosticInput::default()
    }
}

fn assert_all_win32_gains_qualitative(input: &DiagnosticInput) {
    let report = DiagnosticEngine::evaluate(input);
    for f in report
        .findings
        .iter()
        .filter(|f| f.rule_id.starts_with("win32."))
    {
        match &f.est_gain {
            EstGain::Qualitative { label, detail } => {
                assert!(
                    !label.is_empty(),
                    "empty qualitative label on {}",
                    f.rule_id
                );
                assert!(
                    !detail.is_empty(),
                    "empty qualitative detail on {}",
                    f.rule_id
                );
                assert!(
                    !label.contains("IPC"),
                    "unexpected IPC gain on {}",
                    f.rule_id
                );
            }
            other => panic!(
                "expected Qualitative est_gain on {}, got {other:?}",
                f.rule_id
            ),
        }
    }
}

#[test]
fn gpu_bound_fires_only_when_gpu_saturated_and_cpu_below_75() {
    let mut gpu_bound = base_win32_input();
    gpu_bound.gpu_3d_pct = Some(97.0);
    set_cpu_activity(&mut gpu_bound, &[74.9, 30.0, 20.0]);
    let r = DiagnosticEngine::evaluate(&gpu_bound);
    assert!(r.gpu_bound);
    assert_eq!(r.verdict_id, "gpu_bound");
    assert!(r.findings.iter().any(|f| f.rule_id == "win32.gpu_bound"));
    assert_all_win32_gains_qualitative(&gpu_bound);

    let mut cpu_hot = base_win32_input();
    cpu_hot.gpu_3d_pct = Some(99.0);
    set_cpu_activity(&mut cpu_hot, &[75.0, 40.0]);
    let r_hot = DiagnosticEngine::evaluate(&cpu_hot);
    assert!(!r_hot.gpu_bound);
    assert_ne!(r_hot.verdict_id, "gpu_bound");
    assert!(!r_hot
        .findings
        .iter()
        .any(|f| f.rule_id == "win32.gpu_bound"));
    assert!(!r_hot
        .verified_healthy
        .iter()
        .any(|h| h.rule_id == "win32.gpu_bound"));
}

#[test]
fn dpc_irq_collision_requires_same_hot_core_intersection() {
    // Disjoint cores: CPU0 is hot (80% C0, 1% DPC), CPU1 has high DPC (20% C0, 12% DPC).
    let mut disjoint = base_win32_input();
    set_cpu_activity(&mut disjoint, &[80.0, 20.0]);
    for ((cpu, dpc), irq) in disjoint
        .cpu_topology
        .iter_mut()
        .zip([1.0, 10.0])
        .zip([0.0, 2.0])
    {
        cpu.dpc_pct = Some(dpc);
        cpu.irq_pct = Some(irq);
    }
    let r_disjoint = DiagnosticEngine::evaluate(&disjoint);
    assert!(!r_disjoint
        .findings
        .iter()
        .any(|f| f.rule_id == "win32.dpc_irq_collision"));
    assert!(r_disjoint
        .verified_healthy
        .iter()
        .any(|h| h.rule_id == "win32.dpc_irq_collision" && h.observed_summary.contains("1.0%")));

    // Intersection on CPU1: C0 >= 60% AND DPC+IRQ >= 5%.
    let mut same_core = base_win32_input();
    set_cpu_activity(&mut same_core, &[40.0, 60.0]);
    for ((cpu, dpc), irq) in same_core
        .cpu_topology
        .iter_mut()
        .zip([10.0, 3.5])
        .zip([2.0, 1.5])
    {
        cpu.dpc_pct = Some(dpc);
        cpu.irq_pct = Some(irq);
    }
    let r_hit = DiagnosticEngine::evaluate(&same_core);
    let f = r_hit
        .findings
        .iter()
        .find(|f| f.rule_id == "win32.dpc_irq_collision")
        .expect("same-core DPC/IRQ collision should fire");
    assert_eq!(f.severity, Severity::Md);
    assert!(f.title.contains("CPU1"));
    assert_all_win32_gains_qualitative(&same_core);
}

#[test]
fn all_remaining_win32_etw_rules_trigger_and_use_qualitative_gains() {
    let mut input = base_win32_input();
    input.no_pmu = false;
    input.enabled_packs = vec![MetricPack::ItlbFull];
    input.noisy_neighbors = vec![
        ("System Idle Process".into(), 0, 80.0),
        ("indexer.exe".into(), 4242, 4.5), // 4.5% * 12 = 54% of 1 core
    ];
    input.available_metrics.push("noisy_neighbors".into());
    input.available_metrics.push("logical_cpus".into());
    input.priority_class = "BELOW_NORMAL".into();
    input.available_metrics.push("priority_class".into());
    input.ecoqos_active = Some(true);
    input.avail_phys_pct = 4.2;
    input.available_metrics.push("avail_phys_pct".into());
    input.commit_pct = 91.0;
    input.available_metrics.push("commit_pct".into());
    input.hard_page_faults_per_sec = 25.0;
    input
        .available_metrics
        .push("hard_page_faults_per_sec".into());
    input.target_huge_mib = 512.0;
    input.available_metrics.push("target_huge_mib".into());
    input.ctx_sw_per_sec = 62_000.0;
    input.available_metrics.push("ctx_sw_per_sec".into());
    input.sync_wait_pct = 48.0;
    input.available_metrics.push("sync_wait_pct".into());
    input.top_wait_reason = "WrPageIn".into();
    input.available_metrics.push("top_wait_reason".into());
    input.composed_flip_pct = Some(88.0);
    input.l2_itlb_mpki = 0.55;
    input.available_metrics.push("l2_itlb_mpki".into());
    input.image_large_2m_pct = 82.0;
    input.available_metrics.push("image_large_2m_pct".into());
    input.jit_exec_4k_mib = 14.0;
    input.available_metrics.push("jit_exec_4k_mib".into());
    input.disk_read_mb_s = 95.0;
    input.available_metrics.push("disk_read_mb_s".into());
    input.disk_read_iops = 1400.0;
    input.available_metrics.push("disk_read_iops".into());
    input.frametime_spikes = 12;
    input.available_metrics.push("frametime_spikes".into());

    let report = DiagnosticEngine::evaluate(&input);
    for expected_id in [
        "win32.noisy_neighbor",
        "win32.priority_ecoqos",
        "win32.hard_page_faults",
        "win32.ctx_sw_lock_storm",
        "win32.composed_flip",
        "win32.jit_4k_itlb_residual",
        "win32.disk_io_stall",
        "win32.frametime_spike_correlator",
    ] {
        assert!(
            report.findings.iter().any(|f| f.rule_id == expected_id),
            "missing expected finding {expected_id}"
        );
    }
    let spike = report
        .findings
        .iter()
        .find(|f| f.rule_id == "win32.frametime_spike_correlator")
        .unwrap();
    assert_eq!(spike.severity, Severity::Info);
    assert!(spike.why.contains("no aligned event buckets"));
    assert!(!spike.why.contains("disk read I/O"));

    let pf = report
        .findings
        .iter()
        .find(|f| f.rule_id == "win32.hard_page_faults")
        .unwrap();
    assert!(pf.action.contains("locked huge pages"));
    assert_all_win32_gains_qualitative(&input);
}

#[test]
fn tab7_profiler_note_enriches_matching_findings_and_verified_healthy_populates() {
    let mut triggered = base_win32_input();
    triggered.no_pmu = false;
    triggered.enabled_packs = vec![MetricPack::ItlbFull];
    triggered.gpu_3d_pct = Some(98.0);
    set_cpu_activity(&mut triggered, &[50.0, 40.0]);
    triggered.ctx_sw_per_sec = 75_000.0;
    triggered.available_metrics.push("ctx_sw_per_sec".into());
    triggered.sync_wait_pct = 55.0;
    triggered.available_metrics.push("sync_wait_pct".into());
    triggered.l2_itlb_mpki = 0.60;
    triggered.available_metrics.push("l2_itlb_mpki".into());
    triggered.image_large_2m_pct = 85.0;
    triggered
        .available_metrics
        .push("image_large_2m_pct".into());
    triggered.jit_exec_4k_mib = 16.0;
    triggered.available_metrics.push("jit_exec_4k_mib".into());
    triggered.frametime_spikes = 7;
    triggered.available_metrics.push("frametime_spikes".into());
    triggered.top_on_cpu_fn = Some("jit_runtime.dll!compile_hot_trace (31.4% self)".into());
    triggered.top_off_cpu_wait =
        Some("RtlEnterCriticalSection (52% blocked, woken by Worker)".into());

    let r = DiagnosticEngine::evaluate(&triggered);
    let lock = r
        .findings
        .iter()
        .find(|f| f.rule_id == "win32.ctx_sw_lock_storm")
        .unwrap();
    assert_eq!(
        lock.profiler_note.as_deref(),
        Some("Window-wide profiler context (not causal attribution): RtlEnterCriticalSection (52% blocked, woken by Worker)")
    );
    let jit = r
        .findings
        .iter()
        .find(|f| f.rule_id == "win32.jit_4k_itlb_residual")
        .unwrap();
    assert_eq!(
        jit.profiler_note.as_deref(),
        Some("Window-wide profiler context (not causal attribution): jit_runtime.dll!compile_hot_trace (31.4% self)")
    );
    let spike = r
        .findings
        .iter()
        .find(|f| f.rule_id == "win32.frametime_spike_correlator")
        .unwrap();
    assert_eq!(
        spike.profiler_note.as_deref(),
        Some("Window-wide profiler context (not causal attribution): RtlEnterCriticalSection (52% blocked, woken by Worker)")
    );
    let gpu = r
        .findings
        .iter()
        .find(|f| f.rule_id == "win32.gpu_bound")
        .unwrap();
    assert!(gpu.profiler_note.is_none());

    // Healthy Win32 snapshot populates Verified Healthy strip with observed summaries.
    let mut healthy_input = base_win32_input();
    healthy_input.gpu_3d_pct = Some(52.0);
    set_cpu_activity(&mut healthy_input, &[65.0, 45.0]);
    for ((cpu, dpc), irq) in healthy_input
        .cpu_topology
        .iter_mut()
        .zip([1.2, 0.4])
        .zip([0.3, 0.1])
    {
        cpu.dpc_pct = Some(dpc);
        cpu.irq_pct = Some(irq);
    }
    healthy_input.priority_class = "NORMAL".into();
    healthy_input
        .available_metrics
        .push("priority_class".into());
    healthy_input.ecoqos_active = Some(false);
    healthy_input.avail_phys_pct = 42.0;
    healthy_input
        .available_metrics
        .push("avail_phys_pct".into());
    healthy_input.hard_page_faults_per_sec = 0.0;
    healthy_input
        .available_metrics
        .push("hard_page_faults_per_sec".into());
    healthy_input.ctx_sw_per_sec = 12_000.0;
    healthy_input
        .available_metrics
        .push("ctx_sw_per_sec".into());
    healthy_input.sync_wait_pct = 8.0;
    healthy_input.available_metrics.push("sync_wait_pct".into());
    healthy_input.composed_flip_pct = Some(0.0);
    healthy_input.disk_read_mb_s = 1.5;
    healthy_input
        .available_metrics
        .push("disk_read_mb_s".into());
    healthy_input.disk_read_iops = 20.0;
    healthy_input
        .available_metrics
        .push("disk_read_iops".into());
    healthy_input.frametime_spikes = 0;
    healthy_input
        .available_metrics
        .push("frametime_spikes".into());

    healthy_input
        .available_metrics
        .push("noisy_neighbors".into()); // observed empty list
    let clean = DiagnosticEngine::evaluate(&healthy_input);
    assert_eq!(clean.verdict_id, "win32_only_clear");
    assert!(clean.findings.is_empty());
    for expected_healthy in [
        "win32.gpu_bound",
        "win32.dpc_irq_collision",
        "win32.noisy_neighbor",
        "win32.priority_ecoqos",
        "win32.hard_page_faults",
        "win32.ctx_sw_lock_storm",
        "win32.composed_flip",
        "win32.disk_io_stall",
        "win32.frametime_spike_correlator",
    ] {
        let chk = clean
            .verified_healthy
            .iter()
            .find(|h| h.rule_id == expected_healthy)
            .unwrap_or_else(|| panic!("missing healthy check {expected_healthy}"));
        assert!(!chk.observed_summary.is_empty());
    }
}

#[test]
fn edge_cases_pack_gating_zero_ram_defaults_and_uncorrelated_spikes() {
    // Default unpopulated RAM fields must not false-trigger hard_page_faults, and missing ItlbFull gates JIT rule.
    let mut base = base_win32_input();
    base.enabled_packs = vec![MetricPack::DcDemand];
    base.l2_itlb_mpki = 1.2;
    base.available_metrics.push("l2_itlb_mpki".into());
    base.image_large_2m_pct = 90.0;
    base.available_metrics.push("image_large_2m_pct".into());
    base.jit_exec_4k_mib = 32.0;
    base.available_metrics.push("jit_exec_4k_mib".into());
    base.frametime_spikes = 6;
    base.available_metrics.push("frametime_spikes".into());
    base.top_on_cpu_fn = Some("app.exe!render_pass (24% self)".into());
    let r = DiagnosticEngine::evaluate(&base);
    assert!(!r
        .findings
        .iter()
        .any(|f| f.rule_id == "win32.hard_page_faults"));
    assert!(!r
        .findings
        .iter()
        .any(|f| f.rule_id == "win32.jit_4k_itlb_residual"));
    let spike = r
        .findings
        .iter()
        .find(|f| f.rule_id == "win32.frametime_spike_correlator")
        .unwrap();
    assert_eq!(spike.severity, Severity::Info);
    assert_eq!(
        spike.profiler_note.as_deref(),
        Some(
            "Window-wide profiler context (not causal attribution): app.exe!render_pass (24% self)"
        )
    );

    // Heavy disk I/O triggers even without secondary symptoms; DPC+IRQ >= 8% escalates to Hi.
    let mut hi_case = base_win32_input();
    hi_case.disk_read_mb_s = 160.0;
    hi_case.available_metrics.push("disk_read_mb_s".into());
    set_cpu_activity(&mut hi_case, &[70.0]);
    for ((cpu, dpc), irq) in hi_case.cpu_topology.iter_mut().zip([6.0]).zip([2.5]) {
        cpu.dpc_pct = Some(dpc);
        cpu.irq_pct = Some(irq);
    }
    let r_hi = DiagnosticEngine::evaluate(&hi_case);
    assert_eq!(
        r_hi.findings
            .iter()
            .find(|f| f.rule_id == "win32.dpc_irq_collision")
            .unwrap()
            .severity,
        Severity::Hi
    );
    assert!(!r_hi
        .findings
        .iter()
        .any(|f| f.rule_id == "win32.disk_io_stall"));
}

#[test]
fn no_pmu_active_win32_findings_never_emit_clear_verdict() {
    // High-severity Win32 finding under --no-pmu selects matching Win32 bottleneck verdict.
    let mut hi_mem = base_win32_input();
    hi_mem.hard_page_faults_per_sec = 25.0;
    hi_mem
        .available_metrics
        .push("hard_page_faults_per_sec".into());
    hi_mem.avail_phys_pct = 4.2;
    hi_mem.available_metrics.push("avail_phys_pct".into());
    hi_mem.commit_pct = 91.0;
    hi_mem.available_metrics.push("commit_pct".into());
    let r_mem = DiagnosticEngine::evaluate(&hi_mem);
    assert!(r_mem.ready && r_mem.evidence_gate_passed);
    assert_ne!(r_mem.verdict_id, "win32_only_clear");
    assert_eq!(r_mem.verdict_id, "win32_hard_page_faults");
    assert!(!r_mem.verdict_label.contains("Clear"));
    assert!(!r_mem
        .winning_stall_line
        .contains("No Win32 OS bottleneck detected"));
    assert!(r_mem.proof.contains("25.0") && r_mem.proof.contains("4.2%"));

    // Medium-severity Win32 finding under --no-pmu also overrides win32_only_clear.
    let mut md_flip = base_win32_input();
    md_flip.composed_flip_pct = Some(88.0);
    let r_flip = DiagnosticEngine::evaluate(&md_flip);
    assert_ne!(r_flip.verdict_id, "win32_only_clear");
    assert_eq!(r_flip.verdict_id, "win32_composed_flip");
    assert!(!r_flip
        .winning_stall_line
        .contains("No Win32 OS bottleneck detected"));
    assert!(r_flip.proof.contains("88.0%"));

    // Highest severity/impact finding determines the verdict when multiple Win32 rules fire.
    let mut multi = base_win32_input();
    multi.composed_flip_pct = Some(90.0);
    set_cpu_activity(&mut multi, &[70.0]);
    for ((cpu, dpc), irq) in multi.cpu_topology.iter_mut().zip([7.0]).zip([2.5]) {
        cpu.dpc_pct = Some(dpc);
        cpu.irq_pct = Some(irq);
    }
    let r_multi = DiagnosticEngine::evaluate(&multi);
    assert_eq!(r_multi.verdict_id, "win32_dpc_irq_collision");
    assert!(r_multi.proof.contains("CPU0") && r_multi.proof.contains("9.5%"));

    // Info-only findings (e.g. uncorrelated frametime spikes) still allow win32_only_clear.
    let mut info_only = base_win32_input();
    info_only.frametime_spikes = 6;
    info_only.available_metrics.push("frametime_spikes".into());
    let r_info = DiagnosticEngine::evaluate(&info_only);
    assert_eq!(r_info.verdict_id, "win32_only_clear");

    // GPU-bound continues to take precedence over other Win32 findings under --no-pmu.
    let mut gpu_and_qos = base_win32_input();
    gpu_and_qos.gpu_3d_pct = Some(98.0);
    set_cpu_activity(&mut gpu_and_qos, &[65.0, 20.0]);
    gpu_and_qos.priority_class = "BELOW_NORMAL".into();
    gpu_and_qos.available_metrics.push("priority_class".into());
    let r_gpu = DiagnosticEngine::evaluate(&gpu_and_qos);
    assert_eq!(r_gpu.verdict_id, "gpu_bound");
}

#[test]
fn hard_page_faults_pop_guard_ignores_target_fields_when_ram_pcts_unpopulated() {
    let mut target_only = base_win32_input();
    target_only.target_present = true;
    target_only.target_ws_mib = 2048.0;
    target_only.soft_page_faults_per_sec = 4500.0;
    target_only.avail_phys_pct = 0.0;
    target_only.available_metrics.push("avail_phys_pct".into());
    target_only.commit_pct = 0.0;
    target_only.available_metrics.push("commit_pct".into());
    target_only.hard_page_faults_per_sec = 0.0;
    target_only
        .available_metrics
        .push("hard_page_faults_per_sec".into());
    target_only
        .available_metrics
        .retain(|m| m != "avail_phys_pct" && m != "commit_pct" && m != "hard_page_faults_per_sec");
    let r_clean = DiagnosticEngine::evaluate(&target_only);
    assert!(!r_clean
        .findings
        .iter()
        .any(|f| f.rule_id == "win32.hard_page_faults"));
    assert!(!r_clean
        .verified_healthy
        .iter()
        .any(|h| h.rule_id == "win32.hard_page_faults"));
    assert_eq!(r_clean.verdict_id, "win32_only_clear");

    // Genuine 0.0% free physical RAM with populated commit_pct > 0.0 must still fire Hi.
    let mut real_exhaustion = target_only;
    real_exhaustion.commit_pct = 98.5;
    real_exhaustion
        .available_metrics
        .push("avail_phys_pct".into());
    real_exhaustion.available_metrics.push("commit_pct".into());
    let r_real = DiagnosticEngine::evaluate(&real_exhaustion);
    let pf = r_real
        .findings
        .iter()
        .find(|f| f.rule_id == "win32.hard_page_faults")
        .expect("populated commit_pct with 0% avail RAM should fire");
    assert_eq!(pf.severity, Severity::Hi);
    assert_eq!(r_real.verdict_id, "win32_hard_page_faults");
}
#[test]
fn missing_interrupts_or_qos_do_not_certify_health() {
    let mut input = base_win32_input();
    set_cpu_activity(&mut input, &[0.0, 90.0]);
    input.cpu_topology[0].dpc_pct = Some(0.0);
    input.cpu_topology[0].irq_pct = Some(0.0);
    input.priority_class = "NORMAL".into();
    input.available_metrics.push("priority_class".into());
    let report = DiagnosticEngine::evaluate(&input);
    for id in [
        "win32.dpc_irq_collision",
        "win32.priority_ecoqos",
        "win32.noisy_neighbor",
    ] {
        assert!(
            !report.verified_healthy.iter().any(|h| h.rule_id == id),
            "{id}"
        );
    }
    input.cpu_topology[1].dpc_pct = Some(0.0);
    input.cpu_topology[1].irq_pct = Some(0.0);
    input.ecoqos_active = Some(false);
    input.available_metrics.push("noisy_neighbors".into());
    let report = DiagnosticEngine::evaluate(&input);
    for id in [
        "win32.dpc_irq_collision",
        "win32.priority_ecoqos",
        "win32.noisy_neighbor",
    ] {
        assert!(
            report.verified_healthy.iter().any(|h| h.rule_id == id),
            "{id}"
        );
    }
}

#[test]
fn noisy_neighbor_requires_cpu_count_for_per_core_equivalent() {
    let mut input = base_win32_input();
    input.noisy_neighbors = vec![("indexer.exe".into(), 42, 4.5)];
    input.available_metrics.push("noisy_neighbors".into());
    let unknown = DiagnosticEngine::evaluate(&input);
    assert!(!unknown
        .findings
        .iter()
        .any(|f| f.rule_id == "win32.noisy_neighbor"));
    assert!(!unknown
        .verified_healthy
        .iter()
        .any(|h| h.rule_id == "win32.noisy_neighbor"));
    input.available_metrics.push("logical_cpus".into());
    let known = DiagnosticEngine::evaluate(&input);
    assert!(known
        .findings
        .iter()
        .any(|f| f.rule_id == "win32.noisy_neighbor"));
}

#[test]
fn noisy_neighbor_excludes_only_the_target_pid_not_its_executable_name() {
    let mut input = base_win32_input();
    input.target_name = Some("worker.exe".into());
    input.target_pid = Some(4242);
    input.noisy_neighbors = vec![
        ("worker.exe".into(), 4242, 50.0),
        ("worker.exe".into(), 999, 20.0),
    ];
    input.available_metrics.push("noisy_neighbors".into());
    let report = DiagnosticEngine::evaluate(&input);
    let finding = report
        .findings
        .iter()
        .find(|f| f.rule_id == "win32.noisy_neighbor")
        .unwrap();
    assert!(finding.key_metric.contains("999"));
}

#[test]
fn name_only_target_is_ambiguous_but_other_processes_can_be_identified() {
    let mut input = base_win32_input();
    input.target_present = true;
    input
        .available_metrics
        .extend(["noisy_neighbors".into(), "logical_cpus".into()]);
    input.noisy_neighbors = vec![
        ("worker.exe".into(), 4242, 50.0),
        ("other.exe".into(), 999, 0.1),
    ];
    for (target, candidate) in [
        (" Worker.EXE ", "worker.exe"),
        (r"C:\app\Worker.EXE", "worker.exe"),
        ("Žlutý.exe", r"C:\app\žlutý.exe"),
    ] {
        input.target_name = Some(target.into());
        input.noisy_neighbors[0].0 = candidate.into();
        let report = DiagnosticEngine::evaluate(&input);
        assert!(
            !report
                .findings
                .iter()
                .any(|f| f.rule_id == "win32.noisy_neighbor"),
            "{target}"
        );
        assert!(
            !report
                .verified_healthy
                .iter()
                .any(|h| h.rule_id == "win32.noisy_neighbor"),
            "{target}"
        );
    }

    input.noisy_neighbors[1].2 = 20.0;
    let report = DiagnosticEngine::evaluate(&input);
    let finding = report
        .findings
        .iter()
        .find(|f| f.rule_id == "win32.noisy_neighbor")
        .unwrap();
    assert!(finding.key_metric.contains("999"));
    assert!(!finding.action.contains("4242"));

    input.noisy_neighbors.pop();
    input.target_pid = Some(4242);
    let report = DiagnosticEngine::evaluate(&input);
    assert!(!report
        .findings
        .iter()
        .any(|f| f.rule_id == "win32.noisy_neighbor"));
    assert!(report
        .verified_healthy
        .iter()
        .any(|h| h.rule_id == "win32.noisy_neighbor"));
}

#[test]
fn ctx_sw_lock_storm_catches_core_scaled_worker_oversubscription_with_heavy_sync_waits() {
    // 6-core (12 logical CPU) Ryzen 5 3600X: 43,799 ctx/s with 88.1% sync waits exceeds 24,000 ctx/s @ >=75% sync.
    let mut input = base_win32_input();
    set_cpu_activity(&mut input, &[60.0; 12]);
    input.ctx_sw_per_sec = 43_799.0;
    input.sync_wait_pct = 88.1;
    input.available_metrics.push("ctx_sw_per_sec".into());
    input.available_metrics.push("sync_wait_pct".into());

    let report = DiagnosticEngine::evaluate(&input);
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.rule_id == "win32.ctx_sw_lock_storm"),
        "expected core-scaled ctx_sw_lock_storm at 43.8k ctx/s and 88.1% sync wait"
    );

    // Same ctx/s but moderate sync wait (<75%) below 50k stays healthy.
    let mut moderate_sync = input.clone();
    moderate_sync.sync_wait_pct = 50.0;
    assert!(!DiagnosticEngine::evaluate(&moderate_sync)
        .findings
        .iter()
        .any(|f| f.rule_id == "win32.ctx_sw_lock_storm"));

    // Below 6 * 4,000 = 24,000 ctx/s stays healthy even with high sync wait.
    let mut low_switches = input;
    low_switches.ctx_sw_per_sec = 20_000.0;
    assert!(!DiagnosticEngine::evaluate(&low_switches)
        .findings
        .iter()
        .any(|f| f.rule_id == "win32.ctx_sw_lock_storm"));
}

#[test]
fn disk_io_stall_fires_for_unbuffered_io_waits_and_avoids_false_positives() {
    // Unbuffered direct I/O (`FILE_FLAG_NO_BUFFERING`) produces WrQueue / WrResource / Executive / UserRequest
    // alongside high read throughput/IOPS.
    for reason in [
        "WrPageIn",
        "WrQueue",
        "WrResource",
        "Executive",
        "UserRequest",
    ] {
        let mut input = base_win32_input();
        input.disk_read_mb_s = 2546.1;
        input.disk_read_iops = 2546.0;
        input.top_wait_reason = reason.into();
        input.available_metrics.extend([
            "disk_read_mb_s".into(),
            "disk_read_iops".into(),
            "top_wait_reason".into(),
        ]);
        let report = DiagnosticEngine::evaluate(&input);
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.rule_id == "win32.disk_io_stall"),
            "expected win32.disk_io_stall for top_wait_reason={reason} at 2546 MB/s"
        );
    }

    // Low disk throughput with WrQueue (e.g. ctxsw-storm / compute / network) must stay healthy.
    let mut low_io_wrqueue = base_win32_input();
    low_io_wrqueue.disk_read_mb_s = 1.2;
    low_io_wrqueue.disk_read_iops = 12.0;
    low_io_wrqueue.top_wait_reason = "WrQueue".into();
    low_io_wrqueue.available_metrics.extend([
        "disk_read_mb_s".into(),
        "disk_read_iops".into(),
        "top_wait_reason".into(),
    ]);
    let low_report = DiagnosticEngine::evaluate(&low_io_wrqueue);
    assert!(!low_report
        .findings
        .iter()
        .any(|f| f.rule_id == "win32.disk_io_stall"));
    assert!(low_report
        .verified_healthy
        .iter()
        .any(|h| h.rule_id == "win32.disk_io_stall"));

    // High disk reads with non-I/O sleep wait (DelayExecution) must not false-positive.
    let mut non_io_wait = base_win32_input();
    non_io_wait.disk_read_mb_s = 200.0;
    non_io_wait.disk_read_iops = 2000.0;
    non_io_wait.top_wait_reason = "DelayExecution".into();
    non_io_wait.available_metrics.extend([
        "disk_read_mb_s".into(),
        "disk_read_iops".into(),
        "top_wait_reason".into(),
    ]);
    assert!(!DiagnosticEngine::evaluate(&non_io_wait)
        .findings
        .iter()
        .any(|f| f.rule_id == "win32.disk_io_stall"));
}
