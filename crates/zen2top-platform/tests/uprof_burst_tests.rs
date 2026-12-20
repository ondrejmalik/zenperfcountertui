use std::{
    ffi::OsStr,
    fs,
    panic::{catch_unwind, AssertUnwindSafe},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
    time::Duration,
};

use zen2top_platform::{
    live::{discover_uprof_cli_in, run_coordinated_ibs_burst},
    pmu::{
        uprof_burst::{
            build_collect_args, build_report_args, clamp_burst_duration, extract_burst_degradation,
            parse_uprof_cli_report, BurstDegradationReason, BurstPhase, BurstTempDir,
            UprofBurstRunner, DEFAULT_REPORT_TIMEOUT_SEC, MAX_BURST_DURATION_SEC,
            MAX_HOT_FUNCTIONS, MIN_BURST_DURATION_SEC,
        },
        BurstKind, BurstRequest, PmuBackend, PmuCoordinator, PmuSample,
    },
};

#[derive(Debug, Clone, PartialEq, Eq)]
enum LifecycleEvent {
    Start,
    Pause,
    Resume,
    Stop,
}

struct TrackingPmuBackend {
    running: Arc<AtomicBool>,
    log: Arc<Mutex<Vec<LifecycleEvent>>>,
    fail_resume: bool,
}

impl TrackingPmuBackend {
    fn new(running: Arc<AtomicBool>, log: Arc<Mutex<Vec<LifecycleEvent>>>) -> Self {
        Self {
            running,
            log,
            fail_resume: false,
        }
    }
}

impl PmuBackend for TrackingPmuBackend {
    fn start(&mut self) -> anyhow::Result<()> {
        self.log.lock().unwrap().push(LifecycleEvent::Start);
        self.running.store(true, Ordering::SeqCst);
        Ok(())
    }

    fn stop(&mut self) -> anyhow::Result<()> {
        self.log.lock().unwrap().push(LifecycleEvent::Stop);
        self.running.store(false, Ordering::SeqCst);
        Ok(())
    }

    fn pause(&mut self) -> anyhow::Result<()> {
        self.log.lock().unwrap().push(LifecycleEvent::Pause);
        self.running.store(false, Ordering::SeqCst);
        Ok(())
    }

    fn resume(&mut self) -> anyhow::Result<()> {
        self.log.lock().unwrap().push(LifecycleEvent::Resume);
        if self.fail_resume {
            anyhow::bail!("simulated PCM resume failure after burst");
        }
        self.running.store(true, Ordering::SeqCst);
        Ok(())
    }

    fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    fn poll_sample(&mut self) -> anyhow::Result<Option<PmuSample>> {
        Ok(None)
    }
}

#[test]
fn duration_is_strictly_clamped_to_5_through_10_seconds() {
    assert_eq!(clamp_burst_duration(0), MIN_BURST_DURATION_SEC);
    assert_eq!(clamp_burst_duration(1), MIN_BURST_DURATION_SEC);
    assert_eq!(clamp_burst_duration(4), MIN_BURST_DURATION_SEC);
    assert_eq!(clamp_burst_duration(5), 5);
    assert_eq!(clamp_burst_duration(7), 7);
    assert_eq!(clamp_burst_duration(10), MAX_BURST_DURATION_SEC);
    assert_eq!(clamp_burst_duration(11), MAX_BURST_DURATION_SEC);
    assert_eq!(clamp_burst_duration(60), MAX_BURST_DURATION_SEC);
    assert_eq!(clamp_burst_duration(u64::MAX), MAX_BURST_DURATION_SEC);
}

#[test]
fn collect_and_report_args_cover_all_burst_kinds_and_clamp_duration() {
    let session = Path::new("session_dir");
    let log_dir = Path::new("log_dir");
    let report_csv = Path::new("report.csv");

    let ibs_args = build_collect_args(
        &BurstRequest {
            kind: BurstKind::IbsOp,
            pid: Some(4321),
            duration_sec: 1,
        },
        session,
        log_dir,
    );
    let ibs_strs: Vec<String> = ibs_args
        .iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        ibs_strs,
        vec![
            "collect",
            "--config",
            "ibs",
            "-d",
            "5",
            "-o",
            "session_dir",
            "--log-path",
            "log_dir",
            "-p",
            "4321",
        ]
    );

    let dram_args = build_collect_args(
        &BurstRequest {
            kind: BurstKind::DramL3,
            pid: None,
            duration_sec: 30,
        },
        session,
        log_dir,
    );
    let dram_strs: Vec<String> = dram_args
        .iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    assert!(dram_strs
        .windows(2)
        .any(|w| w == ["--config", "data_access"]));
    assert!(dram_strs.windows(2).any(|w| w == ["-d", "10"]));
    assert!(dram_strs.contains(&"-a".to_owned()));
    assert!(!dram_strs.contains(&"-p".to_owned()));

    let branch_args = build_collect_args(
        &BurstRequest {
            kind: BurstKind::BranchMiss,
            pid: Some(99),
            duration_sec: 8,
        },
        session,
        log_dir,
    );
    let branch_strs: Vec<String> = branch_args
        .iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    assert!(branch_strs.windows(2).any(|w| w == ["--config", "branch"]));
    assert!(branch_strs.windows(2).any(|w| w == ["-d", "8"]));

    let tlb_args = build_collect_args(
        &BurstRequest {
            kind: BurstKind::TlbWalk,
            pid: None,
            duration_sec: 5,
        },
        session,
        log_dir,
    );
    let tlb_strs: Vec<String> = tlb_args
        .iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    assert!(tlb_strs
        .windows(2)
        .any(|w| w == ["--config", "data_access"]));
    assert!(tlb_strs
        .windows(2)
        .any(|w| w == ["--config", "inst_access"]));

    let report_args = build_report_args(session, report_csv, log_dir, Some(4321), 64);
    let report_strs: Vec<String> = report_args
        .iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    assert!(report_strs.starts_with(&[
        "report".to_owned(),
        "-i".to_owned(),
        "session_dir".to_owned()
    ]));
    assert!(report_strs
        .windows(2)
        .any(|w| w == ["--report-output", "report.csv"]));
    assert!(report_strs
        .windows(2)
        .any(|w| w == ["--agg-interval", "high"]));
    assert!(report_strs.windows(2).any(|w| w == ["--cutoff", "64"]));
    assert!(report_strs.windows(2).any(|w| w == ["-p", "4321"]));
    const { assert!(DEFAULT_REPORT_TIMEOUT_SEC >= 60) };
}

#[test]
fn discover_uprof_cli_follows_precedence_and_degrades_cleanly() {
    let root = BurstTempDir::create().unwrap();
    let override_cli = root.path().join("override_cli.exe");
    let sibling_dir = root.path().join("sibling");
    let sibling_pcm = sibling_dir.join("AMDuProfPcm.exe");
    let sibling_cli = sibling_dir.join("AMDuProfCLI.exe");
    let pf_root = root.path().join("ProgramFiles");
    let pf_old = pf_root.join("AMD").join("AMDuProf_5.0").join("bin");
    let pf_new = pf_root.join("AMD").join("AMDuProf_6.0").join("bin");
    fs::create_dir_all(&sibling_dir).unwrap();
    fs::create_dir_all(&pf_old).unwrap();
    fs::create_dir_all(&pf_new).unwrap();
    fs::write(&override_cli, b"stub").unwrap();
    fs::write(&sibling_pcm, b"stub").unwrap();
    fs::write(&sibling_cli, b"stub").unwrap();
    fs::write(pf_old.join("AMDuProfCLI.exe"), b"stub").unwrap();
    fs::write(pf_new.join("AMDuProfCLI.exe"), b"stub").unwrap();

    // 1. Explicit env override wins.
    let found = discover_uprof_cli_in(
        Some(override_cli.as_os_str()),
        Some(&sibling_pcm),
        None,
        std::slice::from_ref(&pf_root),
    )
    .unwrap();
    assert_eq!(found, override_cli);

    // 2. Invalid env override fails honestly instead of silently falling back (AG-01).
    let missing_override = root.path().join("does_not_exist.exe");
    assert!(discover_uprof_cli_in(
        Some(missing_override.as_os_str()),
        Some(&sibling_pcm),
        None,
        std::slice::from_ref(&pf_root),
    )
    .is_err());

    // 3. Sibling AMDuProfCLI next to AMDuProfPcm wins over Program Files.
    let found = discover_uprof_cli_in(
        None,
        Some(&sibling_pcm),
        None,
        std::slice::from_ref(&pf_root),
    )
    .unwrap();
    assert_eq!(found, sibling_cli);

    // 4. Program Files picks newest AMDuProf version first.
    let found = discover_uprof_cli_in(None, None, None, std::slice::from_ref(&pf_root)).unwrap();
    assert_eq!(found, pf_new.join("AMDuProfCLI.exe"));

    // 5. Missing everywhere degrades cleanly with actionable error.
    let err = discover_uprof_cli_in(None, None, Some(OsStr::new("")), &[]).unwrap_err();
    assert!(err.to_string().contains("AMDuProfCLI.exe not found"));
}

#[test]
fn parse_ibs_multi_section_csv_handles_quoted_cpp_symbols_and_stall_metrics() {
    let csv = r#"AMD uProf Profile Report
Profile Type,Instruction-based Sampling

HOTTEST FUNCTIONS
Function,Module,IBS_ALL_OPS (samples),IBS_ALL_OPS (%),IBS_DC_MISS (samples),IBS_DC_MISS_LAT,AVE_DC_MISS_LAT,IBS_NB_LOCAL_DRAM (samples),IBS_NB_REMOTE_DRAM (samples),IBS_NB_LOCAL_L3 (samples),IBS_MISP_BR (samples),MISP_RATIO,IBS_DTLB_L1M_L2M (samples),IBS_ITLB_L1M_L2M (samples),AVE_TAG_TO_RET
"std::unordered_map<int, int>::find(int const&)",C:\game\bin\sim.exe,"1,200",60.0%,400,88000,220.5,250,50,100,15,4.2%,42,3,310.0
physics_step,C:\game\bin\physics.dll,800,40.0%,200,30000,-,80,0,120,90,19.8%,5,12,145.0

HOTTEST MODULES
Module,IBS_ALL_OPS (samples),IBS_ALL_OPS (%)
sim.exe,1200,60.0%
physics.dll,800,40.0%
"#;

    let report = parse_uprof_cli_report(csv, BurstKind::IbsOp, Some(1234), 5, 5, 5.2).unwrap();
    assert_eq!(report.total_samples, 2000);
    assert_eq!(report.hot_functions.len(), 2);
    assert!(report.warnings.is_empty());

    let top = &report.hot_functions[0];
    assert_eq!(
        top.function,
        "std::unordered_map<int, int>::find(int const&)"
    );
    assert_eq!(top.module, "sim.exe");
    assert_eq!(top.metrics.samples, 1200);
    assert!((top.metrics.sample_pct - 60.0).abs() < 0.01);
    assert_eq!(top.metrics.dc_misses, Some(400));
    assert_eq!(top.metrics.dram_fills, Some(300));
    assert_eq!(top.metrics.l3_fills, Some(100));
    assert_eq!(top.metrics.branch_mispredicts, Some(15));
    assert_eq!(top.metrics.branch_mispredict_pct, Some(4.2));
    assert_eq!(top.metrics.avg_load_latency_cyc, Some(220.5));
    assert_eq!(top.metrics.dtlb_l2_misses, Some(42));
    assert_eq!(top.metrics.itlb_l2_misses, Some(3));
    assert_eq!(top.metrics.avg_tag_to_ret_cyc, Some(310.0));

    // Second row had "-" for AVE_DC_MISS_LAT, so parser derives 30000 / 200 = 150.0 cleanly.
    let second = &report.hot_functions[1];
    assert_eq!(second.function, "physics_step");
    assert_eq!(second.module, "physics.dll");
    assert_eq!(second.metrics.avg_load_latency_cyc, Some(150.0));
    assert_eq!(second.metrics.branch_mispredicts, Some(90));
    assert_eq!(second.metrics.branch_mispredict_pct, Some(19.8));

    // Aggregate sums accurately without including HOTTEST MODULES rows.
    assert_eq!(report.aggregate.samples, 2000);
    assert_eq!(report.aggregate.dc_misses, Some(600));
    assert_eq!(report.aggregate.dram_fills, Some(380));
    assert_eq!(report.aggregate.l3_fills, Some(220));
    assert_eq!(report.aggregate.branch_mispredicts, Some(105));
    assert_eq!(report.aggregate.dtlb_l2_misses, Some(47));
    assert_eq!(report.aggregate.itlb_l2_misses, Some(15));
}

#[test]
fn parse_pmc_burst_reports_handles_dram_branch_tlb_and_zero_samples_honestly() {
    // Empty / zero-sample report must NOT fabricate samples (AG-01).
    let empty_csv = "HOTTEST FUNCTIONS\nFunction,Module,IBS_ALL_OPS (samples)\n";
    let empty = parse_uprof_cli_report(empty_csv, BurstKind::IbsOp, None, 5, 5, 5.0).unwrap();
    assert_eq!(empty.total_samples, 0);
    assert!(empty.hot_functions.is_empty());
    assert!(!empty.warnings.is_empty());

    // Branch report
    let branch_csv = "\
Function,Module,RETIRED_BR_INST_MISP,%RETIRED_BR_INST_MISP
parser_dispatch,app.exe,950,24.5%
lexer_step,app.exe,50,1.2%
";
    let br =
        parse_uprof_cli_report(branch_csv, BurstKind::BranchMiss, Some(88), 5, 5, 5.0).unwrap();
    assert_eq!(br.total_samples, 1000);
    assert_eq!(br.hot_functions[0].function, "parser_dispatch");
    assert!((br.hot_functions[0].metrics.sample_pct - 95.0).abs() < 0.01);
    assert_eq!(br.hot_functions[0].metrics.branch_mispredicts, Some(950));
    assert_eq!(
        br.hot_functions[0].metrics.branch_mispredict_pct,
        Some(24.5)
    );

    // Bounded capping at MAX_HOT_FUNCTIONS (64)
    let mut big_csv = String::from("Function,Module,L2_DTLB_MISSES,L2_ITLB_MISSES\n");
    for i in 0..100 {
        big_csv.push_str(&format!("fn_{i:03},mod.dll,{},{}\n", i + 1, 2));
    }
    let tlb = parse_uprof_cli_report(&big_csv, BurstKind::TlbWalk, None, 10, 10, 10.0).unwrap();
    assert_eq!(tlb.hot_functions.len(), MAX_HOT_FUNCTIONS);
    assert_eq!(tlb.hot_functions[0].function, "fn_099");
    assert_eq!(tlb.total_samples, (1..=100).sum::<u64>());
    assert_eq!(tlb.aggregate.itlb_l2_misses, Some(200));
}

#[test]
fn burst_temp_dir_raii_cleans_up_on_drop_and_panic_unwind() {
    let leaked_path;
    {
        let dir = BurstTempDir::create().unwrap();
        leaked_path = dir.path().to_path_buf();
        fs::create_dir_all(dir.path().join("session")).unwrap();
        fs::write(dir.path().join("session").join("raw.prd"), b"data").unwrap();
        assert!(leaked_path.exists());
    }
    assert!(
        !leaked_path.exists(),
        "BurstTempDir must delete artifacts on drop"
    );

    let unwind_path = Arc::new(Mutex::new(PathBuf::new()));
    let unwind_clone = Arc::clone(&unwind_path);
    let panicked = catch_unwind(AssertUnwindSafe(move || {
        let dir = BurstTempDir::create().unwrap();
        *unwind_clone.lock().unwrap() = dir.path().to_path_buf();
        fs::write(dir.path().join("partial.csv"), b"temp").unwrap();
        panic!("simulated burst unwind");
    }));
    assert!(panicked.is_err());
    assert!(
        !unwind_path.lock().unwrap().exists(),
        "BurstTempDir must delete artifacts on panic unwind"
    );
}

#[test]
fn coordinator_missing_binary_degrades_gracefully_and_restarts_pcm() {
    let running = Arc::new(AtomicBool::new(false));
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut coord = PmuCoordinator::new(TrackingPmuBackend::new(
        Arc::clone(&running),
        Arc::clone(&log),
    ));
    coord.start().unwrap();
    assert!(running.load(Ordering::SeqCst));

    let missing_exe = PathBuf::from("nonexistent_amduprofcli_987654.exe");
    let req = BurstRequest {
        kind: BurstKind::IbsOp,
        pid: Some(42),
        duration_sec: 5,
    };
    let outcome = run_coordinated_ibs_burst(Some(&mut coord), missing_exe, &req, None, None);

    assert!(outcome.report.is_err());
    assert!(matches!(
        outcome.degradation,
        Some(BurstDegradationReason::BinaryNotFound(_))
    ));
    assert!(outcome.pcm_was_running);
    assert!(outcome.pcm_resumed);
    assert!(outcome.pcm_resume_error.is_none());
    assert!(running.load(Ordering::SeqCst));
    assert!(!coord.is_burst_active());
    assert_eq!(
        *log.lock().unwrap(),
        vec![
            LifecycleEvent::Start,
            LifecycleEvent::Pause,
            LifecycleEvent::Resume,
        ]
    );
}

#[cfg(windows)]
fn write_fake_uprof_cmd(dir: &Path, name: &str, body: &str) -> PathBuf {
    let script = dir.join(name);
    fs::write(&script, body).unwrap();
    script
}

#[cfg(windows)]
#[test]
fn coordinator_end_to_end_success_serializes_pcm_cleans_temp_and_resumes() {
    let fixture_root = BurstTempDir::create().unwrap();
    let burst_temp_parent = fixture_root.path().join("burst_runs");
    fs::create_dir_all(&burst_temp_parent).unwrap();
    let pcm_running = Arc::new(AtomicBool::new(false));
    let log = Arc::new(Mutex::new(Vec::new()));

    // Fake AMDuProfCLI that records collect/report invocations, creates a session dir,
    // and emits a real IBS CSV report.
    let fake_cli = write_fake_uprof_cmd(
        fixture_root.path(),
        "fake_uprof_ok.cmd",
        concat!(
            "@echo off\r\n",
            "if \"%1\"==\"collect\" goto do_collect\r\n",
            "if \"%1\"==\"report\" goto do_report\r\n",
            "exit /b 2\r\n",
            ":do_collect\r\n",
            ":collect_loop\r\n",
            "if \"%1\"==\"\" exit /b 3\r\n",
            "if \"%1\"==\"-o\" goto got_out\r\n",
            "shift\r\n",
            "goto collect_loop\r\n",
            ":got_out\r\n",
            "mkdir \"%~2\" >nul 2>&1\r\n",
            "echo raw> \"%~2\\session.raw\"\r\n",
            "exit /b 0\r\n",
            ":do_report\r\n",
            ":report_loop\r\n",
            "if \"%1\"==\"\" exit /b 4\r\n",
            "if \"%1\"==\"--report-output\" goto got_csv\r\n",
            "shift\r\n",
            "goto report_loop\r\n",
            ":got_csv\r\n",
            "> \"%~2\" echo HOTTEST FUNCTIONS\r\n",
            ">> \"%~2\" echo Function,Module,IBS_ALL_OPS (samples^),IBS_DC_MISS (samples^),AVE_DC_MISS_LAT,IBS_NB_LOCAL_DRAM (samples^)\r\n",
            ">> \"%~2\" echo hot_kernel,bench.exe,500,250,192.0,180\r\n",
            ">> \"%~2\" echo cold_helper,bench.exe,100,20,45.0,5\r\n",
            "exit /b 0\r\n",
        ),
    );

    let mut coord = PmuCoordinator::new(TrackingPmuBackend::new(
        Arc::clone(&pcm_running),
        Arc::clone(&log),
    ));
    coord.start().unwrap();
    assert!(pcm_running.load(Ordering::SeqCst));

    let saw_pcm_stopped_during_burst = Arc::new(AtomicBool::new(false));
    let pcm_running_obs = Arc::clone(&pcm_running);
    let saw_clone = Arc::clone(&saw_pcm_stopped_during_burst);
    let phases = Arc::new(Mutex::new(Vec::new()));
    let phases_clone = Arc::clone(&phases);

    let mut runner = UprofBurstRunner::new(fake_cli)
        .with_temp_root(burst_temp_parent.clone())
        .with_progress(move |p| {
            // Prove PCM is NEVER running during Collecting or Reporting phases (AG-08).
            if matches!(p.phase, BurstPhase::Collecting | BurstPhase::Reporting) {
                assert!(
                    !pcm_running_obs.load(Ordering::SeqCst),
                    "AMDuProfPcm MUST NOT run concurrently with AMDuProfCLI!"
                );
                saw_clone.store(true, Ordering::SeqCst);
            }
            phases_clone.lock().unwrap().push(p.phase);
        });

    let req = BurstRequest {
        kind: BurstKind::IbsOp,
        pid: Some(1234),
        duration_sec: 2, // Clamped to 5s!
    };
    let summary = coord.run_coordinated_burst(&mut runner, &req).unwrap();
    let report = runner.take_last_report().unwrap();

    assert!(saw_pcm_stopped_during_burst.load(Ordering::SeqCst));
    assert!(
        pcm_running.load(Ordering::SeqCst),
        "PCM must resume after burst"
    );
    assert!(!coord.is_burst_active());
    assert_eq!(report.clamped_duration_sec, 5);
    assert_eq!(report.total_samples, 600);
    assert_eq!(report.hot_functions.len(), 2);
    assert_eq!(report.hot_functions[0].function, "hot_kernel");
    assert_eq!(
        report.hot_functions[0].metrics.avg_load_latency_cyc,
        Some(192.0)
    );
    assert_eq!(report.hot_functions[0].metrics.dram_fills, Some(180));
    assert_eq!(summary.sample_count, 600);
    assert!(summary.summary.contains("hot_kernel"));

    // Verify RAII temp directory was cleaned up completely (zero leftover session dirs).
    let leftovers: Vec<_> = fs::read_dir(&burst_temp_parent).unwrap().collect();
    assert!(
        leftovers.is_empty(),
        "Temp burst directory must be deleted after completion"
    );

    assert_eq!(
        *log.lock().unwrap(),
        vec![
            LifecycleEvent::Start,
            LifecycleEvent::Pause,
            LifecycleEvent::Resume,
        ]
    );
    let recorded_phases = phases.lock().unwrap();
    assert!(recorded_phases.contains(&BurstPhase::Collecting));
    assert!(recorded_phases.contains(&BurstPhase::Reporting));
}

#[cfg(windows)]
#[test]
fn coordinator_degrades_and_restarts_pcm_on_access_denied_target_exit_and_contention() {
    let fixture_root = BurstTempDir::create().unwrap();
    let burst_temp_parent = fixture_root.path().join("burst_runs");
    fs::create_dir_all(&burst_temp_parent).unwrap();

    let cases = [
        (
            "fake_denied.cmd",
            "@echo off\r\necho ERROR: Access is denied. Requires administrator privileges.\r\nexit /b 5\r\n",
            "privileges",
        ),
        (
            "fake_exited.cmd",
            "@echo off\r\necho ERROR: Invalid PID 9999 - process has exited.\r\nexit /b 1\r\n",
            "target",
        ),
        (
            "fake_busy.cmd",
            "@echo off\r\necho ERROR: Performance counters are already in use by another profiler.\r\nexit /b 1\r\n",
            "contention",
        ),
    ];

    for (script_name, body, expected_kind) in cases {
        let fake_cli = write_fake_uprof_cmd(fixture_root.path(), script_name, body);
        let running = Arc::new(AtomicBool::new(false));
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut coord = PmuCoordinator::new(TrackingPmuBackend::new(
            Arc::clone(&running),
            Arc::clone(&log),
        ));
        coord.start().unwrap();

        let mut runner = UprofBurstRunner::new(fake_cli).with_temp_root(burst_temp_parent.clone());
        let req = BurstRequest {
            kind: BurstKind::IbsOp,
            pid: Some(9999),
            duration_sec: 5,
        };
        let err = coord.run_coordinated_burst(&mut runner, &req).unwrap_err();
        let reason = extract_burst_degradation(&err).expect("typed degradation reason");
        match expected_kind {
            "privileges" => assert!(matches!(
                reason,
                BurstDegradationReason::InsufficientPrivileges(_)
            )),
            "target" => assert!(matches!(reason, BurstDegradationReason::TargetExited(_))),
            "contention" => assert!(matches!(reason, BurstDegradationReason::PmcContention(_))),
            _ => unreachable!(),
        }

        // PCM MUST be restarted and temp dir MUST be empty even on failure!
        assert!(running.load(Ordering::SeqCst));
        assert!(!coord.is_burst_active());
        assert_eq!(
            *log.lock().unwrap(),
            vec![
                LifecycleEvent::Start,
                LifecycleEvent::Pause,
                LifecycleEvent::Resume,
            ]
        );
        assert!(
            fs::read_dir(&burst_temp_parent).unwrap().next().is_none(),
            "temp dir must be removed after failed burst ({expected_kind})"
        );
    }
}

#[cfg(windows)]
#[test]
fn coordinator_cancels_in_flight_burst_reaps_child_cleans_temp_and_resumes_pcm() {
    let fixture_root = BurstTempDir::create().unwrap();
    let burst_temp_parent = fixture_root.path().join("burst_runs");
    fs::create_dir_all(&burst_temp_parent).unwrap();

    // Pure cmd busy-wait with zero grandchild processes so kill() terminates immediately.
    let fake_cli = write_fake_uprof_cmd(
        fixture_root.path(),
        "fake_hang.cmd",
        "@echo off\r\n:spin\r\ngoto spin\r\n",
    );

    let running = Arc::new(AtomicBool::new(false));
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut coord = PmuCoordinator::new(TrackingPmuBackend::new(
        Arc::clone(&running),
        Arc::clone(&log),
    ));
    coord.start().unwrap();

    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_trigger = Arc::clone(&cancel);
    let trigger = thread::spawn(move || {
        thread::sleep(Duration::from_millis(120));
        cancel_trigger.store(true, Ordering::Release);
    });

    let mut runner = UprofBurstRunner::new(fake_cli)
        .with_temp_root(burst_temp_parent.clone())
        .with_cancel(cancel);
    let req = BurstRequest {
        kind: BurstKind::IbsOp,
        pid: None,
        duration_sec: 5,
    };
    let err = coord.run_coordinated_burst(&mut runner, &req).unwrap_err();
    trigger.join().unwrap();

    assert_eq!(
        extract_burst_degradation(&err),
        Some(BurstDegradationReason::Cancelled)
    );
    assert!(
        running.load(Ordering::SeqCst),
        "PCM must resume after cancel"
    );
    assert!(!coord.is_burst_active());
    assert!(
        fs::read_dir(&burst_temp_parent).unwrap().next().is_none(),
        "temp dir must be removed after cancel"
    );
}

#[cfg(windows)]
#[test]
fn resume_failure_after_successful_burst_is_reported_honestly() {
    let fixture_root = BurstTempDir::create().unwrap();
    let fake_cli = write_fake_uprof_cmd(
        fixture_root.path(),
        "fake_uprof_resume_fail.cmd",
        concat!(
            "@echo off\r\n",
            "if \"%1\"==\"collect\" goto do_collect\r\n",
            "if \"%1\"==\"report\" goto do_report\r\n",
            "exit /b 2\r\n",
            ":do_collect\r\n",
            ":collect_loop\r\n",
            "if \"%1\"==\"\" exit /b 3\r\n",
            "if \"%1\"==\"-o\" goto got_out\r\n",
            "shift\r\n",
            "goto collect_loop\r\n",
            ":got_out\r\n",
            "mkdir \"%~2\" >nul 2>&1\r\n",
            "echo raw> \"%~2\\session.raw\"\r\n",
            "exit /b 0\r\n",
            ":do_report\r\n",
            ":report_loop\r\n",
            "if \"%1\"==\"\" exit /b 4\r\n",
            "if \"%1\"==\"--report-output\" goto got_csv\r\n",
            "shift\r\n",
            "goto report_loop\r\n",
            ":got_csv\r\n",
            "> \"%~2\" echo Function,Module,IBS_ALL_OPS (samples^)\r\n",
            ">> \"%~2\" echo kernel_main,app.exe,333\r\n",
            "exit /b 0\r\n",
        ),
    );

    let running = Arc::new(AtomicBool::new(false));
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut backend = TrackingPmuBackend::new(Arc::clone(&running), Arc::clone(&log));
    backend.fail_resume = true;
    let mut coord = PmuCoordinator::new(backend);
    coord.start().unwrap();

    let req = BurstRequest {
        kind: BurstKind::IbsOp,
        pid: None,
        duration_sec: 5,
    };
    let outcome = run_coordinated_ibs_burst(Some(&mut coord), fake_cli, &req, None, None);

    // Real report preserved AND resume failure surfaced honestly (AG-01).
    let report = outcome
        .report
        .expect("captured burst report should be preserved");
    assert_eq!(report.total_samples, 333);
    assert!(outcome.pcm_was_running);
    assert!(!outcome.pcm_resumed);
    assert!(outcome
        .pcm_resume_error
        .as_deref()
        .is_some_and(|e| e.contains("simulated PCM resume failure")));
    assert!(!coord.is_burst_active());
}

#[cfg(windows)]
#[test]
fn report_timeout_kills_child_cleans_temp_and_resumes_pcm() {
    let fixture_root = BurstTempDir::create().unwrap();
    let burst_temp_parent = fixture_root.path().join("burst_runs");
    fs::create_dir_all(&burst_temp_parent).unwrap();

    // Collect succeeds fast; report spins forever and must be killed by report_timeout.
    let fake_cli = write_fake_uprof_cmd(
        fixture_root.path(),
        "fake_report_timeout.cmd",
        concat!(
            "@echo off\r\n",
            "if \"%1\"==\"collect\" (\r\n",
            "  mkdir \"%~7\" >nul 2>&1\r\n",
            "  echo raw > \"%~7\\session.raw\"\r\n",
            "  exit /b 0\r\n",
            ")\r\n",
            ":spin\r\n",
            "goto spin\r\n",
        ),
    );

    let running = Arc::new(AtomicBool::new(false));
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut coord = PmuCoordinator::new(TrackingPmuBackend::new(
        Arc::clone(&running),
        Arc::clone(&log),
    ));
    coord.start().unwrap();

    let mut runner = UprofBurstRunner::new(fake_cli)
        .with_temp_root(burst_temp_parent.clone())
        .with_timeouts(Duration::from_secs(5), Duration::from_millis(150));
    let req = BurstRequest {
        kind: BurstKind::IbsOp,
        pid: None,
        duration_sec: 5,
    };
    let err = coord.run_coordinated_burst(&mut runner, &req).unwrap_err();
    assert!(matches!(
        extract_burst_degradation(&err),
        Some(BurstDegradationReason::TimedOut(_))
    ));
    assert!(
        running.load(Ordering::SeqCst),
        "PCM must resume after timeout"
    );
    assert!(!coord.is_burst_active());
    assert!(
        fs::read_dir(&burst_temp_parent).unwrap().next().is_none(),
        "temp dir must be removed after timeout"
    );
}
