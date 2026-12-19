//! Direct AMD uProf PCM collection using continuous live `top` streaming and
//! bounded, completed time-series `collect` reports.

use super::{PmuBackend, PmuSample, SUPPORTED_SAMPLING_INTERVALS_MS};
use crate::core::{
    csv_parser::{parse_report_core_csv, parse_report_l3_csv, CsvSampleOptions},
    packs::{pack_core_pmcs_for_family, PackPlan, FREE_BASE_L3_EVENTS},
};
use anyhow::{anyhow, bail, ensure, Context, Result};
#[cfg(windows)]
use std::fmt;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    ffi::OsString,
    fmt::Write as _,
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const REPORT_LIMIT: u64 = 1024 * 1024;
const LOG_LIMIT: u64 = 64 * 1024;
const POLL_DELAY: Duration = Duration::from_millis(10);
const REPORT_GRACE: Duration = Duration::from_secs(10);
const STOP_GRACE: Duration = Duration::from_secs(2);
const TOP_ROTATE_BYTES: u64 = 32 * 1024 * 1024;
const TOP_LINE_LIMIT: usize = 512 * 1024;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
#[cfg(windows)]
const PCM_CHILD_CREATION_FLAGS: u32 = CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS;
static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);

/// A busy diagnostic, with the original live discovery evidence retained.
#[cfg(windows)]
pub struct UprofContentionError {
    contention: super::contention::LivePmcContention,
}

#[cfg(windows)]
impl UprofContentionError {
    pub fn report(&self) -> &super::contention::PmcContentionReport {
        self.contention.report()
    }

    pub fn contention(&self) -> &super::contention::LivePmcContention {
        &self.contention
    }
}

#[cfg(windows)]
impl fmt::Debug for UprofContentionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UprofContentionError")
            .field("report", self.report())
            .finish()
    }
}

#[cfg(windows)]
impl fmt::Display for UprofContentionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "AMDuProfPcm reports busy PMC hardware: {}. {}",
            self.report().summary,
            self.report().remediation
        )
    }
}

#[cfg(windows)]
impl std::error::Error for UprofContentionError {}

/// Live PCM backend. Supports two collection modes on uProf 6.0:
/// - Bounded `collect` runs (default, used for `--headless --duration <sec>` and
///   existing fixtures) that emit all valid contiguous full intervals on exit.
/// - Continuous live `top` streaming (`.with_live_streaming()`, used by the TUI
///   and `--rtss`) that tails `report-top.csv` row-by-row with zero per-second
///   process restarts and releases hardware PMCs cleanly on stop.
pub struct UprofBackend {
    executable: PathBuf,
    config: CollectorConfig,
    options: CsvSampleOptions,
    interval_sec: u64,
    log_interval_ms: u64,
    requested_duration_sec: Option<u64>,
    live_streaming: bool,
    completed_bounded: bool,
    active: bool,
    run: Option<OwnedRun>,
    pending: VecDeque<PmuSample>,
    last_emitted_end_ms: Option<u64>,
    clock_origin: Instant,
    epoch_ms: u64,
}

impl UprofBackend {
    /// The caller supplies real topology and base clock; the selected plan is
    /// repacked canonically so mutable public plan fields cannot inject INI text.
    pub fn new(
        executable: PathBuf,
        plan: &PackPlan,
        mut options: CsvSampleOptions,
        interval_sec: u64,
    ) -> Result<Self> {
        ensure!(
            matches!(interval_sec, 1 | 2 | 5),
            "PCM interval must be 1, 2 or 5 seconds"
        );
        ensure!(
            options.base_mhz.is_finite() && options.base_mhz > 0.0,
            "PCM requires a positive finite base clock"
        );
        ensure!(
            options.topology.cpu_ids().next().is_some(),
            "PCM requires explicit CPU topology"
        );
        // Validate every collected CPU, not just the downstream affinity selection.
        options.affinity_mask = None;
        options.interval_sec = interval_sec as f64;
        let config = configs(plan)?;
        let epoch_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .context("system clock before Unix epoch")?
            .as_millis()
            .try_into()
            .context("system clock exceeds u64 milliseconds")?;
        Ok(Self {
            executable,
            config,
            options,
            interval_sec,
            log_interval_ms: interval_sec * 1000,
            requested_duration_sec: None,
            live_streaming: false,
            completed_bounded: false,
            active: false,
            run: None,
            pending: VecDeque::new(),
            last_emitted_end_ms: None,
            clock_origin: Instant::now(),
            epoch_ms,
        })
    }

    /// Selects the requested logging interval for live or bounded collection.
    pub fn with_live_interval_ms(mut self, interval_ms: u64) -> Result<Self> {
        ensure!(
            SUPPORTED_SAMPLING_INTERVALS_MS.contains(&interval_ms),
            "PCM interval must be one of {SUPPORTED_SAMPLING_INTERVALS_MS:?} ms"
        );
        preferred_mux_interval(interval_ms, self.config.core_groups)?;
        self.log_interval_ms = interval_ms;
        self.interval_sec = (interval_ms / 1000).max(1);
        self.options.interval_sec = interval_ms as f64 / 1000.0;
        Ok(self)
    }

    /// Configures a single bounded capture duration (used by `--headless --duration <sec>`)
    /// so all requested intervals are collected contiguously in one `AMDuProfPcm` run.
    pub fn with_capture_duration(mut self, duration_sec: u64) -> Self {
        self.requested_duration_sec = (duration_sec > 0).then_some(duration_sec);
        if self.requested_duration_sec.is_some() {
            self.live_streaming = false;
        }
        self
    }

    /// Enables continuous live `AMDuProfPcm top` streaming for interactive TUI / RTSS
    /// sessions, avoiding per-second collector restarts and multi-tick metric stalls.
    pub fn with_live_streaming(mut self) -> Self {
        if self.requested_duration_sec.is_none() {
            self.live_streaming = true;
        }
        self
    }

    /// Returns the configured `AMDuProfPcm` executable path.
    pub fn executable(&self) -> &Path {
        &self.executable
    }

    fn effective_run_duration(&self) -> u64 {
        collection_duration_for(self.log_interval_ms, self.requested_duration_sec)
    }

    /// Apply the user's interactive decision to the exact original discovery,
    /// then try to resume PCM collection. Headless never evicts or retries.
    /// Further busy results permit bounded acquisition retries only, without
    /// any additional eviction. Call on the PMU worker, not the UI thread.
    #[cfg(windows)]
    pub fn resume_after_confirmed_eviction(
        &mut self,
        error: &UprofContentionError,
        prompt: &super::contention::EvictionPromptState,
        headless: bool,
    ) -> Result<(super::contention::EvictionDecision, Option<PmuSample>)> {
        use super::contention::EvictionDecision;
        if headless {
            return Ok((EvictionDecision::HeadlessExitContention, None));
        }
        ensure!(
            !self.is_running(),
            "stop the PCM backend before resolving contention"
        );
        let decision = error.contention().apply_confirmed(prompt, false)?;
        if decision != EvictionDecision::ConfirmedEvict {
            return Ok((decision, None));
        }
        self.stop()?;
        let sample = retry_busy(
            || {
                self.start()?;
                loop {
                    if let Some(sample) = self.poll_sample()? {
                        return Ok(sample);
                    }
                    ensure!(self.is_running(), "PCM resume yielded no sample");
                    thread::sleep(POLL_DELAY);
                }
            },
            |error| error.downcast_ref::<UprofContentionError>().is_some(),
            thread::sleep,
        )?;
        Ok((decision, Some(sample)))
    }

    fn launch(&mut self) -> Result<()> {
        ensure!(self.run.is_none(), "previous PCM child still owned");
        let dir = RunDirectory::create()?;
        fs::write(dir.0.join("core.ini"), &self.config.core).context("write PCM core config")?;
        fs::write(dir.0.join("l3.ini"), &self.config.l3).context("write PCM L3 config")?;
        let executable = if self.executable.components().count() > 1 {
            fs::canonicalize(&self.executable)
                .map_err(|error| spawn_error(&self.executable, error))?
        } else {
            self.executable.clone()
        };
        if self.live_streaming && self.requested_duration_sec.is_none() {
            #[cfg(windows)]
            let sentinel = Some(SentinelProcess::spawn()?);
            #[cfg(not(windows))]
            let sentinel = None;
            let sentinel_pid = sentinel.as_ref().map(SentinelProcess::id);
            let mut command = Command::new(executable);
            command.args(top_cli_args_with_ms(
                self.log_interval_ms,
                self.config.core_groups,
                sentinel_pid,
            )?);
            let live_state = LiveTopState::new(sentinel);
            self.run = Some(OwnedRun::spawn_live_top(
                command,
                dir,
                self.log_interval_ms,
                live_state,
            )?);
            return Ok(());
        }
        let run_duration = self.effective_run_duration();
        let mut command = Command::new(executable);
        command.args(cli_args_with_ms(self.log_interval_ms, run_duration)?);
        if let Some(mux_ms) = preferred_mux_interval(self.log_interval_ms, self.config.core_groups)?
        {
            command.args(["-t", &mux_ms.to_string()]);
        }
        self.run = Some(OwnedRun::spawn(command, dir, run_duration)?);
        Ok(())
    }

    fn try_collect(&mut self) -> Result<Option<PmuSample>> {
        if let Some(sample) = self.pending.pop_front() {
            return Ok(Some(sample));
        }
        if self.completed_bounded {
            self.active = false;
            return Ok(None);
        }
        if self.run.is_none() {
            self.launch()?;
        }
        if self.run.as_ref().is_some_and(|run| run.live_top.is_some()) {
            return self.try_collect_live_top();
        }
        let run = self.run.as_mut().context("missing PCM child")?;
        let Some(status) = run.try_wait_until_deadline()? else {
            return Ok(None);
        };
        // Timestamp the observation of child exit, before potentially expensive
        // file parsing. The PCM report does not expose a subsecond absolute
        // timestamp; this is the completion observation, not a driver timestamp.
        let completed = Instant::now();
        let diagnostic = run.diagnostic()?;
        if !status.success() || busy_diagnostic(&diagnostic) || access_diagnostic(&diagnostic) {
            return Err(collection_error(status, &diagnostic));
        }
        let min_elapsed = Duration::from_millis(self.log_interval_ms);
        ensure!(
            completed.duration_since(run.started) >= min_elapsed,
            "PCM child exited before the requested sampling interval"
        );
        let run_duration = run.duration_sec;
        let report = read_reports_ms(
            &run.dir.0,
            &self.options,
            self.log_interval_ms,
            run_duration,
            &self.config,
        )?;
        // The last reported row may be a partial interval after the selected
        // full rows. Preserve this offset instead of dating the last selected
        // row at the end of the later partial interval.
        let sample_end = completed
            .checked_sub(Duration::from_millis(report.tail_ms))
            .context("PCM relative timestamp exceeds completion clock")?;
        ensure!(
            sample_end
                .checked_duration_since(run.started)
                .is_some_and(|elapsed| elapsed >= min_elapsed),
            "PCM sample precedes its requested sampling window"
        );
        // Anchor this contiguous single-run batch at the real completion clock.
        // Adjacent rows from one uninterrupted hardware capture are contiguous
        // logical intervals; separate runs preserve real wall-clock gaps.
        let elapsed = u64::try_from(sample_end.duration_since(self.clock_origin).as_millis())
            .context("PCM clock exceeds u64 milliseconds")?;
        let raw_end_ms = self
            .epoch_ms
            .checked_add(elapsed)
            .context("PCM clock overflow")?;
        let interval_ms = self.log_interval_ms;
        let sample_count =
            u64::try_from(report.samples.len()).context("PCM sample count exceeds u64")?;
        let batch_span_ms = sample_count
            .checked_mul(interval_ms)
            .context("PCM batch duration overflow")?;
        let min_start_ms = self.last_emitted_end_ms.unwrap_or(0);
        let batch_start_ms = raw_end_ms.saturating_sub(batch_span_ms).max(min_start_ms);
        for (idx, item) in report.samples.into_iter().enumerate() {
            let offset_ms = u64::try_from(idx + 1)
                .ok()
                .and_then(|n| n.checked_mul(interval_ms))
                .context("PCM sample timestamp overflow")?;
            let timestamp_ms = batch_start_ms
                .checked_add(offset_ms)
                .context("PCM clock overflow")?;
            self.last_emitted_end_ms = Some(timestamp_ms);
            self.pending.push_back(PmuSample::new(
                timestamp_ms,
                Some(item.core_csv),
                Some(item.l3_csv),
                self.interval_sec,
                Some(interval_ms),
            ));
        }
        if self.requested_duration_sec.is_some() {
            self.completed_bounded = true;
        }
        self.stop_completed_run()?;
        Ok(self.pending.pop_front())
    }

    fn try_collect_live_top(&mut self) -> Result<Option<PmuSample>> {
        let mut rotated = false;
        let exited_status = {
            let run = self.run.as_mut().context("missing PCM child")?;
            let top = run.live_top.as_mut().context("missing PCM live state")?;
            if top.report_path.is_none() {
                top.report_path = find_top_report_csv(&run.dir.0)?;
            }
            let status = run.child.try_wait().context("check PCM child status")?;
            if status.is_some() {
                run.exited = true;
                if top.report_path.is_none() {
                    top.report_path = find_top_report_csv(&run.dir.0)?;
                }
            }
            let ctx = LiveTopContext {
                options: &self.options,
                config: &self.config,
                interval_sec: self.interval_sec,
                clock_origin: self.clock_origin,
                epoch_ms: self.epoch_ms,
            };
            let drained = if let Some(path) = top.report_path.clone() {
                drain_live_top_csv(&path, top, &ctx, &mut self.last_emitted_end_ms)?
            } else {
                Vec::new()
            };
            if !drained.is_empty() {
                top.last_activity = Instant::now();
                self.pending.extend(drained);
            }
            if status.is_none() {
                let stall_timeout = REPORT_GRACE.max(Duration::from_millis(
                    self.log_interval_ms.saturating_mul(4),
                ));
                ensure!(
                    top.last_activity.elapsed() < stall_timeout,
                    "AMDuProfPcm live stream timed out waiting for samples"
                );
                if top.file_offset >= TOP_ROTATE_BYTES {
                    rotated = true;
                }
            }
            status
        };
        if let Some(status) = exited_status {
            let diagnostic = self
                .run
                .as_ref()
                .context("missing PCM child")?
                .diagnostic()?;
            if !status.success() || busy_diagnostic(&diagnostic) || access_diagnostic(&diagnostic) {
                return Err(collection_error(status, &diagnostic));
            }
            if self.pending.is_empty() {
                bail!(
                    "AMDuProfPcm live stream exited unexpectedly ({status}): {}",
                    diagnostic.trim()
                );
            }
            self.stop_completed_run()?;
            return Ok(self.pending.pop_front());
        }
        if rotated {
            self.stop_completed_run()?;
            self.launch()?;
        }
        Ok(self.pending.pop_front())
    }

    fn stop_completed_run(&mut self) -> Result<()> {
        if let Some(run) = &mut self.run {
            run.terminate()?;
            run.dir.remove()?;
        }
        self.run.take();
        Ok(())
    }
}

#[cfg(any(windows, test))]
fn retry_busy<T>(
    mut acquire: impl FnMut() -> Result<T>,
    is_busy: impl Fn(&anyhow::Error) -> bool,
    mut delay: impl FnMut(Duration),
) -> Result<T> {
    for millis in [100, 250] {
        delay(Duration::from_millis(millis));
        match acquire() {
            Err(error) if is_busy(&error) => continue,
            result => return result,
        }
    }
    delay(Duration::from_millis(500));
    acquire()
}

impl PmuBackend for UprofBackend {
    fn start(&mut self) -> Result<()> {
        if self.active {
            return Ok(());
        }
        self.stop()?;
        self.completed_bounded = false;
        self.pending.clear();
        self.launch()?;
        self.active = true;
        Ok(())
    }

    fn stop(&mut self) -> Result<()> {
        self.active = false;
        self.pending.clear();
        // Keep the original child on cleanup error; a later stop/drop may retry.
        self.stop_completed_run()
    }

    fn pause(&mut self) -> Result<()> {
        self.stop()
    }

    fn resume(&mut self) -> Result<()> {
        self.start()
    }

    fn is_running(&self) -> bool {
        self.active || !self.pending.is_empty() || self.run.as_ref().is_some_and(|run| !run.exited)
    }

    fn poll_sample(&mut self) -> Result<Option<PmuSample>> {
        if !self.active && self.pending.is_empty() {
            return Ok(None);
        }
        match self.try_collect() {
            Ok(sample) => Ok(sample),
            Err(error) => {
                if let Err(cleanup) = self.stop() {
                    return Err(error.context(format!("PCM cleanup also failed: {cleanup:#}")));
                }
                Err(error)
            }
        }
    }
}

impl Drop for UprofBackend {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

// CLI verified against the uProf 6.0 preflight session: collect --config
// core=...,l3=... -d 3 -I 1000 -T --drop-first-sample 0 --drop-last-sample 0 -P 0 -O ...
// Use relative INI paths inside the owned working directory to avoid ambiguities
// with spaces or commas in the parent directory.
#[cfg(test)]
fn cli_args(interval_sec: u64) -> Result<Vec<OsString>> {
    ensure!(
        matches!(interval_sec, 1 | 2 | 5),
        "unsupported PCM interval"
    );
    cli_args_with_ms(interval_sec * 1000, collection_duration(interval_sec))
}

fn cli_args_with_ms(interval_ms: u64, duration_sec: u64) -> Result<Vec<OsString>> {
    ensure!(
        SUPPORTED_SAMPLING_INTERVALS_MS.contains(&interval_ms),
        "unsupported PCM interval"
    );
    ensure!(
        duration_sec.saturating_mul(1000) >= interval_ms,
        "unsupported PCM duration"
    );
    Ok([
        "collect".into(),
        "--config".into(),
        "core=./core.ini,l3=./l3.ini".into(),
        "-d".into(),
        duration_sec.to_string().into(),
        "-I".into(),
        interval_ms.to_string().into(),
        "-T".into(),
        "--drop-first-sample".into(),
        "0".into(),
        "--drop-last-sample".into(),
        "0".into(),
        "-P".into(),
        "0".into(),
        "-O".into(),
        ".".into(),
    ]
    .into())
}

fn top_cli_args_with_ms(
    interval_ms: u64,
    core_groups: u64,
    sentinel_pid: Option<u32>,
) -> Result<Vec<OsString>> {
    ensure!(
        SUPPORTED_SAMPLING_INTERVALS_MS.contains(&interval_ms),
        "unsupported PCM interval"
    );
    let mut args: Vec<OsString> = vec![
        "top".into(),
        "--config".into(),
        "core=./core.ini,l3=./l3.ini".into(),
        "-A".into(),
        "core,ccx".into(),
        "-I".into(),
        interval_ms.to_string().into(),
        "-O".into(),
        ".".into(),
    ];
    if let Some(mux_ms) = preferred_mux_interval(interval_ms, core_groups)? {
        args.push("-t".into());
        args.push(mux_ms.to_string().into());
    }
    if let Some(pid) = sentinel_pid {
        args.push("--cli-launch-pid".into());
        args.push(pid.to_string().into());
    }
    Ok(args)
}

/// Fast logging periods must contain whole rotations of all configured core
/// event sets. Preserve the existing collector defaults at 500 ms and slower.
pub(super) fn preferred_mux_interval(interval_ms: u64, core_groups: u64) -> Result<Option<u64>> {
    if interval_ms >= 500 {
        return Ok(None);
    }
    // Prefer 16 ms (matches Windows's 15.625 ms tick) and 5 ms (triggers high-res
    // driver timing with <0.5% drift). Avoid 10 ms on Windows because 15.625 ms
    // timer quantization stretches 10 ms slices by ~10-15%.
    [16, 5, 2]
        .into_iter()
        .find(|&mux_ms| core_groups > 0 && interval_ms % (core_groups * mux_ms) == 0)
        .map(Some)
        .with_context(|| {
            format!(
                "PCM cannot request {interval_ms} ms with {core_groups} core mux groups using supported mux slices; select fewer metric packs or a longer compatible interval"
            )
        })
}

#[cfg(test)]
fn collection_duration(interval_sec: u64) -> u64 {
    // Keep leading and trailing rows to measure the duration of subsequent
    // rows. A single nominal-duration run can consist entirely of partials.
    // Two intervals plus one second permit at least one interior full row.
    2 * interval_sec + 1
}

fn collection_duration_for(interval_ms: u64, requested_duration_sec: Option<u64>) -> u64 {
    let minimum = (2 * interval_ms).div_ceil(1000) + 1;
    match requested_duration_sec {
        Some(requested) => {
            let target_intervals = (requested.saturating_mul(1000) / interval_ms).max(1);
            let target_ms = target_intervals.saturating_mul(interval_ms);
            // Add one interval + 1 second margin so leading t=0 partial rows,
            // driver 1008ms quantization, and trailing partial rows never starve
            // the requested number of full interior intervals.
            target_ms
                .saturating_add(interval_ms)
                .div_ceil(1000)
                .saturating_add(1)
                .max(minimum)
        }
        None if interval_ms < 500 => 1,
        None => minimum,
    }
}

/// Allow the leading row (whose duration is unknown) and a trailing partial
/// window at the ends of a capture. For high-rate or long captures, the 25%
/// allowance dominates, retaining the protection against truncated reports.
fn minimum_fast_coverage_ms(interval_ms: u64, duration_sec: u64) -> u64 {
    let duration_ms = duration_sec.saturating_mul(1000);
    duration_ms.saturating_sub((duration_ms / 4).max(2 * interval_ms))
}

fn config_metric(metric: &str) -> Result<&str> {
    let (_, rest) = metric.split_once('/').context("missing PMC domain")?;
    let (name, _) = rest.split_once("=(").context("missing PMC event code")?;
    Ok(name)
}

struct CollectorConfig {
    core: String,
    l3: String,
    core_groups: u64,
    core_counters: BTreeSet<String>,
    l3_counters: BTreeSet<String>,
}

fn configs(plan: &PackPlan) -> Result<CollectorConfig> {
    let plan = pack_core_pmcs_for_family(&plan.selected_packs, plan.cpu_family)?;
    let mut groups = Vec::new();
    let mut metrics = vec![
        (
            "inst".to_owned(),
            "0xfffffffc".to_owned(),
            "core_group1".to_owned(),
        ),
        (
            "aperf".to_owned(),
            "0xfffffffe".to_owned(),
            "core_group1".to_owned(),
        ),
        (
            "mperf".to_owned(),
            "0xfffffffd".to_owned(),
            "core_group1".to_owned(),
        ),
    ];
    let mut seen = BTreeSet::new();
    for bin in &plan.bins {
        let group = format!("core_group{}", bin.group);
        let mut codes: Vec<_> = bin
            .events
            .iter()
            .map(|event| event.hex_code.as_str())
            .collect();
        codes.resize(6, "0x0");
        groups.push((group.clone(), codes.join(", ")));
        for event in &bin.events {
            let name = config_metric(&event.metric)?;
            if seen.insert(name) {
                metrics.push((name.to_owned(), event.hex_code.clone(), group.clone()));
            }
        }
    }
    let core = render_config("zen2top raw counters", &groups, &metrics);

    let mut l3_codes = Vec::new();
    let mut l3_metrics = Vec::new();
    for event in FREE_BASE_L3_EVENTS {
        let name = config_metric(event)?;
        let code = event
            .split_once("=(")
            .and_then(|(_, value)| value.strip_suffix(')'))
            .context("invalid L3 event")?;
        l3_codes.push(code);
        l3_metrics.push((name.to_owned(), code.to_owned(), "l3_group".to_owned()));
    }
    l3_codes.resize(6, "0x0");
    let l3 = render_config(
        "zen2top L3 raw counters",
        &[("l3_group".to_owned(), l3_codes.join(", "))],
        &l3_metrics,
    );
    Ok(CollectorConfig {
        core,
        l3,
        core_groups: plan.bins.len() as u64,
        core_counters: metrics.into_iter().map(|(name, _, _)| name).collect(),
        l3_counters: l3_metrics.into_iter().map(|(name, _, _)| name).collect(),
    })
}

fn render_config(
    section: &str,
    groups: &[(String, String)],
    metrics: &[(String, String, String)],
) -> String {
    let mut out = format!("Arch, ZN\nSection, {section}\n");
    // AMDuProfPcm 6.0 expects each group's Value declarations immediately
    // following its group header; grouping all headers before all Values causes
    // uProf to duplicate groups (turning 3-Mux into 5-Mux and 4-Mux into 7-Mux).
    for (group, codes) in groups {
        let _ = writeln!(out, "{codes}, {group}");
        for (name, code, metric_group) in metrics {
            if metric_group == group {
                let _ = writeln!(out, "Value, v_{name}, {metric_group}, {code}");
            }
        }
    }
    for (name, _, _) in metrics {
        let _ = writeln!(out, "Formula, {name}, {name}, v_{name}");
    }
    out
}

struct RunDirectory(PathBuf, bool);

impl RunDirectory {
    fn create() -> Result<Self> {
        let temp =
            std::path::absolute(std::env::temp_dir()).context("resolve PCM temporary directory")?;
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .context("system clock before Unix epoch")?
            .as_nanos();
        for _ in 0..64 {
            let sequence = NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed);
            let name = format!("zen2top-pcm-{}-{nonce}-{sequence}", std::process::id());
            let path = temp.join(name);
            match fs::create_dir(&path) {
                Ok(()) => return Ok(Self(path, false)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error).context("create PCM temporary directory"),
            }
        }
        bail!("could not reserve unique PCM temporary directory")
    }

    fn remove(&mut self) -> Result<()> {
        if self.1 {
            return Ok(());
        }
        match fs::remove_dir_all(&self.0) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("remove owned PCM temporary directory"),
        }
        self.1 = true;
        Ok(())
    }
}

impl Drop for RunDirectory {
    fn drop(&mut self) {
        let _ = self.remove();
    }
}

#[cfg(windows)]
struct SentinelProcess {
    child: Child,
    stdin: Option<std::process::ChildStdin>,
}

#[cfg(windows)]
impl SentinelProcess {
    fn spawn() -> Result<Self> {
        use std::os::windows::process::CommandExt;
        let system_root = std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let sort_exe = system_root.join("System32").join("sort.exe");
        let mut command = Command::new(&sort_exe);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(PCM_CHILD_CREATION_FLAGS);
        let mut child = command
            .spawn()
            .with_context(|| format!("spawn PCM lifecycle sentinel {}", sort_exe.display()))?;
        let stdin = child.stdin.take();
        Ok(Self { child, stdin })
    }

    fn id(&self) -> u32 {
        self.child.id()
    }

    fn stop(&mut self) {
        // Closing stdin sends immediate EOF so sort.exe exits (~1 ms) and
        // signals `AMDuProfPcm top --cli-launch-pid` to release hardware PMCs.
        self.stdin.take();
        let deadline = Instant::now() + Duration::from_millis(500);
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) if Instant::now() < deadline => thread::sleep(POLL_DELAY),
                _ => break,
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(windows)]
impl Drop for SentinelProcess {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(not(windows))]
struct SentinelProcess;

#[cfg(not(windows))]
impl SentinelProcess {
    fn id(&self) -> u32 {
        0
    }

    fn stop(&mut self) {}
}

struct TopHeaderMapping {
    expected_columns: usize,
    core_header: String,
    core_rows: Vec<(usize, Vec<usize>)>,
    l3_header: String,
    l3_rows: Vec<(usize, Vec<usize>)>,
}

impl TopHeaderMapping {
    fn parse(
        header_line: &str,
        options: &CsvSampleOptions,
        config: &CollectorConfig,
    ) -> Result<Self> {
        let cols: Vec<&str> = header_line.split(',').map(str::trim).collect();
        ensure!(
            cols.first().copied() == Some("Relative Time(ms)") && cols.len() > 1,
            "invalid PCM top CSV header"
        );
        let mut core_map: BTreeMap<usize, BTreeMap<String, usize>> = BTreeMap::new();
        let mut l3_map: BTreeMap<usize, BTreeMap<String, usize>> = BTreeMap::new();
        for (idx, col) in cols.iter().enumerate().skip(1) {
            let mut parts = col.split_whitespace();
            let (Some(domain), Some(device), Some(counter), None) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            if domain == "core" {
                if let Some(id_str) = device.strip_prefix("core_") {
                    let cpu_id: usize = id_str
                        .parse()
                        .with_context(|| format!("invalid PCM top CPU column: {col}"))?;
                    ensure!(
                        core_map
                            .entry(cpu_id)
                            .or_default()
                            .insert(counter.to_owned(), idx)
                            .is_none(),
                        "duplicate PCM top core counter column: {col}"
                    );
                }
            } else if domain == "l3" {
                if let Some(id_str) = device.strip_prefix("ccx_") {
                    let ccx_id: usize = id_str
                        .parse()
                        .with_context(|| format!("invalid PCM top CCX column: {col}"))?;
                    ensure!(
                        l3_map
                            .entry(ccx_id)
                            .or_default()
                            .insert(counter.to_owned(), idx)
                            .is_none(),
                        "duplicate PCM top L3 counter column: {col}"
                    );
                }
            }
        }
        let expected_cpus: BTreeSet<usize> = options.topology.cpu_ids().collect();
        let expected_ccxs: BTreeSet<usize> = expected_cpus
            .iter()
            .filter_map(|&cpu| options.topology.ccx_for_cpu(cpu))
            .collect();
        ensure!(
            core_map.keys().copied().eq(expected_cpus),
            "PCM top report missing logical CPU coverage"
        );
        ensure!(
            l3_map.keys().copied().eq(expected_ccxs),
            "PCM top report missing CCX coverage"
        );
        let core_counters: Vec<String> = config.core_counters.iter().cloned().collect();
        let mut core_rows = Vec::with_capacity(core_map.len());
        for (cpu_id, counters) in core_map {
            let actual: BTreeSet<&str> = counters.keys().map(String::as_str).collect();
            let expected: BTreeSet<&str> =
                config.core_counters.iter().map(String::as_str).collect();
            ensure!(
                actual == expected,
                "PCM top core counter coverage differs for CPU {cpu_id} (missing: {:?}; extra: {:?})",
                expected.difference(&actual).collect::<Vec<_>>(),
                actual.difference(&expected).collect::<Vec<_>>()
            );
            let indices = core_counters.iter().map(|name| counters[name]).collect();
            core_rows.push((cpu_id, indices));
        }
        let l3_counters: Vec<String> = config.l3_counters.iter().cloned().collect();
        let mut l3_rows = Vec::with_capacity(l3_map.len());
        for (ccx_id, counters) in l3_map {
            let actual: BTreeSet<&str> = counters.keys().map(String::as_str).collect();
            let expected: BTreeSet<&str> = config.l3_counters.iter().map(String::as_str).collect();
            ensure!(
                actual == expected,
                "PCM top L3 counter coverage differs for CCX {ccx_id} (missing: {:?}; extra: {:?})",
                expected.difference(&actual).collect::<Vec<_>>(),
                actual.difference(&expected).collect::<Vec<_>>()
            );
            let indices = l3_counters.iter().map(|name| counters[name]).collect();
            l3_rows.push((ccx_id, indices));
        }
        Ok(Self {
            expected_columns: cols.len(),
            core_header: format!("cpu,{}\n", core_counters.join(",")),
            core_rows,
            l3_header: format!("ccx,{}\n", l3_counters.join(",")),
            l3_rows,
        })
    }

    fn format_row(&self, line: &str) -> Result<(u64, String, String)> {
        let mut cols = Vec::with_capacity(self.expected_columns);
        cols.extend(line.split(',').map(str::trim));
        ensure!(
            cols.len() == self.expected_columns,
            "PCM top row width {} differs from header width {}",
            cols.len(),
            self.expected_columns
        );
        let rel_ms: u64 = cols[0]
            .parse()
            .with_context(|| format!("invalid PCM top relative timestamp: {}", cols[0]))?;
        let format = |header: &str, rows: &[(usize, Vec<usize>)]| {
            // Reserve enough for the values, separators and a decimal usize
            // identity. The header is invariant for the life of this report.
            let capacity = header.len()
                + rows
                    .iter()
                    .map(|(_, indices)| {
                        21 + indices
                            .iter()
                            .map(|&idx| 1 + cols[idx].len())
                            .sum::<usize>()
                    })
                    .sum::<usize>();
            let mut csv = String::with_capacity(capacity);
            csv.push_str(header);
            for (id, indices) in rows {
                let _ = write!(csv, "{id}");
                for &idx in indices {
                    csv.push(',');
                    csv.push_str(cols[idx]);
                }
                csv.push('\n');
            }
            csv
        };
        let core_csv = format(&self.core_header, &self.core_rows);
        let l3_csv = format(&self.l3_header, &self.l3_rows);
        Ok((rel_ms, core_csv, l3_csv))
    }
}

struct LiveTopState {
    sentinel: Option<SentinelProcess>,
    report_path: Option<PathBuf>,
    report_file: Option<File>,
    file_offset: u64,
    line_buf: Vec<u8>,
    header: Option<TopHeaderMapping>,
    last_rel_ms: Option<u64>,
    last_activity: Instant,
}

impl LiveTopState {
    fn new(sentinel: Option<SentinelProcess>) -> Self {
        Self {
            sentinel,
            report_path: None,
            report_file: None,
            file_offset: 0,
            line_buf: Vec::new(),
            header: None,
            last_rel_ms: None,
            last_activity: Instant::now(),
        }
    }
}

fn find_top_report_csv(directory: &Path) -> Result<Option<PathBuf>> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if entry.file_type()?.is_dir()
            && entry
                .file_name()
                .to_string_lossy()
                .starts_with("AMDuProfPcm-Top_")
        {
            let candidate = entry.path().join("report-top.csv");
            if candidate.is_file() {
                return Ok(Some(candidate));
            }
        }
    }
    Ok(None)
}

struct LiveTopContext<'a> {
    options: &'a CsvSampleOptions,
    config: &'a CollectorConfig,
    interval_sec: u64,
    clock_origin: Instant,
    epoch_ms: u64,
}

fn drain_live_top_csv(
    path: &Path,
    top: &mut LiveTopState,
    ctx: &LiveTopContext<'_>,
    last_emitted_end_ms: &mut Option<u64>,
) -> Result<Vec<PmuSample>> {
    if top.report_file.is_none() {
        match File::open(path) {
            Ok(file) => top.report_file = Some(file),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error).with_context(|| format!("open {}", path.display())),
        }
    }
    let file = top.report_file.as_mut().expect("report file opened");
    file.seek(SeekFrom::Start(top.file_offset))?;
    let old_len = top.line_buf.len();
    let read = match file.take(REPORT_LIMIT).read_to_end(&mut top.line_buf) {
        Ok(read) => read,
        Err(error) => {
            top.line_buf.truncate(old_len);
            return Err(error.into());
        }
    };
    if read == 0 {
        return Ok(Vec::new());
    }
    top.file_offset = top
        .file_offset
        .checked_add(read as u64)
        .context("PCM live report offset overflow")?;
    ensure!(
        top.line_buf.len() <= TOP_LINE_LIMIT * 4,
        "PCM live report line buffer exceeded limit"
    );

    let mut samples = Vec::new();
    let now_elapsed = u64::try_from(Instant::now().duration_since(ctx.clock_origin).as_millis())
        .context("PCM clock exceeds u64 milliseconds")?;
    let now_epoch_ms = ctx
        .epoch_ms
        .checked_add(now_elapsed)
        .context("PCM clock overflow")?;

    let mut consumed = 0;
    let result = (|| -> Result<()> {
        while let Some(pos) = top.line_buf[consumed..].iter().position(|&b| b == b'\n') {
            let start = consumed;
            consumed += pos + 1;
            let line = std::str::from_utf8(&top.line_buf[start..consumed])
                .context("invalid UTF-8 in PCM top CSV")?
                .trim();
            if line.is_empty() {
                continue;
            }
            if top.header.is_none() {
                if !line.starts_with("Relative Time(ms),") {
                    continue;
                }
                top.header = Some(TopHeaderMapping::parse(line, ctx.options, ctx.config)?);
                continue;
            }
            let header = top.header.as_ref().expect("header parsed");
            let (rel_ms, core_csv, l3_csv) = header.format_row(line)?;
            let Some(prev_ms) = top.last_rel_ms else {
                // Row 0 establishes the time origin; its window duration is unknown.
                top.last_rel_ms = Some(rel_ms);
                continue;
            };
            if rel_ms == prev_ms {
                continue;
            }
            let dt_ms = rel_ms
                .checked_sub(prev_ms)
                .context("PCM live timestamps run backwards")?;
            top.last_rel_ms = Some(rel_ms);

            let mut sample_opts = ctx.options.clone();
            sample_opts.interval_sec = dt_ms as f64 / 1000.0;
            let parsed = parse_report_core_csv(&core_csv, &sample_opts)
                .context("validate PCM live core CSV")?;
            let parsed_l3 = parse_report_l3_csv(&l3_csv, parsed.total.eff_ghz)
                .context("validate PCM live L3 CSV")?;

            let min_end_ms = last_emitted_end_ms.map_or(dt_ms, |prev| prev.saturating_add(dt_ms));
            let timestamp_ms = now_epoch_ms.max(min_end_ms);
            *last_emitted_end_ms = Some(timestamp_ms);
            samples.push(
                PmuSample::new(
                    timestamp_ms,
                    Some(core_csv),
                    Some(l3_csv),
                    ctx.interval_sec,
                    Some(dt_ms),
                )
                .with_validated(sample_opts, parsed, parsed_l3),
            );
        }
        Ok(())
    })();
    // Compact once even on a malformed row: previously each visited line was
    // removed before parsing, so preserve the same error/consumption semantics.
    top.line_buf.drain(..consumed);
    result?;
    Ok(samples)
}

struct OwnedRun {
    child: Child,
    dir: RunDirectory,
    duration_sec: u64,
    started: Instant,
    deadline: Instant,
    exited: bool,
    live_top: Option<LiveTopState>,
    stop_grace: Duration,
}

impl OwnedRun {
    fn spawn(mut command: Command, dir: RunDirectory, duration_sec: u64) -> Result<Self> {
        let log = File::create(dir.0.join("collector.log")).context("create PCM diagnostic log")?;
        command
            .current_dir(&dir.0)
            .stdin(Stdio::null())
            .stdout(Stdio::from(
                log.try_clone().context("clone PCM log handle")?,
            ))
            .stderr(Stdio::from(log));
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(PCM_CHILD_CREATION_FLAGS);
        }
        let started = Instant::now();
        let deadline = started + Duration::from_secs(duration_sec) + REPORT_GRACE;
        let child = command
            .spawn()
            .map_err(|error| spawn_error(Path::new(command.get_program()), error))?;
        Ok(Self {
            child,
            dir,
            duration_sec,
            started,
            deadline,
            exited: false,
            live_top: None,
            stop_grace: STOP_GRACE,
        })
    }

    fn spawn_live_top(
        mut command: Command,
        dir: RunDirectory,
        interval_ms: u64,
        live_top: LiveTopState,
    ) -> Result<Self> {
        let log = File::create(dir.0.join("collector.log")).context("create PCM diagnostic log")?;
        command
            .current_dir(&dir.0)
            .stdin(Stdio::null())
            .stdout(Stdio::from(
                log.try_clone().context("clone PCM log handle")?,
            ))
            .stderr(Stdio::from(log));
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(PCM_CHILD_CREATION_FLAGS);
        }
        let started = Instant::now();
        let child = command
            .spawn()
            .map_err(|error| spawn_error(Path::new(command.get_program()), error))?;
        Ok(Self {
            child,
            dir,
            duration_sec: 0,
            started,
            deadline: started + REPORT_GRACE,
            exited: false,
            live_top: Some(live_top),
            stop_grace: Duration::from_millis(interval_ms.saturating_mul(2).max(2000)),
        })
    }

    fn try_wait_until_deadline(&mut self) -> Result<Option<ExitStatus>> {
        if let Some(status) = self.child.try_wait().context("check PCM child status")? {
            self.exited = true;
            return Ok(Some(status));
        }
        ensure!(
            Instant::now() < self.deadline,
            "AMDuProfPcm timed out waiting for a completed report"
        );
        Ok(None)
    }

    fn terminate(&mut self) -> Result<()> {
        if let Some(top) = self.live_top.as_mut() {
            // Release any retained report handle before directory cleanup on Windows.
            top.report_file.take();
            if let Some(mut sentinel) = top.sentinel.take() {
                sentinel.stop();
                if !self.exited {
                    let graceful_deadline = Instant::now() + self.stop_grace;
                    while Instant::now() < graceful_deadline {
                        if self
                            .child
                            .try_wait()
                            .context("wait for graceful PCM top exit")?
                            .is_some()
                        {
                            self.exited = true;
                            return Ok(());
                        }
                        thread::sleep(POLL_DELAY);
                    }
                }
            }
        }
        if self.exited {
            return Ok(());
        }
        if self
            .child
            .try_wait()
            .context("check PCM child before termination")?
            .is_none()
        {
            // std::process::Child owns the exact Windows process handle. Never
            // reopen a PID or kill a process based on its name.
            if let Err(error) = self.child.kill() {
                if self
                    .child
                    .try_wait()
                    .context("check PCM child after termination failure")?
                    .is_none()
                {
                    return Err(error).context("terminate owned PCM child");
                }
            }
        }
        let deadline = Instant::now() + STOP_GRACE;
        loop {
            if self
                .child
                .try_wait()
                .context("reap owned PCM child")?
                .is_some()
            {
                self.exited = true;
                return Ok(());
            }
            ensure!(
                Instant::now() < deadline,
                "timed out terminating the owned PCM child"
            );
            thread::sleep(POLL_DELAY);
        }
    }

    fn diagnostic(&self) -> Result<String> {
        let mut file =
            File::open(self.dir.0.join("collector.log")).context("open PCM diagnostic log")?;
        let size = file.metadata()?.len();
        file.seek(SeekFrom::Start(size.saturating_sub(LOG_LIMIT)))?;
        let mut bytes = Vec::new();
        file.take(LOG_LIMIT).read_to_end(&mut bytes)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }
}

impl Drop for OwnedRun {
    fn drop(&mut self) {
        let _ = self.terminate();
    }
}

fn spawn_error(executable: &Path, error: io::Error) -> anyhow::Error {
    let detail = match (error.kind(), error.raw_os_error()) {
        (io::ErrorKind::NotFound, _) => "Install AMD uProf or specify the AMDuProfPcm.exe path",
        (io::ErrorKind::PermissionDenied, _) | (_, Some(740)) => {
            "Check AMD uProf driver access and run with the required privileges"
        }
        _ => "Check the AMD uProf installation and executable path",
    };
    anyhow::Error::new(error).context(format!(
        "Cannot launch {}. {detail}; --no-pmu is available",
        executable.display()
    ))
}

fn busy_diagnostic(log: &str) -> bool {
    let log = log.to_ascii_lowercase();
    log.contains("resource busy")
        || log.contains("device or resource busy")
        || log.contains("pmc busy")
        || log.contains("pmu busy")
        || log.contains("pmc is busy")
        || log.contains("pmu is busy")
        || log.contains("hardware counters are in use")
        || log.contains("performance counters are in use")
        || log.contains("performance counters are already in use")
        || log.contains("pmc is already in use")
        || log.contains("pmu is already in use")
        || log.contains("another instance of amduprofpcm")
        || log.contains("the profiler is already in use")
        // The installed uProf 6.0 collector emits this pair when starting
        // fails after successful configuration. With no workload or PID
        // argument, its alternate explanation (target exited) cannot apply.
        || (log.contains("failed to start the profile run")
            && log.contains("counters are not already claimed by another profiler"))
        // uProf 6.0 also fails CountMode configuration when hardware Core/L3 PMCs
        // or the AMD uProf kernel driver state are occupied/stuck from another client.
        || log.contains("failed to configure countmode api")
}

fn access_diagnostic(log: &str) -> bool {
    let log = log.to_ascii_lowercase();
    log.contains("access is denied")
        || log.contains("access denied")
        || log.contains("permission denied")
        || log.contains("requires administrator privileges")
        || log.contains("insufficient privileges")
        || log.contains("insufficient system privileges")
}

fn collection_error(status: ExitStatus, diagnostic: &str) -> anyhow::Error {
    if access_diagnostic(diagnostic) || status.code() == Some(5) {
        return anyhow!("AMDuProfPcm access denied ({status}); check driver access and required privileges or use --no-pmu: {}", diagnostic.trim());
    }
    if busy_diagnostic(diagnostic) {
        #[cfg(windows)]
        return anyhow::Error::new(UprofContentionError {
            contention: super::contention::LivePmcContention::discover(),
        })
        .context(format!("AMDuProfPcm ({status}): {}", diagnostic.trim()));
        #[cfg(not(windows))]
        return anyhow!(
            "AMDuProfPcm reports busy PMC hardware ({status}): {}",
            diagnostic.trim()
        );
    }
    anyhow!("AMDuProfPcm collection failed ({status}); verify the driver, executable and config or use --no-pmu: {}", diagnostic.trim())
}

fn bounded_text(path: &Path) -> Result<String> {
    let mut contents = String::new();
    File::open(path)
        .with_context(|| format!("open PCM report {}", path.display()))?
        .take(REPORT_LIMIT + 1)
        .read_to_string(&mut contents)
        .with_context(|| format!("read PCM report {}", path.display()))?;
    ensure!(
        contents.len() as u64 <= REPORT_LIMIT,
        "PCM report exceeds size limit"
    );
    Ok(contents)
}

/// The driver rounds its log period to a sampling quantum (e.g. 1000 -> 1008 ms).
/// Accept only observed timestamp deltas near that period. This accommodates
/// timestamp quantization and modest scheduling jitter, never short partials.
fn interval_tolerance(interval_ms: u64) -> u64 {
    if interval_ms < 500 {
        (interval_ms / 10).clamp(2, 32)
    } else {
        (interval_ms / 100).max(32)
    }
}

const DEVICE_ALIGNMENT_MS: u64 = 32;

struct DeviceRows {
    timestamps: Vec<u64>,
    values: Vec<String>,
}

struct DeviceReport<'a> {
    header: &'a str,
    rows: DeviceRows,
}

/// Extract only time-series data, never MIN/MAX/AVERAGE summary values.
/// A row at relative time zero has no prior timestamp and may be partial.
fn device_report(report: &str) -> Result<DeviceReport<'_>> {
    let mut lines = report
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty());
    let header = lines
        .find(|line| line.starts_with("Relative Time(ms),"))
        .context("PCM report missing time-series header")?;
    let (section, columns) = header
        .strip_prefix("Relative Time(ms),")
        .and_then(|rest| rest.split_once(','))
        .context("PCM report missing counter columns")?;
    ensure!(
        section.starts_with("Section:") && !columns.is_empty(),
        "invalid PCM time-series header"
    );
    let mut timestamps: Vec<u64> = Vec::new();
    let mut values_by_row = Vec::new();
    let mut trailing_duplicate = false;
    for row in lines {
        let (timestamp, remainder) = row
            .split_once(',')
            .context("PCM sample missing timestamp")?;
        let (section, values) = remainder
            .split_once(',')
            .context("PCM sample missing counters")?;
        ensure!(
            section.is_empty() && !values.is_empty(),
            "invalid PCM time-series row"
        );
        let timestamp: u64 = timestamp
            .parse()
            .context("invalid PCM relative timestamp")?;
        if let Some(&previous) = timestamps.last() {
            let delta = timestamp
                .checked_sub(previous)
                .context("PCM timestamps run backwards")?;
            if delta == 0 {
                // uProf 6.0 can emit a zero-elapsed flush row at collection stop
                // repeating the final timestamp. Discard a single trailing flush
                // row, but still reject duplicate timestamps followed by more rows.
                ensure!(!trailing_duplicate, "duplicate PCM relative timestamp");
                trailing_duplicate = true;
                continue;
            }
            ensure!(!trailing_duplicate, "duplicate PCM relative timestamp");
        } else {
            ensure!(timestamp == 0, "PCM report missing relative time origin");
        }
        timestamps.push(timestamp);
        values_by_row.push(values.to_owned());
    }
    ensure!(
        timestamps.len() >= 2,
        "PCM report has no complete interval evidence"
    );
    Ok(DeviceReport {
        header: columns,
        rows: DeviceRows {
            timestamps,
            values: values_by_row,
        },
    })
}

#[derive(Default)]
struct SampleRows {
    header: Option<String>,
    rows: BTreeMap<usize, DeviceRows>,
}

impl SampleRows {
    fn add(&mut self, id: usize, report: &str) -> Result<()> {
        let report = device_report(report)?;
        ensure!(
            self.header
                .as_deref()
                .is_none_or(|old| old == report.header),
            "PCM report counter columns differ"
        );
        self.header.get_or_insert_with(|| report.header.to_owned());
        ensure!(
            self.rows.insert(id, report.rows).is_none(),
            "duplicate PCM report identity {id}"
        );
        Ok(())
    }

    fn csv(&self, identity: &str, selected: usize) -> Result<String> {
        let header = self.header.as_deref().context("no PCM report rows")?;
        let mut csv = format!("{identity},{header}\n");
        for (id, rows) in &self.rows {
            let values = rows
                .values
                .get(selected)
                .context("PCM report missing selected row")?;
            let _ = writeln!(csv, "{id},{values}");
        }
        Ok(csv)
    }

    fn validate_counters(&self, expected: &BTreeSet<String>) -> Result<()> {
        let header = self
            .header
            .as_deref()
            .context("missing PCM counter header")?;
        let names: Vec<_> = header.split(',').map(str::trim).collect();
        let actual: BTreeSet<_> = names.iter().copied().collect();
        ensure!(actual.len() == names.len(), "duplicate PCM report counter");
        let expected: BTreeSet<_> = expected.iter().map(String::as_str).collect();
        ensure!(
            actual == expected,
            "PCM report counter coverage differs from configured plan (missing: {:?}; extra: {:?})",
            expected.difference(&actual).collect::<Vec<_>>(),
            actual.difference(&expected).collect::<Vec<_>>()
        );
        Ok(())
    }
}

/// Match contiguous full intervals across all CPU and CCX reports. Fast reports
/// allow bounded device skew and up to two unmatched trailing rows at collection
/// stop, but never treat these unmatched rows as measurements. Select the
/// longest contiguous run of full intervals (breaking ties by smallest error).
fn shared_intervals(
    devices: &[&DeviceRows],
    interval_ms: u64,
    duration_ms: u64,
) -> Result<(Vec<usize>, u64)> {
    ensure!(!devices.is_empty(), "PCM report has no devices");
    let min_count = devices
        .iter()
        .map(|rows| rows.timestamps.len())
        .min()
        .context("PCM report has no devices")?;
    let max_count = devices
        .iter()
        .map(|rows| rows.timestamps.len())
        .max()
        .context("PCM report has no devices")?;
    let fast = interval_ms < 500;
    let max_trailing_rows = if fast { 2 } else { 1 };
    ensure!(
        min_count >= 2 && max_count - min_count <= max_trailing_rows,
        "PCM report row counts differ: {min_count}..{max_count}"
    );
    let mut overall_end = 0u64;
    for rows in devices {
        let last = rows.timestamps.last().copied().unwrap_or_default();
        ensure!(
            last <= duration_ms + 1500,
            "PCM report timestamps exceed bounded collection duration"
        );
        overall_end = overall_end.max(last);
    }
    let mut ends = Vec::with_capacity(min_count);
    let alignment_ms = if fast {
        // Distinct devices can have small phase offsets even when their own
        // periods agree. Limit skew to 20% of a period and at most 32 ms.
        (interval_ms / 5).clamp(2, DEVICE_ALIGNMENT_MS)
    } else {
        DEVICE_ALIGNMENT_MS
    };
    for index in 0..min_count {
        let earliest = devices
            .iter()
            .map(|rows| rows.timestamps[index])
            .min()
            .context("PCM report has no timestamp")?;
        let latest = devices
            .iter()
            .map(|rows| rows.timestamps[index])
            .max()
            .context("PCM report has no timestamp")?;
        if fast && index + 1 == min_count && latest - earliest > interval_tolerance(interval_ms) {
            // Stop-time partials can end at different times. Exclude this
            // common final row, retaining the final observed timestamp for
            // the batch's trailing-time offset.
            break;
        }
        ensure!(
            latest - earliest <= alignment_ms,
            "PCM report timestamps differ at row {index}: {earliest}..{latest} ms (maximum skew {alignment_ms} ms)"
        );
        ends.push(latest);
    }
    if fast && max_count > min_count {
        let last_common_end = *ends.last().context("PCM report has no aligned endpoint")?;
        let shortest_end = devices
            .iter()
            .filter_map(|rows| rows.timestamps.last().copied())
            .min()
            .context("PCM report has no timestamp")?;
        ensure!(
            overall_end.saturating_sub(shortest_end)
                <= interval_ms * max_trailing_rows as u64 + alignment_ms
                && overall_end.saturating_sub(last_common_end)
                    <= interval_ms * (max_trailing_rows as u64 + 1) + alignment_ms,
            "PCM reports have excessive unmatched trailing timestamps"
        );
    }
    let tol = interval_tolerance(interval_ms);
    let mut best_start = 0;
    let mut best_len = 0;
    let mut best_worst = u64::MAX;
    let mut cur_start = 1;
    let mut cur_worst = 0u64;
    for index in 1..ends.len() {
        let worst = devices
            .iter()
            .map(|rows| {
                let delta = rows.timestamps[index] - rows.timestamps[index - 1];
                delta.abs_diff(interval_ms)
            })
            .max()
            .context("PCM report has no interval")?;
        if worst <= tol {
            cur_worst = cur_worst.max(worst);
            let cur_len = index - cur_start + 1;
            let better = cur_len > best_len || (cur_len == best_len && cur_worst <= best_worst);
            if better {
                best_start = cur_start;
                best_len = cur_len;
                best_worst = cur_worst;
            }
        } else {
            cur_start = index + 1;
            cur_worst = 0;
        }
    }
    ensure!(
        best_len > 0,
        "PCM reports contain no shared full interval; refusing partial counts"
    );
    let last_selected = best_start + best_len - 1;
    if interval_ms < 500 {
        // Per-row jitter must not accumulate into a different sampling rate.
        // Allow uncertainty at both endpoints, independently of the row count.
        let expected_span_ms = (best_len as u64)
            .checked_mul(interval_ms)
            .context("PCM fast interval span overflow")?;
        let endpoint_tolerance_ms = 2 * tol;
        for rows in devices {
            let actual_span_ms = rows.timestamps[last_selected] - rows.timestamps[best_start - 1];
            ensure!(
                actual_span_ms.abs_diff(expected_span_ms) <= endpoint_tolerance_ms,
                "PCM fast capture timestamp span ({actual_span_ms} ms) differs from nominal span ({expected_span_ms} ms, endpoint tolerance {endpoint_tolerance_ms} ms); select a longer interval or fewer metric packs"
            );
        }
    }
    let best_run: Vec<_> = (best_start..best_start + best_len).collect();
    let tail_ms = overall_end.saturating_sub(ends[last_selected]);
    Ok((best_run, tail_ms))
}

struct ReportInterval {
    core_csv: String,
    l3_csv: String,
}

struct ReportBatch {
    samples: Vec<ReportInterval>,
    tail_ms: u64,
}

#[cfg(test)]
fn read_reports(
    directory: &Path,
    options: &CsvSampleOptions,
    interval_sec: u64,
    expected_duration_sec: u64,
    config: &CollectorConfig,
) -> Result<ReportBatch> {
    read_reports_ms(
        directory,
        options,
        interval_sec * 1000,
        expected_duration_sec,
        config,
    )
}

fn read_reports_ms(
    directory: &Path,
    options: &CsvSampleOptions,
    nominal_ms: u64,
    expected_duration_sec: u64,
    config: &CollectorConfig,
) -> Result<ReportBatch> {
    let mut report_directory = None;
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if entry.file_type()?.is_dir()
            && entry
                .file_name()
                .to_string_lossy()
                .starts_with("AMDuProfPcm-Timeseries_")
        {
            ensure!(
                report_directory.replace(entry.path()).is_none(),
                "ambiguous PCM output directories"
            );
        }
    }
    let directory = report_directory
        .context("AMDuProfPcm produced no time-series report; verify driver access and config")?;
    let session: serde_json::Value =
        serde_json::from_str(&bounded_text(&directory.join("session.ses"))?)
            .context("invalid PCM session metadata")?;
    let profile = &session["profile"];
    let interval_ms = profile["log_interval_ms"]
        .as_u64()
        .context("PCM session missing actual log interval")?;
    ensure!(interval_ms > 0, "PCM session has zero log interval");
    let mux_period_ms = session["predefined_values"]["event_sets_per_pmu"]["core"]
        .as_u64()
        .zip(session["predefined_values"]["mux_intervals_per_pmu"]["core"].as_u64())
        .map(|(sets, mux_ms)| sets.saturating_mul(mux_ms).min(128))
        .unwrap_or(0);
    let max_interval_delta = interval_tolerance(nominal_ms).max(mux_period_ms);
    ensure!(
        nominal_ms < 500 || interval_ms.abs_diff(nominal_ms) <= max_interval_delta,
        "PCM driver log interval ({interval_ms} ms) differs from requested interval ({nominal_ms} ms, tolerance {max_interval_delta} ms)"
    );
    if nominal_ms < 500 {
        // A rounded session period would mislabel newly supported fast samples.
        // The row tolerance below is for timestamp jitter, not driver rounding.
        ensure!(
            interval_ms == nominal_ms,
            "PCM driver log interval ({interval_ms} ms) differs from requested {nominal_ms} ms with {} core mux groups; select a longer interval or fewer metric packs",
            config.core_groups
        );
        let expected_mux = preferred_mux_interval(nominal_ms, config.core_groups)?
            .context("PCM fast capture requires an explicit mux interval")?;
        for (domain, expected_groups) in [("core", config.core_groups), ("l3", 1)] {
            let actual_groups = session["predefined_values"]["event_sets_per_pmu"][domain]
                .as_u64()
                .context("PCM session missing actual mux group count")?;
            let actual_mux = session["predefined_values"]["mux_intervals_per_pmu"][domain]
                .as_u64()
                .context("PCM session missing actual mux interval")?;
            ensure!(
                actual_groups == expected_groups && actual_mux == expected_mux,
                "PCM fast capture {domain} mux differs from requested configuration ({actual_groups} groups at {actual_mux} ms; expected {expected_groups} at {expected_mux} ms)"
            );
        }
    }
    ensure!(
        profile["duration"].as_u64() == Some(expected_duration_sec),
        "PCM session duration differs from requested duration"
    );
    ensure!(
        profile["scale_mux_counts"].as_bool() == Some(true),
        "PCM session did not scale multiplexed counts"
    );
    let mut core = SampleRows::default();
    let mut l3 = SampleRows::default();
    let expected_cpus: BTreeSet<_> = options.topology.cpu_ids().collect();
    let expected_ccxs: BTreeSet<_> = expected_cpus
        .iter()
        .filter_map(|&cpu| options.topology.ccx_for_cpu(cpu))
        .collect();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let Some((is_core, suffix)) = name
            .strip_prefix("report_core_cpu_")
            .map(|suffix| (true, suffix))
            .or_else(|| {
                name.strip_prefix("report_l3_cpu_")
                    .map(|suffix| (false, suffix))
            })
        else {
            continue;
        };
        let Some(id) = suffix.strip_suffix(".csv") else {
            continue;
        };
        ensure!(
            entry.file_type()?.is_file(),
            "PCM report is not a regular file"
        );
        let cpu: usize = id.parse().context("invalid PCM report CPU identity")?;
        let ccx = options
            .topology
            .ccx_for_cpu(cpu)
            .context("PCM report CPU absent from supplied topology")?;
        let report = bounded_text(&entry.path())?;
        if is_core {
            core.add(cpu, &report)?;
        } else {
            l3.add(ccx, &report)?;
        }
    }
    ensure!(
        core.rows.keys().copied().eq(expected_cpus),
        "PCM report missing logical CPU coverage"
    );
    ensure!(
        l3.rows.keys().copied().eq(expected_ccxs),
        "PCM report missing CCX coverage"
    );
    core.validate_counters(&config.core_counters)?;
    l3.validate_counters(&config.l3_counters)?;
    let devices: Vec<_> = core.rows.values().chain(l3.rows.values()).collect();
    if nominal_ms < 500 {
        let min_end = devices
            .iter()
            .filter_map(|rows| rows.timestamps.last().copied())
            .min()
            .context("PCM report has no timestamps")?;
        // At very high rates the driver can return only a short fragment of the
        // requested capture. Do not anchor that fragment at the completion clock.
        ensure!(
            min_end >= minimum_fast_coverage_ms(nominal_ms, expected_duration_sec),
            "PCM fast capture returned only {min_end} ms of {expected_duration_sec} s; select a longer interval or fewer metric packs"
        );
    }
    let (selected_rows, tail_ms) =
        shared_intervals(&devices, interval_ms, expected_duration_sec * 1000)?;
    if nominal_ms < 500 {
        let selected_ms = (selected_rows.len() as u64).saturating_mul(nominal_ms);
        ensure!(
            selected_ms >= minimum_fast_coverage_ms(nominal_ms, expected_duration_sec),
            "PCM fast capture returned only {selected_ms} ms of aligned full intervals in {expected_duration_sec} s; select a longer interval or fewer metric packs"
        );
    }
    let mut samples = Vec::with_capacity(selected_rows.len());
    for selected in selected_rows {
        let core_csv = core.csv("cpu", selected)?;
        let l3_csv = l3.csv("ccx", selected)?;
        let parsed = parse_report_core_csv(&core_csv, options).context("validate PCM core CSV")?;
        parse_report_l3_csv(&l3_csv, parsed.total.eff_ghz).context("validate PCM L3 CSV")?;
        samples.push(ReportInterval { core_csv, l3_csv });
    }
    Ok(ReportBatch { samples, tail_ms })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{
        csv_parser::CcxTopology,
        packs::{pack_core_pmcs, MetricPack, AMD_FAMILY_ZEN2},
    };

    fn options(interval: u64) -> CsvSampleOptions {
        CsvSampleOptions {
            affinity_mask: None,
            base_mhz: 3800.0,
            interval_sec: interval as f64,
            topology: CcxTopology::from_cpu_ccx_pairs(&[(0, 7), (1, 7), (3, 9)]),
        }
    }

    fn backend(executable: PathBuf, interval: u64) -> UprofBackend {
        UprofBackend::new(
            executable,
            &pack_core_pmcs(&[MetricPack::Branches]).unwrap(),
            options(interval),
            interval,
        )
        .unwrap()
    }

    #[test]
    fn cli_is_direct_bounded_and_never_resets_hardware() {
        for interval in [1, 2, 5] {
            let args = cli_args(interval).unwrap();
            let expected: Vec<OsString> = [
                "collect".to_owned(),
                "--config".to_owned(),
                "core=./core.ini,l3=./l3.ini".to_owned(),
                "-d".to_owned(),
                (interval * 2 + 1).to_string(),
                "-I".to_owned(),
                (interval * 1000).to_string(),
                "-T".to_owned(),
                "--drop-first-sample".to_owned(),
                "0".to_owned(),
                "--drop-last-sample".to_owned(),
                "0".to_owned(),
                "-P".to_owned(),
                "0".to_owned(),
                "-O".to_owned(),
                ".".to_owned(),
            ]
            .into_iter()
            .map(OsString::from)
            .collect();
            assert_eq!(args, expected);
        }
        assert!(cli_args(0).is_err());
        assert!(cli_args(3).is_err());
    }

    #[test]
    fn millisecond_options_preserve_legacy_field_and_logging_args() {
        assert!(SUPPORTED_SAMPLING_INTERVALS_MS
            .windows(2)
            .all(|pair| pair[0] < pair[1]));
        for &ms in SUPPORTED_SAMPLING_INTERVALS_MS {
            let backend = backend(PathBuf::from("fixture"), 5)
                .with_live_interval_ms(ms)
                .unwrap();
            assert_eq!(backend.log_interval_ms, ms);
            assert_eq!(backend.interval_sec, (ms / 1000).max(1));
            assert_eq!(backend.options.interval_sec, ms as f64 / 1000.0);
            let run_seconds = backend.effective_run_duration();
            let args = cli_args_with_ms(ms, run_seconds).unwrap();
            assert_eq!(args[6], OsString::from(ms.to_string()));
            assert!(run_seconds.saturating_mul(1000) >= 2 * ms);
            let bounded = backend.with_capture_duration(3).effective_run_duration();
            assert!(bounded.saturating_mul(1000) >= 3000);
        }
        assert!(backend(PathBuf::from("fixture"), 1)
            .with_live_interval_ms(11)
            .is_err());
        assert_eq!(preferred_mux_interval(10, 1).unwrap(), Some(5));
        assert_eq!(preferred_mux_interval(16, 1).unwrap(), Some(16));
        assert_eq!(preferred_mux_interval(20, 4).unwrap(), Some(5));
        assert_eq!(preferred_mux_interval(150, 3).unwrap(), Some(5));
        assert_eq!(preferred_mux_interval(192, 3).unwrap(), Some(16));
        assert_eq!(preferred_mux_interval(240, 3).unwrap(), Some(16));
        assert_eq!(preferred_mux_interval(300, 3).unwrap(), Some(5));
        assert_eq!(preferred_mux_interval(256, 4).unwrap(), Some(16));
        for ms in [30, 60, 120, 192, 240] {
            let mux = preferred_mux_interval(ms, 3).unwrap().unwrap();
            assert_eq!(ms % (3 * mux), 0);
        }
        for ms in [16, 40, 60, 80, 120, 240] {
            let mux = preferred_mux_interval(ms, 4).unwrap().unwrap();
            assert_eq!(ms % (4 * mux), 0);
        }
        assert_eq!(preferred_mux_interval(500, 4).unwrap(), None);
        assert!(preferred_mux_interval(10, 4).is_err());
        assert!(preferred_mux_interval(25, 2).is_err());
    }

    #[test]
    fn config_keeps_fixed_msrs_and_canonical_mux_groups() {
        let plan = pack_core_pmcs(&MetricPack::ALL).unwrap();
        let config = configs(&plan).unwrap();
        let core = config.core;
        let l3 = config.l3;
        for bin in &plan.bins {
            let group = format!("core_group{}", bin.group);
            let line = core
                .lines()
                .find(|line| line.ends_with(&format!(", {group}")))
                .unwrap();
            assert_eq!(line.split(", ").count(), 7);
            for event in &bin.events {
                assert!(line.contains(&event.hex_code));
            }
        }
        assert!(core.contains("Value, v_inst, core_group1, 0xfffffffc"));
        assert!(core.contains("Value, v_aperf, core_group1, 0xfffffffe"));
        assert!(core.contains("Value, v_mperf, core_group1, 0xfffffffd"));
        assert!(core.contains("Formula, branch_miss, branch_miss, v_branch_miss"));
        // Each group's Values must immediately follow its header before the next group header.
        let g1_pos = core.find(", core_group1\n").unwrap();
        let g2_pos = core.find(", core_group2\n").unwrap();
        let inst_pos = core.find("Value, v_inst, core_group1").unwrap();
        assert!(g1_pos < inst_pos && inst_pos < g2_pos);
        assert!(l3.contains("0xFF0F00000040FF04"));
        assert!(l3.contains("Formula, l3_mtype, l3_mtype, v_l3_mtype"));
    }

    fn core_report(timestamps: &[u64]) -> String {
        let mut csv = String::from(
            "AMDuProfPcm Version,6.0.1520.0 (Public)\r\n\
             System Name:,fixture\r\n\
             STATISTICS,Section:zen2top raw counters,inst,aperf,mperf,branches,branch_miss\r\n\
             MIN,,1,2,3,4,0\r\n\
             MAX,,999,999,999,999,999\r\n\
             AVERAGE,,1,2,3,4,0\r\n\r\n\
             Relative Time(ms),Section:zen2top raw counters,inst,aperf,mperf,branches,branch_miss\r\n",
        );
        for (index, time) in timestamps.iter().enumerate() {
            let _ = write!(
                csv,
                "{time},,{},{},{},{},1\r\n",
                100 + index,
                200 + index,
                300 + index,
                400 + index
            );
        }
        csv
    }

    fn l3_report(timestamps: &[u64]) -> String {
        let mut csv = String::from(
            "AMDuProfPcm Version,6.0.1520.0 (Public)\n\
             Relative Time(ms),Section:zen2top L3 raw counters,l3_access,l3_miss,l3_lat,l3_mtype\n",
        );
        for (index, time) in timestamps.iter().enumerate() {
            let _ = writeln!(csv, "{time},,{},2,300,10", 50 + index);
        }
        csv
    }

    fn write_fixture(parent: &Path, interval: u64, driver_ms: u64, timestamps: &[u64]) -> PathBuf {
        let dir = parent.join("AMDuProfPcm-Timeseries_fixture");
        fs::create_dir(&dir).unwrap();
        fs::write(
            dir.join("session.ses"),
            serde_json::json!({
                "profile": {
                    "duration": collection_duration(interval),
                    "log_interval_ms": driver_ms,
                    "scale_mux_counts": true
                }
            })
            .to_string(),
        )
        .unwrap();
        for cpu in [0, 1, 3] {
            fs::write(
                dir.join(format!("report_core_cpu_{cpu}.csv")),
                core_report(timestamps),
            )
            .unwrap();
        }
        for cpu in [0, 3] {
            fs::write(
                dir.join(format!("report_l3_cpu_{cpu}.csv")),
                l3_report(timestamps),
            )
            .unwrap();
        }
        dir
    }

    fn fixture_config() -> CollectorConfig {
        configs(&pack_core_pmcs(&[MetricPack::Branches]).unwrap()).unwrap()
    }

    #[test]
    fn fast_report_requires_exact_driver_period_and_contiguous_full_coverage() {
        let dir = RunDirectory::create().unwrap();
        let timestamps: Vec<_> = (0..=100).map(|row| row * 10).collect();
        let fixture = write_fixture(&dir.0, 1, 10, &timestamps);
        let session_path = fixture.join("session.ses");
        let mux = preferred_mux_interval(10, 1).unwrap().unwrap();
        let session = |actual_ms| {
            serde_json::json!({
                "profile": {
                    "duration": 1,
                    "log_interval_ms": actual_ms,
                    "scale_mux_counts": true
                },
                "predefined_values": {
                    "event_sets_per_pmu": {"core": 1, "l3": 1},
                    "mux_intervals_per_pmu": {"core": mux, "l3": mux}
                }
            })
            .to_string()
        };
        fs::write(&session_path, session(10)).unwrap();
        let mut opts = options(1);
        opts.interval_sec = 0.01;
        let config = fixture_config();
        let read = || read_reports_ms(&dir.0, &opts, 10, 1, &config);
        assert_eq!(read().unwrap().samples.len(), 100);
        fs::write(&session_path, session(16)).unwrap();
        assert!(read().err().unwrap().to_string().contains("differs"));
        fs::write(&session_path, session(10)).unwrap();
        let short = &timestamps[..31];
        for cpu in [0, 1, 3] {
            fs::write(
                fixture.join(format!("report_core_cpu_{cpu}.csv")),
                core_report(short),
            )
            .unwrap();
        }
        for cpu in [0, 3] {
            fs::write(
                fixture.join(format!("report_l3_cpu_{cpu}.csv")),
                l3_report(short),
            )
            .unwrap();
        }
        assert!(read().err().unwrap().to_string().contains("only 300 ms"));
        // Each 12 ms row is within the 10 ms period's 2 ms jitter allowance,
        // but the batch as a whole is 20% slower than the reported period.
        // Alternating 9/11 ms deltas, by contrast, preserve the nominal span.
        for (times, valid) in [
            ((0..=100).map(|row| row * 12).collect::<Vec<_>>(), false),
            (
                (0..=100).map(|row| row * 10 - row % 2).collect::<Vec<_>>(),
                true,
            ),
        ] {
            for cpu in [0, 1, 3] {
                fs::write(
                    fixture.join(format!("report_core_cpu_{cpu}.csv")),
                    core_report(&times),
                )
                .unwrap();
            }
            for cpu in [0, 3] {
                fs::write(
                    fixture.join(format!("report_l3_cpu_{cpu}.csv")),
                    l3_report(&times),
                )
                .unwrap();
            }
            if valid {
                assert_eq!(read().unwrap().samples.len(), 100);
            } else {
                assert!(read().err().unwrap().to_string().contains("timestamp span"));
            }
        }
        let broken: Vec<_> = timestamps.iter().copied().filter(|&ms| ms != 500).collect();
        for cpu in [0, 1, 3] {
            fs::write(
                fixture.join(format!("report_core_cpu_{cpu}.csv")),
                core_report(&broken),
            )
            .unwrap();
        }
        for cpu in [0, 3] {
            fs::write(
                fixture.join(format!("report_l3_cpu_{cpu}.csv")),
                l3_report(&broken),
            )
            .unwrap();
        }
        assert!(read()
            .err()
            .unwrap()
            .to_string()
            .contains("aligned full intervals"));
    }

    #[test]
    fn normal_fast_captures_allow_boundary_partial_windows() {
        for (ms, timestamps, expected) in [
            (100, vec![0, 100, 200, 300, 400, 500, 600, 700, 800, 875], 8),
            (250, vec![0, 250, 500, 700], 2),
        ] {
            let dir = RunDirectory::create().unwrap();
            let fixture = write_fixture(&dir.0, 1, ms, &timestamps);
            let mux = preferred_mux_interval(ms, 1).unwrap().unwrap();
            fs::write(
                fixture.join("session.ses"),
                serde_json::json!({
                    "profile": {
                        "duration": 1,
                        "log_interval_ms": ms,
                        "scale_mux_counts": true
                    },
                    "predefined_values": {
                        "event_sets_per_pmu": {"core": 1, "l3": 1},
                        "mux_intervals_per_pmu": {"core": mux, "l3": mux}
                    }
                })
                .to_string(),
            )
            .unwrap();
            let mut opts = options(1);
            opts.interval_sec = ms as f64 / 1000.0;
            let report = read_reports_ms(&dir.0, &opts, ms, 1, &fixture_config()).unwrap();
            assert_eq!(report.samples.len(), expected);
        }
        assert_eq!(minimum_fast_coverage_ms(10, 1), 750);
        assert_eq!(minimum_fast_coverage_ms(100, 1), 750);
        assert_eq!(minimum_fast_coverage_ms(250, 1), 500);
        assert_eq!(minimum_fast_coverage_ms(250, 10), 7500);
    }

    #[test]
    fn fast_capture_excludes_only_misaligned_final_common_row() {
        let mut a: Vec<_> = (0..=28).map(|row| row * 100).collect();
        let mut b = a.clone();
        a.push(2921);
        b.push(2933);
        let a_report = core_report(&a);
        let b_report = core_report(&b);
        let a_rows = device_report(&a_report).unwrap().rows;
        let b_rows = device_report(&b_report).unwrap().rows;
        let (selected, tail_ms) = shared_intervals(&[&a_rows, &b_rows], 100, 3000).unwrap();
        assert_eq!(selected, (1..=28).collect::<Vec<_>>());
        assert_eq!(tail_ms, 133);
        // Excessive skew inside the report remains a hard failure.
        b[29] = 2955;
        a.push(3000);
        b.push(3000);
        let a_report = core_report(&a);
        let b_report = core_report(&b);
        let a_rows = device_report(&a_report).unwrap().rows;
        let b_rows = device_report(&b_report).unwrap().rows;
        assert!(shared_intervals(&[&a_rows, &b_rows], 100, 3000).is_err());
    }

    #[test]
    fn fast_capture_accepts_bounded_phase_skew_and_unmatched_trailing_rows() {
        for (ms, skew) in [(20, 3), (200, 30)] {
            let a: Vec<_> = (0..=20).map(|row| row * ms).collect();
            // Gradually establish a device phase offset, while preserving
            // individual row periods and aggregate span within tolerance.
            let b: Vec<_> = (0..=20)
                .map(|row| row * ms + (row * skew / 3).min(skew))
                .collect();
            let a_report = core_report(&a);
            let b_report = core_report(&b);
            let a_rows = device_report(&a_report).unwrap().rows;
            let b_rows = device_report(&b_report).unwrap().rows;
            let (selected, _) = shared_intervals(&[&a_rows, &b_rows], ms, 20 * ms).unwrap();
            assert_eq!(selected, (1..=19).collect::<Vec<_>>());
        }

        let short: Vec<_> = (0..=28).map(|row| row * 120).collect();
        let long: Vec<_> = (0..=30).map(|row| row * 120).collect();
        let short_report = core_report(&short);
        let long_report = core_report(&long);
        let short_rows = device_report(&short_report).unwrap().rows;
        let long_rows = device_report(&long_report).unwrap().rows;
        let (selected, tail_ms) = shared_intervals(&[&short_rows, &long_rows], 120, 3600).unwrap();
        assert_eq!(selected, (1..=28).collect::<Vec<_>>());
        assert_eq!(tail_ms, 240);
    }

    #[test]
    fn completed_csv_stream_selects_all_contiguous_full_intervals_and_preserves_cpu_identity() {
        // Relative timestamps from real uProf 6.0 smoke runs, with synthetic counts.
        for (interval, driver_ms, timestamps, expected_selected, tail_ms) in [
            (1, 1008, vec![0, 1008, 2016, 3010], vec![1, 2, 3], 0),
            (2, 2000, vec![0, 2002, 3522], vec![1], 1520),
            (5, 5008, vec![0, 5009, 6470], vec![1], 1461),
        ] {
            let dir = RunDirectory::create().unwrap();
            let run_dur = collection_duration(interval);
            write_fixture(&dir.0, interval, driver_ms, &timestamps);
            let result = read_reports(
                &dir.0,
                &options(interval),
                interval,
                run_dur,
                &fixture_config(),
            )
            .unwrap();
            assert_eq!(result.tail_ms, tail_ms);
            assert_eq!(result.samples.len(), expected_selected.len());
            for (item, selected) in result.samples.iter().zip(expected_selected) {
                let core = parse_report_core_csv(&item.core_csv, &options(interval)).unwrap();
                assert_eq!(
                    core.per_cpu
                        .iter()
                        .map(|row| row.cpu_id)
                        .collect::<Vec<_>>(),
                    vec![0, 1, 3]
                );
                assert_eq!(core.total.counters.inst, 3.0 * (100 + selected) as f64);
                let l3 = parse_report_l3_csv(&item.l3_csv, core.total.eff_ghz).unwrap();
                assert_eq!(
                    l3.per_ccx.iter().map(|row| row.ccx_id).collect::<Vec<_>>(),
                    vec![7, 9]
                );
                assert_eq!(l3.total.l3_access, 2.0 * (50 + selected) as f64);
            }
        }
    }

    #[test]
    fn discards_single_trailing_zero_delta_flush_row_but_rejects_interior_duplicates() {
        // Single trailing duplicate timestamp (0ms flush on collection stop) is discarded cleanly.
        let trailing = core_report(&[0, 1008, 2016, 2016]);
        let parsed = device_report(&trailing).unwrap();
        assert_eq!(parsed.rows.timestamps, vec![0, 1008, 2016]);

        // Interior duplicate timestamp (followed by later row) or triple duplicate must fail.
        assert!(device_report(&core_report(&[0, 1008, 1008, 2016])).is_err());
        assert!(device_report(&core_report(&[0, 1008, 1008, 1008])).is_err());
    }

    #[test]
    fn rejects_partial_mismatched_and_incomplete_reports() {
        for times in [vec![0], vec![0, 1008, 1008, 2016], vec![0, 1008, 2]] {
            assert!(device_report(&core_report(&times)).is_err());
        }
        let short_report = core_report(&[0, 727]);
        let partial = device_report(&short_report).unwrap();
        assert!(shared_intervals(&[&partial.rows], 1008, 3000).is_err());
        let dir = RunDirectory::create().unwrap();
        let dur1 = collection_duration(1);
        let fixture = write_fixture(&dir.0, 1, 1008, &[0, 1008]);
        fs::write(fixture.join("report_l3_cpu_3.csv"), l3_report(&[0, 1009])).unwrap();
        assert!(read_reports(&dir.0, &options(1), 1, dur1, &fixture_config()).is_ok());
        fs::write(fixture.join("report_l3_cpu_3.csv"), l3_report(&[0, 1041])).unwrap();
        assert!(read_reports(&dir.0, &options(1), 1, dur1, &fixture_config()).is_err());
        fs::write(fixture.join("report_l3_cpu_3.csv"), l3_report(&[0, 1008])).unwrap();
        fs::remove_file(fixture.join("report_core_cpu_1.csv")).unwrap();
        assert!(read_reports(&dir.0, &options(1), 1, dur1, &fixture_config()).is_err());
        fs::write(
            fixture.join("report_core_cpu_1.csv"),
            core_report(&[0, 1008]).replace("101,201", "invalid,201"),
        )
        .unwrap();
        assert!(read_reports(&dir.0, &options(1), 1, dur1, &fixture_config()).is_err());
    }

    #[test]
    fn rejects_missing_or_extra_configured_counters() {
        let dir = RunDirectory::create().unwrap();
        let dur1 = collection_duration(1);
        let fixture = write_fixture(&dir.0, 1, 1008, &[0, 1008]);
        let config = fixture_config();
        let all_packs = configs(&pack_core_pmcs(&MetricPack::ALL).unwrap()).unwrap();
        assert!(read_reports(&dir.0, &options(1), 1, dur1, &all_packs).is_err());
        for cpu in [0, 3] {
            fs::write(
                fixture.join(format!("report_l3_cpu_{cpu}.csv")),
                l3_report(&[0, 1008])
                    .replace(",l3_mtype", "")
                    .replace(",300,10", ",300"),
            )
            .unwrap();
        }
        assert!(read_reports(&dir.0, &options(1), 1, dur1, &config).is_err());
        for cpu in [0, 3] {
            fs::write(
                fixture.join(format!("report_l3_cpu_{cpu}.csv")),
                l3_report(&[0, 1008]),
            )
            .unwrap();
        }
        for cpu in [0, 1, 3] {
            fs::write(
                fixture.join(format!("report_core_cpu_{cpu}.csv")),
                core_report(&[0, 1008]).replace(",branch_miss", ",branch_miss,branch_miss"),
            )
            .unwrap();
        }
        assert!(read_reports(&dir.0, &options(1), 1, dur1, &config).is_err());
    }

    #[test]
    fn missing_executable_fails_cleanly_with_remediation() {
        let dir = RunDirectory::create().unwrap();
        let mut backend = backend(dir.0.join("missing-AMDuProfPcm.exe"), 1);
        let error = backend.start().unwrap_err().to_string();
        assert!(error.contains("Install AMD uProf"));
        assert!(error.contains("--no-pmu"));
        assert!(!backend.is_running());
        assert!(backend.run.is_none());
        assert!(backend.poll_sample().unwrap().is_none());
        backend.stop().unwrap();
        let denied = spawn_error(
            Path::new("AMDuProfPcm.exe"),
            io::Error::from(io::ErrorKind::PermissionDenied),
        );
        assert!(denied.to_string().contains("required privileges"));
    }

    #[test]
    fn actual_collector_failure_messages_are_classified() {
        let startup = "Failed to start the profile run. Configuration succeeded, so check that the counters are not already claimed by another profiler and that the target is still alive.";
        assert!(busy_diagnostic(startup));
        assert!(busy_diagnostic(
            "[FATAL] [CFG] 12: Collector engine configuration failed. Failed to configure CountMode API: General failure."
        ));
        assert!(busy_diagnostic("ERROR: PMC is already in use"));
        assert!(!busy_diagnostic("Failed to load configuration"));
        assert!(!busy_diagnostic("SMT contention"));
        assert!(access_diagnostic("Insufficient system privileges."));
        assert!(access_diagnostic("Access is denied."));
        assert!(!access_diagnostic("administrator privileges not required"));
    }

    #[test]
    fn retry_is_bounded_and_only_for_busy_errors() {
        let mut attempts = 0;
        let mut delays = Vec::new();
        let result = retry_busy(
            || {
                attempts += 1;
                if attempts < 3 {
                    Err(anyhow!("busy"))
                } else {
                    Ok(7)
                }
            },
            |error| error.to_string() == "busy",
            |delay| delays.push(delay.as_millis()),
        )
        .unwrap();
        assert_eq!(result, 7);
        assert_eq!(attempts, 3);
        assert_eq!(delays, vec![100, 250, 500]);
        let mut attempts = 0;
        assert!(retry_busy::<()>(
            || {
                attempts += 1;
                Err(anyhow!("denied"))
            },
            |error| error.to_string() == "busy",
            |_| {},
        )
        .is_err());
        assert_eq!(attempts, 1);
        let mut attempts = 0;
        assert!(retry_busy::<()>(
            || {
                attempts += 1;
                Err(anyhow!("busy"))
            },
            |_| true,
            |_| {},
        )
        .is_err());
        assert_eq!(attempts, 3);
    }

    // Only the directly spawned copy of this test binary gets the fixture
    // environment variable. The normal test harness never sleeps or writes.
    #[test]
    fn fixture_child() {
        let Ok(mode) = std::env::var("ZEN2TOP_PCM_FIXTURE_MODE") else {
            return;
        };
        let cwd = std::env::current_dir().unwrap();
        fs::write(cwd.join("ready"), "").unwrap();
        match mode.as_str() {
            "hold" => thread::sleep(Duration::from_secs(30)),
            "success" => {
                write_fixture(&cwd, 1, 1008, &[0, 1008]);
                thread::sleep(Duration::from_millis(1100));
            }
            "invalid" => thread::sleep(Duration::from_millis(1100)),
            _ => panic!("unknown fixture mode"),
        }
    }

    fn attach_fixture(backend: &mut UprofBackend, mode: &str) -> PathBuf {
        let dir = RunDirectory::create().unwrap();
        let path = dir.0.clone();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args(["--exact", "pmu::uprof::tests::fixture_child", "--nocapture"]);
        command.env("ZEN2TOP_PCM_FIXTURE_MODE", mode);
        backend.run = Some(OwnedRun::spawn(command, dir, collection_duration(1)).unwrap());
        backend.active = true;
        let deadline = Instant::now() + Duration::from_secs(5);
        while !path.join("ready").exists() {
            assert!(Instant::now() < deadline, "fixture did not start");
            thread::sleep(POLL_DELAY);
        }
        path
    }

    fn poll_until_done(backend: &mut UprofBackend) -> Result<Option<PmuSample>> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match backend.poll_sample()? {
                Some(sample) => return Ok(Some(sample)),
                None if !backend.is_running() => return Ok(None),
                None => {
                    assert!(Instant::now() < deadline, "timed out waiting for fixture");
                    thread::sleep(POLL_DELAY);
                }
            }
        }
    }

    #[test]
    fn poll_success_reaps_child_and_removes_reports() {
        let mut backend = backend(PathBuf::from("unused-fixture"), 1);
        let dir = attach_fixture(&mut backend, "success");
        // Non-blocking poll returns Ok(None) while the fixture is still sleeping.
        assert!(backend.poll_sample().unwrap().is_none());
        assert!(backend.is_running());
        let sample = poll_until_done(&mut backend).unwrap().unwrap();
        assert_eq!(sample.interval_sec, 1);
        assert!(sample
            .raw_csv_core()
            .unwrap()
            .contains("0,101,201,301,401,1"));
        assert!(sample.raw_csv_l3().unwrap().contains("7,51,2,300,10"));
        assert!(backend.is_running());
        assert!(backend.run.is_none());
        assert!(!dir.exists());
        backend.stop().unwrap();
        assert!(!backend.is_running());
    }

    #[cfg(windows)]
    fn retained_handle(backend: &UprofBackend) -> std::os::windows::io::OwnedHandle {
        use std::os::windows::io::AsHandle;
        backend
            .run
            .as_ref()
            .unwrap()
            .child
            .as_handle()
            .try_clone_to_owned()
            .unwrap()
    }

    #[cfg(windows)]
    fn assert_process_signaled(handle: &std::os::windows::io::OwnedHandle, expected: bool) {
        use std::os::windows::io::{AsRawHandle, RawHandle};
        // SAFETY: ABI of the kernel32 wait API for a borrowed process handle.
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn WaitForSingleObject(handle: RawHandle, timeout: u32) -> u32;
        }
        // SAFETY: The separately owned process handle remains valid throughout
        // this non-blocking wait; it refers to the same process even after exit.
        let status = unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) };
        assert_eq!(status, if expected { 0 } else { 258 });
    }

    #[cfg(windows)]
    #[test]
    fn pause_drop_and_timeout_terminate_exact_owned_child() {
        for mode in ["pause", "drop", "timeout"] {
            let mut backend = backend(PathBuf::from("unused-fixture"), 1);
            let dir = attach_fixture(&mut backend, "hold");
            let handle = retained_handle(&backend);
            assert_process_signaled(&handle, false);
            match mode {
                "pause" => {
                    backend.pause().unwrap();
                    assert!(!backend.is_running());
                    assert!(backend.poll_sample().unwrap().is_none());
                }
                "timeout" => {
                    backend.run.as_mut().unwrap().deadline = Instant::now();
                    assert!(backend
                        .poll_sample()
                        .unwrap_err()
                        .to_string()
                        .contains("timed out"));
                    assert!(!backend.is_running());
                }
                "drop" => {}
                _ => unreachable!(),
            }
            drop(backend);
            assert_process_signaled(&handle, true);
            assert!(!dir.exists());
        }
    }

    #[cfg(windows)]
    #[test]
    fn invalid_report_error_reaps_exact_owned_child() {
        let mut backend = backend(PathBuf::from("unused-fixture"), 1);
        let dir = attach_fixture(&mut backend, "invalid");
        let handle = retained_handle(&backend);
        assert_process_signaled(&handle, false);
        assert!(poll_until_done(&mut backend).is_err());
        assert!(!backend.is_running());
        assert_process_signaled(&handle, true);
        assert!(!dir.exists());
    }

    #[test]
    fn uprof_config_omits_0x430443_for_zen2_family_plans() {
        let plan = pack_core_pmcs_for_family(
            &[MetricPack::DcDemand, MetricPack::CrossCcxLocks],
            Some(AMD_FAMILY_ZEN2),
        )
        .unwrap();
        let cfg = configs(&plan).unwrap();
        assert!(cfg.core.contains("0x430325"));
        assert!(!cfg.core.contains("0x430443"));
        assert!(!cfg.core_counters.contains("dc_cross_ccx"));
        assert!(cfg.core_counters.contains("locks_serial"));
    }

    #[test]
    fn top_cli_args_use_live_core_ccx_aggregation_and_lifecycle_pid() {
        let args = top_cli_args_with_ms(192, 3, Some(4242)).unwrap();
        let expected: Vec<OsString> = [
            "top",
            "--config",
            "core=./core.ini,l3=./l3.ini",
            "-A",
            "core,ccx",
            "-I",
            "192",
            "-O",
            ".",
            "-t",
            "16",
            "--cli-launch-pid",
            "4242",
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        assert_eq!(args, expected);
        let slow = top_cli_args_with_ms(500, 3, None).unwrap();
        assert!(!slow.contains(&OsString::from("-t")));
        assert!(!slow.contains(&OsString::from("--cli-launch-pid")));
    }

    #[test]
    fn live_top_tailing_parses_incremental_rows_and_tracks_exact_elapsed_ms() {
        let dir = RunDirectory::create().unwrap();
        let top_dir = dir.0.join("AMDuProfPcm-Top_fixture");
        fs::create_dir(&top_dir).unwrap();
        let csv_path = top_dir.join("report-top.csv");

        // Include core per-CCX aggregate columns (ignored) alongside per-CPU and L3 CCX columns.
        let header = "Relative Time(ms),\
            core ccx_7 inst,\
            core core_0 inst,core core_0 aperf,core core_0 mperf,core core_0 branches,core core_0 branch_miss,\
            core core_1 inst,core core_1 aperf,core core_1 mperf,core core_1 branches,core core_1 branch_miss,\
            core core_3 inst,core core_3 aperf,core core_3 mperf,core core_3 branches,core core_3 branch_miss,\
            l3 ccx_7 l3_access,l3 ccx_7 l3_miss,l3 ccx_7 l3_lat,l3 ccx_7 l3_mtype,\
            l3 ccx_9 l3_access,l3 ccx_9 l3_miss,l3 ccx_9 l3_lat,l3 ccx_9 l3_mtype\n";
        let row0 = "0,999,100.000,200.000,300.000,400.000,1.000,101.000,201.000,301.000,401.000,2.000,102.000,202.000,302.000,402.000,3.000,50.000,2.000,300.000,10.000,60.000,3.000,320.000,10.000\n";
        let row1 = "224,999,110.000,210.000,310.000,410.000,4.000,111.000,211.000,311.000,411.000,5.000,112.000,212.000,312.000,412.000,6.000,70.000,4.000,350.000,10.000,80.000,5.000,360.000,10.000\n";
        let row2_part1 = "450,999,120.000,220.000,320.000,420.000,7.000,";
        let row2_part2 = "121.000,221.000,321.000,421.000,8.000,122.000,222.000,322.000,422.000,9.000,90.000,6.000,400.000,10.000,100.000,7.000,410.000,10.000\n";
        let dup_flush = "450,999,120.000,220.000,320.000,420.000,7.000,121.000,221.000,321.000,421.000,8.000,122.000,222.000,322.000,422.000,9.000,90.000,6.000,400.000,10.000,100.000,7.000,410.000,10.000\n";

        fs::write(&csv_path, format!("{header}{row0}")).unwrap();
        assert_eq!(find_top_report_csv(&dir.0).unwrap(), Some(csv_path.clone()));

        let opts = options(1);
        let cfg = fixture_config();
        let mut state = LiveTopState::new(None);
        let ctx = LiveTopContext {
            options: &opts,
            config: &cfg,
            interval_sec: 1,
            clock_origin: Instant::now(),
            epoch_ms: 10_000,
        };
        let mut last_end = None;

        // Row 0 establishes time origin and is never emitted as a full interval.
        let first = drain_live_top_csv(&csv_path, &mut state, &ctx, &mut last_end).unwrap();
        assert!(first.is_empty());
        assert_eq!(state.last_rel_ms, Some(0));

        // Append row 1 + incomplete partial row 2; only row 1 should emit.
        let mut file = fs::OpenOptions::new().append(true).open(&csv_path).unwrap();
        std::io::Write::write_all(&mut file, format!("{row1}{row2_part1}").as_bytes()).unwrap();
        drop(file);

        let second = drain_live_top_csv(&csv_path, &mut state, &ctx, &mut last_end).unwrap();
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].interval_ms, Some(224));
        let parsed_core = parse_report_core_csv(second[0].raw_csv_core().unwrap(), &opts).unwrap();
        assert_eq!(parsed_core.total.counters.inst, 110.0 + 111.0 + 112.0);
        let parsed_l3 =
            parse_report_l3_csv(second[0].raw_csv_l3().unwrap(), parsed_core.total.eff_ghz)
                .unwrap();
        assert_eq!(parsed_l3.total.l3_access, 150.0);

        // Complete row 2 and append a duplicate zero-delta flush row; only row 2 emits.
        let mut file = fs::OpenOptions::new().append(true).open(&csv_path).unwrap();
        std::io::Write::write_all(&mut file, format!("{row2_part2}{dup_flush}").as_bytes())
            .unwrap();
        drop(file);

        let third = drain_live_top_csv(&csv_path, &mut state, &ctx, &mut last_end).unwrap();
        assert_eq!(third.len(), 1);
        assert_eq!(third[0].interval_ms, Some(226));
        assert!(
            third[0].timestamp_ms - 226 >= second[0].timestamp_ms,
            "consecutive live samples must never overlap"
        );
    }

    #[test]
    fn live_top_header_rejects_missing_cpu_or_l3_coverage() {
        let opts = options(1);
        let cfg = fixture_config();
        let incomplete = "Relative Time(ms),core core_0 inst,core core_0 aperf,core core_0 mperf,core core_0 branches,core core_0 branch_miss,l3 ccx_7 l3_access,l3 ccx_7 l3_miss,l3 ccx_7 l3_lat,l3 ccx_7 l3_mtype";
        assert!(TopHeaderMapping::parse(incomplete, &opts, &cfg).is_err());
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "live hardware observation; requires AMDuProfPcm and free PMCs"]
    fn live_streaming_streams_continuously_without_multi_tick_stalls() {
        use crate::live::{discover_topology, discover_uprof_pcm};
        use crate::pmu::recommended_sampling_interval_ms;

        let exe = discover_uprof_pcm().expect("AMDuProfPcm installed");
        let topo = discover_topology();
        let ccx = topo.ccx_topology.expect("CCX topology");

        let cases: &[(&str, &[MetricPack])] = &[
            ("1-mux", &[MetricPack::Branches]),
            (
                "3-mux",
                &[
                    MetricPack::DcDemand,
                    MetricPack::DcHwpf,
                    MetricPack::L1L2Ic,
                    MetricPack::L2Hwpf,
                    MetricPack::Branches,
                    MetricPack::ItlbFull,
                    MetricPack::DtlbFull,
                    MetricPack::ExactRetiring,
                ],
            ),
            (
                "4-mux",
                &[
                    MetricPack::DcDemand,
                    MetricPack::DcHwpf,
                    MetricPack::L1L2Dc,
                    MetricPack::L1L2Ic,
                    MetricPack::L2Hwpf,
                    MetricPack::Branches,
                    MetricPack::ItlbFull,
                    MetricPack::DtlbFull,
                    MetricPack::CrossCcxLocks,
                    MetricPack::OpCacheDecode,
                    MetricPack::StlfSplits,
                    MetricPack::ExactRetiring,
                ],
            ),
        ];

        for &(label, packs) in cases {
            let plan = pack_core_pmcs_for_family(packs, topo.cpu_family).unwrap();
            let interval_ms = recommended_sampling_interval_ms(plan.mux_groups);
            let opts = CsvSampleOptions {
                affinity_mask: None,
                base_mhz: 3800.0,
                interval_sec: interval_ms as f64 / 1000.0,
                topology: ccx.clone(),
            };
            let mut backend =
                UprofBackend::new(exe.clone(), &plan, opts, (interval_ms / 1000).max(1))
                    .unwrap()
                    .with_live_interval_ms(interval_ms)
                    .unwrap()
                    .with_live_streaming();
            backend.start().unwrap();
            let start = Instant::now();
            let mut arrivals = Vec::new();
            let mut dts = Vec::new();
            while arrivals.len() < 10 && start.elapsed() < Duration::from_secs(6) {
                if let Some(sample) = backend.poll_sample().unwrap() {
                    arrivals.push(start.elapsed().as_millis());
                    dts.push(sample.effective_interval_ms());
                } else {
                    thread::sleep(Duration::from_millis(10));
                }
            }
            backend.stop().unwrap();
            let wall_gaps: Vec<u128> = arrivals.windows(2).map(|w| w[1] - w[0]).collect();
            let max_gap = wall_gaps.iter().copied().max().unwrap_or(0);
            eprintln!(
                "{label} (mux={} req={interval_ms}ms): samples={} max_gap={}ms dts={dts:?} wall_gaps={wall_gaps:?}",
                plan.mux_groups,
                arrivals.len(),
                max_gap
            );
            assert!(
                arrivals.len() >= 10,
                "{label}: expected >= 10 continuous live samples, got {}",
                arrivals.len()
            );
            assert!(
                max_gap < 700,
                "{label}: unexpected multi-tick stall gap of {max_gap} ms"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn pcm_child_flags_include_below_normal_priority() {
        assert_eq!(
            PCM_CHILD_CREATION_FLAGS,
            CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS
        );
    }

    #[test]
    fn live_top_reuses_open_report_handle_and_allows_cleanup() {
        use std::io::Write as _;

        let mut dir = RunDirectory::create().unwrap();
        let path = dir.0.join("report-top.csv");
        let plan = pack_core_pmcs(&[MetricPack::Branches]).unwrap();
        let config = configs(&plan).unwrap();
        let opts = CsvSampleOptions {
            affinity_mask: None,
            base_mhz: 3800.0,
            interval_sec: 1.0,
            topology: CcxTopology::from_cpu_ccx_pairs(&[(0, 0)]),
        };
        let header = "Relative Time(ms),core core_0 inst,core core_0 aperf,core core_0 mperf,core core_0 branches,core core_0 branch_miss,l3 ccx_0 l3_access,l3 ccx_0 l3_miss,l3 ccx_0 l3_lat,l3 ccx_0 l3_mtype\n";
        let row0 = "0,1000,1000,1000,100,5,10,1,40,1\n";
        let row1 = "1000,2000,2000,2000,200,10,20,2,80,2\n";
        fs::write(&path, format!("{header}{row0}")).unwrap();

        let mut top = LiveTopState::new(None);
        let ctx = LiveTopContext {
            options: &opts,
            config: &config,
            interval_sec: 1,
            clock_origin: Instant::now(),
            epoch_ms: 1_000_000,
        };
        let mut last_end = None;
        let first = drain_live_top_csv(&path, &mut top, &ctx, &mut last_end).unwrap();
        assert!(first.is_empty());
        assert!(top.report_file.is_some());

        let mut appender = fs::OpenOptions::new().append(true).open(&path).unwrap();
        appender.write_all(row1.as_bytes()).unwrap();
        appender.flush().unwrap();
        drop(appender);

        let second = drain_live_top_csv(&path, &mut top, &ctx, &mut last_end).unwrap();
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].effective_interval_ms(), 1000);

        // Dropping the retained handle lets RunDirectory remove the directory on Windows.
        top.report_file.take();
        dir.remove().unwrap();
    }
}
