//! PMU backend abstractions, coordinated burst execution, and PMC contention handling.

pub mod contention;
pub mod uprof;
pub mod uprof_burst;

use crate::core::csv_parser::{CsvSampleOptions, ParsedCoreCsv, ParsedL3Csv};
use serde::{Deserialize, Serialize};
use std::panic::{catch_unwind, AssertUnwindSafe};

/// Practical sampling periods offered by the CLI and interactive settings.
pub const SAMPLING_INTERVALS_MS: &[u64] = &[
    125, 128, 144, 150, 160, 192, 200, 240, 250, 256, 300, 400, 500, 750, 1000,
];

/// Backend periods, including historical options retained for existing API callers and fixtures.
pub(crate) const SUPPORTED_SAMPLING_INTERVALS_MS: &[u64] = &[
    10, 16, 20, 25, 30, 40, 50, 60, 80, 100, 120, 125, 128, 144, 150, 160, 192, 200, 240, 250, 256,
    300, 400, 500, 750, 1000, 2000, 5000,
];

/// Whether the backend accepts this interval for the actual number of core event groups.
/// A non-multiplexed plan has one group. For user-facing choices, filter
/// `SAMPLING_INTERVALS_MS` with this helper.
pub fn sampling_interval_compatible(ms: u64, core_groups: u8) -> bool {
    core_groups > 0
        && SUPPORTED_SAMPLING_INTERVALS_MS.contains(&ms)
        && uprof::preferred_mux_interval(ms, u64::from(core_groups)).is_ok()
}

/// Default sampling period for a selected plan, using its actual core event group count.
/// Empirically verified on Ryzen 5 3600X with uProf 6.0 using drift-free 16 ms / 5 ms mux slices:
/// One through five groups: 125, 128, 144, 128 and 160 ms respectively.
/// Six groups: 150 ms, five full rotations with 5 ms slices.
pub fn recommended_sampling_interval_ms(core_groups: u8) -> u64 {
    match core_groups {
        1 => 125,
        2 => 128,
        3 => 144,
        4 => 128,
        5 => 160,
        6 => 150,
        _ => 500,
    }
}

/// User-facing PMU choice: a supported period, at least the tested recommendation,
/// with a compatible counter rotation. Slower periods are not guaranteed on every driver.
pub fn sampling_interval_available(ms: u64, core_groups: u8) -> bool {
    SAMPLING_INTERVALS_MS.contains(&ms)
        && ms >= recommended_sampling_interval_ms(core_groups)
        && sampling_interval_compatible(ms, core_groups)
}

#[cfg(test)]
mod sampling_tests {
    use super::*;

    #[test]
    fn practical_choices_respect_whole_core_group_rotations() {
        assert_eq!(
            SAMPLING_INTERVALS_MS,
            &[125, 128, 144, 150, 160, 192, 200, 240, 250, 256, 300, 400, 500, 750, 1000]
        );
        for (groups, expected) in [
            (1, SAMPLING_INTERVALS_MS),
            (
                2,
                &[
                    128, 144, 150, 160, 192, 200, 240, 250, 256, 300, 400, 500, 750, 1000,
                ][..],
            ),
            (3, &[144, 150, 192, 240, 300, 500, 750, 1000][..]),
            (
                4,
                &[128, 144, 160, 192, 200, 240, 256, 300, 400, 500, 750, 1000][..],
            ),
            (
                5,
                &[125, 150, 160, 200, 240, 250, 300, 400, 500, 750, 1000][..],
            ),
            (6, &[144, 150, 192, 240, 300, 500, 750, 1000][..]),
        ] {
            let compatible: Vec<_> = SAMPLING_INTERVALS_MS
                .iter()
                .copied()
                .filter(|&ms| sampling_interval_compatible(ms, groups))
                .collect();
            assert_eq!(compatible.as_slice(), expected);
            let recommended = recommended_sampling_interval_ms(groups);
            assert!(compatible.contains(&recommended));
            assert_eq!(
                SAMPLING_INTERVALS_MS
                    .iter()
                    .copied()
                    .find(|&ms| sampling_interval_available(ms, groups)),
                Some(recommended)
            );
        }
        assert!(sampling_interval_compatible(10, 1));
        assert!(sampling_interval_compatible(5000, 4));
        assert!(!sampling_interval_compatible(11, 1));
        assert!(!sampling_interval_compatible(500, 0));
    }
}

/// One raw PMU telemetry sample emitted by a `PmuBackend`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PmuSample {
    pub timestamp_ms: u64,
    raw_csv_core: Option<String>,
    raw_csv_l3: Option<String>,
    pub interval_sec: u64,
    /// Exact millisecond interval when sub-second polling (e.g. 500 ms) is used.
    #[serde(default)]
    pub interval_ms: Option<u64>,
    #[serde(skip)]
    validated: Option<ValidatedPmu>,
}

#[derive(Debug, Clone)]
struct ValidatedPmu {
    options: CsvSampleOptions,
    core: ParsedCoreCsv,
    l3: ParsedL3Csv,
}

// A validated cache is an implementation detail, not part of the sample's
// identity or serialized representation.
impl PartialEq for PmuSample {
    fn eq(&self, other: &Self) -> bool {
        self.timestamp_ms == other.timestamp_ms
            && self.raw_csv_core == other.raw_csv_core
            && self.raw_csv_l3 == other.raw_csv_l3
            && self.interval_sec == other.interval_sec
            && self.interval_ms == other.interval_ms
    }
}
impl Eq for PmuSample {}

impl PmuSample {
    pub fn new(
        timestamp_ms: u64,
        raw_csv_core: Option<String>,
        raw_csv_l3: Option<String>,
        interval_sec: u64,
        interval_ms: Option<u64>,
    ) -> Self {
        Self {
            timestamp_ms,
            raw_csv_core,
            raw_csv_l3,
            interval_sec,
            interval_ms,
            validated: None,
        }
    }

    pub fn raw_csv_core(&self) -> Option<&str> {
        self.raw_csv_core.as_deref()
    }
    pub fn raw_csv_l3(&self) -> Option<&str> {
        self.raw_csv_l3.as_deref()
    }
    pub fn with_interval_ms(mut self, ms: u64) -> Self {
        self.interval_ms = Some(ms);
        self.validated = None;
        self
    }

    // Only the acquisition module can associate validated data with the raw
    // immutable CSV. Consumers must match all derivation inputs before reuse.
    fn with_validated(
        mut self,
        options: CsvSampleOptions,
        core: ParsedCoreCsv,
        l3: ParsedL3Csv,
    ) -> Self {
        self.validated = Some(ValidatedPmu { options, core, l3 });
        self
    }

    pub fn take_validated(
        &mut self,
        options: &CsvSampleOptions,
    ) -> Option<(ParsedCoreCsv, ParsedL3Csv)> {
        let cached = self.validated.take()?;
        let old = &cached.options;
        if old.affinity_mask == options.affinity_mask
            && old.base_mhz == options.base_mhz
            && old.interval_sec == options.interval_sec
            && old.topology == options.topology
            && options.interval_sec == self.effective_interval_sec()
        {
            Some((cached.core, cached.l3))
        } else {
            None
        }
    }

    pub fn validated_l3_lat_ns(&self) -> Option<f64> {
        let row = &self.validated.as_ref()?.l3.total;
        (row.lat_ns_valid && row.lat_ns.is_finite() && row.lat_ns >= 0.0).then_some(row.lat_ns)
    }

    pub fn effective_interval_ms(&self) -> u64 {
        self.interval_ms
            .filter(|&ms| ms > 0)
            .unwrap_or_else(|| self.interval_sec.saturating_mul(1000))
    }

    pub fn effective_interval_sec(&self) -> f64 {
        self.effective_interval_ms() as f64 / 1000.0
    }
}

#[cfg(test)]
mod validated_sample_tests {
    use super::*;
    use crate::core::csv_parser::{parse_report_core_csv, parse_report_l3_csv, CcxTopology};

    #[test]
    fn validated_sample_reuse_requires_exact_derivation_context() {
        let opts = CsvSampleOptions {
            topology: CcxTopology::from_cpu_ccx_pairs(&[(0, 0)]),
            interval_sec: 0.125,
            ..Default::default()
        };
        let core_csv = "cpu,inst,aperf,mperf\n0,100,200,300\n";
        let l3_csv = "ccx,l3_access,l3_miss\n0,100,10\n";
        let core = parse_report_core_csv(core_csv, &opts).unwrap();
        let l3 = parse_report_l3_csv(l3_csv, core.total.eff_ghz).unwrap();
        let raw = PmuSample::new(
            125,
            Some(core_csv.into()),
            Some(l3_csv.into()),
            1,
            Some(125),
        );
        let cached = raw
            .clone()
            .with_validated(opts.clone(), core.clone(), l3.clone());
        assert_eq!(raw, cached);
        assert_eq!(
            serde_json::to_string(&raw).unwrap(),
            serde_json::to_string(&cached).unwrap()
        );
        let mut roundtrip: PmuSample =
            serde_json::from_str(&serde_json::to_string(&cached).unwrap()).unwrap();
        assert!(roundtrip.take_validated(&opts).is_none());
        let mut exact = cached.clone();
        assert_eq!(exact.take_validated(&opts), Some((core, l3)));
        assert!(exact.take_validated(&opts).is_none());
        for changed in [
            CsvSampleOptions {
                affinity_mask: Some(1),
                ..opts.clone()
            },
            CsvSampleOptions {
                base_mhz: 3900.0,
                ..opts.clone()
            },
            CsvSampleOptions {
                interval_sec: 0.25,
                ..opts.clone()
            },
            CsvSampleOptions {
                topology: CcxTopology::from_cpu_ccx_pairs(&[(0, 1)]),
                ..opts.clone()
            },
        ] {
            assert!(cached.clone().take_validated(&changed).is_none());
        }
        assert!(cached.with_interval_ms(250).take_validated(&opts).is_none());
    }
}

/// Supported short-duration diagnostic burst profiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BurstKind {
    IbsOp,
    DramL3,
    BranchMiss,
    TlbWalk,
}

impl BurstKind {
    pub const ALL: [Self; 4] = [Self::IbsOp, Self::DramL3, Self::BranchMiss, Self::TlbWalk];

    pub const fn label(self) -> &'static str {
        match self {
            Self::IbsOp => "IBS Op / Load Latency",
            Self::DramL3 => "DRAM / L3 Cache Misses",
            Self::BranchMiss => "Branch Mispredicts",
            Self::TlbWalk => "L2 iTLB / dTLB Walks",
        }
    }

    pub const fn short_label(self) -> &'static str {
        match self {
            Self::IbsOp => "IBS Op",
            Self::DramL3 => "DRAM/L3",
            Self::BranchMiss => "Branch",
            Self::TlbWalk => "TLB",
        }
    }

    pub const fn next(self) -> Self {
        match self {
            Self::IbsOp => Self::DramL3,
            Self::DramL3 => Self::BranchMiss,
            Self::BranchMiss => Self::TlbWalk,
            Self::TlbWalk => Self::IbsOp,
        }
    }
}

/// Parameters for a single coordinated diagnostic burst.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BurstRequest {
    pub kind: BurstKind,
    pub pid: Option<u32>,
    pub duration_sec: u64,
}

/// Output summary returned after a coordinated diagnostic burst completes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BurstResult {
    pub kind: BurstKind,
    pub sample_count: u64,
    pub summary: String,
}

/// Hardware/OS PMU streaming backend abstraction (e.g., `AMDuProfPcm`).
pub trait PmuBackend: Send {
    fn start(&mut self) -> anyhow::Result<()>;
    /// Releases owned resources, including those acquired by an unsuccessful start.
    /// Must be safe even when `is_running()` is false.
    fn stop(&mut self) -> anyhow::Result<()>;
    fn pause(&mut self) -> anyhow::Result<()>;
    fn resume(&mut self) -> anyhow::Result<()>;
    fn is_running(&self) -> bool;
    /// Returns the next completed sample, or `None` when collection has ended.
    /// A native backend may wait for a bounded capture to complete; call this
    /// on the telemetry worker, never on the UI event loop. Sample timestamps
    /// describe observed capture windows and need not be contiguous.
    fn poll_sample(&mut self) -> anyhow::Result<Option<PmuSample>>;
}

/// On-demand burst profiling backend abstraction (e.g., `AMDuProfCLI`).
pub trait BurstRunner {
    fn run_burst(&mut self, req: &BurstRequest) -> anyhow::Result<BurstResult>;
}

/// Coordinates exclusive PMC access between a primary `PmuBackend` and a `BurstRunner`.
///
/// Guarantees that continuous PMU sampling and diagnostic bursts never run concurrently.
#[derive(Debug)]
pub struct PmuCoordinator<B: PmuBackend> {
    backend: B,
    burst_active: bool,
    last_resume_error: Option<String>,
    last_stop_error: Option<String>,
}

impl<B: PmuBackend> PmuCoordinator<B> {
    /// Wraps a primary PMU backend with burst coordination.
    pub fn new(backend: B) -> Self {
        Self {
            backend,
            burst_active: false,
            last_resume_error: None,
            last_stop_error: None,
        }
    }

    /// Starts the underlying PMU backend unless a burst is currently active.
    pub fn start(&mut self) -> anyhow::Result<()> {
        if self.burst_active {
            anyhow::bail!("Cannot start primary PMU backend while a diagnostic burst is active.");
        }
        self.last_stop_error = None;
        let mut guard = StopGuard::new(self);
        match guard.coordinator.backend.start() {
            Ok(()) => {
                guard.armed = false;
                Ok(())
            }
            Err(error) => guard.finish(Err(error)),
        }
    }

    /// Starts sampling for the duration of a capture, including error and unwind cleanup.
    pub(crate) fn with_capture<T>(
        &mut self,
        capture: impl FnOnce(&mut Self) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        self.start()?;
        let mut guard = StopGuard::new(self);
        let result = capture(guard.coordinator);
        guard.finish(result)
    }

    /// Stops the underlying PMU backend and checks the observable stop postcondition.
    pub fn stop(&mut self) -> anyhow::Result<()> {
        self.backend.stop()?;
        anyhow::ensure!(
            !self.backend.is_running(),
            "Primary PMU backend is still running after stop."
        );
        Ok(())
    }

    /// Polls the next sample from the underlying PMU backend.
    pub fn poll_sample(&mut self) -> anyhow::Result<Option<PmuSample>> {
        if self.burst_active {
            return Ok(None);
        }
        self.backend.poll_sample()
    }

    /// Returns a shared reference to the underlying PMU backend.
    pub fn backend(&self) -> &B {
        &self.backend
    }

    /// Returns a mutable reference to the underlying PMU backend.
    pub fn backend_mut(&mut self) -> &mut B {
        &mut self.backend
    }

    /// Returns `true` while a coordinated diagnostic burst is in flight.
    pub fn is_burst_active(&self) -> bool {
        self.burst_active
    }

    /// Most recent failed resume, including one attempted during panic unwind.
    pub fn last_resume_error(&self) -> Option<&str> {
        self.last_resume_error.as_deref()
    }

    /// Most recent failed capture cleanup, including during panic unwind.
    /// Cleared when a new start is attempted.
    pub fn last_stop_error(&self) -> Option<&str> {
        self.last_stop_error.as_deref()
    }

    /// Executes a diagnostic burst while ensuring the primary PMU backend is paused.
    ///
    /// An internal RAII `Drop` guard clears `burst_active` and resumes the primary
    /// backend if it was running before the burst, even on error or panic unwind.
    pub fn run_coordinated_burst<R: BurstRunner>(
        &mut self,
        runner: &mut R,
        req: &BurstRequest,
    ) -> anyhow::Result<BurstResult> {
        if self.burst_active {
            anyhow::bail!("Re-entrant diagnostic burst rejected: another burst is already active.");
        }

        self.last_resume_error = None;
        let was_running = self.backend.is_running();
        self.burst_active = true;
        let mut guard = ResumeGuard {
            coordinator: self,
            should_resume: was_running,
        };

        // A backend may change state before returning an error or unwinding.
        // Install the recovery guard before attempting the pause.
        let burst = (|| {
            if was_running {
                guard.coordinator.backend.pause()?;
                anyhow::ensure!(
                    !guard.coordinator.backend.is_running(),
                    "Primary PMU backend is still running after pause."
                );
            }
            runner.run_burst(req)
        })();
        let resume = guard.restore();
        match (burst, resume) {
            (Ok(result), Ok(())) => Ok(result),
            (Err(error), Ok(())) => Err(error),
            (Ok(_), Err(error)) => {
                Err(error.context("Burst completed but primary PMU resume failed"))
            }
            (Err(burst), Err(resume)) => {
                let message = format!(
                    "Pause or burst failed: {burst:#}; primary PMU resume also failed: {resume:#}"
                );
                Err(burst.context(message))
            }
        }
    }
}

struct StopGuard<'a, B: PmuBackend> {
    coordinator: &'a mut PmuCoordinator<B>,
    armed: bool,
}

impl<'a, B: PmuBackend> StopGuard<'a, B> {
    fn new(coordinator: &'a mut PmuCoordinator<B>) -> Self {
        Self {
            coordinator,
            armed: true,
        }
    }

    fn stop(&mut self) -> anyhow::Result<()> {
        if !std::mem::take(&mut self.armed) {
            return Ok(());
        }
        // A cleanup panic must not replace the primary error or abort an ongoing unwind.
        let result =
            catch_unwind(AssertUnwindSafe(|| self.coordinator.stop())).unwrap_or_else(|panic| {
                Err(anyhow::anyhow!(
                    "PMU stop panicked: {}",
                    panic_message(panic.as_ref())
                ))
            });
        if let Err(error) = &result {
            self.coordinator.last_stop_error = Some(format!("{error:#}"));
        }
        result
    }

    fn finish<T>(&mut self, result: anyhow::Result<T>) -> anyhow::Result<T> {
        match (result, self.stop()) {
            (Ok(value), Ok(())) => Ok(value),
            (Err(error), Ok(())) => Err(error),
            (Ok(_), Err(stop)) => Err(stop.context("stop PMU capture")),
            (Err(primary), Err(stop)) => {
                let message = format!(
                    "PMU operation failed: {primary:#}; stop PMU capture also failed: {stop:#}"
                );
                Err(primary.context(message))
            }
        }
    }
}

impl<B: PmuBackend> Drop for StopGuard<'_, B> {
    fn drop(&mut self) {
        // Explicit completion reports cleanup errors; unwind retains them on the coordinator.
        let _ = self.stop();
    }
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> &str {
    payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("non-string panic payload")
}

fn resume_panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    let message = panic_message(payload.as_ref()).to_owned();
    if let Err(disposal_panic) = catch_unwind(AssertUnwindSafe(|| drop(payload))) {
        // A destructor can panic with another instance of the same payload type.
        // Do not run that destructor again while handling cleanup.
        std::mem::forget(disposal_panic);
    }
    message
}

fn resume_step<T>(phase: &str, operation: impl FnOnce() -> anyhow::Result<T>) -> anyhow::Result<T> {
    match catch_unwind(AssertUnwindSafe(operation)) {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) => {
            // Keep ownership outside the formatting catch so a broken Display and
            // a broken destructor cannot unwind through the same catch boundary.
            let detail =
                catch_unwind(AssertUnwindSafe(|| format!("{error:#}"))).unwrap_or_else(|panic| {
                    format!(
                        "backend error formatting panicked: {}",
                        resume_panic_message(panic)
                    )
                });
            let detail = match catch_unwind(AssertUnwindSafe(|| drop(error))) {
                Ok(()) => detail,
                Err(panic) => format!(
                    "{detail}; backend error disposal panicked: {}",
                    resume_panic_message(panic)
                ),
            };
            Err(anyhow::anyhow!("PMU {phase} failed: {detail}"))
        }
        Err(panic) => Err(anyhow::anyhow!(
            "PMU {phase} panicked: {}",
            resume_panic_message(panic)
        )),
    }
}

struct ResumeGuard<'a, B: PmuBackend> {
    coordinator: &'a mut PmuCoordinator<B>,
    should_resume: bool,
}

impl<B: PmuBackend> ResumeGuard<'_, B> {
    fn restore(&mut self) -> anyhow::Result<()> {
        self.coordinator.burst_active = false;
        if !std::mem::take(&mut self.should_resume) {
            return Ok(());
        }

        let result = (|| {
            if resume_step("pre-resume state check", || {
                Ok(self.coordinator.backend.is_running())
            })? {
                return Ok(());
            }

            resume_step("resume call", || self.coordinator.backend.resume())?;
            anyhow::ensure!(
                resume_step("post-resume state check", || {
                    Ok(self.coordinator.backend.is_running())
                })?,
                "PMU post-resume state check failed: primary backend is not running."
            );
            Ok(())
        })();
        if let Err(error) = &result {
            self.coordinator.last_resume_error = Some(format!("{error:#}"));
        }
        result
    }
}

impl<B: PmuBackend> Drop for ResumeGuard<'_, B> {
    fn drop(&mut self) {
        // Backend panics are contained by restore; this final boundary also prevents an
        // unexpected internal cleanup panic from replacing an existing unwind.
        if let Err(panic) = catch_unwind(AssertUnwindSafe(|| self.restore())) {
            self.coordinator.last_resume_error = Some(format!(
                "PMU resume cleanup panicked in Drop: {}",
                resume_panic_message(panic)
            ));
        }
    }
}
