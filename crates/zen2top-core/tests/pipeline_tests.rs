use zen2top_core::{
    baseline::RawCumulativeCounters,
    config::Zen2Config,
    csv_parser::{
        merge_core_samples, parse_report_core_csv, CoreCounters, CounterId, CsvSampleOptions,
    },
    diagnostics::DiagnosticInput,
    metrics::{compute_backend_queues6, compute_core_metrics, compute_pipeline_stalls},
    packs::{MetricPack, PresetId},
};

fn counters() -> CoreCounters {
    CoreCounters {
        present: [
            CounterId::Aperf,
            CounterId::Inst,
            CounterId::FeQueueEmpty,
            CounterId::BeStallAe,
            CounterId::BeStallAfAll,
            CounterId::DecUops,
            CounterId::OcUops,
            CounterId::RetUops,
            CounterId::BeLoadQueue,
            CounterId::BeIntPrf,
            CounterId::BeRetire,
        ]
        .into_iter()
        .collect(),
        aperf: 1000.0,
        inst: 2000.0,
        fe_queue_empty: 0.0,
        be_stall_ae: 600.0,
        be_stall_af_all: 500.0,
        dec_uops: 100.0,
        oc_uops: 900.0,
        ret_uops: 900.0,
        be_load_queue: 150.0,
        be_int_prf: 50.0,
        be_retire: 200.0,
        ..Default::default()
    }
}

#[test]
fn observed_stall_subsets_overlap_and_operation_proxy_is_not_a_cycle_share() {
    let c = counters();
    let p = compute_pipeline_stalls(&c);
    assert_eq!(p.frontend_pct, Some(0.0));
    assert_eq!(p.backend_ae_pct, Some(60.0));
    assert_eq!(p.backend_af_pct, Some(50.0));
    assert_eq!(p.backend_lower_pct, Some(60.0));
    assert_eq!(p.backend_upper_pct, Some(100.0));
    assert_eq!(p.speculation_ops_pct, Some(10.0));
    let q = compute_backend_queues6(&c);
    assert_eq!(q.load_queue_pct, Some(15.0));
    assert_eq!(q.prf_pct, Some(5.0));
    assert_eq!(q.store_queue_pct, None);
    assert_eq!(q.retire_pct, Some(20.0));
}

#[test]
fn legacy_masks_never_become_wider_resource_or_backend_measurements() {
    let c = CoreCounters {
        aperf: 1000.0,
        be_stall_ae: 120.0,
        be_stall_af: 450.0,
        be_alu: 250.0,
        be_prf: 300.0,
        present: [
            CounterId::Aperf,
            CounterId::BeStallAe,
            CounterId::BeStallAf,
            CounterId::BeAlu,
            CounterId::BePrf,
        ]
        .into_iter()
        .collect(),
        ..Default::default()
    };
    let p = compute_pipeline_stalls(&c);
    assert_eq!(p.backend_ae_pct, Some(12.0));
    assert_eq!(p.backend_af_pct, None);
    assert_eq!(p.backend_lower_pct, None);
    assert_eq!(p.backend_upper_pct, None);
    let q = compute_backend_queues6(&c);
    assert_eq!(q.retire_pct, None);
    assert_eq!(q.alu_pct, None);
    assert_eq!(q.prf_pct, None);
}

#[test]
fn contradictory_or_absent_stalls_cannot_certify_zero() {
    let mut c = counters();
    c.be_stall_ae = 1001.0;
    c.ret_uops = 1001.0;
    let p = compute_pipeline_stalls(&c);
    assert_eq!(p.backend_ae_pct, None);
    assert_eq!(p.backend_af_pct, Some(50.0));
    assert_eq!(p.backend_lower_pct, None);
    assert_eq!(p.backend_upper_pct, None);
    assert_eq!(p.speculation_ops_pct, None);
    c.aperf = 0.0;
    assert_eq!(compute_pipeline_stalls(&c).frontend_pct, None);
    assert_eq!(compute_backend_queues6(&c).load_queue_pct, None);
    assert_eq!(
        compute_pipeline_stalls(&CoreCounters::default()).frontend_pct,
        None
    );
}

#[test]
fn active_pack_gate_requires_dispatched_and_retired_ops() {
    let c = counters();
    let cfg = Zen2Config::default();
    let pipeline = compute_core_metrics(&c, &cfg, PresetId::Pipeline.packs(), None, 1.0);
    assert_eq!(pipeline.pipeline_stalls.speculation_ops_pct, Some(10.0));
    assert_eq!(pipeline.backend_queues6.load_queue_pct, None);
    let partial = compute_core_metrics(&c, &cfg, &[MetricPack::PipelineStalls], None, 1.0);
    assert_eq!(partial.pipeline_stalls.frontend_pct, Some(0.0));
    assert_eq!(partial.pipeline_stalls.speculation_ops_pct, None);
    let queues = compute_core_metrics(&c, &cfg, PresetId::Backend6q.packs(), None, 1.0);
    assert_eq!(queues.pipeline_stalls.frontend_pct, None);
    assert_eq!(queues.backend_queues6.load_queue_pct, Some(15.0));
}

#[test]
fn mux_scaled_pipeline_ratio_is_validated_at_the_requested_scope() {
    let csv = "core,core/aperf=(aperf),core/mperf=(mperf),core/inst=(irperf),core/fe_queue_empty=(0x4300A9),core/be_stall_ae=(0x0143FFAE),core/be_stall_af_all=(0x01437FAF)\nCore 0,100,100,200,101,70,20\nCore 1,900,900,1800,0,180,90\n";
    let sample = parse_report_core_csv(csv, &CsvSampleOptions::default()).unwrap();
    let p = compute_pipeline_stalls(&sample.per_cpu[0].counters);
    assert_eq!(p.frontend_pct, None);
    let aggregate = compute_pipeline_stalls(&sample.ccx_totals[0].counters);
    assert_eq!(aggregate.frontend_pct, Some(10.1));
    assert_eq!(aggregate.backend_lower_pct, Some(25.0));
    assert_eq!(aggregate.backend_upper_pct, Some(36.0));
}

#[test]
fn live_mux_estimates_keep_aggregate_coverage_through_smoothing() {
    let opts = CsvSampleOptions::default();
    let first = parse_report_core_csv(
        "cpu,inst,aperf,mperf,fe_queue_empty,be_stall_ae,be_stall_af_all,dec_uops,oc_uops,ret_uops\n0,100,40874837,40874837,81968959,48110634,0,10,20,40\n1,200,311520082,311578736,76706870,36072920,3636733,60,40,70\n",
        &opts,
    )
    .unwrap();
    let single = compute_pipeline_stalls(&first.per_cpu[0].counters);
    assert_eq!(single.frontend_pct, None);
    assert_eq!(single.backend_lower_pct, None);
    assert_eq!(single.speculation_ops_pct, None);
    let aggregate = compute_pipeline_stalls(&first.total.counters);
    let expected = (81968959.0 + 76706870.0) * 100.0 / (40874837.0 + 311520082.0);
    assert!((aggregate.frontend_pct.unwrap() - expected).abs() < 1e-9);
    assert!(aggregate.backend_lower_pct.is_some());
    assert!(aggregate.speculation_ops_pct.is_some());
    let (merged, _) = merge_core_samples(&[(&first, 0.5), (&first, 0.5)], 3800.0).unwrap();
    assert_eq!(compute_pipeline_stalls(&merged.total.counters), aggregate);
    assert_eq!(compute_pipeline_stalls(&merged.per_cpu[0].counters), single);
}

#[test]
fn diagnostics_require_pack_and_actual_observation() {
    let mut input = DiagnosticInput {
        enabled_packs: PresetId::Pipeline.packs().to_vec(),
        available_metrics: vec!["pipeline.frontend_pct".into()],
        ..Default::default()
    };
    assert!(!input.has_metric("pipeline.frontend_pct"));
    input.pipeline_stalls.frontend_pct = Some(0.0);
    assert!(input.has_metric("pipeline.frontend_pct"));
    input.pipeline_stalls.frontend_pct = Some(101.0);
    assert!(!input.has_metric("pipeline.frontend_pct"));
    input.pipeline_stalls.frontend_pct = Some(0.0);
    input.no_pmu = true;
    assert!(!input.has_metric("pipeline.frontend_pct"));
}

#[test]
fn baseline_uses_weighted_raw_counters_and_does_not_fabricate_legacy_observations() {
    let c = RawCumulativeCounters {
        present: counters().present,
        aperf: 1000,
        inst: 2000,
        be_stall_ae: 600,
        be_stall_af_all: 500,
        be_retire: 200,
        dec_uops: 100,
        oc_uops: 900,
        ret_uops: 900,
        ..Default::default()
    };
    let rates = c.derived_rates(PresetId::Pipeline.packs());
    assert_eq!(rates.pipeline_stalls, compute_pipeline_stalls(&counters()));
    assert_eq!(
        RawCumulativeCounters::default()
            .derived_rates(PresetId::Pipeline.packs())
            .pipeline_stalls
            .frontend_pct,
        None
    );
}
