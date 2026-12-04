use super::*;
use clap::Parser;
use zen2top_platform::pmu::contention::{classify_occupant, PmcOccupantKind};

#[test]
fn launch_affinity_parses_masks_and_preserves_child_arguments() {
    for mask in ["16", "0x10", "0X10"] {
        let cli = Cli::try_parse_from([
            "zen2top",
            "--headless",
            "--launch",
            "child.exe",
            "--affinity",
            mask,
            "--",
            "--affinity",
            "0",
            "arg with spaces",
        ])
        .unwrap();
        assert_eq!(cli.affinity, Some(16));
        assert_eq!(cli.launch_args, ["--affinity", "0", "arg with spaces"]);
    }
    for mask in ["0", "0x0", "0x", "0xgg", "+1", "18446744073709551616"] {
        assert!(Cli::try_parse_from([
            "zen2top",
            "--headless",
            "--launch",
            "child.exe",
            "--affinity",
            mask,
        ])
        .is_err());
    }
    assert!(Cli::try_parse_from(["zen2top", "--headless", "--affinity", "1"]).is_err());
    assert!(Cli::try_parse_from(["zen2top", "--launch", "child.exe", "--affinity", "1"]).is_err());
}

#[test]
fn launch_affinity_conflicts_with_attach_even_without_launch() {
    for args in [
        ["--affinity", "1", "--target", "1234"],
        ["--target", "1234", "--affinity", "1"],
    ] {
        let error = Cli::try_parse_from(
            ["zen2top", "--headless", "--no-pmu"]
                .into_iter()
                .chain(args),
        )
        .unwrap_err();
        assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
    }
}

#[test]
fn contention_writes_json_before_returning_exit_three() {
    let occupant = classify_occupant(
        PmcOccupantKind::EtwPmcSession,
        "SHS-test",
        None,
        None,
        Some("SHS-test".into()),
    );
    let request = CaptureRequest {
        contention: Some(PmcContentionReport {
            detected: true,
            occupants: vec![occupant],
            summary: "Fixture PMCs occupied".into(),
            remediation: "Use --no-pmu".into(),
        }),
        ..Default::default()
    };
    let mut output = Vec::new();

    let code = write_capture(&request, None, None, &mut output, None, 0.0).unwrap();
    let report: serde_json::Value = serde_json::from_slice(&output).unwrap();

    assert_eq!(code.as_i32(), 3);
    assert_eq!(
        report["meta"]["pmc_contention"]["occupants"][0]["session_name"],
        "SHS-test"
    );
    assert_eq!(report["meta"]["evidence_gate_passed"], false);
    assert_eq!(report["advisor"]["findings"], serde_json::json!([]));
}

#[test]
fn utc_timestamp_handles_leap_day_and_midnight() {
    assert_eq!(utc_timestamp(0), "1970-01-01T00:00:00Z");
    assert_eq!(utc_timestamp(1_709_251_199), "2024-02-29T23:59:59Z");
    assert_eq!(utc_timestamp(1_709_251_200), "2024-03-01T00:00:00Z");
}

#[test]
fn no_pmu_live_win32_snapshot_preserves_measured_window_and_zero_pmu_elapsed() {
    let mut win32 = zen2top_platform::headless::Win32EtwSummary {
        cpu_usr_pct: 12.5,
        cpu_sys_pct: 4.0,
        free_ram_pct: 55.0,
        commit_pct: 42.0,
        logical_cpus: Some(12),
        ..Default::default()
    };
    win32.available_metrics = vec![
        "commit_pct".into(),
        "cpu_sys_pct".into(),
        "cpu_usr_pct".into(),
        "free_ram_pct".into(),
    ];
    let request = CaptureRequest {
        no_pmu: true,
        duration_sec: 2,
        interval_sec: Some(1),
        win32_etw: win32,
        win32_sample_count: 2,
        win32_window_ms: Some((1_000, 3_000)),
        avg_c0_override_pct: Some(16.5),
        ..Default::default()
    };
    let mut output = Vec::new();
    let code = write_capture(&request, None, None, &mut output, None, 2.04).unwrap();
    let report: serde_json::Value = serde_json::from_slice(&output).unwrap();

    assert_eq!(code.as_i32(), 0);
    assert_eq!(report["meta"]["sample_count"], 2);
    assert_eq!(report["meta"]["elapsed_sec"], 2.04);
    assert_eq!(report["summary"]["measurement_elapsed_sec"], 0.0);
    assert_eq!(report["win32_etw"]["free_ram_pct"], 55.0);
    assert!(report["win32_etw"]["available_metrics"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m == "free_ram_pct"));
}

#[test]
fn early_exit_after_valid_os_sample_returns_ok_with_exited_early_flag() {
    let request = CaptureRequest {
        no_pmu: true,
        duration_sec: 3,
        interval_sec: Some(1),
        target_pid: Some(4242),
        target_name: Some("worker.exe".into()),
        target_exited_early: true,
        target_missing_or_exited: false,
        win32_sample_count: 1,
        win32_window_ms: Some((5_000, 6_000)),
        ..Default::default()
    };
    let mut output = Vec::new();
    let code = write_capture(&request, None, None, &mut output, None, 1.25).unwrap();
    let report: serde_json::Value = serde_json::from_slice(&output).unwrap();

    assert_eq!(code.as_i32(), 0);
    assert_eq!(report["target"]["exited_early"], true);
    assert_eq!(report["meta"]["sample_count"], 1);
}

#[test]
fn subsecond_headless_json_reports_requested_interval_and_actual_elapsed() {
    let request = CaptureRequest {
        no_pmu: true,
        duration_sec: 1,
        interval_ms: Some(10),
        win32_sample_count: 30,
        win32_window_ms: Some((1_000, 1_300)),
        ..Default::default()
    };
    let mut output = Vec::new();
    let code = write_capture(&request, None, None, &mut output, None, 0.34).unwrap();
    let report: serde_json::Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(code.as_i32(), 0);
    assert_eq!(report["meta"]["interval_ms"], 10);
    assert_eq!(report["meta"]["interval_sec"], 1);
    assert_eq!(report["meta"]["elapsed_sec"], 0.34);
    assert_eq!(report["meta"]["sample_count"], 30);
    assert_eq!(report["summary"]["measurement_elapsed_sec"], 0.0);
}
