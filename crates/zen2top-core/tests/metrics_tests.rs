use zen2top_core::config::Zen2Config;
use zen2top_core::csv_parser::{
    parse_report_core_csv, parse_report_l3_csv, CoreCounters, CoreCsvRow, CounterId,
    CsvSampleOptions, ParsedL3Csv,
};
use zen2top_core::diagnostics::TierCpiSummary;
use zen2top_core::metrics::{
    aggregate_smt_pairs, classify_smt_pair, compute_core_metrics, compute_cpi_stack,
    compute_retiring, compute_throughput, summarize_ccx, MetricHistory, RingBuffer, SmtPairState,
};
use zen2top_core::packs::MetricPack;

fn approx(a: f64, b: f64) {
    assert!((a - b).abs() < 1e-9, "expected {a} ~= {b}");
}

#[test]
fn throughput_reports_rates_ipc_cpi_and_never_nan() {
    let c = CoreCounters {
        present: [CounterId::Inst, CounterId::Aperf].into_iter().collect(),
        inst: 6e9,
        aperf: 4e9,
        ..CoreCounters::default()
    };
    let t = compute_throughput(&c, 2.0);
    approx(t.inst_per_sec, 3e9);
    approx(t.cyc_per_sec, 2e9);
    approx(t.ipc, 1.5);
    approx(t.actual_cpi, 4.0 / 6.0);

    // `cycles` is used only when `aperf` is absent.
    let fallback = CoreCounters {
        present: [CounterId::Inst, CounterId::Cycles].into_iter().collect(),
        inst: 3e9,
        cycles: 6e9,
        ..CoreCounters::default()
    };
    approx(compute_throughput(&fallback, 1.0).ipc, 0.5);

    let zero = compute_throughput(&CoreCounters::default(), 0.0);
    assert!(!zero.ipc_valid && !zero.actual_cpi_valid && !zero.inst_per_sec_valid);
}

#[test]
fn retiring_is_exact_with_pack_and_estimated_without() {
    let c = CoreCounters {
        present: [CounterId::Inst, CounterId::Aperf, CounterId::RetUops]
            .into_iter()
            .collect(),
        inst: 6e9,
        aperf: 4e9,
        ret_uops: 9e9,
        ..CoreCounters::default()
    };
    let cfg = Zen2Config::default();

    // Exact: 9e9 / (6 * 4e9) = 37.5%.
    let exact = compute_core_metrics(&c, &cfg, &[MetricPack::ExactRetiring], None, 1.0);
    assert!(exact.retiring.exact);
    approx(exact.retiring.pct, 37.5);

    // Estimated: IPC 1.5 * 1.15 / 6 = 28.75%, and ret_uops must be ignored.
    let est = compute_core_metrics(&c, &cfg, &[MetricPack::Branches], None, 1.0);
    assert!(!est.retiring.exact);
    approx(est.retiring.pct, 28.75);

    // The uops-per-inst factor comes from config.
    approx(compute_retiring(&c, 2.0, false).pct, 50.0);
    // Never exceeds the 6-wide limit.
    let over = CoreCounters {
        present: [CounterId::Aperf, CounterId::RetUops].into_iter().collect(),
        aperf: 1e9,
        ret_uops: 9e9,
        ..CoreCounters::default()
    };
    approx(compute_retiring(&over, 1.15, true).pct, 100.0);
}

#[test]
fn exclusive_tiers_clamp_multiplexed_skew_to_zero() {
    let cfg = Zen2Config::default();
    // Multiplexing skew: L2 misses exceed L1 misses.
    let skewed = CoreCounters {
        present: [
            CounterId::Inst,
            CounterId::Aperf,
            CounterId::L1DcMiss,
            CounterId::L2DcMiss,
            CounterId::L1IcMiss,
            CounterId::L2IcMiss,
        ]
        .into_iter()
        .collect(),
        inst: 1e6,
        aperf: 1e6,
        l1_dc_miss: 1000.0,
        l2_dc_miss: 3000.0,
        l1_ic_miss: 10.0,
        l2_ic_miss: 50.0,
        ..CoreCounters::default()
    };
    let s = compute_cpi_stack(&skewed, &cfg.latencies, None);
    assert_eq!(s.l2_dc.mpki, 0.0);
    assert_eq!(s.l2_dc.cpi, 0.0);
    assert_eq!(s.l2_ic.mpki, 0.0);
    assert_eq!(s.l2_ic.cpi, 0.0);
    // l2_ic_miss = 50 per 1M inst = 0.05 MPKI * 39 cyc L3 hit / 1000 = 0.00195 CPI.
    approx(s.l2_ic_l3.mpki, 0.05);
    approx(s.l2_ic_l3.cpi, 0.00195);
    approx(s.modeled_cpi, 0.00195);
    assert!(s.l2_dc.valid && s.l2_ic.valid && s.l2_ic_l3.valid);
    assert!(!s.modeled_complete);

    // Normal case: (5000 - 2000) per 1M inst = 3.0 MPKI * 12 cyc L2 hit / 1000 = 0.036 CPI.
    let normal = CoreCounters {
        l1_dc_miss: 5000.0,
        l2_dc_miss: 2000.0,
        ..skewed
    };
    let n = compute_cpi_stack(&normal, &cfg.latencies, None);
    approx(n.l2_dc.mpki, 3.0);
    approx(n.l2_dc.cpi, 0.036);
}

#[test]
fn dram_tier_prefers_valid_live_latency_over_config_fallback() {
    let cfg = Zen2Config::default();
    let c = CoreCounters {
        present: [CounterId::Inst, CounterId::Aperf, CounterId::DcDemDram]
            .into_iter()
            .collect(),
        inst: 1e6,
        aperf: 1e6,
        dc_dem_dram: 2000.0,
        ..CoreCounters::default()
    };
    // 2.0 MPKI * 100 cyc live = 0.2; fallback 225 cyc = 0.45.
    let live = compute_cpi_stack(&c, &cfg.latencies, Some(100.0));
    assert!(live.dram_latency_live);
    approx(live.dram.cpi, 0.2);
    let fallback = compute_cpi_stack(&c, &cfg.latencies, None);
    assert!(!fallback.dram_latency_live);
    approx(fallback.dram.cpi, 0.45);
    for invalid in [0.0, -5.0, f64::NAN, f64::INFINITY] {
        let s = compute_cpi_stack(&c, &cfg.latencies, Some(invalid));
        assert!(!s.dram_latency_live, "{invalid} must fall back");
        approx(s.dram.cpi, 0.45);
    }
}

fn stack_counters(aperf: f64) -> CoreCounters {
    CoreCounters {
        present: [
            CounterId::Inst,
            CounterId::BranchMiss,
            CounterId::L1IcMiss,
            CounterId::L2IcMiss,
            CounterId::L2ItlbMiss,
            CounterId::L1DcMiss,
            CounterId::L2DcMiss,
            CounterId::DcDemL3,
            CounterId::DcDemDram,
            CounterId::L2DtlbMiss,
            CounterId::Aperf,
        ]
        .into_iter()
        .collect(),
        inst: 1e9,
        aperf,
        branch_miss: 5e6,
        l1_ic_miss: 4e6,
        l2_ic_miss: 1e6,
        l2_itlb_miss: 1e6,
        l1_dc_miss: 20e6,
        l2_dc_miss: 5e6,
        dc_dem_l3: 10e6,
        dc_dem_dram: 4e6,
        l2_dtlb_miss: 2e6,
        ..CoreCounters::default()
    }
}

#[test]
fn cpi_stack_groups_flush_vs_mlp_and_is_never_normalized() {
    let cfg = Zen2Config::default();
    // Flush: 5*17 + 1*32 = 117 -> 0.117.
    // Fetch (incl. L1i PF): 3*12 + 1*39 = 75 -> 0.075.
    // MLP: 15*12 + 10*39 + 4*225 + 2*32 = 1534 -> 1.534.
    let hidden = compute_cpi_stack(&stack_counters(1e9), &cfg.latencies, None);
    approx(hidden.flush_cpi, 0.117);
    approx(hidden.fetch_cpi, 0.075);
    approx(hidden.mlp_cpi, 1.534);
    approx(hidden.modeled_cpi, 1.726);
    // Actual CPI stays 1.0 (not reduced by stalls) and modeled exceeds it: 0.726 hidden by OoO/MLP.
    approx(hidden.actual_cpi, 1.0);
    approx(hidden.hidden_ooo_mlp, 0.726);

    // Actual CPI 2.0 exceeds modeled 1.726: nothing is hidden and the gap is never negative.
    let exposed = compute_cpi_stack(&stack_counters(2e9), &cfg.latencies, None);
    approx(exposed.actual_cpi, 2.0);
    approx(exposed.modeled_cpi, 1.726);
    assert_eq!(exposed.hidden_ooo_mlp, 0.0);

    let summary = TierCpiSummary::from(&hidden);
    approx(summary.dram, 0.9);
    approx(summary.l3_hit, 0.39);
    approx(summary.l2_dc, 0.18);
    approx(summary.l2_ic, 0.036);
    approx(summary.l2_ic_l3, 0.039);
    approx(summary.branch, 0.085);
    approx(summary.l2_dtlb, 0.064);
    approx(summary.l2_itlb, 0.032);
}

#[test]
fn ring_buffer_wraps_and_sanitizes_samples() {
    let mut rb = RingBuffer::new(3);
    assert!(rb.is_empty());
    assert_eq!(rb.latest(), None);
    for v in 1..=5 {
        rb.push(f64::from(v));
    }
    assert_eq!(rb.len(), 3);
    assert_eq!(rb.capacity(), 3);
    assert_eq!(rb.to_vec(), vec![Some(3.0), Some(4.0), Some(5.0)]);
    assert_eq!(rb.latest(), Some(5.0));
    rb.push(f64::NAN);
    assert_eq!(rb.to_vec(), vec![Some(4.0), Some(5.0), None]);
    rb.clear();
    assert!(rb.is_empty());

    let mut tiny = RingBuffer::new(0);
    tiny.push(1.0);
    tiny.push(2.0);
    assert_eq!(tiny.capacity(), 1);
    assert_eq!(tiny.to_vec(), vec![Some(2.0)]);

    let cfg = Zen2Config::default();
    let mut hist = MetricHistory::new(2);
    for aperf in [1e9, 2e9, 4e9] {
        let m = compute_core_metrics(&stack_counters(aperf), &cfg, &[], None, 1.0);
        hist.push(&m);
    }
    assert_eq!(hist.ipc.to_vec(), vec![Some(0.5), Some(0.25)]);
    assert_eq!(hist.actual_cpi.to_vec(), vec![Some(2.0), Some(4.0)]);
    assert_eq!(hist.modeled_cpi.len(), 2);
}

#[test]
fn overview_histories_keep_metric_identity_and_sample_alignment() {
    let mut hist = MetricHistory::new(4);
    hist.push_overview(&[("dram_mpki", Some(10.0)), ("branch_mpki", Some(2.0))]);
    hist.push_overview(&[("dram_mpki", Some(1.0)), ("branch_mpki", Some(20.0))]);
    hist.push_overview(&[("branch_mpki", Some(f64::NAN)), ("locks_mpki", Some(0.0))]);
    assert_eq!(
        hist.overview("dram_mpki").unwrap().to_vec(),
        vec![Some(10.0), Some(1.0), None]
    );
    assert_eq!(
        hist.overview("branch_mpki").unwrap().to_vec(),
        vec![Some(2.0), Some(20.0), None]
    );
    assert_eq!(
        hist.overview("locks_mpki").unwrap().to_vec(),
        vec![None, None, Some(0.0)]
    );
    assert_eq!(hist.overview("dram_mpki").unwrap().mean(), Some(5.5));

    hist.push_overview(&[]);
    hist.push_overview(&[("branch_mpki", Some(5.0)), ("late_metric", Some(7.0))]);
    assert_eq!(
        hist.overview("branch_mpki").unwrap().to_vec(),
        vec![Some(20.0), None, None, Some(5.0)]
    );
    assert_eq!(
        hist.overview("late_metric").unwrap().to_vec(),
        vec![None, None, None, Some(7.0)]
    );
    assert_eq!(hist.overview("unknown"), None);
}

#[test]
fn overview_history_records_each_key_only_once_per_sample() {
    let mut hist = MetricHistory::new(2);
    hist.push_overview(&[]);
    hist.push_overview(&[("ipc", Some(1.0)), ("ipc", Some(2.0))]);
    assert_eq!(
        hist.overview("ipc").unwrap().to_vec(),
        vec![None, Some(2.0)]
    );
    hist.push_overview(&[("ipc", None), ("ipc", Some(3.0))]);
    assert_eq!(
        hist.overview("ipc").unwrap().to_vec(),
        vec![Some(2.0), Some(3.0)]
    );
}

fn row(cpu_id: usize, c0_pct: f64, ipc: f64) -> CoreCsvRow {
    CoreCsvRow {
        cpu_id,
        c0_pct,
        ipc,
        valid: zen2top_core::csv_parser::CoreMetricValidity {
            ipc: true,
            c0_pct: true,
            ..Default::default()
        },
        ..CoreCsvRow::default()
    }
}

#[test]
fn smt_pair_classification_uses_15_and_2_percent_thresholds() {
    assert_eq!(classify_smt_pair(15.0, 15.0), SmtPairState::BothActive);
    assert_eq!(classify_smt_pair(14.99, 80.0), SmtPairState::SingleThread);
    assert_eq!(classify_smt_pair(1.99, 1.99), SmtPairState::BothIdle);
    assert_eq!(classify_smt_pair(2.0, 1.0), SmtPairState::SingleThread);
    assert_eq!(classify_smt_pair(1.9, 50.0), SmtPairState::SingleThread);

    // Sibling pairs come from topology discovery, not even/odd assumptions; CPU 9 has no row.
    let rows = [
        row(0, 88.0, 1.42),
        row(6, 40.0, 0.9),
        row(1, 1.0, 0.0),
        row(7, 0.5, 0.0),
        row(2, 5.0, 0.3),
    ];
    let pairs = aggregate_smt_pairs(&rows, &[(0, 6), (1, 7), (2, 9)]);
    assert_eq!(pairs.len(), 3);
    assert_eq!(pairs[0].state, SmtPairState::BothActive);
    approx(pairs[0].ipc_a.unwrap(), 1.42);
    assert_eq!(pairs[1].state, SmtPairState::BothIdle);
    assert!(pairs[1].idle_a() && pairs[1].idle_b());
    assert_eq!(pairs[2].state, SmtPairState::Unavailable);
    assert!(!pairs[2].idle_a() && !pairs[2].idle_b());
    assert_eq!(pairs[2].c0_b, None);
    assert_eq!(pairs[2].cpu_b, 9);
}

#[test]
fn ccx_summary_joins_core_and_l3_parses_per_ccx() {
    let core_csv = "\
core,core/dc_dem_dram=(0x430843),core/aperf=(aperf),core/mperf=(mperf),core/inst=(irperf)
Core 0,8000000,4000000000,3800000000,8000000000
Core 6,8000000,4000000000,3800000000,2000000000
";
    let l3_csv = "\
ccx,l3/l3_access=(0xFF0F00000040FF04),l3/l3_miss=(0xFF0F000000400104),l3/l3_lat=(0xFF0F000000400090),l3/l3_mtype=(0xFF0F000000401F9A)
CCX 0,1000,100,500,100
CCX 1,1000,500,1000,100
";
    let core = parse_report_core_csv(core_csv, &CsvSampleOptions::default()).expect("core csv");
    let l3 = parse_report_l3_csv(l3_csv, 4.0).expect("l3 csv");
    let out = summarize_ccx(&core, &l3);
    assert_eq!(out.len(), 2);

    // CCX0: IPC 2.0, 4.0 GHz, 8M DRAM per 8B inst = 1.0 MPKI, L3 hit 90%, 80 cyc / 20 ns.
    assert_eq!((out[0].ccx_id, out[0].cpu_count), (0, 1));
    approx(out[0].ipc.unwrap(), 2.0);
    approx(out[0].eff_ghz.unwrap(), 4.0);
    approx(out[0].dram_mpki.unwrap(), 1.0);
    approx(out[0].l3_hit_pct.unwrap(), 90.0);
    approx(out[0].l3_lat_cyc.unwrap(), 80.0);
    approx(out[0].l3_lat_ns.unwrap(), 20.0);

    // CCX1: IPC 0.5, 8M DRAM per 2B inst = 4.0 MPKI, L3 hit 50%, 160 cyc / 40 ns.
    approx(out[1].ipc.unwrap(), 0.5);
    approx(out[1].dram_mpki.unwrap(), 4.0);
    approx(out[1].l3_hit_pct.unwrap(), 50.0);
    approx(out[1].l3_lat_cyc.unwrap(), 160.0);
    approx(out[1].l3_lat_ns.unwrap(), 40.0);

    // Missing L3 data remains unavailable.
    let no_l3 = summarize_ccx(&core, &ParsedL3Csv::default());
    assert_eq!(no_l3.len(), 2);
    assert_eq!(no_l3[0].l3_hit_pct, None);
    approx(no_l3[0].dram_mpki.unwrap(), 1.0);
}

#[test]
fn ccx_summary_uses_local_clocks_instead_of_parser_global_frequency() {
    let core = parse_report_core_csv(
        "cpu,inst,aperf,mperf\n0,8000000000,4000000000,3800000000\n6,2000000000,2000000000,3800000000\n",
        &CsvSampleOptions::default(),
    )
    .unwrap();
    let l3_csv = "ccx,l3_access,l3_miss,l3_lat,l3_mtype\n0,1000,100,500,100\n1,1000,500,500,100\n";
    for global_ghz in [4.0, 0.0, f64::NAN] {
        let mut l3 = parse_report_l3_csv(l3_csv, global_ghz).unwrap();
        for row in &l3.per_ccx {
            assert_eq!(row.lat_cyc, 80.0);
            assert_eq!(row.lat_ns_valid, global_ghz == 4.0);
            if row.lat_ns_valid {
                approx(row.lat_ns, 20.0);
            }
        }
        l3.per_ccx.reverse();
        let out = summarize_ccx(&core, &l3);
        assert_eq!(out.len(), 2);
        let expected = [(0, 4.0, 90.0, 20.0), (1, 2.0, 50.0, 40.0)];
        for (row, (id, ghz, hit, ns)) in out.iter().zip(expected) {
            assert_eq!(row.ccx_id, id);
            approx(row.eff_ghz.unwrap(), ghz);
            approx(row.l3_hit_pct.unwrap(), hit);
            assert_eq!(row.l3_lat_cyc, Some(80.0));
            approx(row.l3_lat_ns.unwrap(), ns);
        }
    }
}

#[test]
fn ccx_summary_requires_valid_local_latency_and_clock() {
    let core = parse_report_core_csv(
        "cpu,inst,aperf,mperf\n0,8000000000,4000000000,3800000000\n",
        &CsvSampleOptions::default(),
    )
    .unwrap();
    let l3 = parse_report_l3_csv(
        "ccx,l3_access,l3_miss,l3_lat,l3_mtype\n0,1000,100,500,100\n",
        4.0,
    )
    .unwrap();
    for (valid, ghz) in [
        (false, 4.0),
        (true, 0.0),
        (true, -1.0),
        (true, f64::NAN),
        (true, f64::INFINITY),
    ] {
        let mut invalid_core = core.clone();
        invalid_core.ccx_totals[0].valid.eff_ghz = valid;
        invalid_core.ccx_totals[0].eff_ghz = ghz;
        let row = summarize_ccx(&invalid_core, &l3)[0];
        approx(row.l3_hit_pct.unwrap(), 90.0);
        assert_eq!(row.l3_lat_cyc, Some(80.0));
        assert_eq!(row.l3_lat_ns, None);
    }
    for (valid, cycles) in [
        (false, 80.0),
        (true, -1.0),
        (true, f64::NAN),
        (true, f64::INFINITY),
        (true, 0.0),
    ] {
        let mut invalid_l3 = l3.clone();
        invalid_l3.per_ccx[0].lat_cyc_valid = valid;
        invalid_l3.per_ccx[0].lat_cyc = cycles;
        let row = summarize_ccx(&core, &invalid_l3)[0];
        approx(row.l3_hit_pct.unwrap(), 90.0);
        approx(row.eff_ghz.unwrap(), 4.0);
        assert_eq!(row.l3_lat_ns, (valid && cycles == 0.0).then_some(0.0));
        if !valid {
            assert_eq!(row.l3_lat_cyc, None);
        }
    }
    let row = summarize_ccx(&core, &ParsedL3Csv::default())[0];
    assert_eq!(row.l3_hit_pct, None);
    assert_eq!(row.l3_lat_cyc, None);
    assert_eq!(row.l3_lat_ns, None);
}

#[test]
fn selected_but_unmeasured_retiring_is_not_exact() {
    let counters = CoreCounters {
        inst: 1000.0,
        aperf: 1000.0,
        present: [CounterId::Inst, CounterId::Aperf].into_iter().collect(),
        ..Default::default()
    };
    let m = compute_core_metrics(
        &counters,
        &Zen2Config::default(),
        &[MetricPack::ExactRetiring],
        None,
        1.0,
    );
    assert!(m.retiring.valid && !m.retiring.exact);
    assert!(!m.cpi_stack.modeled_complete);
    let mut measured = counters;
    measured.present.insert_counter(CounterId::RetUops);
    let m = compute_core_metrics(
        &measured,
        &Zen2Config::default(),
        &[MetricPack::ExactRetiring],
        None,
        1.0,
    );
    assert!(m.retiring.valid && m.retiring.exact);
    assert_eq!(m.retiring.pct, 0.0);
}

#[test]
fn disabled_packs_cannot_contribute_to_modeled_cpi() {
    let counters = stack_counters(1e9);
    let cfg = Zen2Config::default();
    let metrics = compute_core_metrics(&counters, &cfg, &[MetricPack::Branches], None, 1.0);
    let stack = metrics.cpi_stack;
    assert!(stack.branch.valid);
    assert!(
        !stack.dram.valid
            && !stack.l3_hit.valid
            && !stack.l2_dc.valid
            && !stack.l2_ic.valid
            && !stack.l2_ic_l3.valid
            && !stack.l2_itlb.valid
            && !stack.l2_dtlb.valid
    );
    assert!(!stack.modeled_complete);
    approx(stack.modeled_cpi, stack.branch.cpi);
    assert_eq!(stack.hidden_ooo_mlp, 0.0);
    let all = compute_core_metrics(&counters, &cfg, &MetricPack::ALL, None, 1.0);
    assert!(all.cpi_stack.modeled_complete);
    approx(all.cpi_stack.modeled_cpi, 1.726);
}

#[test]
fn invalid_counter_values_and_overflow_cannot_become_valid_zero_or_infinite_cpi() {
    let cfg = Zen2Config::default();
    let mut counters = stack_counters(1e9);
    counters.branch_miss = f64::NAN;
    counters.l1_dc_miss = -1.0;
    let stack = compute_cpi_stack(&counters, &cfg.latencies, None);
    assert!(!stack.branch.valid && !stack.l2_dc.valid && !stack.modeled_complete);
    assert!(stack.modeled_cpi.is_finite());
    let mut counters = stack_counters(1.0);
    counters.inst = 1.0;
    counters.branch_miss = 10.0;
    let mut latency = cfg.latencies.clone();
    latency.branch_mispredict = f64::MAX;
    let stack = compute_cpi_stack(&counters, &latency, None);
    assert!(!stack.branch.valid && !stack.modeled_complete);
    assert!(stack.modeled_cpi.is_finite());
    latency.branch_mispredict = f64::NAN;
    assert!(compute_cpi_stack(&counters, &latency, None)
        .branch
        .cpi
        .is_finite());

    counters.aperf = f64::NAN;
    counters.cycles = 1.0;
    counters.present.insert_counter(CounterId::Cycles);
    assert!(!compute_throughput(&counters, 1.0).ipc_valid);
    counters.inst = 0.5;
    assert!(!compute_throughput(&counters, 1.0).inst_per_sec_valid);
}

#[test]
fn shared_metric_inputs_preserve_independent_availability() {
    let cfg = Zen2Config::default();
    let mut c = stack_counters(1000.0);
    c.inst = 0.0;
    c.ret_uops = 3000.0;
    c.present.insert_counter(CounterId::RetUops);
    let m = compute_core_metrics(&c, &cfg, &MetricPack::ALL, None, 0.0);
    assert!(m.throughput.ipc_valid && m.throughput.ipc == 0.0);
    assert!(!m.throughput.actual_cpi_valid && !m.throughput.inst_per_sec_valid);
    assert!(!m.throughput.cyc_per_sec_valid && !m.cpi_stack.actual_cpi_valid);
    assert!(!m.cpi_stack.modeled_complete && !m.cpi_stack.branch.valid);
    assert!(m.retiring.exact && m.retiring.valid);
    approx(m.retiring.pct, 50.0);

    c.inst = 1000.0;
    c.aperf = 0.0;
    c.cycles = 2000.0;
    c.present.insert_counter(CounterId::Cycles);
    let m = compute_core_metrics(&c, &cfg, &MetricPack::ALL, None, 1.0);
    assert!(!m.throughput.ipc_valid && !m.retiring.valid);
    assert!(m.throughput.actual_cpi_valid && m.cpi_stack.actual_cpi_valid);
    assert_eq!(m.cpi_stack.actual_cpi, 0.0);
    assert!(m.cpi_stack.modeled_complete);

    c.present.remove_counter(CounterId::Aperf);
    c.ret_uops = f64::NAN;
    let m = compute_core_metrics(&c, &cfg, &MetricPack::ALL, None, 1.0);
    approx(m.throughput.ipc, 0.5);
    approx(m.cpi_stack.actual_cpi, 2.0);
    assert!(
        !m.retiring.valid,
        "invalid exact counter must not become an estimate"
    );
    c.present.remove_counter(CounterId::RetUops);
    let m = compute_core_metrics(&c, &cfg, &MetricPack::ALL, None, 1.0);
    assert!(m.retiring.valid && !m.retiring.exact);
    approx(
        m.retiring.pct,
        0.5 * cfg.retiring.uops_per_inst / 6.0 * 100.0,
    );
}

#[test]
fn invalid_sibling_identity_and_activity_are_unavailable() {
    assert_eq!(classify_smt_pair(-1.0, 0.0), SmtPairState::Unavailable);
    assert_eq!(classify_smt_pair(f64::NAN, 80.0), SmtPairState::Unavailable);
    assert_eq!(classify_smt_pair(101.0, 80.0), SmtPairState::Unavailable);
    let mut rows = [row(0, 80.0, 1.0), row(6, 40.0, 1.0), row(7, 40.0, 1.0)];
    assert_eq!(
        aggregate_smt_pairs(&rows, &[(0, 0)])[0].state,
        SmtPairState::Unavailable
    );
    assert!(aggregate_smt_pairs(&rows, &[(0, 6), (0, 7)])
        .iter()
        .all(|p| p.state == SmtPairState::Unavailable));
    rows[1].ccx_id = 1;
    assert_eq!(
        aggregate_smt_pairs(&rows, &[(0, 6)])[0].state,
        SmtPairState::Unavailable
    );
    rows[1].ccx_id = 0;
    rows[2].cpu_id = 6;
    assert_eq!(
        aggregate_smt_pairs(&rows, &[(0, 6)])[0].state,
        SmtPairState::Unavailable
    );
}

#[test]
fn bounded_count_ratios_match_checked_reference() {
    fn reference(num: f64, den: f64) -> Option<f64> {
        if num.is_finite() && num >= 0.0 && den.is_finite() && den > 0.0 {
            let ratio = num / den;
            ratio.is_finite().then_some(ratio)
        } else {
            None
        }
    }
    fn valid_count(value: f64) -> bool {
        (0.0..9_007_199_254_740_992.0).contains(&value) && value.fract() == 0.0
    }
    fn bits(value: f64, valid: bool) -> Option<u64> {
        valid.then(|| value.to_bits())
    }
    let values = [
        -0.0,
        0.0,
        1.0,
        2.0,
        9_007_199_254_740_991.0,
        9_007_199_254_740_992.0,
        -1.0,
        0.5,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
    ];
    let cfg = Zen2Config::default();
    for inst in values {
        for cycles in values {
            for interval in [
                -0.0,
                0.0,
                f64::from_bits(1),
                1.0,
                2.0,
                f64::MAX,
                f64::NAN,
                f64::INFINITY,
            ] {
                let c = CoreCounters {
                    present: [CounterId::Inst, CounterId::Aperf, CounterId::RetUops]
                        .into_iter()
                        .collect(),
                    inst,
                    aperf: cycles,
                    ret_uops: inst,
                    ..Default::default()
                };
                let m = compute_core_metrics(&c, &cfg, &MetricPack::ALL, None, interval);
                let both = valid_count(inst) && valid_count(cycles);
                let ipc = both.then(|| reference(inst, cycles)).flatten();
                let cpi = both.then(|| reference(cycles, inst)).flatten();
                let ips = valid_count(inst)
                    .then(|| reference(inst, interval))
                    .flatten();
                let cps = valid_count(cycles)
                    .then(|| reference(cycles, interval))
                    .flatten();
                let ret = both.then(|| reference(inst, 6.0 * cycles)).flatten();
                let t = m.throughput;
                assert_eq!(bits(t.ipc, t.ipc_valid), ipc.map(f64::to_bits));
                assert_eq!(
                    bits(t.actual_cpi, t.actual_cpi_valid),
                    cpi.map(f64::to_bits)
                );
                assert_eq!(
                    bits(t.inst_per_sec, t.inst_per_sec_valid),
                    ips.map(f64::to_bits)
                );
                assert_eq!(
                    bits(t.cyc_per_sec, t.cyc_per_sec_valid),
                    cps.map(f64::to_bits)
                );
                assert_eq!(
                    bits(m.cpi_stack.actual_cpi, m.cpi_stack.actual_cpi_valid),
                    cpi.map(f64::to_bits)
                );
                assert_eq!(
                    bits(m.retiring.pct, m.retiring.valid),
                    ret.map(|r| (r.clamp(0.0, 1.0) * 100.0).to_bits())
                );
                let estimated = compute_retiring(&c, cfg.retiring.uops_per_inst, false);
                let estimate = ipc.and_then(|i| reference(i * cfg.retiring.uops_per_inst, 6.0));
                assert_eq!(
                    bits(estimated.pct, estimated.valid),
                    estimate.map(|r| (r.clamp(0.0, 1.0) * 100.0).to_bits())
                );
            }
        }
    }
}

fn synthetic_stack(
    fetch_l2: f64,
    fetch_l3: f64,
    data_l2: f64,
    data_l3: f64,
    dram: f64,
) -> zen2top_core::metrics::CpiStack {
    use zen2top_core::metrics::{CpiStack, TierStall};
    let tier = |cpi: f64| TierStall {
        mpki: cpi * 10.0,
        latency_cyc: 12.0,
        cpi,
        valid: true,
    };
    let fetch_cpi = fetch_l2 + fetch_l3;
    let mlp_cpi = data_l2 + data_l3 + dram;
    CpiStack {
        actual_cpi: 0.8,
        actual_cpi_valid: true,
        l2_ic: tier(fetch_l2),
        l2_ic_l3: tier(fetch_l3),
        l2_dc: tier(data_l2),
        l3_hit: tier(data_l3),
        dram: tier(dram),
        fetch_cpi,
        mlp_cpi,
        modeled_cpi: fetch_cpi + mlp_cpi,
        ..CpiStack::default()
    }
}

#[test]
fn stall_stack_tracker_steps_up_immediately_and_holds_three_seconds_before_step_down() {
    use zen2top_core::metrics::{StallGearLock, StallStackTracker};

    let mut tracker = StallStackTracker::new();
    let low = synthetic_stack(0.10, 0.15, 0.08, 0.05, 0.02); // demand = 0.40
    let mid = synthetic_stack(0.30, 0.45, 0.12, 0.10, 0.13); // demand = 1.10
    let high = synthetic_stack(0.30, 0.60, 0.20, 0.50, 1.00); // demand = 2.60

    // Low demand starts in 1.0c fast gear on both 2-gear and 3-gear profiles.
    let d0 = tracker.update(&low, 0.5);
    assert!(d0.valid);
    assert_eq!(d0.gear_ceiling_2, 1.0);
    assert_eq!(d0.gear_ceiling_tui, 1.0);
    approx(d0.fetch_ghost_cpi.unwrap(), 0.25);
    approx(d0.data_ghost_cpi.unwrap(), 0.15);

    // Demand 1.10 steps up immediately to 2.5c on both 2-gear and 3-gear profiles.
    let d1 = tracker.update(&mid, 0.5);
    assert_eq!(d1.gear_ceiling_2, 2.5);
    assert_eq!(d1.gear_ceiling_tui, 2.5);
    assert!(!d1.clipped_2 && !d1.clipped_tui);

    // Demand 2.60 clips 2-gear at 2.5c and steps 3-gear up immediately to 4.0c.
    let d2 = tracker.update(&high, 0.5);
    assert_eq!(d2.gear_ceiling_2, 2.5);
    assert!(d2.clipped_2);
    assert_eq!(d2.gear_ceiling_tui, 4.0);
    assert!(!d2.clipped_tui);

    // Dropping below 0.70c/0.65c for 2.5s must NOT step down yet.
    for _ in 0..5 {
        let d = tracker.update(&low, 0.5);
        assert_eq!(d.gear_ceiling_2, 2.5);
        assert_eq!(d.gear_ceiling_tui, 4.0);
    }
    // Brief bounce resets the 3s hold timer.
    let _ = tracker.update(&mid, 0.5);
    for _ in 0..5 {
        let d = tracker.update(&low, 0.5);
        assert_eq!(d.gear_ceiling_2, 2.5);
    }
    // One more 0.5s reaches 3.0s continuous low demand -> steps down to 1.0c.
    let settled = tracker.update(&low, 0.5);
    assert_eq!(settled.gear_ceiling_2, 1.0);
    assert_eq!(settled.gear_ceiling_tui, 1.0);

    // Manual lock overrides auto ceiling and flags clipping when demand > ceiling.
    tracker.set_lock(StallGearLock::Lock1c);
    let clipped = tracker.snapshot(&mid);
    assert_eq!(clipped.gear_ceiling_tui, 1.0);
    assert_eq!(clipped.gear_ceiling_2, 1.0);
    assert!(clipped.clipped_tui && clipped.clipped_2);
    approx(clipped.effective_span_tui(), 1.10);

    // Lock2_5c propagates cleanly to both TUI and 2-gear surfaces.
    tracker.set_lock(StallGearLock::Lock2_5c);
    let locked_mid = tracker.snapshot(&mid);
    assert_eq!(locked_mid.gear_ceiling_tui, 2.5);
    assert_eq!(locked_mid.gear_ceiling_2, 2.5);
    assert!(!locked_mid.clipped_tui && !locked_mid.clipped_2);

    // Reset clears ghosts while preserving manual lock.
    tracker.reset();
    assert_eq!(tracker.lock(), StallGearLock::Lock2_5c);
    assert!(tracker
        .snapshot(&zen2top_core::metrics::CpiStack::default())
        .fetch_ghost_cpi
        .is_none());
}

#[test]
fn stall_stack_ghost_ema_converges_consistently_across_sampling_rates() {
    use zen2top_core::metrics::StallStackTracker;

    let start = synthetic_stack(0.20, 0.60, 0.10, 0.10, 0.10); // fetch = 0.80, data = 0.30
    let target = synthetic_stack(0.10, 0.10, 0.20, 0.30, 0.50); // fetch = 0.20, data = 1.00

    let mut fast = StallStackTracker::new();
    let mut slow = StallStackTracker::new();
    fast.update(&start, 0.125);
    slow.update(&start, 1.0);

    // Advance both for exactly 5.0 seconds (one time constant tau -> ~63.2% of step).
    let mut df = fast.snapshot(&start);
    for _ in 0..40 {
        df = fast.update(&target, 0.125);
    }
    let mut ds = slow.snapshot(&start);
    for _ in 0..5 {
        ds = slow.update(&target, 1.0);
    }

    let expected_fetch = 0.80 + (1.0 - (-1.0_f64).exp()) * (0.20 - 0.80);
    let expected_data = 0.30 + (1.0 - (-1.0_f64).exp()) * (1.00 - 0.30);
    assert!((df.fetch_ghost_cpi.unwrap() - expected_fetch).abs() < 1e-3);
    assert!((ds.fetch_ghost_cpi.unwrap() - expected_fetch).abs() < 1e-3);
    assert!((df.data_ghost_cpi.unwrap() - expected_data).abs() < 1e-3);
    assert!((ds.data_ghost_cpi.unwrap() - expected_data).abs() < 1e-3);
}
