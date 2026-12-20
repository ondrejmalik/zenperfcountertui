//! On-demand 5–10s `AMDuProfCLI` IBS and hardware-stall burst profiler.
//!
//! Strictly serialized with live `AMDuProfPcm` collection through [`PmuCoordinator`]
//! (`AG-08`, `NG-02`): `AMDuProfCLI` never runs concurrently with `AMDuProfPcm`.
//! Every spawned child process and temporary session directory is guarded by RAII
//! `Drop` cleanup (`AG-09`), and all unavailable/unprivileged/target-exit/timeout
//! conditions degrade gracefully with explicit diagnostics (`AG-01`, `AG-10`).

use std::{
    ffi::OsString,
    fmt,
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};

use super::{BurstKind, BurstRequest, BurstResult, BurstRunner};

/// Environment variable override for locating `AMDuProfCLI.exe`.
pub const UPROF_CLI_ENV_VAR: &str = "ZEN2TOP_UPROF_CLI";

/// Minimum on-demand hardware burst duration in seconds (`G-23`).
pub const MIN_BURST_DURATION_SEC: u64 = 5;

/// Maximum on-demand hardware burst duration in seconds (`G-23`).
pub const MAX_BURST_DURATION_SEC: u64 = 10;

/// Default on-demand hardware burst duration in seconds.
pub const DEFAULT_BURST_DURATION_SEC: u64 = 5;

/// Maximum hot functions retained in a parsed burst report (bounded memory).
pub const MAX_HOT_FUNCTIONS: usize = 64;

/// Default timeout in seconds for `AMDuProfCLI report` translation and CSV generation.
///
/// Sized for large multi-GB targets (100+ loaded modules) while keeping `Esc` cancellation
/// polled every 25ms.
pub const DEFAULT_REPORT_TIMEOUT_SEC: u64 = 90;

const POLL_DELAY: Duration = Duration::from_millis(25);
const STOP_GRACE: Duration = Duration::from_secs(2);
const DEFAULT_COLLECT_GRACE: Duration = Duration::from_secs(15);
const DEFAULT_REPORT_TIMEOUT: Duration = Duration::from_secs(DEFAULT_REPORT_TIMEOUT_SEC);
const LOG_LIMIT: u64 = 64 * 1024;
const REPORT_CSV_LIMIT: u64 = 16 * 1024 * 1024;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
#[cfg(windows)]
const COLLECT_CHILD_CREATION_FLAGS: u32 = CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS;
#[cfg(windows)]
const REPORT_CHILD_CREATION_FLAGS: u32 = CREATE_NO_WINDOW;

static NEXT_BURST_DIR: AtomicU64 = AtomicU64::new(0);

/// Clamps any requested burst duration strictly to the 5–10 second on-demand range.
pub fn clamp_burst_duration(duration_sec: u64) -> u64 {
    duration_sec.clamp(MIN_BURST_DURATION_SEC, MAX_BURST_DURATION_SEC)
}

/// Lifecycle phase of an on-demand hardware burst.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BurstPhase {
    PausingPcm,
    Collecting,
    Reporting,
    ResumingPcm,
}

impl BurstPhase {
    pub const fn label(self) -> &'static str {
        match self {
            Self::PausingPcm => "pausing PCM",
            Self::Collecting => "collecting",
            Self::Reporting => "reporting",
            Self::ResumingPcm => "resuming PCM",
        }
    }
}

/// Non-blocking progress update emitted while an on-demand burst is executing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BurstProgress {
    pub kind: BurstKind,
    pub phase: BurstPhase,
    pub duration_sec: u64,
    pub elapsed_sec: u64,
    pub remaining_sec: u64,
    pub pid: Option<u32>,
}

/// Explicit degradation reason when a hardware burst cannot complete normally (`AG-01`, `AG-10`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BurstDegradationReason {
    BinaryNotFound(String),
    InsufficientPrivileges(String),
    PmcContention(String),
    TargetExited(String),
    TimedOut(String),
    Cancelled,
    UnsupportedOrFailed(String),
}

impl fmt::Display for BurstDegradationReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BinaryNotFound(msg) => write!(f, "AMDuProfCLI unavailable: {msg}"),
            Self::InsufficientPrivileges(msg) => {
                write!(f, "AMDuProfCLI requires elevated privileges: {msg}")
            }
            Self::PmcContention(msg) => write!(f, "PMC hardware busy during burst: {msg}"),
            Self::TargetExited(msg) => write!(f, "Target process unavailable during burst: {msg}"),
            Self::TimedOut(msg) => write!(f, "AMDuProfCLI burst timed out: {msg}"),
            Self::Cancelled => write!(f, "Hardware burst cancelled by user"),
            Self::UnsupportedOrFailed(msg) => write!(f, "AMDuProfCLI burst failed: {msg}"),
        }
    }
}

/// Typed error returned by [`UprofBurstRunner`] so callers can inspect degradation reasons.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BurstError {
    pub reason: BurstDegradationReason,
}

impl BurstError {
    pub fn new(reason: BurstDegradationReason) -> Self {
        Self { reason }
    }
}

impl fmt::Display for BurstError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.reason)
    }
}

impl std::error::Error for BurstError {}

/// Extracts a structured [`BurstDegradationReason`] from an `anyhow::Error` chain if present.
pub fn extract_burst_degradation(err: &anyhow::Error) -> Option<BurstDegradationReason> {
    err.chain()
        .find_map(|cause| cause.downcast_ref::<BurstError>())
        .map(|burst| burst.reason.clone())
}

/// Structured IBS and hardware-stall metrics attributed to a function or aggregate burst.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct IbsStallMetrics {
    /// Primary sample count (e.g. `IBS_ALL_OPS`, `IBS_OP`, `CYCLES_NOT_IN_HALT`, or primary event).
    pub samples: u64,
    /// Percentage share of total burst samples (`0.0..=100.0`).
    pub sample_pct: f64,
    /// L1/data-cache miss sample or event count (`IBS_DC_MISS` / `L1_DC_MISSES`).
    pub dc_misses: Option<u64>,
    /// Local/remote DRAM refill count (`IBS_NB_LOCAL_DRAM` + `IBS_NB_REMOTE_DRAM` / demand DRAM).
    pub dram_fills: Option<u64>,
    /// L3 / local-cache refill count (`IBS_NB_LOCAL_L3` / demand L3).
    pub l3_fills: Option<u64>,
    /// Branch misprediction count (`IBS_MISP_BR` / `RETIRED_BR_INST_MISP`).
    pub branch_mispredicts: Option<u64>,
    /// Branch misprediction ratio/percentage if reported.
    pub branch_mispredict_pct: Option<f64>,
    /// Mean data-cache miss load latency in cycles (`AVE_DC_MISS_LAT` or `IBS_DC_MISS_LAT / dc_misses`).
    pub avg_load_latency_cyc: Option<f64>,
    /// Cumulative data-cache miss load latency in cycles (`IBS_DC_MISS_LAT`).
    pub total_load_latency_cyc: Option<u64>,
    /// L2 dTLB miss / page-walk count (`IBS_DTLB_L1M_L2M` / `L2_DTLB_MISSES`).
    pub dtlb_l2_misses: Option<u64>,
    /// L2 iTLB miss / page-walk count (`IBS_ITLB_L1M_L2M` / `L2_ITLB_MISSES`).
    pub itlb_l2_misses: Option<u64>,
    /// Mean IBS op tag-to-retire latency in cycles (`AVE_TAG_TO_RET`).
    pub avg_tag_to_ret_cyc: Option<f64>,
}

/// Single hot function parsed from an `AMDuProfCLI` IBS/stall report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IbsHotFunction {
    pub function: String,
    pub module: String,
    pub metrics: IbsStallMetrics,
}

/// Complete structured result of an on-demand `AMDuProfCLI` hardware burst.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IbsBurstReport {
    pub kind: BurstKind,
    pub pid: Option<u32>,
    pub requested_duration_sec: u64,
    pub clamped_duration_sec: u64,
    pub elapsed_sec: f64,
    pub total_samples: u64,
    pub hot_functions: Vec<IbsHotFunction>,
    pub aggregate: IbsStallMetrics,
    pub warnings: Vec<String>,
}

impl IbsBurstReport {
    /// Summarizes this structured report into a [`BurstResult`] compatible with [`BurstRunner`].
    pub fn to_burst_result(&self) -> BurstResult {
        let summary = if let Some(top) = self.hot_functions.first() {
            let mut detail = format!(
                "{} ({}s): {} samples, top={} ({:.1}%",
                self.kind.short_label(),
                self.clamped_duration_sec,
                self.total_samples,
                top.function,
                top.metrics.sample_pct,
            );
            if let Some(lat) = top.metrics.avg_load_latency_cyc {
                detail.push_str(&format!(", {lat:.0} cyc ld-lat"));
            } else if let Some(dram) = top.metrics.dram_fills {
                detail.push_str(&format!(", {dram} DRAM"));
            } else if let Some(br) = top.metrics.branch_mispredicts {
                detail.push_str(&format!(", {br} br-misp"));
            } else if let Some(tlb) = top.metrics.dtlb_l2_misses.or(top.metrics.itlb_l2_misses) {
                detail.push_str(&format!(", {tlb} L2-TLB"));
            }
            detail.push(')');
            detail
        } else {
            format!(
                "{} ({}s): 0 samples collected",
                self.kind.short_label(),
                self.clamped_duration_sec
            )
        };
        BurstResult {
            kind: self.kind,
            sample_count: self.total_samples,
            summary,
        }
    }
}

/// RAII temporary working directory for a single `AMDuProfCLI` burst.
///
/// Created atomically with unique naming and always removed on drop, error, or cancel (`AG-09`).
#[derive(Debug)]
pub struct BurstTempDir {
    path: PathBuf,
    removed: bool,
}

impl BurstTempDir {
    /// Allocates a fresh unique directory under the system temp root.
    pub fn create() -> Result<Self> {
        let root = std::path::absolute(std::env::temp_dir())
            .context("resolve burst temporary directory root")?;
        Self::create_in(&root)
    }

    /// Allocates a fresh unique directory under `root`.
    pub fn create_in(root: &Path) -> Result<Self> {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .context("system clock before Unix epoch")?
            .as_nanos();
        for _ in 0..64 {
            let seq = NEXT_BURST_DIR.fetch_add(1, Ordering::Relaxed);
            let name = format!("zen2top-burst-{}-{nonce}-{seq}", std::process::id());
            let path = root.join(name);
            match fs::create_dir(&path) {
                Ok(()) => {
                    return Ok(Self {
                        path,
                        removed: false,
                    })
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error).context("create burst temporary directory"),
            }
        }
        bail!("could not reserve unique burst temporary directory")
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Explicitly removes the directory and all collected raw/report artifacts.
    pub fn remove(&mut self) -> Result<()> {
        if self.removed {
            return Ok(());
        }
        match fs::remove_dir_all(&self.path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("remove burst temporary directory {}", self.path.display())
                })
            }
        }
        self.removed = true;
        Ok(())
    }
}

impl Drop for BurstTempDir {
    fn drop(&mut self) {
        let _ = self.remove();
    }
}

/// RAII child process guard that kills and reaps the owned `AMDuProfCLI` process on drop.
struct ManagedChild {
    child: Child,
    log_path: PathBuf,
    exited: bool,
}

impl ManagedChild {
    fn spawn(
        executable: &Path,
        args: &[OsString],
        work_dir: &Path,
        log_name: &str,
        below_normal_priority: bool,
    ) -> Result<Self> {
        let log_path = work_dir.join(log_name);
        let log = File::create(&log_path)
            .with_context(|| format!("create burst log {}", log_path.display()))?;
        let mut command = Command::new(executable);
        command
            .args(args)
            .current_dir(work_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::from(
                log.try_clone().context("clone burst log handle")?,
            ))
            .stderr(Stdio::from(log));
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            let flags = if below_normal_priority {
                COLLECT_CHILD_CREATION_FLAGS
            } else {
                REPORT_CHILD_CREATION_FLAGS
            };
            command.creation_flags(flags);
        }
        #[cfg(not(windows))]
        let _ = below_normal_priority;
        let child = command
            .spawn()
            .map_err(|error| classify_spawn_error(executable, error))?;
        Ok(Self {
            child,
            log_path,
            exited: false,
        })
    }

    fn wait_polled(
        &mut self,
        deadline: Instant,
        timeout_hint_sec: u64,
        phase_label: &str,
        cancel: Option<&AtomicBool>,
        mut on_tick: impl FnMut(),
    ) -> Result<ExitStatus> {
        loop {
            if let Some(status) = self.child.try_wait().context("poll AMDuProfCLI child")? {
                self.exited = true;
                return Ok(status);
            }
            if cancel.is_some_and(|flag| flag.load(Ordering::Acquire)) {
                let _ = self.terminate();
                return Err(BurstError::new(BurstDegradationReason::Cancelled).into());
            }
            if Instant::now() >= deadline {
                let _ = self.terminate();
                return Err(BurstError::new(BurstDegradationReason::TimedOut(format!(
                    "AMDuProfCLI {phase_label} exceeded {timeout_hint_sec}s deadline"
                )))
                .into());
            }
            on_tick();
            thread::sleep(POLL_DELAY);
        }
    }

    fn terminate(&mut self) -> Result<()> {
        if self.exited {
            return Ok(());
        }
        if self
            .child
            .try_wait()
            .context("check AMDuProfCLI child before termination")?
            .is_some()
        {
            self.exited = true;
            return Ok(());
        }
        if let Err(error) = self.child.kill() {
            if self
                .child
                .try_wait()
                .context("check AMDuProfCLI child after kill error")?
                .is_none()
            {
                return Err(error).context("terminate owned AMDuProfCLI child");
            }
        }
        let deadline = Instant::now() + STOP_GRACE;
        loop {
            if self
                .child
                .try_wait()
                .context("reap owned AMDuProfCLI child")?
                .is_some()
            {
                self.exited = true;
                return Ok(());
            }
            ensure!(
                Instant::now() < deadline,
                "timed out waiting for AMDuProfCLI child termination"
            );
            thread::sleep(POLL_DELAY);
        }
    }

    fn read_log(&self) -> String {
        let Ok(mut file) = File::open(&self.log_path) else {
            return String::new();
        };
        let Ok(meta) = file.metadata() else {
            return String::new();
        };
        let _ = file.seek(SeekFrom::Start(meta.len().saturating_sub(LOG_LIMIT)));
        let mut bytes = Vec::new();
        let _ = file.take(LOG_LIMIT).read_to_end(&mut bytes);
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

impl Drop for ManagedChild {
    fn drop(&mut self) {
        let _ = self.terminate();
    }
}

/// Builds the exact `AMDuProfCLI collect` argument list for a burst request.
///
/// Enforces 5–10s duration clamping and maps each [`BurstKind`] onto verified Zen 2
/// predefined profiles without spawning PowerShell (`AG-08`).
pub fn build_collect_args(req: &BurstRequest, session_dir: &Path, log_dir: &Path) -> Vec<OsString> {
    let clamped = clamp_burst_duration(req.duration_sec);
    let mut args: Vec<OsString> = vec!["collect".into()];
    match req.kind {
        BurstKind::IbsOp => {
            args.push("--config".into());
            args.push("ibs".into());
        }
        BurstKind::DramL3 => {
            args.push("--config".into());
            args.push("data_access".into());
        }
        BurstKind::BranchMiss => {
            args.push("--config".into());
            args.push("branch".into());
        }
        BurstKind::TlbWalk => {
            args.push("--config".into());
            args.push("data_access".into());
            args.push("--config".into());
            args.push("inst_access".into());
        }
    }
    args.push("-d".into());
    args.push(clamped.to_string().into());
    args.push("-o".into());
    args.push(session_dir.as_os_str().to_os_string());
    args.push("--log-path".into());
    args.push(log_dir.as_os_str().to_os_string());
    if let Some(pid) = req.pid {
        args.push("-p".into());
        args.push(pid.to_string().into());
    } else {
        args.push("-a".into());
    }
    args
}

/// Builds the exact `AMDuProfCLI report` argument list producing a bounded CSV report.
pub fn build_report_args(
    session_dir: &Path,
    report_csv: &Path,
    log_dir: &Path,
    pid: Option<u32>,
    cutoff: usize,
) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec![
        "report".into(),
        "-i".into(),
        session_dir.as_os_str().to_os_string(),
        "--view".into(),
        "all".into(),
        "--show-sample-count".into(),
        "--agg-interval".into(),
        "high".into(),
        "--cutoff".into(),
        cutoff.max(1).to_string().into(),
        "--report-output".into(),
        report_csv.as_os_str().to_os_string(),
        "--log-path".into(),
        log_dir.as_os_str().to_os_string(),
    ];
    if let Some(pid) = pid {
        args.push("-p".into());
        args.push(pid.to_string().into());
    }
    args
}

/// On-demand `AMDuProfCLI` burst runner designed to execute strictly inside
/// [`crate::pmu::PmuCoordinator::run_coordinated_burst`].
pub struct UprofBurstRunner {
    executable: PathBuf,
    collect_grace: Duration,
    report_timeout: Duration,
    cancel: Option<Arc<AtomicBool>>,
    progress: Option<Box<dyn FnMut(BurstProgress) + Send>>,
    last_report: Option<IbsBurstReport>,
    temp_root: Option<PathBuf>,
}

impl fmt::Debug for UprofBurstRunner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UprofBurstRunner")
            .field("executable", &self.executable)
            .field("collect_grace", &self.collect_grace)
            .field("report_timeout", &self.report_timeout)
            .field("has_report", &self.last_report.is_some())
            .finish()
    }
}

impl UprofBurstRunner {
    pub fn new(executable: PathBuf) -> Self {
        Self {
            executable,
            collect_grace: DEFAULT_COLLECT_GRACE,
            report_timeout: DEFAULT_REPORT_TIMEOUT,
            cancel: None,
            progress: None,
            last_report: None,
            temp_root: None,
        }
    }

    pub fn with_timeouts(mut self, collect_grace: Duration, report_timeout: Duration) -> Self {
        self.collect_grace = collect_grace;
        self.report_timeout = report_timeout;
        self
    }

    pub fn with_cancel(mut self, cancel: Arc<AtomicBool>) -> Self {
        self.cancel = Some(cancel);
        self
    }

    pub fn with_progress(mut self, callback: impl FnMut(BurstProgress) + Send + 'static) -> Self {
        self.progress = Some(Box::new(callback));
        self
    }

    /// Overrides the parent directory for RAII temporary burst directories (useful for tests).
    pub fn with_temp_root(mut self, root: PathBuf) -> Self {
        self.temp_root = Some(root);
        self
    }

    pub fn executable(&self) -> &Path {
        &self.executable
    }

    pub fn last_report(&self) -> Option<&IbsBurstReport> {
        self.last_report.as_ref()
    }

    pub fn take_last_report(&mut self) -> Option<IbsBurstReport> {
        self.last_report.take()
    }

    fn emit_progress(&mut self, progress: BurstProgress) {
        if let Some(cb) = self.progress.as_mut() {
            cb(progress);
        }
    }

    fn execute_burst(&mut self, req: &BurstRequest) -> Result<IbsBurstReport> {
        let clamped_sec = clamp_burst_duration(req.duration_sec);
        if self
            .cancel
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Acquire))
        {
            return Err(BurstError::new(BurstDegradationReason::Cancelled).into());
        }

        // Allocate RAII temp directory before spawning any child so drop order always
        // terminates/reaps children BEFORE removing the directory on Windows.
        let mut temp_dir = match &self.temp_root {
            Some(root) => BurstTempDir::create_in(root)?,
            None => BurstTempDir::create()?,
        };
        let session_dir = temp_dir.path().join("session");
        let report_csv = temp_dir.path().join("report.csv");
        let started = Instant::now();

        // Phase 1: AMDuProfCLI collect
        let collect_args = build_collect_args(req, &session_dir, temp_dir.path());
        self.emit_progress(BurstProgress {
            kind: req.kind,
            phase: BurstPhase::Collecting,
            duration_sec: clamped_sec,
            elapsed_sec: 0,
            remaining_sec: clamped_sec,
            pid: req.pid,
        });

        let collect_timeout = Duration::from_secs(clamped_sec) + self.collect_grace;
        let collect_deadline = started + collect_timeout;
        let collect_status = {
            let mut child = ManagedChild::spawn(
                &self.executable,
                &collect_args,
                temp_dir.path(),
                "collect.log",
                true,
            )?;
            let mut last_remaining = clamped_sec;
            let cancel_ref = self.cancel.as_deref();
            let progress_cb = &mut self.progress;
            let status = child.wait_polled(
                collect_deadline,
                collect_timeout.as_secs().max(1),
                "collect",
                cancel_ref,
                || {
                    let elapsed = started.elapsed().as_secs();
                    let remaining = clamped_sec.saturating_sub(elapsed);
                    if remaining != last_remaining {
                        last_remaining = remaining;
                        if let Some(cb) = progress_cb.as_mut() {
                            cb(BurstProgress {
                                kind: req.kind,
                                phase: BurstPhase::Collecting,
                                duration_sec: clamped_sec,
                                elapsed_sec: elapsed,
                                remaining_sec: remaining,
                                pid: req.pid,
                            });
                        }
                    }
                },
            )?;
            let log = child.read_log();
            (status, log)
        };
        let (status, collect_log) = collect_status;
        if !status.success() {
            return Err(classify_cli_failure("collect", status, &collect_log));
        }

        let resolved_session =
            resolve_session_dir(&session_dir, temp_dir.path()).ok_or_else(|| {
                BurstError::new(BurstDegradationReason::UnsupportedOrFailed(
                    "AMDuProfCLI collect completed without producing a session directory".into(),
                ))
            })?;

        // Phase 2: AMDuProfCLI report (offline translation + CSV export at normal priority
        // so a busy target game does not starve DuckDB/symbol resolution).
        let report_started = Instant::now();
        self.emit_progress(BurstProgress {
            kind: req.kind,
            phase: BurstPhase::Reporting,
            duration_sec: clamped_sec,
            elapsed_sec: 0,
            remaining_sec: 0,
            pid: req.pid,
        });
        let report_args = build_report_args(
            &resolved_session,
            &report_csv,
            temp_dir.path(),
            req.pid,
            MAX_HOT_FUNCTIONS,
        );
        let report_deadline = report_started + self.report_timeout;
        let (report_status, report_log) = {
            let mut child = ManagedChild::spawn(
                &self.executable,
                &report_args,
                temp_dir.path(),
                "report.log",
                false,
            )?;
            let mut last_report_elapsed = 0u64;
            let cancel_ref = self.cancel.as_deref();
            let progress_cb = &mut self.progress;
            let status = child.wait_polled(
                report_deadline,
                self.report_timeout.as_secs().max(1),
                "report",
                cancel_ref,
                || {
                    let report_elapsed = report_started.elapsed().as_secs();
                    if report_elapsed != last_report_elapsed {
                        last_report_elapsed = report_elapsed;
                        if let Some(cb) = progress_cb.as_mut() {
                            cb(BurstProgress {
                                kind: req.kind,
                                phase: BurstPhase::Reporting,
                                duration_sec: clamped_sec,
                                elapsed_sec: report_elapsed,
                                remaining_sec: 0,
                                pid: req.pid,
                            });
                        }
                    }
                },
            )?;
            let log = child.read_log();
            (status, log)
        };
        if !report_status.success() {
            return Err(classify_cli_failure("report", report_status, &report_log));
        }

        let csv_path = resolve_report_csv(&report_csv, &resolved_session, temp_dir.path())
            .ok_or_else(|| {
                BurstError::new(BurstDegradationReason::UnsupportedOrFailed(
                    "AMDuProfCLI report completed without writing a CSV report".into(),
                ))
            })?;

        let csv_text = read_bounded_text(&csv_path, REPORT_CSV_LIMIT)?;
        let elapsed_sec = started.elapsed().as_secs_f64();
        let report = parse_uprof_cli_report(
            &csv_text,
            req.kind,
            req.pid,
            req.duration_sec,
            clamped_sec,
            elapsed_sec,
        )?;

        // Explicitly remove temp directory before returning; Drop guarantees cleanup on any error.
        let _ = temp_dir.remove();
        Ok(report)
    }
}

impl BurstRunner for UprofBurstRunner {
    fn run_burst(&mut self, req: &BurstRequest) -> Result<BurstResult> {
        self.last_report = None;
        let report = self.execute_burst(req)?;
        let summary = report.to_burst_result();
        self.last_report = Some(report);
        Ok(summary)
    }
}

fn classify_spawn_error(executable: &Path, error: io::Error) -> anyhow::Error {
    match (error.kind(), error.raw_os_error()) {
        (io::ErrorKind::NotFound, _) => {
            BurstError::new(BurstDegradationReason::BinaryNotFound(format!(
                "{} not found (install AMD uProf or set {UPROF_CLI_ENV_VAR})",
                executable.display()
            )))
            .into()
        }
        (io::ErrorKind::PermissionDenied, _) | (_, Some(740)) => {
            BurstError::new(BurstDegradationReason::InsufficientPrivileges(format!(
                "cannot execute {} ({error})",
                executable.display()
            )))
            .into()
        }
        _ => BurstError::new(BurstDegradationReason::UnsupportedOrFailed(format!(
            "cannot launch {}: {error}",
            executable.display()
        )))
        .into(),
    }
}

/// Classifies non-zero `AMDuProfCLI` exit diagnostics into an explicit degradation reason.
pub fn classify_cli_failure(phase: &str, status: ExitStatus, log: &str) -> anyhow::Error {
    let lower = log.to_ascii_lowercase();
    let snippet = first_meaningful_line(log)
        .unwrap_or_else(|| format!("AMDuProfCLI {phase} exited with {status}"));

    if lower.contains("access is denied")
        || lower.contains("access denied")
        || lower.contains("permission denied")
        || lower.contains("administrator privileges")
        || lower.contains("elevated privileges")
        || lower.contains("insufficient privileges")
        || status.code() == Some(5)
    {
        return BurstError::new(BurstDegradationReason::InsufficientPrivileges(snippet)).into();
    }

    if lower.contains("already in use")
        || lower.contains("resource busy")
        || lower.contains("pmc busy")
        || lower.contains("pmu busy")
        || lower.contains("another instance")
        || lower.contains("another profiler")
        || lower.contains("profiler is busy")
    {
        return BurstError::new(BurstDegradationReason::PmcContention(snippet)).into();
    }

    if lower.contains("process not found")
        || lower.contains("invalid pid")
        || lower.contains("no such process")
        || lower.contains("process has exited")
        || lower.contains("failed to attach")
        || lower.contains("target process terminated")
        || lower.contains("process does not exist")
        || lower.contains("could not profile the given process")
        || lower.contains("not alive")
    {
        return BurstError::new(BurstDegradationReason::TargetExited(snippet)).into();
    }

    BurstError::new(BurstDegradationReason::UnsupportedOrFailed(format!(
        "{phase} ({status}): {snippet}"
    )))
    .into()
}

fn first_meaningful_line(log: &str) -> Option<String> {
    let mut fallback = None;
    for raw in log.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.contains("error") || lower.contains("failed") || lower.contains("denied") {
            return Some(trimmed.chars().take(240).collect());
        }
        if fallback.is_none() {
            fallback = Some(trimmed.chars().take(240).collect());
        }
    }
    fallback
}

fn resolve_session_dir(expected: &Path, temp_root: &Path) -> Option<PathBuf> {
    if expected.is_dir() {
        // If `expected` contains a nested `AMDuProf-*` subdir with no direct raw files, descend.
        if let Ok(entries) = fs::read_dir(expected) {
            let mut subdirs = Vec::new();
            let mut has_files = false;
            for entry in entries.flatten() {
                if let Ok(ft) = entry.file_type() {
                    if ft.is_file() {
                        has_files = true;
                    } else if ft.is_dir() {
                        subdirs.push(entry.path());
                    }
                }
            }
            if !has_files && subdirs.len() == 1 {
                return subdirs.into_iter().next();
            }
        }
        return Some(expected.to_path_buf());
    }
    let Ok(entries) = fs::read_dir(temp_root) else {
        return None;
    };
    entries
        .flatten()
        .find(|entry| entry.file_type().is_ok_and(|ft| ft.is_dir()))
        .map(|entry| entry.path())
}

fn resolve_report_csv(expected: &Path, session_dir: &Path, temp_root: &Path) -> Option<PathBuf> {
    if expected.is_file() {
        return Some(expected.to_path_buf());
    }
    for dir in [session_dir, temp_root] {
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file()
                    && path
                        .extension()
                        .and_then(|ext| ext.to_str())
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("csv"))
                {
                    return Some(path);
                }
            }
        }
    }
    None
}

fn read_bounded_text(path: &Path, limit: u64) -> Result<String> {
    let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= limit,
        "burst report {} exceeds {} byte limit",
        path.display(),
        limit
    );
    let mut text = String::new();
    file.take(limit + 1).read_to_string(&mut text)?;
    ensure!(
        text.len() as u64 <= limit,
        "burst report {} exceeded byte limit while reading",
        path.display()
    );
    Ok(text)
}

#[derive(Debug, Default)]
struct ReportColumnMap {
    function: usize,
    module: Option<usize>,
    primary_samples: Option<usize>,
    primary_pct: Option<usize>,
    dc_misses: Option<usize>,
    dram_local: Option<usize>,
    dram_remote: Option<usize>,
    l3_fills: Option<usize>,
    branch_mispredicts: Option<usize>,
    branch_mispredict_pct: Option<usize>,
    avg_load_lat: Option<usize>,
    total_load_lat: Option<usize>,
    dtlb_l2: Option<usize>,
    itlb_l2: Option<usize>,
    avg_tag_to_ret: Option<usize>,
}

/// Parses an `AMDuProfCLI report` CSV output into structured IBS/stall hot functions.
///
/// Handles both multi-section uProf reports (containing `HOTTEST FUNCTIONS`, `HOTTEST MODULES`,
/// etc.) and flat function CSV tables, RFC-4180 quoted C++ template symbols, and all Zen 2
/// IBS/PMC column variants. Never fabricates data when 0 samples are present (`AG-01`).
pub fn parse_uprof_cli_report(
    csv: &str,
    kind: BurstKind,
    pid: Option<u32>,
    requested_duration_sec: u64,
    clamped_duration_sec: u64,
    elapsed_sec: f64,
) -> Result<IbsBurstReport> {
    let mut col_map: Option<ReportColumnMap> = None;
    let mut in_functions_section = false;
    let mut saw_any_section_header = false;
    let mut hot_functions = Vec::new();
    let mut warnings = Vec::new();

    for raw_line in csv.lines() {
        let line = raw_line.trim().trim_start_matches('\u{feff}');
        if line.is_empty() {
            if col_map.is_some() && !hot_functions.is_empty() {
                // Blank line ends the active function table section.
                col_map = None;
                in_functions_section = false;
            }
            continue;
        }

        let fields = split_csv_row(line);
        if fields.is_empty() {
            continue;
        }

        // Detect section banners like "HOTTEST FUNCTIONS", "HOTTEST MODULES", "PROCESS SUMMARY".
        if fields.len() == 1 || (fields.len() >= 2 && fields[1..].iter().all(|f| f.is_empty())) {
            let banner = fields[0].trim().to_ascii_uppercase();
            if is_function_section_banner(&banner) {
                saw_any_section_header = true;
                in_functions_section = true;
                col_map = None;
                continue;
            }
            if is_other_section_banner(&banner) {
                saw_any_section_header = true;
                in_functions_section = false;
                col_map = None;
                continue;
            }
        }

        if col_map.is_none() {
            // Accept a Function header row either inside HOTTEST FUNCTIONS or in a flat CSV
            // that has not entered another unrelated section.
            if (in_functions_section || !saw_any_section_header)
                && looks_like_function_header(&fields)
            {
                col_map = parse_column_map(&fields, kind);
                continue;
            }
            continue;
        }

        let Some(map) = col_map.as_ref() else {
            continue;
        };

        // Guard against a second header row or a summary divider row inside the table.
        let func_name = fields
            .get(map.function)
            .map(|s| s.trim())
            .unwrap_or_default();
        if func_name.is_empty()
            || func_name.eq_ignore_ascii_case("function")
            || func_name.eq_ignore_ascii_case("total")
            || is_other_section_banner(&func_name.to_ascii_uppercase())
        {
            if is_other_section_banner(&func_name.to_ascii_uppercase()) {
                col_map = None;
                in_functions_section = false;
            }
            continue;
        }

        let explicit_module = map
            .module
            .and_then(|idx| fields.get(idx))
            .map(|s| basename_of_module(s.trim()))
            .filter(|s| !s.is_empty());

        // AMDuProfCLI 6.0 `HOTTEST FUNCTIONS` omits a separate `Module` column and encodes
        // `module!symbol` directly inside `FUNCTION`. Split cleanly when no Module column exists.
        let (resolved_function, module) = match explicit_module {
            Some(m) => (func_name.to_owned(), m),
            None => match func_name.split_once('!') {
                Some((mod_part, sym_part))
                    if !mod_part.trim().is_empty() && !sym_part.trim().is_empty() =>
                {
                    (
                        sym_part.trim().to_owned(),
                        basename_of_module(mod_part.trim()),
                    )
                }
                _ => (func_name.to_owned(), "<unknown>".to_string()),
            },
        };

        let dc_misses = map.dc_misses.and_then(|i| parse_u64_field(fields.get(i)));
        let dram_local = map.dram_local.and_then(|i| parse_u64_field(fields.get(i)));
        let dram_remote = map.dram_remote.and_then(|i| parse_u64_field(fields.get(i)));
        let dram_fills = match (dram_local, dram_remote) {
            (Some(a), Some(b)) => Some(a.saturating_add(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        let l3_fills = map.l3_fills.and_then(|i| parse_u64_field(fields.get(i)));
        let branch_mispredicts = map
            .branch_mispredicts
            .and_then(|i| parse_u64_field(fields.get(i)));
        let branch_mispredict_pct = map
            .branch_mispredict_pct
            .and_then(|i| parse_f64_field(fields.get(i)))
            .filter(|v| v.is_finite() && *v >= 0.0);
        let total_load_latency_cyc = map
            .total_load_lat
            .and_then(|i| parse_u64_field(fields.get(i)));
        let avg_load_latency_cyc = map
            .avg_load_lat
            .and_then(|i| parse_f64_field(fields.get(i)))
            .filter(|v| v.is_finite() && *v >= 0.0)
            .or_else(|| {
                let total = total_load_latency_cyc?;
                let misses = dc_misses.filter(|&m| m > 0)?;
                Some(total as f64 / misses as f64)
            });
        let dtlb_l2_misses = map.dtlb_l2.and_then(|i| parse_u64_field(fields.get(i)));
        let itlb_l2_misses = map.itlb_l2.and_then(|i| parse_u64_field(fields.get(i)));
        let avg_tag_to_ret_cyc = map
            .avg_tag_to_ret
            .and_then(|i| parse_f64_field(fields.get(i)))
            .filter(|v| v.is_finite() && *v >= 0.0);

        let primary_samples = map
            .primary_samples
            .and_then(|i| parse_u64_field(fields.get(i)))
            .or(dc_misses)
            .or(dram_fills)
            .or(branch_mispredicts)
            .or(dtlb_l2_misses)
            .or(itlb_l2_misses)
            .unwrap_or(0);

        let sample_pct = map
            .primary_pct
            .and_then(|i| parse_f64_field(fields.get(i)))
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(0.0);

        // Skip zero-sample noise rows that carry no stall evidence.
        if primary_samples == 0
            && dc_misses.unwrap_or(0) == 0
            && dram_fills.unwrap_or(0) == 0
            && branch_mispredicts.unwrap_or(0) == 0
            && dtlb_l2_misses.unwrap_or(0) == 0
            && itlb_l2_misses.unwrap_or(0) == 0
        {
            continue;
        }

        hot_functions.push(IbsHotFunction {
            function: resolved_function,
            module,
            metrics: IbsStallMetrics {
                samples: primary_samples,
                sample_pct,
                dc_misses,
                dram_fills,
                l3_fills,
                branch_mispredicts,
                branch_mispredict_pct,
                avg_load_latency_cyc,
                total_load_latency_cyc,
                dtlb_l2_misses,
                itlb_l2_misses,
                avg_tag_to_ret_cyc,
            },
        });
    }

    let total_samples: u64 = hot_functions
        .iter()
        .map(|f| f.metrics.samples)
        .fold(0u64, u64::saturating_add);

    // Derive missing sample_pct strictly from real sample counts (never divide by zero).
    if total_samples > 0 {
        for entry in &mut hot_functions {
            if entry.metrics.sample_pct <= 0.0 && entry.metrics.samples > 0 {
                entry.metrics.sample_pct =
                    (entry.metrics.samples as f64 / total_samples as f64 * 100.0).clamp(0.0, 100.0);
            }
        }
    }

    // Aggregate across all parsed functions before bounding to MAX_HOT_FUNCTIONS.
    let aggregate = aggregate_stall_metrics(&hot_functions, total_samples);

    // Sort descending by sample count, then load latency, then function name for determinism.
    hot_functions.sort_by(|a, b| {
        b.metrics
            .samples
            .cmp(&a.metrics.samples)
            .then_with(|| {
                b.metrics
                    .avg_load_latency_cyc
                    .unwrap_or(0.0)
                    .total_cmp(&a.metrics.avg_load_latency_cyc.unwrap_or(0.0))
            })
            .then_with(|| a.function.cmp(&b.function))
    });
    hot_functions.truncate(MAX_HOT_FUNCTIONS);

    if total_samples == 0 {
        warnings.push(
            "AMDuProfCLI burst collected 0 samples (workload may have been idle or target exited)."
                .to_owned(),
        );
    }

    Ok(IbsBurstReport {
        kind,
        pid,
        requested_duration_sec,
        clamped_duration_sec,
        elapsed_sec,
        total_samples,
        hot_functions,
        aggregate,
        warnings,
    })
}

fn aggregate_stall_metrics(rows: &[IbsHotFunction], total_samples: u64) -> IbsStallMetrics {
    let mut agg = IbsStallMetrics {
        samples: total_samples,
        sample_pct: if total_samples > 0 { 100.0 } else { 0.0 },
        ..Default::default()
    };
    let mut weighted_lat_sum = 0.0;
    let mut weighted_lat_weight = 0u64;
    let mut weighted_tag_sum = 0.0;
    let mut weighted_tag_weight = 0u64;

    for row in rows {
        let m = &row.metrics;
        if let Some(v) = m.dc_misses {
            agg.dc_misses = Some(agg.dc_misses.unwrap_or(0).saturating_add(v));
        }
        if let Some(v) = m.dram_fills {
            agg.dram_fills = Some(agg.dram_fills.unwrap_or(0).saturating_add(v));
        }
        if let Some(v) = m.l3_fills {
            agg.l3_fills = Some(agg.l3_fills.unwrap_or(0).saturating_add(v));
        }
        if let Some(v) = m.branch_mispredicts {
            agg.branch_mispredicts = Some(agg.branch_mispredicts.unwrap_or(0).saturating_add(v));
        }
        if let Some(v) = m.total_load_latency_cyc {
            agg.total_load_latency_cyc =
                Some(agg.total_load_latency_cyc.unwrap_or(0).saturating_add(v));
        }
        if let Some(v) = m.dtlb_l2_misses {
            agg.dtlb_l2_misses = Some(agg.dtlb_l2_misses.unwrap_or(0).saturating_add(v));
        }
        if let Some(v) = m.itlb_l2_misses {
            agg.itlb_l2_misses = Some(agg.itlb_l2_misses.unwrap_or(0).saturating_add(v));
        }
        if let Some(lat) = m.avg_load_latency_cyc {
            let weight = m.dc_misses.unwrap_or(m.samples).max(1);
            weighted_lat_sum += lat * weight as f64;
            weighted_lat_weight = weighted_lat_weight.saturating_add(weight);
        }
        if let Some(tag) = m.avg_tag_to_ret_cyc {
            let weight = m.samples.max(1);
            weighted_tag_sum += tag * weight as f64;
            weighted_tag_weight = weighted_tag_weight.saturating_add(weight);
        }
    }

    if let (Some(total_lat), Some(dc)) = (agg.total_load_latency_cyc, agg.dc_misses) {
        if dc > 0 {
            agg.avg_load_latency_cyc = Some(total_lat as f64 / dc as f64);
        }
    }
    if agg.avg_load_latency_cyc.is_none() && weighted_lat_weight > 0 {
        agg.avg_load_latency_cyc = Some(weighted_lat_sum / weighted_lat_weight as f64);
    }
    if weighted_tag_weight > 0 {
        agg.avg_tag_to_ret_cyc = Some(weighted_tag_sum / weighted_tag_weight as f64);
    }
    agg
}

fn is_function_section_banner(upper: &str) -> bool {
    upper.contains("HOTTEST FUNCTIONS")
        || upper == "FUNCTION SUMMARY"
        || upper == "FUNCTIONS"
        || upper.starts_with("TOP FUNCTIONS")
}

fn is_other_section_banner(upper: &str) -> bool {
    upper.contains("HOTTEST MODULES")
        || upper.contains("HOTTEST PROCESSES")
        || upper.contains("HOTTEST THREADS")
        || upper.starts_with("MODULE SUMMARY")
        || upper.starts_with("PROCESS SUMMARY")
        || upper.starts_with("THREAD SUMMARY")
        || upper.starts_with("CALLGRAPH")
        || upper.starts_with("CALL STACK")
        || upper.starts_with("CACHELINE")
}

fn looks_like_function_header(fields: &[String]) -> bool {
    fields.len() >= 2
        && fields.iter().any(|field| {
            let norm = normalize_header(field);
            norm == "function" || norm == "function name" || norm == "symbol"
        })
}

fn parse_column_map(fields: &[String], kind: BurstKind) -> Option<ReportColumnMap> {
    let function = fields.iter().position(|field| {
        let norm = normalize_header(field);
        norm == "function" || norm == "function name" || norm == "symbol"
    })?;
    let mut map = ReportColumnMap {
        function,
        ..Default::default()
    };

    let mut primary_rank = 0u8;
    let mut pct_rank = 0u8;

    for (idx, raw) in fields.iter().enumerate() {
        if idx == function {
            continue;
        }
        let norm = normalize_header(raw);
        let is_pct = raw.contains('%') || norm.contains("percent") || norm.ends_with(" pct");

        if map.module.is_none() && (norm == "module" || norm == "module name" || norm == "binary") {
            map.module = Some(idx);
            continue;
        }

        // Load latency columns
        if norm.contains("ave_dc_miss_lat")
            || norm.contains("avg_dc_miss_lat")
            || norm.contains("dc_miss_lat_avg")
        {
            map.avg_load_lat = Some(idx);
            continue;
        }
        if norm.contains("ibs_dc_miss_lat") || norm == "dc_miss_lat" {
            map.total_load_lat = Some(idx);
            continue;
        }
        if norm.contains("ave_tag_to_ret") || norm.contains("avg_tag_to_ret") {
            map.avg_tag_to_ret = Some(idx);
            continue;
        }

        // Branch misprediction columns
        if norm.contains("misp_ratio")
            || norm.contains("retired_br_inst_misp") && is_pct
            || norm.contains("branch_mispredict_pct")
        {
            map.branch_mispredict_pct = Some(idx);
            continue;
        }
        if !is_pct
            && (norm.contains("ibs_misp_br")
                || norm.contains("retired_br_inst_misp")
                || norm.contains("branch_misp"))
        {
            map.branch_mispredicts = Some(idx);
            if matches!(kind, BurstKind::BranchMiss) && primary_rank < 3 {
                map.primary_samples = Some(idx);
                primary_rank = 3;
            }
            continue;
        }

        // DRAM & L3 refill columns
        if !is_pct
            && (norm.contains("ibs_nb_local_dram")
                || norm.contains("refills_local_dram")
                || norm.contains("dram_miss")
                || norm.contains("local_dram"))
        {
            map.dram_local = Some(idx);
            if matches!(kind, BurstKind::DramL3) && primary_rank < 3 {
                map.primary_samples = Some(idx);
                primary_rank = 3;
            }
            continue;
        }
        if !is_pct && (norm.contains("ibs_nb_remote_dram") || norm.contains("remote_dram")) {
            map.dram_remote = Some(idx);
            continue;
        }
        if !is_pct
            && (norm.contains("ibs_nb_local_l3")
                || norm.contains("refills_local_cache")
                || norm.contains("l3_fills"))
        {
            map.l3_fills = Some(idx);
            continue;
        }

        // DC miss columns
        if !is_pct
            && (norm.contains("ibs_dc_miss") || norm.contains("l1_dc_misses") || norm == "dc_miss")
            && !norm.contains("rate")
            && !norm.contains("ratio")
        {
            map.dc_misses = Some(idx);
            if matches!(kind, BurstKind::DramL3) && primary_rank < 2 {
                map.primary_samples = Some(idx);
                primary_rank = 2;
            }
            continue;
        }

        // L2 dTLB / iTLB columns
        if !is_pct
            && (norm.contains("ibs_dtlb_l1m_l2m") || norm.contains("l2_dtlb_misses"))
            && !norm.contains("rate")
        {
            map.dtlb_l2 = Some(idx);
            if matches!(kind, BurstKind::TlbWalk) && primary_rank < 3 {
                map.primary_samples = Some(idx);
                primary_rank = 3;
            }
            continue;
        }
        if !is_pct
            && (norm.contains("ibs_itlb_l1m_l2m") || norm.contains("l2_itlb_misses"))
            && !norm.contains("rate")
        {
            map.itlb_l2 = Some(idx);
            if matches!(kind, BurstKind::TlbWalk) && primary_rank < 2 {
                map.primary_samples = Some(idx);
                primary_rank = 2;
            }
            continue;
        }

        // Primary sample count & share columns
        let candidate_rank = if norm.contains("ibs_all_ops") || norm.contains("ibs_op") {
            if matches!(kind, BurstKind::IbsOp) {
                4
            } else {
                2
            }
        } else if norm.contains("cycles_not_in_halt") || norm.contains("cpu_time") {
            2
        } else if norm == "samples" || norm == "sample count" || norm.contains("retired_inst") {
            1
        } else {
            0
        };
        if candidate_rank > 0 {
            if is_pct {
                if candidate_rank > pct_rank {
                    map.primary_pct = Some(idx);
                    pct_rank = candidate_rank;
                }
            } else if candidate_rank > primary_rank {
                map.primary_samples = Some(idx);
                primary_rank = candidate_rank;
            }
        }
    }

    Some(map)
}

fn normalize_header(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.trim().chars() {
        let lower = ch.to_ascii_lowercase();
        if matches!(lower, '(' | ')') {
            out.push(' ');
        } else {
            out.push(lower);
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn basename_of_module(raw: &str) -> String {
    raw.rsplit(['\\', '/'])
        .next()
        .unwrap_or(raw)
        .trim()
        .to_owned()
}

fn parse_u64_field(field: Option<&String>) -> Option<u64> {
    let raw = field?.trim();
    if raw.is_empty() || raw == "-" || raw.eq_ignore_ascii_case("n/a") {
        return None;
    }
    let cleaned: String = raw
        .chars()
        .filter(|&ch| ch != ',' && !ch.is_ascii_whitespace())
        .collect();
    if let Ok(val) = cleaned.parse::<u64>() {
        return Some(val);
    }
    let float_val = cleaned.parse::<f64>().ok()?;
    if float_val.is_finite() && float_val >= 0.0 && float_val <= u64::MAX as f64 {
        Some(float_val.round() as u64)
    } else {
        None
    }
}

fn parse_f64_field(field: Option<&String>) -> Option<f64> {
    let raw = field?.trim().trim_end_matches('%').trim();
    if raw.is_empty() || raw == "-" || raw.eq_ignore_ascii_case("n/a") {
        return None;
    }
    let cleaned: String = raw
        .chars()
        .filter(|&ch| ch != ',' && !ch.is_ascii_whitespace())
        .collect();
    cleaned.parse::<f64>().ok().filter(|v| v.is_finite())
}

/// Splits a single RFC-4180 CSV line while preserving commas inside quoted C++ function names.
pub(crate) fn split_csv_row(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut current = String::new();
    let mut chars = line.chars().peekable();
    let mut in_quotes = false;

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    current.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                current.push(ch);
            }
        } else if ch == '"' && current.trim().is_empty() {
            current.clear();
            in_quotes = true;
        } else if ch == ',' {
            fields.push(current.trim().to_owned());
            current.clear();
        } else {
            current.push(ch);
        }
    }
    fields.push(current.trim().to_owned());
    fields
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn burst_child_sleep_fixture() {
        if std::env::var_os("ZEN2TOP_BURST_CHILD_HOLD").is_none() {
            return;
        }
        let cwd = std::env::current_dir().unwrap();
        let _ = fs::write(cwd.join("child_ready"), "ok");
        thread::sleep(Duration::from_secs(30));
    }

    #[test]
    fn managed_child_drop_terminates_and_reaps_native_child_before_temp_dir_cleanup() {
        let dir = BurstTempDir::create().unwrap();
        let dir_path = dir.path().to_path_buf();
        {
            let log_path = dir.path().join("child.log");
            let log = File::create(&log_path).unwrap();
            let mut cmd = Command::new(std::env::current_exe().unwrap());
            cmd.args([
                "--exact",
                "pmu::uprof_burst::tests::burst_child_sleep_fixture",
                "--nocapture",
            ])
            .env("ZEN2TOP_BURST_CHILD_HOLD", "1")
            .current_dir(dir.path())
            .stdin(Stdio::null())
            .stdout(Stdio::from(log.try_clone().unwrap()))
            .stderr(Stdio::from(log));
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(COLLECT_CHILD_CREATION_FLAGS);
            }
            let child = ManagedChild {
                child: cmd.spawn().unwrap(),
                log_path,
                exited: false,
            };
            let deadline = Instant::now() + Duration::from_secs(5);
            while !dir_path.join("child_ready").exists() {
                assert!(Instant::now() < deadline, "fixture child did not start");
                thread::sleep(POLL_DELAY);
            }
            drop(child);
        }
        drop(dir);
        assert!(
            !dir_path.exists(),
            "RAII temp dir should be completely removed once ManagedChild is reaped"
        );
    }
}
