use std::{
    fs,
    io::{self, Write},
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::Context;
use zen2top_platform::{
    allocator::AllocatorInspector,
    core::{
        baseline::{deserialize_baseline_json, serialize_baseline_json, BaselineSnapshot},
        config::parse_config,
        csv_parser::CsvSampleOptions,
        packs::pack_core_pmcs_for_family,
        HeadlessExitCode,
    },
    headless::{run_headless_capture, HeadlessCaptureReport},
    headless_host::{attach_target, outputs_alias, resolve_launch_path, spawn_child},
    live::{
        collect_live_pmu_session_ms, discover_topology, discover_uprof_pcm,
        run_live_no_pmu_loop_ms, sync_observed_modules_into_resolver, LiveEtwProfiler,
        LivePmuLoopOutcome, LiveWin32Sampler, PollPolicy, ReplayPmuBackend, RetainedTarget,
    },
    pmu::{contention::PmcContentionReport, uprof::UprofBackend, PmuCoordinator},
    symbols::{SymbolLoadOptions, SymbolResolver, TieredSymbolResolver},
    CaptureRequest,
};

use super::Cli;

pub(super) fn run(cli: Cli) -> anyhow::Result<HeadlessExitCode> {
    let duration = cli.capture_duration();
    let report_path = cli
        .json_report
        .as_deref()
        .filter(|path| path.as_os_str() != "-");
    let baseline_path = cli.save_baseline.as_deref();
    validate_outputs(report_path, baseline_path)?;
    let launch_path = if report_path.is_some() || baseline_path.is_some() {
        cli.launch
            .as_deref()
            .map(|path| {
                resolve_launch_path(path)
                    .with_context(|| format!("resolve launch executable {}", path.display()))
            })
            .transpose()?
    } else {
        None
    };
    validate_launch_outputs(launch_path.as_deref(), report_path, baseline_path)?;
    for output in [report_path, baseline_path].into_iter().flatten() {
        for input in [
            cli.config.as_deref(),
            cli.baseline.as_deref(),
            cli.symbols.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            anyhow::ensure!(
                !outputs_alias(output, input)?,
                "output {} aliases input {}",
                output.display(),
                input.display()
            );
        }
    }
    anyhow::ensure!(
        baseline_path.is_none() || !cli.no_pmu,
        "Cannot save a performance baseline without measured PMU counters."
    );
    let config = if let Some(path) = cli.config.as_deref() {
        parse_config(&read(path)?).with_context(|| format!("parse {}", path.display()))?
    } else {
        let default_path = zen2top_platform::live::resolve_config_path(None);
        fs::read_to_string(&default_path)
            .ok()
            .and_then(|text| parse_config(&text).ok())
            .unwrap_or_default()
    };
    let discovered = discover_topology();
    let packs = config.resolve_default_packs(
        cli.preset.as_deref(),
        cli.packs.as_ref().map(|selection| selection.0.as_slice()),
    )?;
    let interval_ms = cli.sampling_interval_ms(&packs, discovered.cpu_family)?;
    let mut req = CaptureRequest {
        config,
        preset: cli.preset.unwrap_or_default(),
        packs: cli.packs.map(|selection| selection.0),
        interval_ms: Some(interval_ms),
        duration_sec: duration,
        no_pmu: cli.no_pmu,
        include_profiler: cli.include_profiler,
        baseline: cli
            .baseline
            .as_deref()
            .map(|path| {
                deserialize_baseline_json(&read(path)?)
                    .with_context(|| format!("parse {}", path.display()))
            })
            .transpose()?,
        ..Default::default()
    };
    req.topology = discovered.ccx_topology.clone();
    req.cpu_family = discovered.cpu_family;
    req.smt_pairs = discovered.smt_pairs.clone();

    let interval_sec = (interval_ms / 1000).max(1);
    let plan = pack_core_pmcs_for_family(&packs, req.cpu_family)?;

    let mut resolver = cli
        .symbols
        .as_ref()
        .map(|path| {
            let mut resolver = TieredSymbolResolver::new();
            resolver
                .load_sidecar_json(&read(path)?)
                .with_context(|| format!("load {}", path.display()))?;
            Ok::<_, anyhow::Error>(resolver)
        })
        .transpose()?;

    // Never discover or initialize AMDuProfPcm in --no-pmu mode.
    let mut live_pmu_coordinator = if !req.no_pmu {
        let ccx_topology = discovered.ccx_topology.clone().context(
            "Live PMU collection requires discovered Windows L3/CCX topology; use --no-pmu on unsupported hosts.",
        )?;
        let uprof_exe = discover_uprof_pcm()?;
        let options = CsvSampleOptions {
            affinity_mask: None,
            base_mhz: req.config.base_mhz,
            interval_sec: interval_ms as f64 / 1000.0,
            topology: ccx_topology,
        };
        let backend = UprofBackend::new(uprof_exe, &plan, options, interval_sec)?
            .with_live_interval_ms(interval_ms)?
            .with_capture_duration(req.duration_sec);
        Some(PmuCoordinator::new(backend))
    } else {
        None
    };

    let mut retained_target: Option<RetainedTarget> = None;
    let mut attached = None;
    if let Some(target) = &cli.target {
        if let Some(process) = attach_target(target)? {
            req.target_name = Some(process.name.clone());
            req.target_pid = Some(process.pid);
            retained_target = Some(RetainedTarget::from_attached(&process)?);
            attached = Some(process);
        } else {
            req.target_name = Some(target.clone());
            req.target_missing_or_exited = true;
        }
    }
    let mut child = cli
        .launch
        .as_ref()
        .map(|exe| {
            // Preserve argv[0] and Command's original lookup: a bare name with a
            // non-.exe extension can resolve differently if passed as an explicit path.
            let mut command = Command::new(exe);
            command
                .args(&cli.launch_args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let child = CaptureChild(
                spawn_child(&mut command, cli.affinity)
                    .with_context(|| format!("launch {}", exe.display()))?,
            );
            req.target_pid = Some(child.0.id());
            req.target_name = exe
                .file_name()
                .map(|name| name.to_string_lossy().into_owned());
            retained_target = Some(RetainedTarget::from_child(&child.0)?);
            Ok::<_, anyhow::Error>(child)
        })
        .transpose()?;
    if let Some(child) = &mut child {
        req.target_missing_or_exited =
            child.wait_until(Duration::from_secs(cli.warmup.unwrap_or(0)))?;
    }
    req.timestamp_utc = utc_timestamp(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs());

    #[cfg(windows)]
    if !req.target_missing_or_exited && (req.include_profiler || cli.symbols.is_some()) {
        if let Some(pid) = req.target_pid {
            let live_resolver = resolver.get_or_insert_with(TieredSymbolResolver::new);
            let _ = live_resolver.populate_from_pid(pid, &SymbolLoadOptions::default());
        }
    }
    let mut live_etw_profiler = if req.include_profiler && !req.target_missing_or_exited {
        req.target_pid.map(LiveEtwProfiler::start_for_pid)
    } else {
        None
    };
    let mut win32_sampler = LiveWin32Sampler::new(discovered);
    #[cfg(windows)]
    let allocator_inspector = (!req.target_missing_or_exited)
        .then(|| {
            retained_target
                .as_ref()
                .and_then(RetainedTarget::build_allocator_inspector)
        })
        .flatten();
    #[cfg(windows)]
    let allocator_ref: Option<&dyn AllocatorInspector> = allocator_inspector
        .as_ref()
        .map(|i| i as &dyn AllocatorInspector);
    #[cfg(not(windows))]
    let allocator_ref: Option<&dyn AllocatorInspector> = None;

    let finalize_live_etw = |etw: &mut Option<LiveEtwProfiler>,
                             resolver: &mut Option<TieredSymbolResolver>,
                             req: &mut CaptureRequest| {
        if let Some(mut session) = etw.take() {
            session.stop();
            let live_resolver = resolver.get_or_insert_with(TieredSymbolResolver::new);
            let _ = sync_observed_modules_into_resolver(
                &session.observed_modules(),
                live_resolver,
                &SymbolLoadOptions::default(),
            );
            let snap = session.snapshot(live_resolver);
            req.apply_profiler_snapshot(&snap);
        }
    };

    let (code, mut report) = if req.target_missing_or_exited {
        let resolver_ref = resolver.as_ref().map(|r| r as &dyn SymbolResolver);
        run_headless_capture::<ReplayPmuBackend>(&req, None, None, resolver_ref)?
    } else if req.no_pmu {
        let outcome = run_live_no_pmu_loop_ms(
            &mut win32_sampler,
            retained_target.as_ref(),
            duration,
            interval_ms,
        )?;
        finalize_live_etw(&mut live_etw_profiler, &mut resolver, &mut req);
        let win32_result = win32_sampler.finalize();
        req.win32_etw = win32_result.win32_etw;
        req.avg_c0_override_pct = win32_result.avg_c0_override_pct;
        req.affinity_mask = win32_result.affinity_mask;
        req.allocator_obs = win32_result.allocator_obs;
        req.win32_sample_count = outcome.sample_count;
        req.win32_window_ms = outcome.window_ms;
        req.target_missing_or_exited = outcome.target_missing_or_exited;
        req.target_exited_early = outcome.target_exited_early;
        // Inspect live allocator before terminating any launched child.
        let resolver_ref = resolver.as_ref().map(|r| r as &dyn SymbolResolver);
        let (code, mut report) =
            run_headless_capture::<ReplayPmuBackend>(&req, None, allocator_ref, resolver_ref)?;
        // Preserve actual wall elapsed time while sample_count counts only completed intervals.
        report.meta.elapsed_sec = outcome.elapsed_sec;
        (code, report)
    } else {
        let coordinator = live_pmu_coordinator
            .as_mut()
            .context("missing live PMU coordinator")?;
        let outcome = collect_live_pmu_session_ms::<_, RetainedTarget>(
            coordinator,
            Some(&mut win32_sampler),
            retained_target.as_ref(),
            None,
            duration,
            interval_ms,
            PollPolicy::default(),
        )?;
        match outcome {
            LivePmuLoopOutcome::Contention {
                report: contention_report,
                ..
            } => {
                drop(live_etw_profiler.take());
                req.contention = Some(contention_report);
                let resolver_ref = resolver.as_ref().map(|r| r as &dyn SymbolResolver);
                run_headless_capture::<ReplayPmuBackend>(&req, None, allocator_ref, resolver_ref)?
            }
            LivePmuLoopOutcome::Completed {
                samples,
                win32_sample_count,
                win32_window_ms,
                target_missing_or_exited,
                target_exited_early,
                ..
            } => {
                finalize_live_etw(&mut live_etw_profiler, &mut resolver, &mut req);
                let win32_result = win32_sampler.finalize();
                req.win32_etw = win32_result.win32_etw;
                req.avg_c0_override_pct = win32_result.avg_c0_override_pct;
                req.affinity_mask = win32_result.affinity_mask;
                req.allocator_obs = win32_result.allocator_obs;
                req.win32_sample_count = win32_sample_count;
                req.win32_window_ms = win32_window_ms;
                req.target_missing_or_exited = target_missing_or_exited;
                req.target_exited_early = target_exited_early;
                let mut replay = PmuCoordinator::new(ReplayPmuBackend::new(samples));
                let resolver_ref = resolver.as_ref().map(|r| r as &dyn SymbolResolver);
                run_headless_capture(
                    &req,
                    (!req.target_missing_or_exited).then_some(&mut replay),
                    allocator_ref,
                    resolver_ref,
                )?
            }
        }
    };

    // Release duplicated process handles before reaping the launched child.
    #[cfg(windows)]
    drop(allocator_inspector);
    drop(retained_target);
    drop(attached);
    if let Some(child) = &mut child {
        child.stop()?;
    }
    // A launched process may have created an alias during its capture.
    validate_launch_outputs(launch_path.as_deref(), report_path, baseline_path)?;
    emit_capture_report(
        code,
        &mut report,
        report_path,
        baseline_path,
        &mut io::stdout().lock(),
    )
}

fn validate_launch_outputs(
    launch_path: Option<&Path>,
    report_path: Option<&Path>,
    baseline_path: Option<&Path>,
) -> anyhow::Result<()> {
    if let Some(executable) = launch_path {
        for (flag, output) in [
            ("--json-report", report_path),
            ("--save-baseline", baseline_path),
        ] {
            if let Some(output) = output {
                anyhow::ensure!(
                    !outputs_alias(output, executable)?,
                    "{flag} {} aliases launch executable {}",
                    output.display(),
                    executable.display()
                );
            }
        }
    }
    Ok(())
}

fn validate_outputs(
    report_path: Option<&Path>,
    baseline_path: Option<&Path>,
) -> anyhow::Result<()> {
    if let (Some(report_path), Some(baseline_path)) = (report_path, baseline_path) {
        anyhow::ensure!(
            !outputs_alias(report_path, baseline_path)?,
            "--json-report and --save-baseline resolve to the same file"
        );
    }
    Ok(())
}

fn emit_capture_report(
    code: HeadlessExitCode,
    report: &mut HeadlessCaptureReport,
    report_path: Option<&Path>,
    baseline_path: Option<&Path>,
    stdout: &mut impl Write,
) -> anyhow::Result<HeadlessExitCode> {
    validate_outputs(report_path, baseline_path)?;
    if code == HeadlessExitCode::Ok {
        if let Some(path) = baseline_path {
            let baseline = BaselineSnapshot {
                name: "capture".into(),
                timestamp_utc: report.meta.timestamp_utc.clone(),
                elapsed_sec: report.summary.measurement_elapsed_sec,
                sample_count: report.meta.sample_count,
                target_name: report.target.name.clone(),
                affinity_mask: report.target.affinity_mask,
                enabled_packs: report.meta.enabled_packs.clone(),
                core_pmc_slots: report.meta.core_pmc_slots,
                mux_groups: report.meta.mux_groups,
                counters: report.summary.raw_cumulative_counters.clone(),
                ..Default::default()
            };
            anyhow::ensure!(
                baseline.is_measured(),
                "Cannot save a performance baseline without measured PMU counters."
            );
            write_file(path, &serialize_baseline_json(&baseline)?)?;
        }
    }
    let json = serde_json::to_string_pretty(&report)?;
    match report_path {
        Some(path) => write_file(path, &json)?,
        None => writeln!(stdout, "{json}")?,
    }
    if let Some(PmcContentionReport { remediation, .. }) = &report.meta.pmc_contention {
        eprintln!("zen2top: {remediation}");
    }
    Ok(code)
}

#[cfg(test)]
fn write_capture(
    req: &CaptureRequest,
    report_path: Option<&Path>,
    baseline_path: Option<&Path>,
    stdout: &mut impl Write,
    resolver: Option<&dyn SymbolResolver>,
    elapsed_sec: f64,
) -> anyhow::Result<HeadlessExitCode> {
    validate_outputs(report_path, baseline_path)?;
    let (code, mut report) =
        zen2top_platform::headless::run_no_pmu_capture_with_symbols(req, resolver)?;
    if req.no_pmu {
        // Wall time spent observing the capture is not a count of measured samples.
        report.meta.elapsed_sec = elapsed_sec;
    }
    emit_capture_report(code, &mut report, report_path, baseline_path, stdout)
}

fn read(path: &Path) -> anyhow::Result<String> {
    fs::read_to_string(path).with_context(|| format!("read {}", path.display()))
}

fn write_file(path: &Path, json: &str) -> anyhow::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    fs::write(path, format!("{json}\n")).with_context(|| format!("write {}", path.display()))
}

struct CaptureChild(Child);

impl CaptureChild {
    fn wait_until(&mut self, duration: Duration) -> io::Result<bool> {
        let started = Instant::now();
        loop {
            if self.0.try_wait()?.is_some() {
                return Ok(true);
            }
            let remaining = duration.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                return Ok(false);
            }
            thread::sleep(remaining.min(Duration::from_millis(25)));
        }
    }

    fn stop(&mut self) -> io::Result<()> {
        if self.0.try_wait()?.is_none() {
            if let Err(error) = self.0.kill() {
                if self.0.try_wait()?.is_none() {
                    return Err(error);
                }
            }
            self.0.wait()?;
        }
        Ok(())
    }
}

impl Drop for CaptureChild {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

fn utc_timestamp(seconds: u64) -> String {
    let mut days = seconds / 86_400;
    let mut year = 1970;
    let leap = |year| year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    while days >= 365 + u64::from(leap(year)) {
        days -= 365 + u64::from(leap(year));
        year += 1;
    }
    let mut month = 1;
    for days_in_month in [
        31,
        28 + u64::from(leap(year)),
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ] {
        if days < days_in_month {
            break;
        }
        days -= days_in_month;
        month += 1;
    }
    let day = days + 1;
    let hour = seconds / 3_600 % 24;
    let minute = seconds / 60 % 60;
    let second = seconds % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

#[cfg(test)]
#[path = "headless_tests.rs"]
mod tests;
