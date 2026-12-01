#![forbid(unsafe_code)]

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct ScratchDir(PathBuf);

impl ScratchDir {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = env::temp_dir().join(format!(
            "zen2top-live-int-{label}-{}-{nanos}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn zen2top_cmd(scratch: &ScratchDir) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_zen2top"));
    let config_home = scratch.path().join("config-home");
    let appdata = scratch.path().join("appdata");
    let _ = fs::create_dir_all(&config_home);
    let _ = fs::create_dir_all(&appdata);
    cmd.env("ZEN2TOP_CONFIG_HOME", config_home)
        .env("APPDATA", appdata)
        .env("LOCALAPPDATA", scratch.path().join("localappdata"))
        .env("ZEN2TOP_NO_AUDIO", "1")
        .env("ZEN2TOP_NO_SELF_UPDATE", "1")
        .env("ZEN2TOP_TELEMETRY_URL", "off")
        .current_dir(scratch.path());
    cmd
}

fn parse_json(output: &Output) -> serde_json::Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!(
            "invalid JSON stdout ({err}):\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

#[test]
fn no_pmu_ignores_missing_uprof_and_measures_real_win32_window() {
    let scratch = ScratchDir::new("no-pmu-live");
    let bogus_uprof = scratch.path().join("does-not-exist-uprof.exe");
    let out = zen2top_cmd(&scratch)
        .env("ZEN2TOP_UPROF_PCM", &bogus_uprof)
        .args([
            "--headless",
            "--no-pmu",
            "--preset",
            "balanced",
            "--duration",
            "1",
            "--interval",
            "1",
            "--json-report",
            "-",
        ])
        .output()
        .expect("run zen2top --no-pmu");

    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report = parse_json(&out);
    assert_eq!(report["meta"]["schema_version"], 1);
    assert_eq!(report["meta"]["no_pmu"], true);
    assert_eq!(report["summary"]["measurement_elapsed_sec"], 0.0);

    #[cfg(windows)]
    {
        assert!(
            report["meta"]["sample_count"].as_u64().unwrap_or(0) >= 1,
            "expected >=1 measured Win32 interval: {}",
            report["meta"]
        );
        let metrics = report["win32_etw"]["available_metrics"]
            .as_array()
            .expect("available_metrics array");
        assert!(
            metrics.iter().any(|m| m == "free_ram_pct"),
            "missing free_ram_pct in {metrics:?}"
        );
        assert!(
            metrics.iter().any(|m| m == "cpu_usr_pct"),
            "missing cpu_usr_pct in {metrics:?}"
        );
    }

    // --duration 1 --interval 2 has 0 full intervals -> sample_count must stay 0.
    let out_short = zen2top_cmd(&scratch)
        .env("ZEN2TOP_UPROF_PCM", &bogus_uprof)
        .args([
            "--headless",
            "--no-pmu",
            "--duration",
            "1",
            "--interval",
            "2",
            "--json-report",
            "-",
        ])
        .output()
        .expect("run short interval capture");
    assert_eq!(out_short.status.code(), Some(0));
    let short_report = parse_json(&out_short);
    assert_eq!(short_report["meta"]["sample_count"], 0);
    assert_eq!(short_report["summary"]["measurement_elapsed_sec"], 0.0);
}

#[test]
fn live_pmu_with_missing_uprof_exits_one_with_actionable_error() {
    let scratch = ScratchDir::new("missing-uprof");
    let bogus_uprof = scratch.path().join("missing-AMDuProfPcm.exe");
    let out = zen2top_cmd(&scratch)
        .env("ZEN2TOP_UPROF_PCM", &bogus_uprof)
        .args(["--headless", "--duration", "1", "--json-report", "-"])
        .output()
        .expect("run zen2top live PMU");

    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("--no-pmu"),
        "expected actionable --no-pmu hint in stderr: {stderr}"
    );
}

#[test]
fn calibrate_persists_scratch_config_and_rejects_alias() {
    let scratch = ScratchDir::new("calibrate");
    let config_path = scratch.path().join("custom").join("config.toml");

    // Alias between --json-report and --config must fail without writing config.
    let alias_out = zen2top_cmd(&scratch)
        .args([
            "--calibrate",
            "--config",
            config_path.to_str().unwrap(),
            "--json-report",
            config_path.to_str().unwrap(),
        ])
        .output()
        .expect("run aliased --calibrate");
    assert_eq!(alias_out.status.code(), Some(1));
    assert!(!config_path.exists());

    // Normal --calibrate persists calibrated = true.
    let cal_out = zen2top_cmd(&scratch)
        .args([
            "--calibrate",
            "--config",
            config_path.to_str().unwrap(),
            "--json-report",
            "-",
        ])
        .output()
        .expect("run --calibrate");
    assert_eq!(
        cal_out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&cal_out.stderr)
    );
    let cal_json = parse_json(&cal_out);
    assert_eq!(cal_json["schema_version"], 1);
    assert!(cal_json["l1"]["latency_ns"].as_f64().unwrap_or(0.0) > 0.0);
    assert!(config_path.is_file());

    // Subsequent --headless --no-pmu --config reflects calibrated = true.
    let cap_out = zen2top_cmd(&scratch)
        .args([
            "--headless",
            "--no-pmu",
            "--config",
            config_path.to_str().unwrap(),
            "--duration",
            "1",
            "--json-report",
            "-",
        ])
        .output()
        .expect("run headless with calibrated config");
    assert_eq!(cap_out.status.code(), Some(0));
    let cap_json = parse_json(&cap_out);
    assert_eq!(cap_json["meta"]["calibrated"], true);
}

#[cfg(windows)]
#[test]
fn early_target_exit_before_and_after_valid_samples() {
    let scratch = ScratchDir::new("early-exit");
    let cmd_exe = PathBuf::from(env::var_os("SystemRoot").unwrap()).join(r"System32\cmd.exe");
    let ping_exe = PathBuf::from(env::var_os("SystemRoot").unwrap()).join(r"System32\ping.exe");

    // 1. Exit immediately BEFORE completing first interval -> exit code 2.
    let fast_out = zen2top_cmd(&scratch)
        .args([
            "--headless",
            "--no-pmu",
            "--duration",
            "3",
            "--interval",
            "1",
            "--launch",
            cmd_exe.to_str().unwrap(),
            "--",
            "/d",
            "/c",
            "exit 0",
        ])
        .output()
        .expect("run fast-exiting child");
    assert_eq!(
        fast_out.status.code(),
        Some(2),
        "stderr: {}",
        String::from_utf8_lossy(&fast_out.stderr)
    );
    let fast_json = parse_json(&fast_out);
    assert_eq!(fast_json["target"]["exited_early"], true);
    assert_eq!(fast_json["meta"]["sample_count"], 0);
    assert_eq!(
        fast_json["meta"]["evidence_gate_reason"],
        "target_unavailable"
    );

    // 2. Stay alive ~2s (ping -n 3 127.0.0.1) during a 5s capture -> completes >=1 interval then exits -> exit code 0 + exited_early: true.
    let mid_out = zen2top_cmd(&scratch)
        .args([
            "--headless",
            "--no-pmu",
            "--duration",
            "6",
            "--interval",
            "1",
            "--launch",
            ping_exe.to_str().unwrap(),
            "--",
            "-n",
            "3",
            "127.0.0.1",
        ])
        .output()
        .expect("run mid-exiting child");
    assert_eq!(
        mid_out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&mid_out.stderr)
    );
    let mid_json = parse_json(&mid_out);
    assert_eq!(mid_json["target"]["exited_early"], true);
    assert!(
        mid_json["meta"]["sample_count"].as_u64().unwrap_or(0) >= 1,
        "expected preserved samples: {}",
        mid_json["meta"]
    );
}

#[cfg(windows)]
#[test]
fn live_uprof_busy_contention_emits_json_and_exits_three() {
    let scratch = ScratchDir::new("uprof-busy");
    let fake_uprof = scratch.path().join("fake-uprof.cmd");
    fs::write(
        &fake_uprof,
        "@echo off\r\necho AMDuProfPcm: PMC is busy 1>&2\r\nexit /b 1\r\n",
    )
    .unwrap();

    let out = zen2top_cmd(&scratch)
        .env("ZEN2TOP_UPROF_PCM", &fake_uprof)
        .args(["--headless", "--duration", "1", "--json-report", "-"])
        .output()
        .expect("run zen2top with busy fake uProf");

    assert_eq!(
        out.status.code(),
        Some(3),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let report = parse_json(&out);
    assert_eq!(report["meta"]["schema_version"], 1);
    assert_eq!(report["meta"]["evidence_gate_reason"], "pmc_contention");
    assert_eq!(report["meta"]["pmc_contention"]["detected"], true);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("zen2top:"),
        "expected remediation on stderr: {stderr}"
    );
}
