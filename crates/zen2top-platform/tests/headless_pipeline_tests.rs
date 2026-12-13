use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};

use zen2top_platform::allocator::{AllocatorObservation, ObservedModule};
use zen2top_platform::core::baseline::{
    serialize_baseline_json, BaselineSnapshot, RawCumulativeCounters,
};
use zen2top_platform::core::config::parse_config;
use zen2top_platform::core::csv_parser::CcxTopology;
use zen2top_platform::core::diagnostics::DiagnosticCpu;
use zen2top_platform::core::packs::MetricPack;
use zen2top_platform::core::HeadlessExitCode;
use zen2top_platform::headless::{
    run_headless_capture, run_no_pmu_capture, run_no_pmu_capture_with_symbols, CaptureRequest,
    RawProfilerSample,
};
use zen2top_platform::pmu::contention::{classify_occupant, PmcContentionReport, PmcOccupantKind};
use zen2top_platform::pmu::{PmuBackend, PmuCoordinator, PmuSample};
use zen2top_platform::symbols::{ModuleSymbols, RuntimeFunction, TieredSymbolResolver};

struct QueuePmuBackend {
    running: bool,
    samples: VecDeque<PmuSample>,
}

impl PmuBackend for QueuePmuBackend {
    fn start(&mut self) -> anyhow::Result<()> {
        self.running = true;
        Ok(())
    }
    fn stop(&mut self) -> anyhow::Result<()> {
        self.running = false;
        Ok(())
    }
    fn pause(&mut self) -> anyhow::Result<()> {
        self.running = false;
        Ok(())
    }
    fn resume(&mut self) -> anyhow::Result<()> {
        self.running = true;
        Ok(())
    }
    fn is_running(&self) -> bool {
        self.running
    }
    fn poll_sample(&mut self) -> anyhow::Result<Option<PmuSample>> {
        Ok(self.samples.pop_front())
    }
}

#[test]
fn no_pmu_capture_emits_full_schema_v1_report_with_allocator_and_evidence_gate() {
    let mut req = CaptureRequest {
        preset: "balanced".to_string(),
        no_pmu: true,
        duration_sec: 1,
        target_pid: Some(4242),
        target_name: Some("worker.exe".to_string()),
        allocator_obs: Some(AllocatorObservation {
            modules: vec![ObservedModule {
                name: "ucrtbase.dll".to_string(),
                exports: Vec::new(),
            }],
            has_crt_malloc: true,
            has_heap_alloc: true,
            has_virtual_alloc: false,
            ws_mib: 1200.0,
            peak_ws_mib: 1600.0,
            has_lock_memory_privilege: true,
            avail_phys_pct: 45.0,
            total_ram_gib: 32.0,
            ..AllocatorObservation::default()
        }),
        ..CaptureRequest::default()
    };
    req.win32_etw.gpu_3d_pct = Some(35.0);

    let (code, report) = run_no_pmu_capture(&req).expect("no-pmu capture should succeed");
    assert_eq!(code, HeadlessExitCode::Ok);
    assert_eq!(report.meta.schema_version, 1);
    assert!(report.meta.no_pmu);
    assert_eq!(report.meta.preset, "balanced");
    assert_eq!(report.meta.core_pmc_slots, 14);
    assert_eq!(report.summary.l3_hit_pct, None);
    assert_eq!(report.summary.l3_lat_cyc, None);
    assert_eq!(report.summary.l3_lat_ns, None);
    let json = serde_json::to_value(&report).unwrap();
    for metric in ["l3_hit_pct", "l3_lat_cyc", "l3_lat_ns"] {
        assert!(json["summary"].get(metric).unwrap().is_null());
    }
    assert!(json["summary"]["pipeline_stalls"]["frontend_pct"].is_null());
    assert!(json["summary"]["pipeline_stalls"]["backend_lower_pct"].is_null());
    assert!(json["summary"]["backend_queues6"]["load_queue_pct"].is_null());
    assert_eq!(report.meta.mux_groups, 3);
    assert!(!report.meta.evidence_gate_passed);
    assert_eq!(report.advisor.verdict_id, "insufficient_data");
    assert_eq!(
        report.target.allocator_detected.as_deref(),
        Some("Standard CRT / Win32 HeapAlloc")
    );
    assert!(report
        .target
        .rminject_eligibility
        .as_ref()
        .is_some_and(|e| e.can_relaunch));

    let json = serde_json::to_value(&report).expect("report serializes to JSON");
    assert!(json.get("meta").is_some());
    assert!(json.get("target").is_some());
    assert!(json.get("summary").is_some());
    assert!(json.get("win32_etw").is_some());
    assert!(json.get("advisor").is_some());
}

#[test]
fn mock_pmu_capture_aggregates_counters_baseline_diff_and_profiler_symbols() {
    let core_csv = "\
cpu,core/inst=(irperf),core/aperf=(aperf),core/mperf=(mperf),core/dc_dem_dram=(0x430843)\n\
0,4000000000,2000000000,1900000000,12000000\n\
6,4000000000,2000000000,1900000000,12000000\n";
    let l3_csv = "\
ccx,l3/l3_access=(0xFF0F00000040FF04),l3/l3_miss=(0xFF0F000000400104),l3/l3_lat=(0xFF0F000000400090),l3/l3_mtype=(0xFF0F000000401F9A)\n\
0,100000,20000,300000,20000\n\
1,100000,20000,300000,20000\n";

    let samples: VecDeque<_> = (0..10)
        .map(|i| {
            PmuSample::new(
                (i + 1) * 1000,
                Some(core_csv.to_string()),
                Some(l3_csv.to_string()),
                1,
                None,
            )
        })
        .collect();
    let mut coord = PmuCoordinator::new(QueuePmuBackend {
        running: false,
        samples,
    });

    let mut symbols = TieredSymbolResolver::new();
    symbols.register_module(ModuleSymbols {
        name: "app.exe".to_string(),
        base_addr: 0x7FF6_0000_0000,
        size_bytes: 16 * 1024 * 1024,
        pdata: vec![RuntimeFunction {
            begin_address: 0x1000,
            end_address: 0x1400,
        }],
        ..ModuleSymbols::default()
    });

    let baseline = BaselineSnapshot {
        name: "before".to_string(),
        elapsed_sec: 10.0,
        sample_count: 10,
        enabled_packs: vec![MetricPack::DcDemand],
        core_pmc_slots: 2,
        mux_groups: 1,
        counters: RawCumulativeCounters {
            cpu_ids: [0, 6].into_iter().collect(),
            present: ["inst", "aperf", "mperf", "dc_dem_dram"]
                .into_iter()
                .map(|name| zen2top_platform::core::csv_parser::CounterId::from_name(name).unwrap())
                .collect(),
            inst: 40_000_000_000,
            aperf: 25_000_000_000,
            mperf: 24_000_000_000,
            dc_dem_dram: 200_000_000,
            ..RawCumulativeCounters::default()
        },
        ..BaselineSnapshot::default()
    };
    assert!(serialize_baseline_json(&baseline).is_ok());

    let req = CaptureRequest {
        preset: "mem-ccx-lab".to_string(),
        no_pmu: false,
        duration_sec: 10,
        topology: Some(CcxTopology::from_cpu_ccx_pairs(&[(0, 0), (6, 1)])),
        include_profiler: true,
        baseline: Some(baseline),
        profiler_samples: vec![RawProfilerSample {
            module: "app.exe".to_string(),
            rva: 0x1100,
            weight: 80,
            blocked_ms: None,
            waker: None,
        }],
        ..CaptureRequest::default()
    };

    let (code, report) = run_headless_capture(&req, Some(&mut coord), None, Some(&symbols))
        .expect("mock PMU capture should succeed");
    assert_eq!(code, HeadlessExitCode::Ok);
    assert!(!coord.backend().is_running());
    assert_eq!(report.meta.sample_count, 10);
    assert!(report.meta.evidence_gate_passed);
    assert!((report.summary.ipc - 2.0).abs() < 1e-6);
    assert!((report.summary.l3_hit_pct.unwrap() - 80.0).abs() < 1e-6);
    assert!((report.summary.l3_lat_cyc.unwrap() - 240.0).abs() < 1e-6);
    assert_eq!(report.summary.ccx_summary.len(), 2);
    assert!(report.summary.smt_pairs.is_empty());
    assert!(report.baseline_diff.is_some());
    let profiler = report.profiler.expect("profiler summary populated");
    assert_eq!(profiler.on_cpu_top[0].name, "app.exe!fn_0x1000");
}

const FIXED: &str = "cpu,inst,aperf,mperf\n0,4000000000,2000000000,1900000000\n";

#[test]
fn pipeline_report_keeps_independent_cycle_and_operation_proxies() {
    // Two accepted intervals: FE and BE overlap and SPEC has a different
    // denominator. The cumulative report must not normalize them to 100%.
    let csv = "cpu,inst,aperf,mperf,fe_queue_empty,be_stall_ae,be_stall_af_all,dec_uops,oc_uops,ret_uops\n0,1000000000,1000000000,900000000,600000000,700000000,400000000,400000000,600000000,800000000\n";
    let mut coord = PmuCoordinator::new(QueuePmuBackend {
        running: false,
        samples: (1..=2)
            .map(|i| sample(i * 1000, 1, Some(csv), None))
            .collect(),
    });
    let req = CaptureRequest {
        preset: "pipeline".into(),
        duration_sec: 2,
        topology: Some(CcxTopology::from_cpu_ccx_pairs(&[(0, 0)])),
        ..CaptureRequest::default()
    };
    let (code, report) = run_headless_capture(&req, Some(&mut coord), None, None).unwrap();
    assert_eq!(code, HeadlessExitCode::Ok);
    let stalls = report.summary.pipeline_stalls;
    assert_eq!(stalls.frontend_pct, Some(60.0));
    assert_eq!(stalls.backend_lower_pct, Some(70.0));
    assert_eq!(stalls.backend_upper_pct, Some(100.0));
    assert_eq!(stalls.speculation_ops_pct, Some(20.0));
    assert!((stalls.flush_slots_pct.unwrap() - 100.0 / 30.0).abs() < 1e-9);
    assert!((stalls.undispatched_slots_pct.unwrap() - 500.0 / 6.0).abs() < 1e-9);
    assert_eq!(report.summary.backend_queues6.load_queue_pct, None);
    assert_eq!(
        report.summary.raw_cumulative_counters.be_stall_ae,
        1_400_000_000
    );
    assert!(report.summary.raw_cumulative_counters.has("be_stall_ae"));
}
const ALL_LEGACY: &str =
    "cpu,inst,aperf,mperf,dec_uops,oc_uops\n0,4000000000,2000000000,1900000000,5000000000,0\n";

fn sample(t: u64, interval: u64, core: Option<&str>, l3: Option<&str>) -> PmuSample {
    PmuSample::new(
        t,
        core.map(str::to_owned),
        l3.map(str::to_owned),
        interval,
        None,
    )
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum LifecycleFault {
    Error,
    Panic,
}

fn fail_lifecycle(fault: Option<LifecycleFault>, stage: &'static str) -> anyhow::Result<()> {
    match fault {
        None => Ok(()),
        Some(LifecycleFault::Error) => Err(std::io::Error::other(stage).into()),
        Some(LifecycleFault::Panic) => std::panic::panic_any(stage),
    }
}

#[derive(Default)]
struct LifecycleBackend {
    acquired: bool,
    running: bool,
    start_fault: Option<LifecycleFault>,
    poll_fault: Option<LifecycleFault>,
    stop_fault: Option<LifecycleFault>,
    stop_leaves_running: bool,
    stop_check_panics: bool,
    samples: VecDeque<PmuSample>,
    calls: Vec<&'static str>,
}

impl PmuBackend for LifecycleBackend {
    fn start(&mut self) -> anyhow::Result<()> {
        self.calls.push("start");
        self.acquired = true;
        fail_lifecycle(self.start_fault, "start failure")?;
        self.running = true;
        Ok(())
    }

    fn stop(&mut self) -> anyhow::Result<()> {
        self.calls.push("stop");
        fail_lifecycle(self.stop_fault, "stop failure")?;
        if self.stop_leaves_running {
            return Ok(());
        }
        self.acquired = false;
        self.running = false;
        Ok(())
    }

    fn pause(&mut self) -> anyhow::Result<()> {
        panic!("capture must not pause")
    }

    fn resume(&mut self) -> anyhow::Result<()> {
        panic!("capture must not resume")
    }

    fn is_running(&self) -> bool {
        if self.stop_check_panics && self.calls.last() == Some(&"stop") {
            panic!("stop state check failure");
        }
        self.running
    }

    fn poll_sample(&mut self) -> anyhow::Result<Option<PmuSample>> {
        self.calls.push("poll");
        fail_lifecycle(self.poll_fault, "poll failure")?;
        Ok(self.samples.pop_front())
    }
}

fn lifecycle_request() -> CaptureRequest {
    CaptureRequest {
        duration_sec: 2,
        topology: Some(CcxTopology::from_cpu_ccx_pairs(&[(0, 0)])),
        ..Default::default()
    }
}

#[test]
fn capture_preserves_start_and_poll_failures_and_attempts_stop_once() {
    use LifecycleFault::{Error, Panic};
    let req = lifecycle_request();
    for (start_fault, poll_fault, primary, calls) in [
        (Some(Error), None, "start failure", &["start", "stop"][..]),
        (Some(Panic), None, "start failure", &["start", "stop"][..]),
        (
            None,
            Some(Error),
            "poll failure",
            &["start", "poll", "stop"][..],
        ),
        (
            None,
            Some(Panic),
            "poll failure",
            &["start", "poll", "stop"][..],
        ),
    ] {
        for stop_fault in [None, Some(Error), Some(Panic)] {
            let mut coordinator = PmuCoordinator::new(LifecycleBackend {
                start_fault,
                poll_fault,
                stop_fault,
                ..Default::default()
            });
            let result = catch_unwind(AssertUnwindSafe(|| {
                run_headless_capture(&req, Some(&mut coordinator), None, None)
            }));
            if start_fault.or(poll_fault) == Some(Panic) {
                let panic = result.unwrap_err();
                assert_eq!(panic.downcast_ref::<&str>(), Some(&primary));
            } else {
                let error = result.unwrap().unwrap_err();
                assert_eq!(
                    error.downcast_ref::<std::io::Error>().unwrap().to_string(),
                    primary
                );
                assert_eq!(
                    format!("{error:#}").contains("stop failure"),
                    stop_fault.is_some()
                );
            }
            let expected_stop_error = match stop_fault {
                None => None,
                Some(Error) => Some("stop failure"),
                Some(Panic) => Some("PMU stop panicked: stop failure"),
            };
            assert_eq!(coordinator.last_stop_error(), expected_stop_error);
            assert_eq!(coordinator.backend().calls, calls);
            assert_eq!(coordinator.backend().acquired, stop_fault.is_some());
            assert_eq!(
                coordinator.backend().is_running(),
                start_fault.is_none() && stop_fault.is_some()
            );
            assert!(!coordinator.is_burst_active());
        }
    }
}

#[test]
fn capture_stops_once_on_completion_and_reports_stop_failure() {
    for (duration_sec, expected_calls) in [
        (1, &["start", "poll", "stop"][..]),
        (2, &["start", "poll", "poll", "stop"][..]),
    ] {
        for stop_fault in [None, Some(LifecycleFault::Error)] {
            let req = CaptureRequest {
                duration_sec,
                ..lifecycle_request()
            };
            let mut coordinator = PmuCoordinator::new(LifecycleBackend {
                samples: [sample(1000, 1, Some(FIXED), None)].into_iter().collect(),
                stop_fault,
                ..Default::default()
            });
            let result = run_headless_capture(&req, Some(&mut coordinator), None, None);
            if stop_fault.is_some() {
                assert!(format!("{:#}", result.unwrap_err()).contains("stop failure"));
            } else {
                let (code, report) = result.unwrap();
                assert_eq!(code, HeadlessExitCode::Ok);
                assert_eq!(report.meta.sample_count, 1);
                assert_eq!(report.summary.ipc, 2.0);
            }
            assert_eq!(coordinator.backend().calls, expected_calls);
            assert_eq!(coordinator.backend().acquired, stop_fault.is_some());
            assert_eq!(
                coordinator.last_stop_error(),
                stop_fault.map(|_| "stop failure")
            );
        }
    }
}

#[test]
fn capture_detects_failed_stop_postcondition_without_masking_primary_failure() {
    for (duration_sec, poll_fault, calls) in [
        (1, None, &["start", "poll", "stop"][..]),
        (2, None, &["start", "poll", "poll", "stop"][..]),
        (
            2,
            Some(LifecycleFault::Error),
            &["start", "poll", "stop"][..],
        ),
        (
            2,
            Some(LifecycleFault::Panic),
            &["start", "poll", "stop"][..],
        ),
    ] {
        for stop_check_panics in [false, true] {
            let req = CaptureRequest {
                duration_sec,
                ..lifecycle_request()
            };
            let mut coordinator = PmuCoordinator::new(LifecycleBackend {
                samples: [sample(1000, 1, Some(FIXED), None)].into_iter().collect(),
                poll_fault,
                stop_leaves_running: !stop_check_panics,
                stop_check_panics,
                ..Default::default()
            });
            let expected = if stop_check_panics {
                "PMU stop panicked: stop state check failure"
            } else {
                "Primary PMU backend is still running after stop."
            };
            let result = catch_unwind(AssertUnwindSafe(|| {
                run_headless_capture(&req, Some(&mut coordinator), None, None)
            }));
            if poll_fault == Some(LifecycleFault::Panic) {
                assert_eq!(
                    result.unwrap_err().downcast_ref::<&str>(),
                    Some(&"poll failure")
                );
            } else {
                let error = result.unwrap().unwrap_err();
                assert!(format!("{error:#}").contains(expected));
                if poll_fault == Some(LifecycleFault::Error) {
                    assert_eq!(
                        error.downcast_ref::<std::io::Error>().unwrap().to_string(),
                        "poll failure"
                    );
                }
            }
            assert_eq!(coordinator.last_stop_error(), Some(expected));
            assert_eq!(coordinator.backend().calls, calls);
            assert_eq!(coordinator.backend().acquired, !stop_check_panics);
            assert_eq!(coordinator.backend().running, !stop_check_panics);
        }
    }
}

fn capture(
    req: &CaptureRequest,
    samples: impl IntoIterator<Item = PmuSample>,
) -> zen2top_platform::headless::HeadlessCaptureReport {
    let mut coordinator = PmuCoordinator::new(QueuePmuBackend {
        running: false,
        samples: samples.into_iter().collect(),
    });
    let (_, report) = run_headless_capture(req, Some(&mut coordinator), None, None).unwrap();
    assert!(!coordinator.backend().is_running());
    report
}

#[test]
fn headless_advisor_and_baseline_share_non_ipc_mux_warning() {
    let packs = vec![
        MetricPack::DcDemand,
        MetricPack::DcHwpf,
        MetricPack::Branches,
        MetricPack::L1L2Dc,
    ];
    let baseline = BaselineSnapshot {
        elapsed_sec: 10.0,
        sample_count: 10,
        enabled_packs: packs.clone(),
        core_pmc_slots: 10,
        mux_groups: 2,
        counters: RawCumulativeCounters {
            cpu_ids: [0].into_iter().collect(),
            present: ["inst", "aperf", "branch_miss"]
                .into_iter()
                .map(|name| zen2top_platform::core::csv_parser::CounterId::from_name(name).unwrap())
                .collect(),
            inst: 40_000_000_000,
            aperf: 40_000_000_000,
            branch_miss: 1_000_000_000,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut req = CaptureRequest {
        duration_sec: 10,
        topology: Some(CcxTopology::from_cpu_ccx_pairs(&[(0, 0)])),
        packs: Some(packs),
        baseline: Some(baseline),
        ..Default::default()
    };
    let csv = "cpu,inst,aperf,mperf,branches,branch_miss\n0,4000000000,2000000000,1900000000,500000000,101000000\n";
    let samples = || (1..=10).map(|i| sample(i * 1000, 1, Some(csv), None));
    let report = capture(&req, samples());
    assert!(report.advisor.evidence_gate_passed);
    let diff = report.baseline_diff.unwrap();
    assert!(diff.small_delta_mux_warning);
    let reason = diff.small_delta_reason.unwrap();
    assert!(reason.contains("Branch Miss MPKI (+1.00%)"));
    assert!(!reason.contains("IPC"));
    let finding = report
        .advisor
        .findings
        .iter()
        .find(|f| f.rule_id == "pmu.hygiene_small_delta_mux")
        .unwrap();
    assert_eq!(finding.key_metric, reason);

    req.baseline.as_mut().unwrap().mux_groups = 1;
    let report = capture(&req, samples());
    let diff = report.baseline_diff.unwrap();
    assert!(diff.deltas.is_empty());
    assert!(!diff.mux_diff_warning && !diff.small_delta_mux_warning);
    assert!(!report
        .advisor
        .findings
        .iter()
        .any(|f| f.rule_id.starts_with("pmu.hygiene_")));
}

#[test]
fn capture_rejects_unidentified_or_incomplete_cpu_scope_and_overlapping_samples() {
    let req = CaptureRequest {
        duration_sec: 10,
        topology: Some(CcxTopology::from_cpu_ccx_pairs(&[(0, 0)])),
        ..Default::default()
    };
    for (request, samples, expected_error) in [
        (
            CaptureRequest {
                topology: None,
                ..req.clone()
            },
            vec![sample(1000, 1, Some(FIXED), None)],
            "explicit CPU topology",
        ),
        (
            CaptureRequest {
                topology: Some(CcxTopology::from_cpu_ccx_pairs(&[(0, 0), (2, 0)])),
                ..req.clone()
            },
            vec![sample(1000, 1, Some(FIXED), None)],
            "coverage",
        ),
        (
            req.clone(),
            vec![sample(2000, 2, Some(FIXED), None)],
            "interval differs",
        ),
        (
            req.clone(),
            vec![
                sample(1000, 1, Some(FIXED), None),
                sample(1500, 1, Some(FIXED), None),
            ],
            "overlap",
        ),
        (
            req.clone(),
            vec![
                sample(
                    1000,
                    1,
                    Some("cpu,inst,aperf,mperf\n0,4503599627370496,1,1\n"),
                    None,
                ),
                sample(
                    2000,
                    1,
                    Some("cpu,inst,aperf,mperf\n0,4503599627370496,1,1\n"),
                    None,
                ),
            ],
            "inst",
        ),
    ] {
        let mut coordinator = PmuCoordinator::new(QueuePmuBackend {
            running: false,
            samples: samples.into_iter().collect(),
        });
        let error = run_headless_capture(&request, Some(&mut coordinator), None, None).unwrap_err();
        assert!(format!("{error:#}").contains(expected_error), "{error:#}");
        assert!(!coordinator.backend().is_running());
    }
}

#[test]
fn partial_affinity_cannot_normalize_whole_ccx_uncore_counters() {
    let req = CaptureRequest {
        duration_sec: 1,
        affinity_mask: Some(1),
        topology: Some(CcxTopology::from_cpu_ccx_pairs(&[(0, 0), (2, 0)])),
        ..Default::default()
    };
    let l3 = "ccx,l3_access,l3_miss,l3_lat,l3_mtype\n0,1000,200,3000,200\n";
    let report = capture(&req, [sample(1000, 1, Some(FIXED), Some(l3))]);
    assert_eq!(
        report.summary.raw_cumulative_counters.cpu_ids,
        [0].into_iter().collect()
    );
    assert!(!report
        .summary
        .raw_cumulative_counters
        .present
        .contains("l3_access"));
    assert_eq!(report.summary.ccx_summary[0].l3_lat_ns, None);
    assert_eq!(report.summary.l3_hit_pct, None);
    assert_eq!(report.summary.l3_lat_cyc, None);
    assert_eq!(report.summary.l3_lat_ns, None);
}

#[test]
fn incomplete_l3_coverage_does_not_hide_per_ccx_count_overflow() {
    let req = CaptureRequest {
        duration_sec: 2,
        topology: Some(CcxTopology::from_cpu_ccx_pairs(&[(0, 0), (6, 1)])),
        ..Default::default()
    };
    let core = "cpu,inst,aperf,mperf\n0,4000000000,2000000000,1900000000\n6,4000000000,2000000000,1900000000";
    // Each interval's CCX0 count is exact, but their sum is outside the raw
    // count domain. CCX1 is missing, so the system-wide L3 total is absent.
    let l3 = "ccx,l3_access,l3_miss\n0,4503599627370496,0";
    let mut coordinator = PmuCoordinator::new(QueuePmuBackend {
        running: false,
        samples: [
            sample(1000, 1, Some(core), Some(l3)),
            sample(2000, 1, Some(core), Some(l3)),
        ]
        .into_iter()
        .collect(),
    });
    let error = run_headless_capture(&req, Some(&mut coordinator), None, None).unwrap_err();
    assert!(
        format!("{error:#}").contains("CCX 0 l3_access"),
        "{error:#}"
    );
    assert!(!coordinator.backend().is_running());
}

#[test]
fn no_pmu_requires_timestamped_os_evidence_and_complete_topology() {
    let mut req = CaptureRequest {
        no_pmu: true,
        duration_sec: 10,
        win32_sample_count: 10,
        avg_c0_override_pct: Some(30.0),
        ..Default::default()
    };
    assert!(run_no_pmu_capture(&req).is_err());
    req.win32_window_ms = Some((0, 10000));
    req.win32_etw.available_metrics.push("cpu_topology".into());
    req.win32_etw.logical_cpus = Some(4);
    req.win32_etw.gpu_3d_pct = Some(99.0);
    req.win32_etw.cpu_topology.push(DiagnosticCpu {
        logical_cpu: 0,
        physical_core: 0,
        ccx: 0,
        c0_pct: 30.0,
        dpc_pct: Some(0.0),
        irq_pct: Some(0.0),
    });
    let (_, report) = run_no_pmu_capture(&req).unwrap();
    assert!(report.meta.evidence_gate_passed);
    assert!(!report
        .advisor
        .findings
        .iter()
        .any(|finding| finding.rule_id == "win32.gpu_bound"));
}

#[test]
fn duration_bounds_capture_and_empty_samples_do_not_count_as_evidence() {
    let req = CaptureRequest {
        duration_sec: 3,
        topology: Some(CcxTopology::from_cpu_ccx_pairs(&[(0, 0)])),
        ..Default::default()
    };
    let report = capture(
        &req,
        [
            sample(1000, 1, Some(FIXED), None),
            sample(2000, 1, None, None),
            sample(3000, 1, Some(FIXED), None),
            sample(4000, 1, Some(FIXED), None),
        ],
    );
    assert_eq!(report.meta.elapsed_sec, 3.0);
    assert_eq!(report.meta.sample_count, 2);
    assert_eq!(report.summary.measurement_elapsed_sec, 2.0);
    assert_eq!(report.summary.inst_per_sec, 4e9);
    assert_eq!(report.summary.raw_cumulative_counters.inst, 8_000_000_000);
    assert!(!report.meta.evidence_gate_passed);
    let report = capture(&req, (1..=20).map(|i| sample(i * 1000, 1, None, None)));
    assert_eq!(report.meta.elapsed_sec, 3.0);
    assert_eq!(report.meta.sample_count, 0);
    assert!(report.summary.available_metrics.is_empty());
    assert!(report.summary.raw_cumulative_counters.present.is_empty());
    let report = capture(
        &CaptureRequest {
            interval_sec: Some(2),
            ..req.clone()
        },
        [
            sample(2000, 2, Some(FIXED), None),
            sample(4000, 2, Some(FIXED), None),
        ],
    );
    assert_eq!(report.meta.elapsed_sec, 2.0);
    assert_eq!(report.meta.sample_count, 1);
    assert_eq!(report.summary.inst_per_sec, 2e9);
}

#[test]
fn subsecond_pmu_capture_uses_exact_measurement_time_and_rejects_rounded_interval() {
    let req = CaptureRequest {
        duration_sec: 1,
        interval_ms: Some(10),
        topology: Some(CcxTopology::from_cpu_ccx_pairs(&[(0, 0)])),
        ..Default::default()
    };
    let at = |t, core| sample(t, 1, core, None).with_interval_ms(10);
    let report = capture(
        &req,
        [at(10, Some(FIXED)), at(20, None), at(30, Some(FIXED))],
    );
    assert_eq!(report.meta.interval_ms, 10);
    assert_eq!(report.meta.interval_sec, 1);
    assert_eq!(report.meta.elapsed_sec, 0.03);
    assert_eq!(report.meta.sample_count, 2);
    assert_eq!(report.summary.measurement_elapsed_sec, 0.02);
    assert_eq!(report.summary.inst_per_sec, 4e11);
    let report = capture(&req, (1..=101).map(|i| at(i * 10, Some(FIXED))));
    assert_eq!(report.meta.sample_count, 100);
    assert_eq!(report.meta.elapsed_sec, 1.0);
    assert_eq!(report.summary.measurement_elapsed_sec, 1.0);
    assert!(!report.meta.evidence_gate_passed);
    assert!(report.meta.evidence_gate_reason.contains("1.000/10.000 s"));
    let mut coordinator = PmuCoordinator::new(QueuePmuBackend {
        running: false,
        samples: [sample(16, 1, Some(FIXED), None).with_interval_ms(16)]
            .into_iter()
            .collect(),
    });
    let error = run_headless_capture(&req, Some(&mut coordinator), None, None).unwrap_err();
    assert!(error
        .to_string()
        .contains("16 ms observed, 10 ms requested"));
    assert!(!coordinator.backend().is_running());
}

#[test]
fn subsecond_no_pmu_window_requires_exact_millisecond_alignment() {
    let mut req = CaptureRequest {
        no_pmu: true,
        duration_sec: 1,
        interval_ms: Some(125),
        win32_sample_count: 3,
        win32_window_ms: Some((1000, 1375)),
        ..Default::default()
    };
    let (_, report) = run_no_pmu_capture(&req).unwrap();
    assert_eq!(report.meta.interval_ms, 125);
    assert_eq!(report.meta.elapsed_sec, 0.375);
    assert_eq!(report.meta.sample_count, 3);
    assert_eq!(report.summary.measurement_elapsed_sec, 0.0);
    req.win32_window_ms = Some((1000, 1376));
    assert!(run_no_pmu_capture(&req).is_err());
    req.win32_sample_count = 9;
    req.win32_window_ms = Some((1000, 2125));
    assert!(run_no_pmu_capture(&req).is_err());
    req.interval_sec = Some(1);
    assert!(run_no_pmu_capture(&req).is_err());
}

#[test]
fn fast_headless_advisor_requires_ten_seconds_of_evidence() {
    let req = CaptureRequest {
        duration_sec: 10,
        interval_ms: Some(100),
        topology: Some(CcxTopology::from_cpu_ccx_pairs(&[(0, 0)])),
        ..Default::default()
    };
    let samples =
        |count| (1..=count).map(|i| sample(i * 100, 1, Some(FIXED), None).with_interval_ms(100));
    let short = capture(&req, samples(99));
    assert_eq!(short.meta.sample_count, 99);
    assert!(!short.meta.evidence_gate_passed);
    assert!(short.meta.evidence_gate_reason.contains("9.900/10.000 s"));
    let ready = capture(&req, samples(100));
    assert_eq!(ready.meta.sample_count, 100);
    assert!(ready.meta.evidence_gate_passed);

    let mut req = CaptureRequest {
        no_pmu: true,
        duration_sec: 10,
        interval_ms: Some(100),
        avg_c0_override_pct: Some(75.0),
        win32_sample_count: 99,
        win32_window_ms: Some((1000, 10_900)),
        ..Default::default()
    };
    let (_, short) = run_no_pmu_capture(&req).unwrap();
    assert!(!short.meta.evidence_gate_passed);
    assert_eq!(short.meta.sample_count, 99);
    req.win32_sample_count = 100;
    req.win32_window_ms = Some((1000, 11_000));
    let (_, ready) = run_no_pmu_capture(&req).unwrap();
    assert!(ready.meta.evidence_gate_passed);
    assert_eq!(ready.meta.sample_count, 100);
}

#[test]
fn counters_and_l3_availability_are_intersections_of_aligned_windows() {
    let req = CaptureRequest {
        duration_sec: 3,
        topology: Some(CcxTopology::from_cpu_ccx_pairs(&[(0, 0)])),
        packs: Some(vec![MetricPack::OpCacheDecode]),
        ..Default::default()
    };
    let l3 = "ccx,l3_access,l3_miss,l3_lat,l3_mtype\n0,1000,200,3000,200\n";
    let report = capture(
        &req,
        [
            sample(1000, 1, Some(ALL_LEGACY), Some(l3)),
            sample(3000, 1, Some(FIXED), None),
        ],
    );
    assert_eq!(report.meta.sample_count, 2);
    assert_eq!(report.summary.raw_cumulative_counters.inst, 8_000_000_000);
    assert!(!report
        .summary
        .raw_cumulative_counters
        .present
        .contains("oc_uops"));
    assert!(!report
        .summary
        .raw_cumulative_counters
        .present
        .contains("l3_lat"));
    assert!(!report
        .summary
        .available_metrics
        .iter()
        .any(|name| name == "l3_lat_ns"));
    assert_eq!(report.summary.ccx_summary[0].l3_lat_ns, None);
    assert!(!report.summary.cpi_stack.dram_latency_live);
    assert_eq!(report.summary.l3_hit_pct, None);
    assert_eq!(report.summary.l3_lat_cyc, None);
    assert_eq!(report.summary.l3_lat_ns, None);
}

#[test]
fn observed_zero_l3_values_are_distinct_from_missing_values() {
    let req = CaptureRequest {
        duration_sec: 1,
        topology: Some(CcxTopology::from_cpu_ccx_pairs(&[(0, 0)])),
        ..Default::default()
    };
    let report = capture(
        &req,
        [sample(
            1000,
            1,
            Some(FIXED),
            Some("ccx,l3_access,l3_miss,l3_lat,l3_mtype\n0,100,100,0,100\n"),
        )],
    );
    let json = serde_json::to_value(&report).unwrap();
    for metric in ["l3_hit_pct", "l3_lat_cyc", "l3_lat_ns"] {
        assert!(report
            .summary
            .available_metrics
            .iter()
            .any(|name| name == metric));
        assert_eq!(json["summary"][metric].as_f64(), Some(0.0));
    }
}

#[test]
fn impossible_counter_pairs_cannot_be_repaired_by_later_intervals() {
    let req = CaptureRequest {
        duration_sec: 2,
        topology: Some(CcxTopology::from_cpu_ccx_pairs(&[(0, 0)])),
        packs: Some(vec![MetricPack::Branches]),
        ..Default::default()
    };
    let invalid = "cpu,inst,aperf,mperf,branches,branch_miss\n0,1000,1000,1000,100,101";
    let valid = "cpu,inst,aperf,mperf,branches,branch_miss\n0,1000,1000,1000,100,0";
    let report = capture(
        &req,
        [
            sample(
                1000,
                1,
                Some(invalid),
                Some("ccx,l3_access,l3_miss\n0,100,101"),
            ),
            sample(2000, 1, Some(valid), Some("ccx,l3_access,l3_miss\n0,100,0")),
        ],
    );
    assert_eq!(report.meta.sample_count, 2);
    assert!(!report.summary.raw_cumulative_counters.has("branch_miss"));
    assert!(!report.summary.raw_cumulative_counters.has("l3_miss"));
    assert!(!report
        .summary
        .available_metrics
        .contains(&"l3_hit_pct".into()));
}

#[test]
fn no_pmu_uses_config_defaults_and_does_not_create_false_baseline_or_healthy_checks() {
    let req = CaptureRequest {
        no_pmu: true,
        duration_sec: 10,
        win32_sample_count: 10,
        win32_window_ms: Some((0, 10000)),
        avg_c0_override_pct: Some(30.0),
        config: parse_config("default_preset='tlb-only'").unwrap(),
        baseline: Some(BaselineSnapshot {
            elapsed_sec: 10.0,
            sample_count: 10,
            counters: RawCumulativeCounters {
                cpu_ids: [0].into_iter().collect(),
                present: ["inst", "aperf"]
                    .into_iter()
                    .map(|name| {
                        zen2top_platform::core::csv_parser::CounterId::from_name(name).unwrap()
                    })
                    .collect(),
                inst: 1000,
                aperf: 1000,
                ..Default::default()
            },
            ..Default::default()
        }),
        include_profiler: true,
        ..Default::default()
    };
    let (_, report) = run_no_pmu_capture(&req).unwrap();
    assert_eq!(report.meta.preset, "tlb-only");
    assert!(report.meta.evidence_gate_passed);
    assert!(report.baseline_diff.is_none());
    assert_eq!(
        report.meta.baseline_status.as_deref(),
        Some("unavailable_no_pmu")
    );
    assert!(report.summary.raw_cumulative_counters.present.is_empty());
    assert!(report.advisor.verified_healthy.is_empty());
    assert!(report.profiler.is_none());
    assert_eq!(
        report.meta.profiler_status.as_deref(),
        Some("unavailable_no_samples")
    );
}

#[test]
fn headless_name_only_target_does_not_certify_or_recommend_pausing_ambiguous_process() {
    let mut req = CaptureRequest {
        no_pmu: true,
        duration_sec: 10,
        win32_sample_count: 10,
        win32_window_ms: Some((0, 10000)),
        avg_c0_override_pct: Some(30.0),
        target_name: Some(" Worker.EXE ".into()),
        ..Default::default()
    };
    req.win32_etw
        .available_metrics
        .push("noisy_neighbors".into());
    req.win32_etw.noisy_neighbors = vec![("worker.exe".into(), 4242, 50.0)];
    let (_, report) = run_no_pmu_capture(&req).unwrap();
    assert!(report.meta.evidence_gate_passed);
    assert!(!report
        .advisor
        .findings
        .iter()
        .any(|f| f.rule_id == "win32.noisy_neighbor"));
    assert!(!report
        .advisor
        .verified_healthy
        .iter()
        .any(|h| h.rule_id == "win32.noisy_neighbor"));

    req.win32_etw
        .noisy_neighbors
        .push(("other.exe".into(), 999, 20.0));
    let (_, report) = run_no_pmu_capture(&req).unwrap();
    let finding = report
        .advisor
        .findings
        .iter()
        .find(|f| f.rule_id == "win32.noisy_neighbor")
        .unwrap();
    assert!(finding.key_metric.contains("999"));

    req.target_pid = Some(4242);
    req.win32_etw.noisy_neighbors[1].0 = "worker.exe".into();
    let (_, report) = run_no_pmu_capture(&req).unwrap();
    let finding = report
        .advisor
        .findings
        .iter()
        .find(|f| f.rule_id == "win32.noisy_neighbor")
        .unwrap();
    assert!(finding.key_metric.contains("999"));
}

#[test]
fn zero_opcache_is_measured_and_reaches_advisor() {
    let req = CaptureRequest {
        duration_sec: 10,
        topology: Some(CcxTopology::from_cpu_ccx_pairs(&[(0, 0)])),
        packs: Some(vec![MetricPack::OpCacheDecode]),
        ..Default::default()
    };
    let report = capture(
        &req,
        (1..=10).map(|i| sample(i * 1000, 1, Some(ALL_LEGACY), None)),
    );
    assert!(report.meta.evidence_gate_passed);
    assert!(report
        .summary
        .raw_cumulative_counters
        .present
        .contains("oc_uops"));
    assert!(report
        .advisor
        .findings
        .iter()
        .any(|f| f.rule_id == "uarch.opcache_thrashing"));
    let report = capture(
        &req,
        (1..=10).map(|i| sample(i * 1000, 1, Some(FIXED), None)),
    );
    assert!(!report
        .advisor
        .findings
        .iter()
        .any(|f| f.rule_id == "uarch.opcache_thrashing"));
    assert!(!report
        .advisor
        .verified_healthy
        .iter()
        .any(|f| f.rule_id == "uarch.opcache_thrashing"));
}

#[test]
fn cpu_identity_not_input_order_controls_dpc_and_smt_diagnostics() {
    let mut req = CaptureRequest {
        duration_sec: 10,
        topology: Some(CcxTopology::from_cpu_ccx_pairs(&[
            (0, 0),
            (1, 0),
            (2, 0),
            (3, 0),
        ])),
        smt_pairs: vec![(0, 2), (1, 3)],
        ..Default::default()
    };
    req.config.logical_cpus = 4;
    req.win32_sample_count = 10;
    req.win32_window_ms = Some((0, 10000));
    req.win32_etw.available_metrics = vec!["cpu_topology".into()];
    req.win32_etw.cpu_topology = vec![
        DiagnosticCpu {
            logical_cpu: 3,
            physical_core: 1,
            ccx: 0,
            c0_pct: 0.0,
            dpc_pct: Some(9.0),
            irq_pct: Some(0.0),
        },
        DiagnosticCpu {
            logical_cpu: 1,
            physical_core: 1,
            ccx: 0,
            c0_pct: 30.0,
            dpc_pct: Some(0.0),
            irq_pct: Some(0.0),
        },
        DiagnosticCpu {
            logical_cpu: 0,
            physical_core: 0,
            ccx: 0,
            c0_pct: 90.0,
            dpc_pct: Some(6.0),
            irq_pct: Some(1.0),
        },
        DiagnosticCpu {
            logical_cpu: 2,
            physical_core: 0,
            ccx: 0,
            c0_pct: 0.0,
            dpc_pct: Some(0.0),
            irq_pct: Some(0.0),
        },
    ];
    let csv = "cpu,inst,aperf,mperf\n1,2000000000,1000000000,1140000000\n0,4000000000,3000000000,3420000000\n3,0,0,0\n2,0,0,0\n";
    let report = capture(&req, (1..=10).map(|i| sample(i * 1000, 1, Some(csv), None)));
    assert!(report
        .advisor
        .findings
        .iter()
        .any(|f| f.rule_id == "win32.dpc_irq_collision"));
    assert!(!report
        .advisor
        .findings
        .iter()
        .any(|f| f.rule_id == "pmu.smt_hot_contention"));
    // The same OS observation cannot be reused for a different-duration PMU window.
    req.win32_window_ms = Some((1000, 11000));
    let report = capture(&req, (1..=10).map(|i| sample(i * 1000, 1, Some(csv), None)));
    assert!(!report
        .advisor
        .findings
        .iter()
        .any(|f| f.rule_id == "win32.dpc_irq_collision"));
    assert!(!report
        .advisor
        .verified_healthy
        .iter()
        .any(|f| f.rule_id == "win32.dpc_irq_collision"));
}

#[test]
fn profiler_waker_is_selected_by_total_blocked_time_and_sidecar_is_used_without_pmu() {
    let mut symbols = TieredSymbolResolver::new();
    symbols
        .load_sidecar_json(r#"[{"module":"x.dll","rva_start":1,"rva_end":8,"name":"wait"}]"#)
        .unwrap();
    let req = CaptureRequest {
        no_pmu: true,
        include_profiler: true,
        profiler_samples: vec![
            RawProfilerSample {
                module: "x.dll".into(),
                rva: 1,
                blocked_ms: Some(1.0),
                waker: Some("first".into()),
                ..Default::default()
            },
            RawProfilerSample {
                module: "x.dll".into(),
                rva: 2,
                blocked_ms: Some(100.0),
                waker: Some("dominant".into()),
                ..Default::default()
            },
            RawProfilerSample {
                module: "x.dll".into(),
                rva: 3,
                blocked_ms: Some(100.0),
                waker: Some("dominant".into()),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let (_, report) = run_no_pmu_capture_with_symbols(&req, Some(&symbols)).unwrap();
    let profiler = report.profiler.unwrap();
    assert_eq!(profiler.off_cpu_top.len(), 1);
    assert_eq!(profiler.off_cpu_top[0].name, "wait");
    assert_eq!(profiler.off_cpu_top[0].blocked_ms, 201.0);
    assert_eq!(
        profiler.off_cpu_top[0].top_waker.as_deref(),
        Some("dominant")
    );
}

#[test]
fn profiler_rejects_overflow_and_does_not_invent_zero_weight_observations() {
    let mut req = CaptureRequest {
        no_pmu: true,
        include_profiler: true,
        profiler_samples: vec![RawProfilerSample::default()],
        ..Default::default()
    };
    let (_, report) = run_no_pmu_capture(&req).unwrap();
    assert!(report.profiler.is_none());
    for sample in [
        RawProfilerSample {
            weight: u64::MAX,
            ..Default::default()
        },
        RawProfilerSample {
            blocked_ms: Some(f64::MAX),
            waker: Some("wake".into()),
            ..Default::default()
        },
    ] {
        req.profiler_samples = vec![sample.clone(), sample];
        assert!(run_no_pmu_capture(&req)
            .unwrap_err()
            .to_string()
            .contains("overflow"));
    }
}

#[test]
fn headless_capture_handles_exit_codes_1_2_and_3_deterministically() {
    // Exit code 2: target unavailable / exited before valid samples.
    let missing_req = CaptureRequest {
        target_name: Some("missing.exe".to_string()),
        target_missing_or_exited: true,
        ..CaptureRequest::default()
    };
    let (code2, rep2) =
        run_no_pmu_capture(&missing_req).expect("target unavailable returns code 2");
    assert_eq!(code2, HeadlessExitCode::TargetUnavailable);
    assert!(rep2.target.exited_early);

    // Exit code 3: PMC contention without eviction.
    let contention_req = CaptureRequest {
        no_pmu: false,
        contention: Some(PmcContentionReport {
            detected: true,
            occupants: vec![classify_occupant(
                PmcOccupantKind::CompetingProcess,
                "AMDuProfCLI.exe",
                Some(5150),
                None,
                None,
            )],
            summary: "PMCs busy".to_string(),
            remediation: "Run interactive --unlock-pmc or pass --no-pmu".to_string(),
        }),
        ..CaptureRequest::default()
    };
    let (code3, rep3) = run_no_pmu_capture(&contention_req).expect("contention returns code 3");
    assert_eq!(code3, HeadlessExitCode::PmcContention);
    assert!(rep3
        .meta
        .pmc_contention
        .as_ref()
        .is_some_and(|c| c.detected));

    // Exit code 1 / error path: invalid interval or live PMU without backend.
    let bad_interval = CaptureRequest {
        interval_sec: Some(3),
        ..CaptureRequest::default()
    };
    assert!(run_no_pmu_capture(&bad_interval).is_err());

    let unimplemented_pmu = CaptureRequest {
        no_pmu: false,
        ..CaptureRequest::default()
    };
    assert!(run_no_pmu_capture(&unimplemented_pmu).is_err());
}
