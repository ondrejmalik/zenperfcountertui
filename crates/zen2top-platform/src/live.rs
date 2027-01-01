//! Live Windows telemetry, AMD uProf PMU orchestration, `--calibrate`, and `--unlock-pmc` flows.

use std::{
    collections::{BTreeMap, VecDeque},
    env,
    ffi::OsStr,
    fmt, fs, io,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{bail, ensure, Context, Result};

use crate::{
    allocator::AllocatorObservation,
    calibrate::{run_calibration_with_config, CalibrationConfig, CalibrationReport},
    core::{
        config::{parse_config, to_toml_string, Zen2Config},
        csv_parser::CcxTopology,
        diagnostics::DiagnosticCpu,
    },
    headless::{VaMapBreakdown, Win32EtwSummary},
    headless_host::{outputs_alias, TargetProcess},
    pmu::{
        contention::{
            is_critical_os_process, EvictionDecision, EvictionPromptState, PmcContentionReport,
            PmcOccupantKind,
        },
        PmuBackend, PmuCoordinator, PmuSample, SUPPORTED_SAMPLING_INTERVALS_MS,
    },
};

/// Environment variable override for locating `AMDuProfPcm.exe`.
pub const UPROF_PCM_ENV_VAR: &str = "ZEN2TOP_UPROF_PCM";

/// Environment variable override for locating `AMDuProfCLI.exe`.
pub use crate::pmu::uprof_burst::UPROF_CLI_ENV_VAR;

const MIB: f64 = 1024.0 * 1024.0;
const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
const MB: f64 = 1_000_000.0;

/// Discovered host processor topology mapped onto flat logical CPU IDs.
#[derive(Debug, Clone, Default)]
pub struct DiscoveredTopology {
    pub ccx_topology: Option<CcxTopology>,
    pub smt_pairs: Vec<(usize, usize)>,
    pub logical_cpus: Option<usize>,
    pub cpu_brand: Option<String>,
    /// CPUID display family (e.g. `0x17` for AMD Zen 1/2, `0x19` for Zen 3/4).
    pub cpu_family: Option<u32>,
    pub cpu_to_physical_core: BTreeMap<usize, u32>,
    pub group_cpu_to_logical: BTreeMap<(u16, u8), usize>,
    pub warnings: Vec<String>,
}

/// Discovers real host CPU/CCX topology without fabricating missing cache or core data.
pub fn discover_topology() -> DiscoveredTopology {
    #[cfg(windows)]
    {
        native::discover_windows_topology()
    }
    #[cfg(not(windows))]
    {
        DiscoveredTopology {
            warnings: vec!["Windows topology discovery is unavailable on this platform.".into()],
            ..Default::default()
        }
    }
}

/// A live target process handle retained across the capture window (no PID recycling).
pub struct RetainedTarget {
    pid: u32,
    #[cfg(windows)]
    inner: native::NativeTargetHandles,
}

impl RetainedTarget {
    /// Retains a duplicated handle from an attached [`TargetProcess`].
    pub fn from_attached(target: &TargetProcess) -> Result<Self> {
        #[cfg(windows)]
        {
            Ok(Self {
                pid: target.pid,
                inner: native::NativeTargetHandles::from_attached(target)?,
            })
        }
        #[cfg(not(windows))]
        {
            Ok(Self { pid: target.pid })
        }
    }

    /// Retains a duplicated handle directly from a launched child process.
    pub fn from_child(child: &std::process::Child) -> Result<Self> {
        #[cfg(windows)]
        {
            Ok(Self {
                pid: child.id(),
                inner: native::NativeTargetHandles::from_child(child)?,
            })
        }
        #[cfg(not(windows))]
        {
            Ok(Self { pid: child.id() })
        }
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Returns `true` if the exact retained process object is still running.
    pub fn is_alive(&self) -> Result<bool> {
        #[cfg(windows)]
        {
            self.inner.is_alive()
        }
        #[cfg(not(windows))]
        {
            Ok(true)
        }
    }

    /// Waits up to `duration` for the exact retained process to exit.
    /// Returns `Ok(true)` if the process exited, `Ok(false)` if still running.
    pub fn wait_for_exit(&self, duration: Duration) -> Result<bool> {
        #[cfg(windows)]
        {
            self.inner.wait_for_exit(duration)
        }
        #[cfg(not(windows))]
        {
            thread::sleep(duration);
            Ok(false)
        }
    }

    /// Builds a read-only live allocator inspector tied to this target while it is live.
    #[cfg(windows)]
    pub fn build_allocator_inspector(&self) -> Option<crate::allocator::LiveAllocatorInspector> {
        if self.is_alive().unwrap_or(false) {
            Some(crate::allocator::LiveAllocatorInspector::new(
                self.pid,
                Vec::new(),
            ))
        } else {
            None
        }
    }
}

/// Abstract target liveness monitor for deterministic testing of early-exit flows.
pub trait TargetMonitor {
    fn check_exited(&mut self) -> Result<bool>;
}

impl TargetMonitor for RetainedTarget {
    fn check_exited(&mut self) -> Result<bool> {
        Ok(!self.is_alive()?)
    }
}

#[derive(Debug, Default, Clone)]
struct CpuAccum {
    idle_sum: f64,
    kernel_sum: f64,
    user_sum: f64,
    dpc_sum: f64,
    irq_sum: f64,
    count: u64,
}

#[derive(Debug, Default, Clone)]
struct VaSnapshot {
    va_map: VaMapBreakdown,
    private_rw_reserved_mib: f64,
    private_rw_huge_2mib_mib: f64,
    target_huge_mib: Option<f64>,
    complete: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ProcessCpuEntry {
    pid: u32,
    creation_time_100ns: u64,
    name: String,
    total_cpu_100ns: u64,
}

#[derive(Debug, Default)]
struct NoisyNeighborTracker {
    prev_snapshot: BTreeMap<(u32, u64), u64>,
    prev_at: Option<Instant>,
    window_cpu_100ns: BTreeMap<(u32, u64), (String, u64)>,
    window_elapsed_sec: f64,
    window_intervals: u64,
}

impl NoisyNeighborTracker {
    fn record_baseline(&mut self, samples: &[ProcessCpuEntry], now: Instant) {
        self.prev_snapshot.clear();
        for s in samples {
            if s.pid != 0 && s.pid != 4 {
                self.prev_snapshot
                    .insert((s.pid, s.creation_time_100ns), s.total_cpu_100ns);
            }
        }
        self.prev_at = Some(now);
    }

    fn record_sample(&mut self, samples: &[ProcessCpuEntry], now: Instant, excluded_pids: &[u32]) {
        let Some(prev_at) = self.prev_at else {
            self.record_baseline(samples, now);
            return;
        };
        let mut next_snapshot = BTreeMap::new();
        let elapsed_sec = now
            .checked_duration_since(prev_at)
            .map_or(0.0, |d| d.as_secs_f64());

        for s in samples {
            if s.pid == 0 || s.pid == 4 {
                continue;
            }
            let key = (s.pid, s.creation_time_100ns);
            if elapsed_sec > 0.0
                && !excluded_pids.contains(&s.pid)
                && !s.name.is_empty()
                && !s.name.eq_ignore_ascii_case("System Idle Process")
                && !s.name.eq_ignore_ascii_case("System")
            {
                if let Some(&prev_cpu) = self.prev_snapshot.get(&key) {
                    if let Some(delta) = s.total_cpu_100ns.checked_sub(prev_cpu) {
                        let entry = self
                            .window_cpu_100ns
                            .entry(key)
                            .or_insert_with(|| (s.name.clone(), 0));
                        entry.1 = entry.1.saturating_add(delta);
                    }
                }
            }
            next_snapshot.insert(key, s.total_cpu_100ns);
        }

        if elapsed_sec > 0.0 {
            self.window_elapsed_sec += elapsed_sec;
            self.window_intervals += 1;
        }
        self.prev_snapshot = next_snapshot;
        self.prev_at = Some(now);
    }

    fn take_summary(
        &mut self,
        logical_cpus: Option<usize>,
        excluded_pids: &[u32],
    ) -> Option<Vec<(String, u32, f64)>> {
        let intervals = self.window_intervals;
        let elapsed_sec = self.window_elapsed_sec;
        let accums = std::mem::take(&mut self.window_cpu_100ns);
        self.window_elapsed_sec = 0.0;
        self.window_intervals = 0;

        if intervals == 0 || elapsed_sec <= 0.0 {
            return None;
        }
        let cpus = logical_cpus.filter(|&n| n > 0)?;
        let denom_100ns = elapsed_sec * 10_000_000.0 * cpus as f64;
        if !denom_100ns.is_finite() || denom_100ns <= 0.0 {
            return None;
        }

        let mut list: Vec<(String, u32, f64)> = accums
            .into_iter()
            .filter_map(|((pid, _), (name, cpu_100ns))| {
                if pid == 0 || pid == 4 || excluded_pids.contains(&pid) || name.is_empty() {
                    return None;
                }
                let pct = (cpu_100ns as f64 / denom_100ns * 100.0).clamp(0.0, 100.0);
                (pct.is_finite() && pct >= 0.1).then_some((name, pid, pct))
            })
            .collect();
        list.sort_by(|a, b| b.2.total_cmp(&a.2).then_with(|| a.1.cmp(&b.1)));
        list.truncate(8);
        Some(list)
    }
}

/// Finalized live Win32 OS + per-target telemetry ready for `CaptureRequest`.
#[derive(Debug, Clone, Default)]
pub struct LiveWin32Result {
    pub win32_etw: Win32EtwSummary,
    pub avg_c0_override_pct: Option<f64>,
    pub affinity_mask: Option<u64>,
    pub allocator_obs: Option<AllocatorObservation>,
    pub completed_intervals: u64,
}

/// Stateful live Win32 telemetry collector combining system and per-target primitives.
pub struct LiveWin32Sampler {
    topology: DiscoveredTopology,
    #[cfg(windows)]
    native: native::NativeSamplerState,
    completed_intervals: u64,
    cpu_accums: BTreeMap<usize, CpuAccum>,
    free_ram_pct_sum: f64,
    free_ram_count: u64,
    commit_pct_sum: f64,
    commit_count: u64,
    total_ram_gib: Option<f64>,
    gpu_sum: f64,
    gpu_count: u64,
    hard_fault_sum: f64,
    hard_fault_count: u64,
    soft_fault_delta: u64,
    soft_fault_elapsed_sec: f64,
    soft_fault_intervals: u64,
    prev_page_faults: Option<(u32, Instant)>,
    had_target: bool,
    target_pid: Option<u32>,
    noisy_tracker: NoisyNeighborTracker,
    ws_mib: Option<f64>,
    peak_ws_mib: Option<f64>,
    private_ws_mib: Option<f64>,
    shared_ws_mib: Option<f64>,
    commit_mib: Option<f64>,
    peak_commit_mib: Option<f64>,
    page_faults_total: Option<u64>,
    target_user_sec: Option<f64>,
    target_sys_sec: Option<f64>,
    target_elapsed_sec: Option<f64>,
    io_read_bytes: f64,
    io_read_ops: f64,
    io_write_bytes: f64,
    io_write_ops: f64,
    io_elapsed_sec: f64,
    io_intervals: u64,
    ctx_sw_total: u64,
    ctx_elapsed_sec: f64,
    ctx_intervals: u64,
    thread_obs_total: u64,
    thread_sync_wait_obs: u64,
    wait_reason_counts: BTreeMap<&'static str, u64>,
    affinity_mask: Option<u64>,
    priority_class: Option<String>,
    ecoqos_active: Option<bool>,
    has_lock_memory_privilege: Option<bool>,
    va_snapshot: Option<VaSnapshot>,
    present_etw: Option<crate::headless::PresentEtwSummary>,
    latest_dram_lat_ns: Option<f64>,
}

impl LiveWin32Sampler {
    pub fn new(topology: DiscoveredTopology) -> Self {
        Self {
            topology,
            #[cfg(windows)]
            native: native::NativeSamplerState::new(),
            completed_intervals: 0,
            cpu_accums: BTreeMap::new(),
            free_ram_pct_sum: 0.0,
            free_ram_count: 0,
            commit_pct_sum: 0.0,
            commit_count: 0,
            total_ram_gib: None,
            gpu_sum: 0.0,
            gpu_count: 0,
            hard_fault_sum: 0.0,
            hard_fault_count: 0,
            soft_fault_delta: 0,
            soft_fault_elapsed_sec: 0.0,
            soft_fault_intervals: 0,
            prev_page_faults: None,
            had_target: false,
            target_pid: None,
            noisy_tracker: NoisyNeighborTracker::default(),
            ws_mib: None,
            peak_ws_mib: None,
            private_ws_mib: None,
            shared_ws_mib: None,
            commit_mib: None,
            peak_commit_mib: None,
            page_faults_total: None,
            target_user_sec: None,
            target_sys_sec: None,
            target_elapsed_sec: None,
            io_read_bytes: 0.0,
            io_read_ops: 0.0,
            io_write_bytes: 0.0,
            io_write_ops: 0.0,
            io_elapsed_sec: 0.0,
            io_intervals: 0,
            ctx_sw_total: 0,
            ctx_elapsed_sec: 0.0,
            ctx_intervals: 0,
            thread_obs_total: 0,
            thread_sync_wait_obs: 0,
            wait_reason_counts: BTreeMap::new(),
            affinity_mask: None,
            priority_class: None,
            ecoqos_active: None,
            has_lock_memory_privilege: None,
            va_snapshot: None,
            present_etw: None,
            latest_dram_lat_ns: None,
        }
    }

    /// Updates the most recent live PMU DRAM/L3 miss latency (ns) for 1-second spike correlation.
    pub fn set_latest_dram_lat_ns(&mut self, lat_ns: Option<f64>) {
        self.latest_dram_lat_ns = lat_ns.filter(|v| v.is_finite() && *v >= 0.0);
    }

    pub fn topology(&self) -> &DiscoveredTopology {
        &self.topology
    }

    /// Captures initial baselines before the first sampling interval begins.
    pub fn begin(&mut self, target: Option<&RetainedTarget>) {
        self.had_target |= target.is_some();
        if let Some(t) = target {
            self.target_pid = Some(t.pid);
        }
        #[cfg(windows)]
        {
            let now = Instant::now();
            let baseline_procs = self.native.begin(target);
            if let Some(procs) = baseline_procs {
                self.noisy_tracker.record_baseline(&procs, now);
            }
            if let Some(target) = target {
                self.sample_target_static_metadata(target);
                if target.is_alive().unwrap_or(false) {
                    self.record_target_memory(target);
                }
            }
        }
    }

    /// Captures one completed OS telemetry interval. Degrades gracefully on access denial.
    /// Returns `true` if a live platform interval was measured.
    pub fn sample_interval(&mut self, target: Option<&RetainedTarget>, elapsed: Duration) -> bool {
        self.had_target |= target.is_some();
        #[cfg(windows)]
        {
            self.sample_interval_windows(target, elapsed);
            self.completed_intervals += 1;
            true
        }
        #[cfg(not(windows))]
        {
            let _ = elapsed;
            false
        }
    }

    /// Captures the target's virtual address map once while the target is still live.
    pub fn snapshot_va_map(&mut self, target: &RetainedTarget) {
        self.had_target = true;
        #[cfg(windows)]
        {
            if self.va_snapshot.is_none() && target.is_alive().unwrap_or(false) {
                self.va_snapshot = native::capture_va_snapshot(&target.inner);
            }
            if self.ws_mib.is_none() && target.is_alive().unwrap_or(false) {
                self.record_target_memory(target);
            }
        }
        #[cfg(not(windows))]
        {
            let _ = target;
        }
    }

    /// Refresh the VA map and replace old evidence even if the new scan fails.
    /// Returns whether the current snapshot has complete page coverage.
    pub fn refresh_va_map(&mut self, target: &RetainedTarget) -> bool {
        self.had_target = true;
        #[cfg(windows)]
        {
            self.va_snapshot = if target.is_alive().unwrap_or(false) {
                native::capture_va_snapshot(&target.inner)
            } else {
                None
            };
        }
        #[cfg(not(windows))]
        {
            let _ = target;
            self.va_snapshot = None;
        }
        self.va_snapshot.as_ref().is_some_and(|va| va.complete)
    }

    /// Stop publishing historical VA data once its refresh budget has expired.
    pub fn clear_va_snapshot(&mut self) {
        self.va_snapshot = None;
    }

    #[cfg(windows)]
    fn record_target_memory(&mut self, target: &RetainedTarget) {
        let os_info = self.native.thread_sampler.process_os_info(target.pid).ok();
        self.record_target_memory_with_os_info(target, os_info);
    }

    #[cfg(windows)]
    fn record_target_memory_with_os_info(
        &mut self,
        target: &RetainedTarget,
        os_info: Option<crate::win32::threads::ProcessOsInfo>,
    ) {
        if let Some(mem) = native::query_target_memory_detail(&target.inner) {
            let now = Instant::now();
            self.ws_mib = Some(mem.ws_mib);
            self.peak_ws_mib = Some(
                self.peak_ws_mib
                    .map_or(mem.peak_ws_mib, |old| old.max(mem.peak_ws_mib)),
            );
            self.commit_mib = Some(mem.commit_mib);
            self.peak_commit_mib = Some(
                self.peak_commit_mib
                    .map_or(mem.peak_commit_mib, |old| old.max(mem.peak_commit_mib)),
            );
            self.page_faults_total = Some(u64::from(mem.page_fault_count));
            if let Some((prev_count, prev_at)) =
                self.prev_page_faults.replace((mem.page_fault_count, now))
            {
                let secs = now.saturating_duration_since(prev_at).as_secs_f64();
                if secs > 0.0 {
                    let delta = mem.page_fault_count.wrapping_sub(prev_count);
                    self.soft_fault_delta = self.soft_fault_delta.saturating_add(u64::from(delta));
                    self.soft_fault_elapsed_sec += secs;
                    self.soft_fault_intervals += 1;
                }
            }
        }
        if let Some(os_info) = os_info {
            let total_ws_mib = self
                .ws_mib
                .unwrap_or(os_info.working_set_bytes as f64 / MIB);
            if self.ws_mib.is_none() {
                self.ws_mib = Some(total_ws_mib);
            }
            let priv_ws_mib = (os_info.private_working_set_bytes as f64 / MIB).min(total_ws_mib);
            self.private_ws_mib = Some(priv_ws_mib);
            self.shared_ws_mib = Some((total_ws_mib - priv_ws_mib).max(0.0));
            self.target_user_sec = Some(os_info.user_sec);
            self.target_sys_sec = Some(os_info.sys_sec);
            self.target_elapsed_sec = Some(os_info.elapsed_sec);
        }
    }

    #[cfg(windows)]
    fn sample_target_static_metadata(&mut self, target: &RetainedTarget) {
        if !target.is_alive().unwrap_or(false) {
            return;
        }
        if self.affinity_mask.is_none() {
            if let Some(mask) = native::query_target_affinity(&target.inner) {
                let compatible = self.topology.ccx_topology.as_ref().is_none_or(|topo| {
                    mask != 0
                        && (0..64)
                            .filter(|i| mask & (1u64 << i) != 0)
                            .all(|i| topo.ccx_for_cpu(i).is_some())
                });
                if compatible {
                    self.affinity_mask = Some(mask);
                }
            }
        }
        if self.priority_class.is_none() {
            self.priority_class = native::query_target_priority(&target.inner);
        }
        if self.ecoqos_active.is_none() {
            self.ecoqos_active = native::query_target_ecoqos(&target.inner);
        }
        if self.has_lock_memory_privilege.is_none() {
            self.has_lock_memory_privilege = native::query_target_lock_memory(&target.inner);
        }
    }

    #[cfg(windows)]
    fn sample_interval_windows(&mut self, target: Option<&RetainedTarget>, elapsed: Duration) {
        let mut interval_hot_dpc_irq: Option<f64> = None;
        if let Ok(usages) = self.native.sys_perf.sample_reused() {
            for usage in usages {
                if let Some(&logical_id) = self
                    .topology
                    .group_cpu_to_logical
                    .get(&(usage.group, usage.processor))
                {
                    let c0 = (100.0 - usage.idle_pct).clamp(0.0, 100.0);
                    if c0 >= 60.0 {
                        let dpc_irq = (usage.dpc_pct + usage.irq_pct).clamp(0.0, 100.0);
                        interval_hot_dpc_irq =
                            Some(interval_hot_dpc_irq.map_or(dpc_irq, |prev| prev.max(dpc_irq)));
                    }
                    let entry = self.cpu_accums.entry(logical_id).or_default();
                    entry.idle_sum += usage.idle_pct;
                    entry.kernel_sum += usage.kernel_pct;
                    entry.user_sum += usage.user_pct;
                    entry.dpc_sum += usage.dpc_pct;
                    entry.irq_sum += usage.irq_pct;
                    entry.count += 1;
                }
            }
        }

        let mut interval_gpu_pct = None;
        if let Some(gpu_pct) = self.native.gpu.sample() {
            if gpu_pct.is_finite() && (0.0..=100.0).contains(&gpu_pct) {
                self.gpu_sum += gpu_pct;
                self.gpu_count += 1;
                interval_gpu_pct = Some(gpu_pct);
            }
        }

        let mut interval_hard_pf = None;
        if let Some(page_reads) = self.native.page_reads.as_mut() {
            if let Ok(rate) = page_reads.sample() {
                if rate.is_finite() && rate >= 0.0 {
                    self.hard_fault_sum += rate;
                    self.hard_fault_count += 1;
                    interval_hard_pf = Some(rate);
                }
            }
        }

        if let Some(mem) = native::query_global_memory_status() {
            if let Some(free_pct) = mem.free_ram_pct {
                self.free_ram_pct_sum += free_pct;
                self.free_ram_count += 1;
            }
            if let Some(commit_pct) = mem.commit_pct {
                self.commit_pct_sum += commit_pct;
                self.commit_count += 1;
            }
            if mem.total_ram_gib.is_some() {
                self.total_ram_gib = mem.total_ram_gib;
            }
        }

        if let Some(target) = target {
            self.target_pid = Some(target.pid);
            let excluded = [target.pid, std::process::id()];
            if target.is_alive().unwrap_or(false) {
                self.sample_target_static_metadata(target);
                let proc_sample_at = Instant::now();
                let (os_info, thread_stats, proc_cpu) = self
                    .native
                    .sample_target_process_and_threads(target.pid, elapsed);
                if let Some(procs) = proc_cpu {
                    self.noisy_tracker
                        .record_sample(&procs, proc_sample_at, &excluded);
                }
                let prev_soft_delta = self.soft_fault_delta;
                let prev_soft_secs = self.soft_fault_elapsed_sec;
                self.record_target_memory_with_os_info(target, os_info);
                let dt_soft = self.soft_fault_elapsed_sec - prev_soft_secs;
                let interval_soft_pf = (dt_soft > 0.0).then(|| {
                    self.soft_fault_delta.saturating_sub(prev_soft_delta) as f64 / dt_soft
                });

                let mut interval_disk_read_mb_s = None;
                let mut interval_disk_write_mb_s = None;
                if let Some(io_delta) = self.native.sample_target_io(&target.inner) {
                    if io_delta.elapsed_sec > 0.0 {
                        interval_disk_read_mb_s =
                            Some((io_delta.read_bytes / io_delta.elapsed_sec) / MB);
                        interval_disk_write_mb_s =
                            Some((io_delta.write_bytes / io_delta.elapsed_sec) / MB);
                    }
                    self.io_read_bytes += io_delta.read_bytes;
                    self.io_read_ops += io_delta.read_ops;
                    self.io_write_bytes += io_delta.write_bytes;
                    self.io_write_ops += io_delta.write_ops;
                    self.io_elapsed_sec += io_delta.elapsed_sec;
                    self.io_intervals += 1;
                }

                let mut interval_ctx_sw = None;
                let mut interval_sync_wait = None;
                if let Some(thread_stats) = thread_stats {
                    if let Some((ctx_delta, secs)) = thread_stats.ctx_switches {
                        if secs > 0.0 {
                            interval_ctx_sw = Some(ctx_delta as f64 / secs);
                        }
                        self.ctx_sw_total = self.ctx_sw_total.saturating_add(ctx_delta);
                        self.ctx_elapsed_sec += secs;
                        self.ctx_intervals += 1;
                    }
                    if thread_stats.observed_threads > 0 {
                        interval_sync_wait = Some(
                            (thread_stats.sync_waiting_threads as f64
                                / thread_stats.observed_threads as f64
                                * 100.0)
                                .clamp(0.0, 100.0),
                        );
                    }
                    self.thread_obs_total += thread_stats.observed_threads;
                    self.thread_sync_wait_obs += thread_stats.sync_waiting_threads;
                    for (reason, count) in thread_stats.wait_reasons {
                        *self.wait_reason_counts.entry(reason).or_insert(0) += count;
                    }
                }

                let elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
                let mut telemetry = crate::win32::present_etw::SpikeTelemetrySample::from_interval(
                    crate::win32::present_etw::qpc_now_ms(),
                    elapsed_ms,
                );
                telemetry.max_hot_core_dpc_irq_pct = interval_hot_dpc_irq;
                telemetry.gpu_3d_pct = interval_gpu_pct;
                telemetry.hard_page_faults_per_sec = interval_hard_pf;
                telemetry.soft_page_faults_per_sec = interval_soft_pf;
                telemetry.ctx_sw_per_sec = interval_ctx_sw;
                telemetry.sync_wait_pct = interval_sync_wait;
                telemetry.disk_read_mb_s = interval_disk_read_mb_s;
                telemetry.disk_write_mb_s = interval_disk_write_mb_s;
                telemetry.dram_lat_ns = self.latest_dram_lat_ns;
                self.present_etw = self
                    .native
                    .sample_present_etw(Some(target.pid), Some(telemetry));
            } else {
                let proc_sample_at = Instant::now();
                if let Some(procs) = self.native.sample_all_process_cpu() {
                    self.noisy_tracker
                        .record_sample(&procs, proc_sample_at, &excluded);
                }
                self.present_etw = self.native.sample_present_etw(None, None);
            }
        } else {
            let proc_sample_at = Instant::now();
            let excluded = [std::process::id()];
            if let Some(procs) = self.native.sample_all_process_cpu() {
                self.noisy_tracker
                    .record_sample(&procs, proc_sample_at, &excluded);
            }
            self.present_etw = self.native.sample_present_etw(None, None);
        }
    }

    /// Builds the final `Win32EtwSummary` and optional `AllocatorObservation`.
    /// Only metrics genuinely measured in completed intervals are listed in `available_metrics`.
    pub fn finalize(mut self) -> LiveWin32Result {
        self.take_interval_result()
    }

    /// Emits the current interval's `LiveWin32Result` and resets per-interval
    /// accumulators while retaining persistent native delta baselines (PDH, IO,
    /// page faults, sys_perf, threads) and cached VA/static target metadata.
    pub fn take_interval_result(&mut self) -> LiveWin32Result {
        self.take_interval_result_reusing(Win32EtwSummary::default())
    }

    /// Emits an interval while recycling the previous summary's metric-name
    /// and CPU-topology allocations. All other fields start from defaults.
    pub fn take_interval_result_reusing(&mut self, summary: Win32EtwSummary) -> LiveWin32Result {
        let mut win32 = Win32EtwSummary {
            available_metrics: summary.available_metrics,
            cpu_topology: summary.cpu_topology,
            logical_cpus: self.topology.logical_cpus,
            ..Default::default()
        };
        win32.available_metrics.clear();
        win32.cpu_topology.clear();
        let mut avg_c0_override_pct = None;

        if self.completed_intervals > 0 {
            if !self.cpu_accums.is_empty() {
                let mut total_user = 0.0;
                let mut total_kernel = 0.0;
                let mut total_cpu_obs = 0u64;
                let mut max_hot_dpc_irq = 0.0_f64;

                let mut selected_c0_sum = 0.0;
                let mut selected_c0_count = 0usize;
                let mut topo_complete = self.topology.ccx_topology.is_some();

                for (&cpu_id, acc) in &self.cpu_accums {
                    if acc.count == 0 {
                        continue;
                    }
                    let inv = 1.0 / acc.count as f64;
                    let idle = (acc.idle_sum * inv).clamp(0.0, 100.0);
                    let dpc = (acc.dpc_sum * inv).clamp(0.0, 100.0);
                    let irq = (acc.irq_sum * inv).clamp(0.0, 100.0);
                    let c0 = (100.0 - idle).clamp(0.0, 100.0);

                    total_user += acc.user_sum;
                    total_kernel += acc.kernel_sum;
                    total_cpu_obs += acc.count;
                    if c0 >= 60.0 {
                        max_hot_dpc_irq = max_hot_dpc_irq.max((dpc + irq).min(100.0));
                    }

                    let included = self
                        .affinity_mask
                        .is_none_or(|mask| cpu_id < 64 && mask & (1u64 << cpu_id) != 0);
                    if included {
                        selected_c0_sum += c0;
                        selected_c0_count += 1;
                        if let (Some(ccx_topo), Some(&physical_core)) = (
                            self.topology.ccx_topology.as_ref(),
                            self.topology.cpu_to_physical_core.get(&cpu_id),
                        ) {
                            if let Some(ccx) = ccx_topo.ccx_for_cpu(cpu_id) {
                                if let (Ok(logical_u32), Ok(ccx_u32)) =
                                    (u32::try_from(cpu_id), u32::try_from(ccx))
                                {
                                    win32.cpu_topology.push(DiagnosticCpu {
                                        logical_cpu: logical_u32,
                                        physical_core,
                                        ccx: ccx_u32,
                                        c0_pct: c0,
                                        dpc_pct: Some(dpc),
                                        irq_pct: Some(irq),
                                    });
                                } else {
                                    topo_complete = false;
                                }
                            } else {
                                topo_complete = false;
                            }
                        } else {
                            topo_complete = false;
                        }
                    }
                }

                if total_cpu_obs > 0 {
                    win32.cpu_usr_pct = (total_user / total_cpu_obs as f64).clamp(0.0, 100.0);
                    win32.cpu_sys_pct = (total_kernel / total_cpu_obs as f64).clamp(0.0, 100.0);
                    win32.max_hot_core_dpc_irq_pct = max_hot_dpc_irq;
                    win32.available_metrics.push("cpu_usr_pct".into());
                    win32.available_metrics.push("cpu_sys_pct".into());
                }

                // CPU accumulators and the topology map both enumerate unique
                // logical IDs in increasing order; compare directly.
                let observed_topo_ids = win32
                    .cpu_topology
                    .iter()
                    .map(|cpu| cpu.logical_cpu as usize);
                let coverage_ok = !win32.cpu_topology.is_empty()
                    && match self.affinity_mask {
                        Some(mask) => {
                            observed_topo_ids.eq((0..64).filter(|i| mask & (1u64 << i) != 0))
                        }
                        None => self
                            .topology
                            .ccx_topology
                            .as_ref()
                            .is_some_and(|topology| observed_topo_ids.eq(topology.cpu_ids())),
                    };

                if topo_complete && coverage_ok {
                    win32.available_metrics.push("cpu_topology".into());
                } else {
                    win32.cpu_topology.clear();
                    if selected_c0_count > 0 {
                        avg_c0_override_pct =
                            Some((selected_c0_sum / selected_c0_count as f64).clamp(0.0, 100.0));
                    }
                }
            }

            if self.gpu_count > 0 {
                win32.gpu_3d_pct = Some((self.gpu_sum / self.gpu_count as f64).clamp(0.0, 100.0));
            }

            if self.hard_fault_count > 0 {
                win32.hard_page_faults_per_sec = self.hard_fault_sum / self.hard_fault_count as f64;
                win32
                    .available_metrics
                    .push("hard_page_faults_per_sec".into());
            }

            if self.soft_fault_intervals > 0 && self.soft_fault_elapsed_sec > 0.0 {
                win32.soft_page_faults_per_sec =
                    self.soft_fault_delta as f64 / self.soft_fault_elapsed_sec;
                win32
                    .available_metrics
                    .push("soft_page_faults_per_sec".into());
            }

            if self.free_ram_count > 0 {
                win32.free_ram_pct =
                    (self.free_ram_pct_sum / self.free_ram_count as f64).clamp(0.0, 100.0);
                win32.available_metrics.push("free_ram_pct".into());
            }

            if self.commit_count > 0 {
                win32.commit_pct =
                    (self.commit_pct_sum / self.commit_count as f64).clamp(0.0, 100.0);
                win32.available_metrics.push("commit_pct".into());
            }

            if self.io_intervals > 0 && self.io_elapsed_sec > 0.0 {
                win32.disk_read_mb_s = (self.io_read_bytes / self.io_elapsed_sec) / MB;
                win32.disk_read_iops = self.io_read_ops / self.io_elapsed_sec;
                win32.disk_write_mb_s = (self.io_write_bytes / self.io_elapsed_sec) / MB;
                win32.disk_write_iops = self.io_write_ops / self.io_elapsed_sec;
                win32.available_metrics.push("disk_read_mb_s".into());
                win32.available_metrics.push("disk_read_iops".into());
                win32.available_metrics.push("disk_write_mb_s".into());
                win32.available_metrics.push("disk_write_iops".into());
            }

            if self.ctx_intervals > 0 && self.ctx_elapsed_sec > 0.0 {
                win32.ctx_sw_per_sec = self.ctx_sw_total as f64 / self.ctx_elapsed_sec;
                win32.available_metrics.push("ctx_sw_per_sec".into());
            }

            if self.thread_obs_total > 0 {
                win32.sync_wait_pct =
                    (self.thread_sync_wait_obs as f64 / self.thread_obs_total as f64 * 100.0)
                        .clamp(0.0, 100.0);
                win32.available_metrics.push("sync_wait_pct".into());
            }

            if let Some((&reason, _)) = self
                .wait_reason_counts
                .iter()
                .max_by(|a, b| a.1.cmp(b.1).then_with(|| b.0.cmp(a.0)))
            {
                win32.top_wait_reason = reason.to_owned();
                win32.available_metrics.push("top_wait_reason".into());
            }

            if let Some(priority) = self.priority_class.clone() {
                win32.priority_class = priority;
                win32.available_metrics.push("priority_class".into());
            }

            let excluded_pids: Vec<u32> = self
                .target_pid
                .into_iter()
                .chain(std::iter::once(std::process::id()))
                .collect();
            if let Some(neighbors) = self
                .noisy_tracker
                .take_summary(self.topology.logical_cpus, &excluded_pids)
            {
                win32.noisy_neighbors = neighbors;
                win32.available_metrics.push("noisy_neighbors".into());
            }

            win32.ecoqos_active = self.ecoqos_active;
            win32.target_ws_mib = self.ws_mib;
            win32.target_private_ws_mib = self.private_ws_mib;
            win32.target_shared_ws_mib = self.shared_ws_mib;
            win32.target_commit_mib = self.commit_mib;
            win32.target_peak_commit_mib = self.peak_commit_mib;
            win32.target_page_faults_total = self.page_faults_total;
            win32.target_user_sec = self.target_user_sec;
            win32.target_sys_sec = self.target_sys_sec;
            win32.target_elapsed_sec = self.target_elapsed_sec;

            if let Some(present) = &self.present_etw {
                win32.present_etw = present.clone();
                if present.degraded_reason.is_none() {
                    win32.composed_flip_pct = present.composed_flip_pct;
                    if present.fps.is_finite() && present.fps > 0.0 {
                        win32.available_metrics.push("fps".into());
                        win32.available_metrics.push("frametime_avg_ms".into());
                        win32.available_metrics.push("frametime_p50_ms".into());
                        win32.available_metrics.push("frametime_p95_ms".into());
                        win32.available_metrics.push("frametime_p99_ms".into());
                        win32.available_metrics.push("frametime_p999_ms".into());
                        win32.available_metrics.push("frametime_spikes".into());
                    }
                    if !present.flip_mode.is_empty() {
                        win32.available_metrics.push("flip_mode".into());
                    }
                }
            }

            if let Some(va) = &self.va_snapshot {
                win32.va_map = va.va_map.clone();
                if va.complete {
                    win32.target_huge_mib = va.target_huge_mib;
                    win32.available_metrics.push("jit_exec_4k_mib".into());
                    if va.va_map.image_2m_mib + va.va_map.image_4k_mib > 0.0 {
                        win32.available_metrics.push("image_large_2m_pct".into());
                    }
                }
            }
        }

        win32.available_metrics.sort_unstable();
        win32.available_metrics.dedup();

        let allocator_obs = if self.had_target {
            let (private_rw_reserved_mib, private_rw_huge_2mib_mib) = self
                .va_snapshot
                .as_ref()
                .filter(|va| va.complete)
                .map_or((0.0, 0.0), |va| {
                    (va.private_rw_reserved_mib, va.private_rw_huge_2mib_mib)
                });
            let avail_phys_pct = if self.free_ram_count > 0 {
                win32.free_ram_pct
            } else {
                0.0
            };
            Some(AllocatorObservation {
                private_rw_reserved_mib,
                private_rw_huge_2mib_mib,
                ws_mib: self.ws_mib.unwrap_or(0.0),
                peak_ws_mib: self.peak_ws_mib.unwrap_or(0.0),
                has_lock_memory_privilege: self.has_lock_memory_privilege.unwrap_or(false),
                avail_phys_pct,
                total_ram_gib: self.total_ram_gib.unwrap_or(0.0),
                ..Default::default()
            })
        } else {
            None
        };

        let completed_intervals = self.completed_intervals;
        // Reset only per-interval sums; preserve delta handles and cached VA/static metadata.
        self.completed_intervals = 0;
        self.cpu_accums.clear();
        self.free_ram_pct_sum = 0.0;
        self.free_ram_count = 0;
        self.commit_pct_sum = 0.0;
        self.commit_count = 0;
        self.gpu_sum = 0.0;
        self.gpu_count = 0;
        self.hard_fault_sum = 0.0;
        self.hard_fault_count = 0;
        self.soft_fault_delta = 0;
        self.soft_fault_elapsed_sec = 0.0;
        self.soft_fault_intervals = 0;
        self.io_read_bytes = 0.0;
        self.io_read_ops = 0.0;
        self.io_write_bytes = 0.0;
        self.io_write_ops = 0.0;
        self.io_elapsed_sec = 0.0;
        self.io_intervals = 0;
        self.ctx_sw_total = 0;
        self.ctx_elapsed_sec = 0.0;
        self.ctx_intervals = 0;
        self.thread_obs_total = 0;
        self.thread_sync_wait_obs = 0;
        self.wait_reason_counts.clear();

        LiveWin32Result {
            win32_etw: win32,
            avg_c0_override_pct,
            affinity_mask: self.affinity_mask,
            allocator_obs,
            completed_intervals,
        }
    }
}

/// Outcome of the live `--no-pmu` Win32 observation loop.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NoPmuLoopOutcome {
    pub sample_count: u64,
    pub window_ms: Option<(u64, u64)>,
    pub elapsed_sec: f64,
    pub target_missing_or_exited: bool,
    pub target_exited_early: bool,
}

/// Runs the live `--no-pmu` Win32 capture loop for up to `duration_sec`, measuring
/// only full `interval_sec` windows and monitoring target liveness throughout.
pub fn run_live_no_pmu_loop(
    sampler: &mut LiveWin32Sampler,
    target: Option<&RetainedTarget>,
    duration_sec: u64,
    interval_sec: u64,
) -> Result<NoPmuLoopOutcome> {
    ensure!(
        matches!(interval_sec, 1 | 2 | 5),
        "bad --interval {interval_sec}"
    );
    run_live_no_pmu_loop_ms(sampler, target, duration_sec, interval_sec * 1000)
}

/// Millisecond variant of the live OS capture loop.
pub fn run_live_no_pmu_loop_ms(
    sampler: &mut LiveWin32Sampler,
    target: Option<&RetainedTarget>,
    duration_sec: u64,
    interval_ms: u64,
) -> Result<NoPmuLoopOutcome> {
    ensure!(
        SUPPORTED_SAMPLING_INTERVALS_MS.contains(&interval_ms),
        "bad --interval-ms {interval_ms}"
    );
    let duration_ms = duration_sec
        .checked_mul(1000)
        .context("capture duration overflows milliseconds")?;
    let start_epoch_ms = current_epoch_ms()?;
    let started = Instant::now();
    let total_duration = Duration::from_secs(duration_sec);
    let max_intervals = duration_ms / interval_ms;

    sampler.begin(target);

    let mut completed = 0u64;
    let mut target_missing_or_exited = false;
    let mut target_exited_early = false;

    let mut last_tick = started;
    for idx in 0..max_intervals {
        let target_deadline = Duration::from_millis((idx + 1) * interval_ms);
        let wait_time = target_deadline.saturating_sub(started.elapsed());
        if !wait_time.is_zero() {
            let exited = wait_or_sleep(target, wait_time)?;
            if exited {
                if completed == 0 {
                    target_missing_or_exited = true;
                } else {
                    target_exited_early = true;
                }
                break;
            }
        } else if let Some(t) = target {
            if !t.is_alive()? {
                if completed == 0 {
                    target_missing_or_exited = true;
                } else {
                    target_exited_early = true;
                }
                break;
            }
        }

        let now = Instant::now();
        let elapsed = now.duration_since(last_tick);
        // A missed deadline must not generate a burst of synthetic OS samples.
        if elapsed < Duration::from_millis(interval_ms) && wait_time.is_zero() {
            continue;
        }
        last_tick = now;
        if sampler.sample_interval(target, elapsed) {
            completed += 1;
            if completed == 1 {
                if let Some(t) = target {
                    sampler.snapshot_va_map(t);
                }
            }
        }
    }

    if !target_missing_or_exited && !target_exited_early {
        let remaining = total_duration.saturating_sub(started.elapsed());
        if !remaining.is_zero() && wait_or_sleep(target, remaining)? {
            if completed == 0 {
                target_missing_or_exited = true;
            } else {
                target_exited_early = true;
            }
        }
    }

    if !target_missing_or_exited && !target_exited_early {
        if let Some(t) = target {
            sampler.snapshot_va_map(t);
        }
    }

    let window_ms = (completed > 0)
        .then(|| {
            let span_ms = completed.checked_mul(interval_ms)?;
            Some((start_epoch_ms, start_epoch_ms.checked_add(span_ms)?))
        })
        .flatten();

    Ok(NoPmuLoopOutcome {
        sample_count: completed,
        window_ms,
        elapsed_sec: started.elapsed().as_secs_f64(),
        target_missing_or_exited,
        target_exited_early,
    })
}

fn wait_or_sleep(target: Option<&RetainedTarget>, duration: Duration) -> Result<bool> {
    if let Some(target) = target {
        target.wait_for_exit(duration)
    } else {
        thread::sleep(duration);
        Ok(false)
    }
}

fn current_epoch_ms() -> Result<u64> {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("system clock before Unix epoch")?
        .as_millis();
    u64::try_from(millis).context("system clock exceeds u64 milliseconds")
}

/// Discovers `AMDuProfPcm.exe` via `ZEN2TOP_UPROF_PCM`, `PATH`, and standard Program Files paths.
/// Uses pure Rust filesystem checks (zero PowerShell spawns).
pub fn discover_uprof_pcm() -> Result<PathBuf> {
    let env_override = env::var_os(UPROF_PCM_ENV_VAR);
    let path_env = env::var_os("PATH");
    let mut program_files = Vec::new();
    for var in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(dir) = env::var_os(var).filter(|v| !v.is_empty()) {
            program_files.push(PathBuf::from(dir));
        }
    }
    discover_uprof_pcm_in(env_override.as_deref(), path_env.as_deref(), &program_files)
}

/// Pure, testable discovery seam for `AMDuProfPcm.exe`.
pub fn discover_uprof_pcm_in(
    env_override: Option<&OsStr>,
    path_env: Option<&OsStr>,
    program_files_dirs: &[PathBuf],
) -> Result<PathBuf> {
    if let Some(override_val) = env_override.filter(|v| !v.is_empty()) {
        let candidate = PathBuf::from(override_val);
        if candidate.is_file() {
            return Ok(candidate);
        }
        bail!(
            "{UPROF_PCM_ENV_VAR} points to {} which does not exist or is not a file. \
             Set {UPROF_PCM_ENV_VAR} to a valid AMDuProfPcm.exe path or use --no-pmu.",
            candidate.display()
        );
    }

    let names: &[&str] = if cfg!(windows) {
        &["AMDuProfPcm.exe"]
    } else {
        &["AMDuProfPcm.exe", "AMDuProfPcm"]
    };

    if let Some(paths) = path_env {
        for dir in env::split_paths(paths).filter(|p| !p.as_os_str().is_empty()) {
            for name in names {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return Ok(candidate);
                }
            }
        }
    }

    let mut install_dirs = Vec::new();
    for root in program_files_dirs {
        let amd_dir = root.join("AMD");
        let Ok(entries) = fs::read_dir(&amd_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let lossy = file_name.to_string_lossy();
            if lossy.to_ascii_lowercase().starts_with("amduprof") {
                install_dirs.push(entry.path());
            }
        }
    }
    // Prefer newer uProf installations (e.g. AMDuProf_6.0 before AMDuProf_5.0).
    install_dirs.sort_by(|a, b| b.cmp(a));
    for dir in install_dirs {
        for rel in [Path::new("bin"), Path::new("")] {
            for name in names {
                let candidate = dir.join(rel).join(name);
                if candidate.is_file() {
                    return Ok(candidate);
                }
            }
        }
    }

    bail!(
        "AMDuProfPcm.exe not found in {UPROF_PCM_ENV_VAR}, PATH, or %ProgramFiles%\\AMD\\AMDuProf*\\bin. \
         Install AMD uProf, set {UPROF_PCM_ENV_VAR}, or run with --no-pmu."
    )
}

/// Discovers `AMDuProfCLI.exe` via `ZEN2TOP_UPROF_CLI`, sibling directory of `AMDuProfPcm.exe`,
/// `PATH`, and standard Program Files paths. Pure Rust filesystem checks (zero PowerShell spawns).
pub fn discover_uprof_cli(pcm_hint: Option<&Path>) -> Result<PathBuf> {
    let env_override = env::var_os(UPROF_CLI_ENV_VAR);
    let path_env = env::var_os("PATH");
    let mut program_files = Vec::new();
    for var in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(dir) = env::var_os(var).filter(|v| !v.is_empty()) {
            program_files.push(PathBuf::from(dir));
        }
    }
    discover_uprof_cli_in(
        env_override.as_deref(),
        pcm_hint,
        path_env.as_deref(),
        &program_files,
    )
}

/// Pure, testable discovery seam for `AMDuProfCLI.exe`.
pub fn discover_uprof_cli_in(
    env_override: Option<&OsStr>,
    pcm_hint: Option<&Path>,
    path_env: Option<&OsStr>,
    program_files_dirs: &[PathBuf],
) -> Result<PathBuf> {
    if let Some(override_val) = env_override.filter(|v| !v.is_empty()) {
        let candidate = PathBuf::from(override_val);
        if candidate.is_file() {
            return Ok(candidate);
        }
        bail!(
            "{UPROF_CLI_ENV_VAR} points to {} which does not exist or is not a file. \
             Set {UPROF_CLI_ENV_VAR} to a valid AMDuProfCLI.exe path.",
            candidate.display()
        );
    }

    let names: &[&str] = if cfg!(windows) {
        &["AMDuProfCLI.exe"]
    } else {
        &["AMDuProfCLI.exe", "AMDuProfCLI"]
    };

    if let Some(parent) = pcm_hint.and_then(Path::parent) {
        for name in names {
            let sibling = parent.join(name);
            if sibling.is_file() {
                return Ok(sibling);
            }
        }
    }

    if let Some(paths) = path_env {
        for dir in env::split_paths(paths).filter(|p| !p.as_os_str().is_empty()) {
            for name in names {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return Ok(candidate);
                }
            }
        }
    }

    let mut install_dirs = Vec::new();
    for root in program_files_dirs {
        let amd_dir = root.join("AMD");
        let Ok(entries) = fs::read_dir(&amd_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let lossy = file_name.to_string_lossy();
            if lossy.to_ascii_lowercase().starts_with("amduprof") {
                install_dirs.push(entry.path());
            }
        }
    }
    install_dirs.sort_by(|a, b| b.cmp(a));
    for dir in install_dirs {
        for rel in [Path::new("bin"), Path::new("")] {
            for name in names {
                let candidate = dir.join(rel).join(name);
                if candidate.is_file() {
                    return Ok(candidate);
                }
            }
        }
    }

    bail!(
        "AMDuProfCLI.exe not found in {UPROF_CLI_ENV_VAR}, PATH, or %ProgramFiles%\\AMD\\AMDuProf*\\bin. \
         Install AMD uProf or set {UPROF_CLI_ENV_VAR}."
    )
}

/// Outcome of an on-demand `AMDuProfCLI` hardware burst serialized through [`PmuCoordinator`].
#[derive(Debug, Clone)]
pub struct CoordinatedBurstOutcome {
    pub report: std::result::Result<crate::pmu::uprof_burst::IbsBurstReport, String>,
    pub degradation: Option<crate::pmu::uprof_burst::BurstDegradationReason>,
    pub pcm_was_running: bool,
    pub pcm_resumed: bool,
    pub pcm_resume_error: Option<String>,
}

/// Runs a bounded 5–10s `AMDuProfCLI` IBS/stall burst strictly serialized through
/// an optional [`PmuCoordinator`] so `AMDuProfPcm` is always stopped before collection
/// and resumed after both success and error/cancel paths (`AG-08`, `G-23`).
pub fn run_coordinated_ibs_burst<B: PmuBackend>(
    coordinator: Option<&mut PmuCoordinator<B>>,
    cli_executable: PathBuf,
    req: &crate::pmu::BurstRequest,
    cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    mut progress: Option<Box<dyn FnMut(crate::pmu::uprof_burst::BurstProgress) + Send>>,
) -> CoordinatedBurstOutcome {
    use crate::pmu::{
        uprof_burst::{
            clamp_burst_duration, extract_burst_degradation, BurstPhase, BurstProgress,
            UprofBurstRunner,
        },
        BurstRunner,
    };

    let clamped = clamp_burst_duration(req.duration_sec);
    let pcm_was_running = coordinator
        .as_ref()
        .is_some_and(|coord| coord.backend().is_running());

    if pcm_was_running {
        if let Some(cb) = progress.as_mut() {
            cb(BurstProgress {
                kind: req.kind,
                phase: BurstPhase::PausingPcm,
                duration_sec: clamped,
                elapsed_sec: 0,
                remaining_sec: clamped,
                pid: req.pid,
            });
        }
    }

    let mut runner = UprofBurstRunner::new(cli_executable);
    if let Some(flag) = cancel {
        runner = runner.with_cancel(flag);
    }
    if let Some(cb) = progress {
        runner = runner.with_progress(cb);
    }

    match coordinator {
        Some(coord) => {
            let run_res = coord.run_coordinated_burst(&mut runner, req);
            let pcm_resume_error = coord.last_resume_error().map(str::to_owned);
            let pcm_resumed =
                pcm_was_running && coord.backend().is_running() && pcm_resume_error.is_none();
            let parsed_report = runner.take_last_report();
            match (run_res, parsed_report) {
                (Ok(_), Some(report)) => CoordinatedBurstOutcome {
                    report: Ok(report),
                    degradation: None,
                    pcm_was_running,
                    pcm_resumed,
                    pcm_resume_error,
                },
                (Ok(_), None) => CoordinatedBurstOutcome {
                    report: Err("AMDuProfCLI burst completed without producing a report".into()),
                    degradation: None,
                    pcm_was_running,
                    pcm_resumed,
                    pcm_resume_error,
                },
                (Err(_), Some(report)) => {
                    // Burst captured real data, but resuming AMDuProfPcm failed; surface both honestly.
                    CoordinatedBurstOutcome {
                        report: Ok(report),
                        degradation: None,
                        pcm_was_running,
                        pcm_resumed,
                        pcm_resume_error: pcm_resume_error
                            .or_else(|| Some("Primary PMU resume failed after burst".into())),
                    }
                }
                (Err(err), None) => CoordinatedBurstOutcome {
                    degradation: extract_burst_degradation(&err),
                    report: Err(format!("{err:#}")),
                    pcm_was_running,
                    pcm_resumed,
                    pcm_resume_error,
                },
            }
        }
        None => match runner.run_burst(req) {
            Ok(_) => match runner.take_last_report() {
                Some(report) => CoordinatedBurstOutcome {
                    report: Ok(report),
                    degradation: None,
                    pcm_was_running: false,
                    pcm_resumed: false,
                    pcm_resume_error: None,
                },
                None => CoordinatedBurstOutcome {
                    report: Err("AMDuProfCLI burst completed without producing a report".into()),
                    degradation: None,
                    pcm_was_running: false,
                    pcm_resumed: false,
                    pcm_resume_error: None,
                },
            },
            Err(err) => CoordinatedBurstOutcome {
                degradation: extract_burst_degradation(&err),
                report: Err(format!("{err:#}")),
                pcm_was_running: false,
                pcm_resumed: false,
                pcm_resume_error: None,
            },
        },
    }
}

/// Structured contention error usable across both live and mock PMU backends.
#[derive(Debug, Clone)]
pub struct LiveContentionError(pub PmcContentionReport);

impl fmt::Display for LiveContentionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "PMC hardware contention detected: {}. {}",
            self.0.summary, self.0.remediation
        )
    }
}

impl std::error::Error for LiveContentionError {}

/// Extracts a structured `PmcContentionReport` from an error chain if present.
pub fn extract_contention_report(err: &anyhow::Error) -> Option<PmcContentionReport> {
    for cause in err.chain() {
        #[cfg(windows)]
        if let Some(uprof_err) = cause.downcast_ref::<crate::pmu::uprof::UprofContentionError>() {
            return Some(uprof_err.report().clone());
        }
        if let Some(live_err) = cause.downcast_ref::<LiveContentionError>() {
            return Some(live_err.0.clone());
        }
    }
    None
}

/// Controls how live PMU collection distinguishes temporary empty polls from EOF.
#[derive(Debug, Clone, Copy)]
pub struct PollPolicy {
    pub max_consecutive_empty_polls: usize,
    pub empty_poll_delay: Duration,
}

impl Default for PollPolicy {
    fn default() -> Self {
        Self {
            max_consecutive_empty_polls: 200,
            empty_poll_delay: Duration::from_millis(25),
        }
    }
}

/// Outcome of coordinating live PMU collection with OS sampling and target liveness.
#[derive(Debug, Clone)]
pub enum LivePmuLoopOutcome {
    Completed {
        samples: Vec<PmuSample>,
        win32_sample_count: u64,
        win32_window_ms: Option<(u64, u64)>,
        elapsed_sec: f64,
        target_missing_or_exited: bool,
        target_exited_early: bool,
    },
    Contention {
        report: PmcContentionReport,
        elapsed_sec: f64,
    },
}

/// Coordinates a live `PmuCoordinator<B>` with optional `LiveWin32Sampler` and target monitor.
///
/// Distinguishes temporary empty polling (`Ok(None)` while `backend.is_running()`) from EOF
/// (`Ok(None)` while `!backend.is_running()`), catches PMC contention cleanly, and tracks
/// early target exit before vs. after valid samples.
pub fn collect_live_pmu_session<B: PmuBackend, M: TargetMonitor>(
    coordinator: &mut PmuCoordinator<B>,
    sampler: Option<&mut LiveWin32Sampler>,
    target_handle: Option<&RetainedTarget>,
    monitor: Option<&mut M>,
    duration_sec: u64,
    interval_sec: u64,
    policy: PollPolicy,
) -> Result<LivePmuLoopOutcome> {
    ensure!(
        matches!(interval_sec, 1 | 2 | 5),
        "bad --interval {interval_sec}"
    );
    collect_live_pmu_session_ms(
        coordinator,
        sampler,
        target_handle,
        monitor,
        duration_sec,
        interval_sec * 1000,
        policy,
    )
}

/// Millisecond variant of the live PMU capture loop.
pub fn collect_live_pmu_session_ms<B: PmuBackend, M: TargetMonitor>(
    coordinator: &mut PmuCoordinator<B>,
    mut sampler: Option<&mut LiveWin32Sampler>,
    target_handle: Option<&RetainedTarget>,
    mut monitor: Option<&mut M>,
    duration_sec: u64,
    interval_ms: u64,
    mut policy: PollPolicy,
) -> Result<LivePmuLoopOutcome> {
    ensure!(
        SUPPORTED_SAMPLING_INTERVALS_MS.contains(&interval_ms),
        "bad --interval-ms {interval_ms}"
    );
    // Keep polling responsive at high sampling rates, while preserving zero-delay fixtures.
    policy.empty_poll_delay = policy
        .empty_poll_delay
        .min(Duration::from_millis((interval_ms / 2).max(1)));
    let duration_ms = duration_sec
        .checked_mul(1000)
        .context("capture duration overflows milliseconds")?;

    let started = Instant::now();
    if let Err(err) = coordinator.start() {
        if let Some(report) = extract_contention_report(&err) {
            let _ = coordinator.stop();
            return Ok(LivePmuLoopOutcome::Contention {
                report,
                elapsed_sec: started.elapsed().as_secs_f64(),
            });
        }
        return Err(err);
    }

    if let Some(os) = sampler.as_deref_mut() {
        os.begin(target_handle);
    }

    let mut samples = Vec::new();
    let mut window_start: Option<u64> = None;
    let mut last_timestamp: Option<u64> = None;
    let mut elapsed_ms = 0u64;
    let mut os_intervals = 0u64;
    let max_os_intervals = duration_ms / interval_ms;
    let os_interval_dur = Duration::from_millis(interval_ms);
    let empty_poll_budget = if policy.empty_poll_delay.is_zero() {
        policy.max_consecutive_empty_polls
    } else {
        // Scale live poll budget so bounded multi-interval PMU runs (e.g. -d 17)
        // never hit a fixed 5-second empty-poll timeout before producing samples.
        let wait_ms = duration_ms
            .saturating_add(interval_ms)
            .saturating_add(20_000);
        let delay_ms = policy.empty_poll_delay.as_millis().max(1);
        let scaled = usize::try_from(u128::from(wait_ms) / delay_ms).unwrap_or(usize::MAX);
        policy.max_consecutive_empty_polls.max(scaled)
    };
    let mut empty_polls = 0usize;
    let mut target_missing_or_exited = false;
    let mut target_exited_early = false;
    let mut last_os_tick = Instant::now();

    let loop_result: Result<Option<PmcContentionReport>> = (|| {
        let check_exited = |monitor: &mut Option<&mut M>| -> Result<bool> {
            if let Some(mon) = monitor.as_deref_mut() {
                return mon.check_exited();
            }
            if let Some(handle) = target_handle {
                return Ok(!handle.is_alive()?);
            }
            Ok(false)
        };

        while elapsed_ms < duration_ms {
            if check_exited(&mut monitor)? {
                if samples.is_empty() {
                    target_missing_or_exited = true;
                } else {
                    target_exited_early = true;
                }
                break;
            }

            match coordinator.poll_sample() {
                Ok(Some(sample)) => {
                    empty_polls = 0;
                    ensure!(
                        sample.effective_interval_ms() == interval_ms,
                        "PMU sample interval differs from requested interval: {} ms observed, {interval_ms} ms requested",
                        sample.effective_interval_ms()
                    );
                    let start = sample
                        .timestamp_ms
                        .checked_sub(interval_ms)
                        .context("PMU sample end precedes interval start")?;
                    let first = *window_start.get_or_insert(start);
                    ensure!(
                        last_timestamp.is_none_or(|end| start >= end),
                        "PMU sample intervals overlap or run backwards"
                    );
                    let span = sample
                        .timestamp_ms
                        .checked_sub(first)
                        .context("PMU timestamp precedes capture start")?;
                    if span > duration_ms {
                        break;
                    }
                    last_timestamp = Some(sample.timestamp_ms);
                    elapsed_ms = span;

                    if let Some(os) = sampler.as_deref_mut() {
                        if let Some(lat_ns) = sample.validated_l3_lat_ns() {
                            os.set_latest_dram_lat_ns(Some(lat_ns));
                        }
                    }

                    // For synchronous/mock backends (zero poll delay) that emit samples faster
                    // than real time, sample OS on each received sample; for live backends,
                    // concurrent periodic ticks already advance OS sampling once per interval.
                    if os_intervals < max_os_intervals
                        && (policy.empty_poll_delay.is_zero()
                            || os_intervals == 0
                            || last_os_tick.elapsed() >= os_interval_dur)
                    {
                        if let Some(os) = sampler.as_deref_mut() {
                            let os_elapsed = last_os_tick.elapsed();
                            last_os_tick = Instant::now();
                            if os.sample_interval(target_handle, os_elapsed) {
                                os_intervals += 1;
                                if os_intervals == 1 {
                                    if let Some(handle) = target_handle {
                                        os.snapshot_va_map(handle);
                                    }
                                }
                            }
                        }
                    }

                    samples.push(sample);

                    if check_exited(&mut monitor)? {
                        target_exited_early = true;
                        break;
                    }
                }
                Ok(None) => {
                    if !coordinator.backend().is_running() {
                        // Definitive EOF from backend.
                        break;
                    }
                    // Sample live Win32 OS telemetry concurrently on real interval ticks
                    // while AMDuProfPcm collects the bounded hardware capture.
                    if os_intervals < max_os_intervals && last_os_tick.elapsed() >= os_interval_dur
                    {
                        if let Some(os) = sampler.as_deref_mut() {
                            let os_elapsed = last_os_tick.elapsed();
                            last_os_tick = Instant::now();
                            if os.sample_interval(target_handle, os_elapsed) {
                                os_intervals += 1;
                                if os_intervals == 1 {
                                    if let Some(handle) = target_handle {
                                        os.snapshot_va_map(handle);
                                    }
                                }
                            }
                        }
                    }
                    empty_polls += 1;
                    if empty_polls > empty_poll_budget {
                        break;
                    }
                    if !policy.empty_poll_delay.is_zero() {
                        thread::sleep(policy.empty_poll_delay);
                    }
                }
                Err(err) => {
                    if let Some(report) = extract_contention_report(&err) {
                        return Ok(Some(report));
                    }
                    return Err(err);
                }
            }
        }
        Ok(None)
    })();

    let stop_result = coordinator.stop();
    let contention = match (loop_result, stop_result) {
        (Ok(contention), Ok(())) => contention,
        (Err(primary), Ok(())) => return Err(primary),
        (Ok(_), Err(stop_err)) => return Err(stop_err.context("stop PMU capture")),
        (Err(primary), Err(stop_err)) => {
            return Err(primary.context(format!(
                "PMU capture failed and stop also failed: {stop_err:#}"
            )));
        }
    };

    if let Some(report) = contention {
        return Ok(LivePmuLoopOutcome::Contention {
            report,
            elapsed_sec: started.elapsed().as_secs_f64(),
        });
    }

    if !target_missing_or_exited && !target_exited_early {
        if let (Some(os), Some(handle)) = (sampler, target_handle) {
            os.snapshot_va_map(handle);
        }
    }

    // At fast live cadences the OS sampler can miss deadlines independently
    // of the PMU. A matching count alone cannot establish common boundaries.
    // Keep OS observations, but withhold alignment evidence for these captures.
    let win32_window_ms =
        if os_intervals > 0 && (interval_ms >= 500 || policy.empty_poll_delay.is_zero()) {
            window_start.zip(last_timestamp)
        } else {
            None
        };

    Ok(LivePmuLoopOutcome::Completed {
        samples,
        win32_sample_count: os_intervals,
        win32_window_ms,
        elapsed_sec: started.elapsed().as_secs_f64(),
        target_missing_or_exited,
        target_exited_early,
    })
}

/// Minimal `PmuBackend` that replays already-collected live `PmuSample`s into `run_headless_capture`.
#[derive(Debug, Default)]
pub struct ReplayPmuBackend {
    samples: VecDeque<PmuSample>,
    running: bool,
}

impl ReplayPmuBackend {
    pub fn new(samples: Vec<PmuSample>) -> Self {
        Self {
            samples: samples.into(),
            running: false,
        }
    }
}

impl PmuBackend for ReplayPmuBackend {
    fn start(&mut self) -> Result<()> {
        self.running = true;
        Ok(())
    }

    fn stop(&mut self) -> Result<()> {
        self.running = false;
        Ok(())
    }

    fn pause(&mut self) -> Result<()> {
        self.running = false;
        Ok(())
    }

    fn resume(&mut self) -> Result<()> {
        self.running = true;
        Ok(())
    }

    fn is_running(&self) -> bool {
        self.running
    }

    fn poll_sample(&mut self) -> Result<Option<PmuSample>> {
        if !self.running {
            return Ok(None);
        }
        let next = self.samples.pop_front();
        if next.is_none() {
            self.running = false;
        }
        Ok(next)
    }
}

/// Resolves the target config file path: `--config` > `ZEN2TOP_CONFIG_HOME/config.toml` >
/// `%APPDATA%\zen2top\config.toml` > `config.toml`.
pub fn resolve_config_path(explicit: Option<&Path>) -> PathBuf {
    let config_home = env::var_os("ZEN2TOP_CONFIG_HOME");
    let appdata = env::var_os("APPDATA");
    resolve_config_path_with(explicit, config_home.as_deref(), appdata.as_deref())
}

/// Pure testable config path resolver.
pub fn resolve_config_path_with(
    explicit: Option<&Path>,
    config_home: Option<&OsStr>,
    appdata: Option<&OsStr>,
) -> PathBuf {
    if let Some(path) = explicit {
        return path.to_path_buf();
    }
    if let Some(dir) = config_home.filter(|v| !v.is_empty()) {
        return PathBuf::from(dir).join("config.toml");
    }
    if let Some(dir) = appdata.filter(|v| !v.is_empty()) {
        return PathBuf::from(dir).join("zen2top").join("config.toml");
    }
    PathBuf::from("config.toml")
}

/// Runs `--calibrate` using the default `CalibrationConfig`, updates config on disk, and emits output.
pub fn run_calibrate(
    explicit_config: Option<&Path>,
    json_report: Option<&Path>,
    stdout: &mut impl io::Write,
) -> Result<CalibrationReport> {
    let config_path = resolve_config_path(explicit_config);
    let (json_report_path, json_to_stdout) = match json_report {
        Some(path) if path.as_os_str() == "-" => (None, true),
        Some(path) => (Some(path), false),
        None => (None, false),
    };
    run_calibrate_with_config(
        &config_path,
        json_report_path,
        json_to_stdout,
        &CalibrationConfig::default(),
        stdout,
    )
}

/// Testable `--calibrate` helper accepting explicit paths and a custom `CalibrationConfig`.
pub fn run_calibrate_with_config(
    config_path: &Path,
    json_report_path: Option<&Path>,
    json_to_stdout: bool,
    cal_config: &CalibrationConfig,
    stdout: &mut impl io::Write,
) -> Result<CalibrationReport> {
    if let Some(report_path) = json_report_path {
        ensure!(
            !outputs_alias(report_path, config_path)?,
            "--json-report {} aliases config {}",
            report_path.display(),
            config_path.display()
        );
    }

    let mut config = match fs::read_to_string(config_path) {
        Ok(contents) => {
            parse_config(&contents).with_context(|| format!("parse {}", config_path.display()))?
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Zen2Config::default(),
        Err(err) => {
            return Err(err).with_context(|| format!("read {}", config_path.display()));
        }
    };

    let report = run_calibration_with_config(cal_config)?;
    report.apply_to_config(&mut config)?;
    let toml_text = to_toml_string(&config)?;
    write_text_file(config_path, &toml_text)?;

    if let Some(report_path) = json_report_path {
        let json = report.to_json_pretty()?;
        write_text_file(report_path, &json)?;
    } else if json_to_stdout {
        writeln!(stdout, "{}", report.to_json_pretty()?)?;
    } else {
        write!(stdout, "{}", report.format_text())?;
        writeln!(stdout, "Saved calibration to {}", config_path.display())?;
    }

    Ok(report)
}

fn write_text_file(path: &Path, contents: &str) -> Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    let body = if contents.ends_with('\n') {
        contents.to_owned()
    } else {
        format!("{contents}\n")
    };
    fs::write(path, body).with_context(|| format!("write {}", path.display()))
}

/// Outcome of the `--unlock-pmc` interactive confirmation flow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnlockPmcOutcome {
    pub decision: EvictionDecision,
    pub had_evictable: bool,
}

/// Runs the interactive `--unlock-pmc` prompt against live Windows PMC contention discovery.
pub fn run_unlock_pmc_live(
    input: &mut impl io::BufRead,
    output: &mut impl io::Write,
) -> Result<UnlockPmcOutcome> {
    #[cfg(windows)]
    {
        let live = crate::pmu::contention::LivePmcContention::discover();
        let report = live.report().clone();
        let outcome = run_unlock_pmc_flow(report, input, output, |state| {
            live.apply_confirmed(state, false)
        })?;
        if outcome.decision == EvictionDecision::ConfirmedEvict {
            if let Ok(exe) = discover_uprof_pcm() {
                writeln!(
                    output,
                    "Verifying non-reset Core (6/6) + L3 (4/4) PMC acquisition..."
                )?;
                output.flush()?;
                crate::pmu::contention::probe_hardware_pmcs_free(&exe).with_context(|| {
                    "PMC eviction completed, but hardware counters could not be verified free; another persistent daemon or hypervisor may be reclaiming them"
                })?;
                writeln!(
                    output,
                    "Verified: AMD Zen 2 Core (6/6) + L3 (4/4) hardware PMCs are unlocked and ready."
                )?;
            }
        }
        Ok(outcome)
    }
    #[cfg(not(windows))]
    {
        let _ = (input, output);
        bail!("Interactive PMC eviction requires Windows.")
    }
}

/// Testable interactive `--unlock-pmc` confirmation flow with strict Default-No semantics.
pub fn run_unlock_pmc_flow<R, W, F>(
    report: PmcContentionReport,
    input: &mut R,
    output: &mut W,
    apply_confirmed: F,
) -> Result<UnlockPmcOutcome>
where
    R: io::BufRead,
    W: io::Write,
    F: FnOnce(&EvictionPromptState) -> Result<EvictionDecision>,
{
    let mut state = EvictionPromptState::new(report);
    writeln!(output, "zen2top PMC Contention Inspection")?;
    writeln!(output, "Summary: {}", state.report().summary)?;

    if state.report().occupants.is_empty() {
        writeln!(output, "Occupants: none")?;
    } else {
        let evictable = state.evictable_occupants();
        writeln!(output, "Occupants:")?;
        for (idx, occ) in state.report().occupants.iter().enumerate() {
            let kind = match occ.kind {
                PmcOccupantKind::EtwPmcSession => "ETW PMC Session",
                PmcOccupantKind::CompetingProcess => "Competing Process",
                PmcOccupantKind::HardwarePmcReset => "Hardware PMC Reset",
                PmcOccupantKind::UnknownProtectedHolder => "Unknown / Protected Holder",
            };
            let eligible = evictable.iter().any(|cand| std::ptr::eq(*cand, occ));
            let status = if eligible {
                "evictable".to_owned()
            } else {
                format!(
                    "refused ({})",
                    occ.refusal_reason
                        .as_deref()
                        .unwrap_or("ineligible or ambiguous target")
                )
            };
            writeln!(output, "  [{}] {} | name: {}", idx + 1, kind, occ.name)?;
            if let Some(pid) = occ.pid {
                writeln!(output, "      pid: {pid}")?;
            }
            if let Some(path) = &occ.path {
                writeln!(output, "      path: {path}")?;
            }
            if let Some(session) = &occ.session_name {
                writeln!(output, "      etw_session: {session}")?;
            }
            if eligible {
                let method = match occ.kind {
                    PmcOccupantKind::EtwPmcSession => "ControlTraceW(EVENT_TRACE_CONTROL_STOP)",
                    PmcOccupantKind::CompetingProcess => "SCM stop / TerminateProcess",
                    PmcOccupantKind::HardwarePmcReset => {
                        "AMDuProfPcm -r (Core 6/6 + L3 4/4 hardware reclaim)"
                    }
                    PmcOccupantKind::UnknownProtectedHolder => "none",
                };
                writeln!(output, "      method: {method}")?;
            }
            writeln!(output, "      status: {status}")?;
        }
    }

    writeln!(
        output,
        "Warning: Evicting an active ETW session interrupts tracing; terminating a competing profiler may lose its unsaved work; resetting hardware PMCs (`AMDuProfPcm -r`) reclaims Core+L3 counters from any hidden or stuck holder."
    )?;
    writeln!(output, "Remediation: {}", state.report().remediation)?;

    let has_critical = state.report().occupants.iter().any(|occ| {
        occ.kind == PmcOccupantKind::CompetingProcess
            && (is_critical_os_process(&occ.name)
                || occ.path.as_deref().is_some_and(is_critical_os_process))
    });

    if state.evictable_occupants().is_empty() {
        writeln!(
            output,
            "No evictable PMC occupants found; no eviction was attempted."
        )?;
        let decision = if has_critical {
            EvictionDecision::RefusedCriticalProcess
        } else {
            EvictionDecision::RefusedUnsafeOccupant
        };
        return Ok(UnlockPmcOutcome {
            decision,
            had_evictable: false,
        });
    }

    write!(output, "Evict the listed eligible PMC occupant(s)? [y/N]: ")?;
    output.flush()?;

    let mut line = String::new();
    let bytes = input.read_line(&mut line)?;
    let confirmed = bytes > 0 && {
        let trimmed = line.trim();
        trimmed.eq_ignore_ascii_case("y") || trimmed.eq_ignore_ascii_case("yes")
    };

    if !confirmed {
        writeln!(
            output,
            "Cancelled (Default-No). No PMC occupants were evicted."
        )?;
        return Ok(UnlockPmcOutcome {
            decision: EvictionDecision::Declined,
            had_evictable: true,
        });
    }

    state.set_confirm(true);
    let decision = apply_confirmed(&state)?;
    match decision {
        EvictionDecision::ConfirmedEvict => {
            writeln!(output, "Confirmed: eligible PMC occupant(s) evicted.")?;
        }
        EvictionDecision::RefusedCriticalProcess => {
            writeln!(
                output,
                "Refused: critical OS process detected; zero occupants were evicted."
            )?;
        }
        EvictionDecision::RefusedUnsafeOccupant => {
            writeln!(output, "Refused: no safe eligible PMC occupants to evict.")?;
        }
        EvictionDecision::Declined
        | EvictionDecision::PendingConfirmation
        | EvictionDecision::HeadlessExitContention => {
            writeln!(output, "No PMC occupants were evicted.")?;
        }
    }

    Ok(UnlockPmcOutcome {
        decision,
        had_evictable: true,
    })
}

/// Live zero-PMC kernel ETW profiler wrapper with RAII session teardown and
/// graceful degradation when unprivileged or conflicted (`G-21`, `AG-09`, `AG-10`).
pub struct LiveEtwProfiler {
    inner: crate::etw::EtwProfiler,
}

impl LiveEtwProfiler {
    /// Starts live ETW profiling for `pid` using default bounded limits (~20k nodes).
    pub fn start_for_pid(pid: u32) -> Self {
        Self::start_with_config(crate::etw::EtwProfilerConfig::for_pid(pid))
    }

    /// Starts live ETW profiling with explicit bounds/configuration.
    pub fn start_with_config(config: crate::etw::EtwProfilerConfig) -> Self {
        Self {
            inner: crate::etw::EtwProfiler::start_live(config),
        }
    }

    pub fn status(&self) -> &crate::etw::EtwProfilerStatus {
        self.inner.status()
    }

    pub fn target_pid(&self) -> u32 {
        self.inner.target_pid()
    }

    pub fn session_name(&self) -> Option<&str> {
        self.inner.session_name()
    }

    pub fn clear(&mut self) {
        self.inner.clear();
    }

    pub fn stop(&mut self) {
        self.inner.stop();
    }

    pub fn snapshot(
        &mut self,
        resolver: &dyn crate::symbols::SymbolResolver,
    ) -> crate::etw::ProfilerSnapshot {
        self.inner.snapshot(resolver)
    }

    pub fn observed_modules(&self) -> Vec<crate::etw::ObservedModule> {
        self.inner.observed_modules()
    }
}

/// Builds a [`crate::symbols::TieredSymbolResolver`] populated with full 4-tier
/// symbols (PDB > PE Export > `.zen2sym.json` > PE `.pdata`) for `pid`.
/// Degrades gracefully on access denial, missing PDBs, or non-Windows hosts (`AG-10`).
pub fn build_target_symbol_resolver(pid: u32) -> crate::symbols::TieredSymbolResolver {
    #[cfg(windows)]
    {
        crate::symbols::TieredSymbolResolver::from_pid(
            pid,
            &crate::symbols::SymbolLoadOptions::default(),
        )
        .0
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
        crate::symbols::TieredSymbolResolver::new()
    }
}

/// Registers any dynamically loaded ETW `ImageLoad` modules not yet present at their
/// current base address into `resolver` using full 4-tier loading. Returns the count
/// of newly registered modules.
pub fn sync_observed_modules_into_resolver(
    observed: &[crate::etw::ObservedModule],
    resolver: &mut crate::symbols::TieredSymbolResolver,
    options: &crate::symbols::SymbolLoadOptions,
) -> usize {
    let mut added = 0usize;
    for module in observed {
        if module.name.is_empty() || module.base_addr == 0 {
            continue;
        }
        if resolver.has_module_at(&module.name, module.base_addr) {
            continue;
        }
        resolver.register_image_load(
            &module.name,
            Path::new(&module.path),
            module.base_addr,
            module.size_bytes,
            options,
        );
        added += 1;
    }
    added
}

#[cfg(windows)]
mod native {
    use super::*;
    use crate::win32::{
        gpu::GpuSampler,
        handle::SafeHandle,
        io::{read_process_io, IoCounters},
        memory::{process_memory, SystemPageReads},
        privileges::{lock_memory_privilege, PrivilegeState},
        process::{open_process, ProcessAccess, ProcessOpen},
        sys_perf::SystemPerfSampler,
        threads::{
            process_affinity, process_ecoqos, process_priority, EcoQos, ProcessCpuSample,
            ThreadSampler, ThreadState, ThreadSummarySample, WaitReason,
        },
        topology::{query_topology, CpuTopology},
        va_map::{scan_va_map, VaScanStop},
    };
    use std::collections::BTreeSet;
    use std::{
        mem::size_of,
        os::windows::io::{AsRawHandle, RawHandle},
        ptr,
    };

    const DUPLICATE_SAME_ACCESS: u32 = 2;
    const WAIT_OBJECT_0: u32 = 0;
    const WAIT_TIMEOUT: u32 = 258;

    const IDLE_PRIORITY_CLASS: u32 = 0x0000_0040;
    const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
    const NORMAL_PRIORITY_CLASS: u32 = 0x0000_0020;
    const ABOVE_NORMAL_PRIORITY_CLASS: u32 = 0x0000_8000;
    const HIGH_PRIORITY_CLASS: u32 = 0x0000_0080;
    const REALTIME_PRIORITY_CLASS: u32 = 0x0000_0100;

    #[repr(C)]
    #[derive(Default)]
    struct MemoryStatusEx {
        length: u32,
        memory_load: u32,
        total_phys: u64,
        avail_phys: u64,
        total_page_file: u64,
        avail_page_file: u64,
        total_virtual: u64,
        avail_virtual: u64,
        avail_extended_virtual: u64,
    }

    const _: () = {
        assert!(size_of::<MemoryStatusEx>() == 64);
    };

    // SAFETY: These declarations match the documented kernel32 Win32 ABI and MEMORYSTATUSEX layout.
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalMemoryStatusEx(buffer: *mut MemoryStatusEx) -> i32;
        fn GetActiveProcessorGroupCount() -> u16;
        fn GetActiveProcessorCount(group: u16) -> u32;
        fn GetCurrentProcess() -> RawHandle;
        fn DuplicateHandle(
            source: RawHandle,
            handle: RawHandle,
            target: RawHandle,
            result: *mut RawHandle,
            access: u32,
            inherit: i32,
            options: u32,
        ) -> i32;
        fn WaitForSingleObject(handle: RawHandle, milliseconds: u32) -> u32;
    }

    // SAFETY: CompareObjectHandles is exported by OneCore and compares two live Win32 handles.
    #[link(name = "onecore")]
    unsafe extern "system" {
        fn CompareObjectHandles(first: RawHandle, second: RawHandle) -> i32;
    }

    pub(super) struct GlobalMemoryReading {
        pub free_ram_pct: Option<f64>,
        pub commit_pct: Option<f64>,
        pub total_ram_gib: Option<f64>,
    }

    pub(super) fn query_global_memory_status() -> Option<GlobalMemoryReading> {
        let mut status = MemoryStatusEx {
            length: size_of::<MemoryStatusEx>() as u32,
            ..Default::default()
        };
        // SAFETY: `status` is writable and initialized with its exact `dwLength` byte size.
        if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 {
            return None;
        }
        let free_ram_pct = (status.total_phys > 0).then(|| {
            (status.avail_phys as f64 / status.total_phys as f64 * 100.0).clamp(0.0, 100.0)
        });
        let commit_pct = (status.total_page_file > 0).then(|| {
            let committed = status
                .total_page_file
                .saturating_sub(status.avail_page_file);
            (committed as f64 / status.total_page_file as f64 * 100.0).clamp(0.0, 100.0)
        });
        let total_ram_gib = (status.total_phys > 0).then_some(status.total_phys as f64 / GIB);
        Some(GlobalMemoryReading {
            free_ram_pct,
            commit_pct,
            total_ram_gib,
        })
    }

    fn active_group_counts() -> Vec<u32> {
        // SAFETY: Parameterless Win32 query returning active processor group count.
        let groups = unsafe { GetActiveProcessorGroupCount() };
        (0..groups)
            .map(|group| {
                // SAFETY: `group` is strictly below the active group count returned by Windows.
                unsafe { GetActiveProcessorCount(group) }
            })
            .collect()
    }

    pub(super) fn discover_windows_topology() -> DiscoveredTopology {
        let topo = query_topology();
        let group_counts = active_group_counts();
        build_discovered_topology(&topo, &group_counts)
    }

    pub(super) fn build_discovered_topology(
        topo: &CpuTopology,
        group_counts: &[u32],
    ) -> DiscoveredTopology {
        let mut group_offsets = Vec::with_capacity(group_counts.len());
        let mut running = 0usize;
        for &count in group_counts {
            group_offsets.push(running);
            running = running.saturating_add(count as usize);
        }

        let flat_id = |group: u16, bit: u8| -> Option<usize> {
            let base = *group_offsets.get(usize::from(group))?;
            let limit = *group_counts.get(usize::from(group))?;
            if u32::from(bit) < limit {
                Some(base + usize::from(bit))
            } else {
                None
            }
        };

        let mut group_cpu_to_logical = BTreeMap::new();
        for (group, &count) in group_counts.iter().enumerate() {
            for proc_idx in 0..count {
                if let (Ok(g), Ok(p)) = (u16::try_from(group), u8::try_from(proc_idx)) {
                    if let Some(id) = flat_id(g, p) {
                        group_cpu_to_logical.insert((g, p), id);
                    }
                }
            }
        }

        let mut cpu_to_physical_core = BTreeMap::new();
        let mut smt_pairs = Vec::new();
        let mut core_cpus_all = BTreeSet::new();

        for (core_idx, core) in topo.physical_cores.iter().enumerate() {
            let mut siblings = Vec::new();
            for gm in &core.masks {
                let mut mask = gm.mask;
                while mask != 0 {
                    let bit = mask.trailing_zeros() as u8;
                    mask &= mask - 1;
                    if let Some(id) = flat_id(gm.group, bit) {
                        siblings.push(id);
                    }
                }
            }
            siblings.sort_unstable();
            siblings.dedup();
            for &id in &siblings {
                if let Ok(core_u32) = u32::try_from(core_idx) {
                    cpu_to_physical_core.insert(id, core_u32);
                }
                core_cpus_all.insert(id);
            }
            if siblings.len() == 2 {
                smt_pairs.push((siblings[0], siblings[1]));
            }
        }
        smt_pairs.sort_unstable();

        let mut cpu_to_ccx = BTreeMap::new();
        let mut ccx_conflict = false;
        for (ccx_idx, ccx) in topo.ccx_groups.iter().enumerate() {
            for gm in &ccx.masks {
                let mut mask = gm.mask;
                while mask != 0 {
                    let bit = mask.trailing_zeros() as u8;
                    mask &= mask - 1;
                    if let Some(id) = flat_id(gm.group, bit) {
                        if let Some(prev) = cpu_to_ccx.insert(id, ccx_idx) {
                            if prev != ccx_idx {
                                ccx_conflict = true;
                            }
                        }
                    }
                }
            }
        }

        let logical_cpus = topo
            .logical_processor_count
            .map(|c| c as usize)
            .filter(|&c| c > 0);

        let ccx_topology = if !topo.ccx_groups.is_empty()
            && !cpu_to_ccx.is_empty()
            && !ccx_conflict
            && !core_cpus_all.is_empty()
            && core_cpus_all.iter().all(|id| cpu_to_ccx.contains_key(id))
            && logical_cpus.is_none_or(|n| cpu_to_ccx.len() == n)
        {
            let pairs: Vec<(usize, usize)> = cpu_to_ccx.into_iter().collect();
            Some(CcxTopology::from_cpu_ccx_pairs(&pairs))
        } else {
            None
        };

        DiscoveredTopology {
            ccx_topology,
            smt_pairs,
            logical_cpus,
            cpu_brand: detect_cpu_brand(),
            cpu_family: detect_cpu_family(),
            cpu_to_physical_core,
            group_cpu_to_logical,
            warnings: topo.warnings.clone(),
        }
    }

    fn detect_cpu_family() -> Option<u32> {
        #[cfg(target_arch = "x86_64")]
        {
            let eax = std::arch::x86_64::__cpuid(1).eax;
            let base_family = (eax >> 8) & 0xF;
            let ext_family = (eax >> 20) & 0xFF;
            let family = if base_family == 0xF {
                base_family + ext_family
            } else {
                base_family
            };
            Some(family)
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            None
        }
    }

    fn detect_cpu_brand() -> Option<String> {
        #[cfg(target_arch = "x86_64")]
        {
            let max_ext = std::arch::x86_64::__cpuid(0x8000_0000).eax;
            if max_ext < 0x8000_0004 {
                return None;
            }
            let mut bytes = [0u8; 48];
            for (idx, leaf) in [0x8000_0002u32, 0x8000_0003, 0x8000_0004]
                .into_iter()
                .enumerate()
            {
                let res = std::arch::x86_64::__cpuid(leaf);
                let base = idx * 16;
                bytes[base..base + 4].copy_from_slice(&res.eax.to_le_bytes());
                bytes[base + 4..base + 8].copy_from_slice(&res.ebx.to_le_bytes());
                bytes[base + 8..base + 12].copy_from_slice(&res.ecx.to_le_bytes());
                bytes[base + 12..base + 16].copy_from_slice(&res.edx.to_le_bytes());
            }
            let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
            let raw = std::str::from_utf8(&bytes[..end]).ok()?.trim();
            let compact = raw
                .strip_prefix("AMD ")
                .unwrap_or(raw)
                .split(" 6-Core")
                .next()
                .unwrap_or(raw)
                .split(" 8-Core")
                .next()
                .unwrap_or(raw)
                .split(" 12-Core")
                .next()
                .unwrap_or(raw)
                .split(" 16-Core")
                .next()
                .unwrap_or(raw)
                .trim();
            (!compact.is_empty()).then(|| compact.to_owned())
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            None
        }
    }

    fn duplicate_current_handle(raw: RawHandle) -> io::Result<SafeHandle> {
        let mut dup = ptr::null_mut();
        // SAFETY: `GetCurrentProcess` returns a valid pseudo-handle; `raw` is a live handle owned by
        // the caller for the duration of this call; `dup` is writable output storage.
        let ok = unsafe {
            let current = GetCurrentProcess();
            DuplicateHandle(current, raw, current, &mut dup, 0, 0, DUPLICATE_SAME_ACCESS)
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: A successful DuplicateHandle call returns a uniquely owned CloseHandle-compatible handle.
        unsafe { SafeHandle::from_raw_owned(dup) }
            .ok_or_else(|| io::Error::other("DuplicateHandle returned an invalid handle"))
    }

    pub(super) struct NativeTargetHandles {
        query_handle: SafeHandle,
        memory_handle: Option<SafeHandle>,
    }

    impl NativeTargetHandles {
        pub(super) fn from_attached(target: &TargetProcess) -> Result<Self> {
            let query_handle = duplicate_current_handle(target.as_raw_handle())
                .context("duplicate attached target handle")?;
            let memory_handle = match open_process(target.pid, ProcessAccess::ReadMemory) {
                Ok(ProcessOpen::Opened(mem)) => {
                    // SAFETY: Both retained handles are live throughout CompareObjectHandles.
                    let same = unsafe {
                        CompareObjectHandles(query_handle.as_raw_handle(), mem.as_raw_handle()) != 0
                    };
                    same.then_some(mem)
                }
                Ok(ProcessOpen::AccessDenied | ProcessOpen::NotFound) | Err(_) => None,
            };
            Ok(Self {
                query_handle,
                memory_handle,
            })
        }

        pub(super) fn from_child(child: &std::process::Child) -> Result<Self> {
            let raw = child.as_raw_handle();
            let query_handle =
                duplicate_current_handle(raw).context("duplicate launched child handle")?;
            let memory_handle = duplicate_current_handle(raw).ok();
            Ok(Self {
                query_handle,
                memory_handle,
            })
        }

        fn best_handle(&self) -> &SafeHandle {
            self.memory_handle.as_ref().unwrap_or(&self.query_handle)
        }

        pub(super) fn is_alive(&self) -> Result<bool> {
            // SAFETY: `query_handle` is live with SYNCHRONIZE access; 0ms wait does not block.
            match unsafe { WaitForSingleObject(self.query_handle.as_raw_handle(), 0) } {
                WAIT_OBJECT_0 => Ok(false),
                WAIT_TIMEOUT => Ok(true),
                _ => Err(io::Error::last_os_error()).context("check retained target liveness"),
            }
        }

        pub(super) fn wait_for_exit(&self, duration: Duration) -> Result<bool> {
            let started = Instant::now();
            loop {
                let remaining = duration.saturating_sub(started.elapsed());
                let ms = remaining.as_millis().min(u128::from(u32::MAX - 1)) as u32;
                // SAFETY: `query_handle` is live with SYNCHRONIZE access.
                match unsafe { WaitForSingleObject(self.query_handle.as_raw_handle(), ms) } {
                    WAIT_OBJECT_0 => return Ok(true),
                    WAIT_TIMEOUT => {
                        if remaining <= Duration::from_millis(u64::from(ms))
                            || started.elapsed() >= duration
                        {
                            return Ok(false);
                        }
                    }
                    _ => {
                        return Err(io::Error::last_os_error()).context("wait for retained target");
                    }
                }
            }
        }
    }

    pub(super) struct IoDeltaSample {
        pub read_bytes: f64,
        pub read_ops: f64,
        pub write_bytes: f64,
        pub write_ops: f64,
        pub elapsed_sec: f64,
    }

    pub(super) struct ThreadIntervalStats {
        pub ctx_switches: Option<(u64, f64)>,
        pub observed_threads: u64,
        pub sync_waiting_threads: u64,
        pub wait_reasons: BTreeMap<&'static str, u64>,
    }

    pub(super) struct NativeSamplerState {
        pub sys_perf: SystemPerfSampler,
        pub gpu: GpuSampler,
        pub page_reads: Option<SystemPageReads>,
        pub(super) thread_sampler: ThreadSampler,
        thread_samples: Vec<ThreadSummarySample>,
        process_cpu_samples: Vec<ProcessCpuSample>,
        prev_io: Option<(IoCounters, Instant)>,
        present_etw: Option<
            Result<
                crate::win32::present_etw::PresentEtwMonitor,
                crate::win32::present_etw::PresentEtwError,
            >,
        >,
    }

    impl NativeSamplerState {
        pub(super) fn new() -> Self {
            Self {
                sys_perf: SystemPerfSampler::new(),
                gpu: GpuSampler::new(),
                page_reads: SystemPageReads::new().ok(),
                thread_sampler: ThreadSampler::default(),
                thread_samples: Vec::new(),
                process_cpu_samples: Vec::new(),
                prev_io: None,
                present_etw: None,
            }
        }

        pub(super) fn sample_present_etw(
            &mut self,
            pid: Option<u32>,
            telemetry: Option<crate::win32::present_etw::SpikeTelemetrySample>,
        ) -> Option<crate::headless::PresentEtwSummary> {
            let Some(pid) = pid else {
                self.present_etw = None;
                return None;
            };
            let state = self
                .present_etw
                .get_or_insert_with(crate::win32::present_etw::PresentEtwMonitor::start_checked);
            match state {
                Ok(mon) => {
                    mon.set_target_pid(Some(pid));
                    if let Some(sample) = telemetry {
                        mon.record_telemetry_sample(sample);
                    }
                    mon.snapshot(Some(pid))
                }
                Err(err) => Some(crate::headless::PresentEtwSummary::degraded(
                    err.to_string(),
                )),
            }
        }

        fn to_cpu_entries(samples: &[ProcessCpuSample]) -> Vec<ProcessCpuEntry> {
            samples
                .iter()
                .map(|s| ProcessCpuEntry {
                    pid: s.pid,
                    creation_time_100ns: s.creation_time_100ns,
                    name: s.name.clone(),
                    total_cpu_100ns: s.total_cpu_100ns,
                })
                .collect()
        }

        pub(super) fn sample_all_process_cpu(&mut self) -> Option<Vec<ProcessCpuEntry>> {
            self.thread_sampler
                .sample_process_cpu_into(&mut self.process_cpu_samples)
                .ok()?;
            Some(Self::to_cpu_entries(&self.process_cpu_samples))
        }

        pub(super) fn begin(
            &mut self,
            target: Option<&RetainedTarget>,
        ) -> Option<Vec<ProcessCpuEntry>> {
            let _ = self.sys_perf.sample_reused();
            let _ = self.gpu.sample();
            if let Some(target) = target {
                if target.is_alive().unwrap_or(false) {
                    if let Ok(io_counters) = read_process_io(target.inner.best_handle()) {
                        self.prev_io = Some((io_counters, Instant::now()));
                    }
                    let ok = self
                        .thread_sampler
                        .sample_process_summary_and_cpu_into(
                            target.pid,
                            &mut self.thread_samples,
                            &mut self.process_cpu_samples,
                            true,
                        )
                        .is_ok();
                    let _ = self.sample_present_etw(Some(target.pid), None);
                    return ok.then(|| Self::to_cpu_entries(&self.process_cpu_samples));
                }
            }
            self.sample_all_process_cpu()
        }

        pub(super) fn sample_target_io(
            &mut self,
            target: &NativeTargetHandles,
        ) -> Option<IoDeltaSample> {
            let now = Instant::now();
            let current = read_process_io(target.best_handle()).ok()?;
            let prev = self.prev_io.replace((current, now))?;
            let elapsed = now.checked_duration_since(prev.1)?;
            let rates = current.rates_since(prev.0, elapsed)?;
            let secs = elapsed.as_secs_f64();
            Some(IoDeltaSample {
                read_bytes: rates.read_bytes_per_sec * secs,
                read_ops: rates.read_operations_per_sec * secs,
                write_bytes: rates.write_bytes_per_sec * secs,
                write_ops: rates.write_operations_per_sec * secs,
                elapsed_sec: secs,
            })
        }

        pub(super) fn sample_target_process_and_threads(
            &mut self,
            pid: u32,
            elapsed: Duration,
        ) -> (
            Option<crate::win32::threads::ProcessOsInfo>,
            Option<ThreadIntervalStats>,
            Option<Vec<ProcessCpuEntry>>,
        ) {
            let Ok(os_info) = self.thread_sampler.sample_process_summary_and_cpu_into(
                pid,
                &mut self.thread_samples,
                &mut self.process_cpu_samples,
                true,
            ) else {
                return (None, None, None);
            };
            let proc_cpu = Some(Self::to_cpu_entries(&self.process_cpu_samples));
            let samples = &self.thread_samples;
            if samples.is_empty() {
                return (os_info, None, proc_cpu);
            }
            let mut ctx_total = 0u64;
            let mut any_ctx_delta = false;
            let mut sync_waiting = 0u64;
            let mut wait_reasons = BTreeMap::new();

            for sample in samples {
                if let Some(delta) = sample.context_switch_delta {
                    ctx_total = ctx_total.saturating_add(u64::from(delta));
                    any_ctx_delta = true;
                }
                if matches!(sample.state, ThreadState::Waiting | ThreadState::GateWait) {
                    if let Some(reason) = sample.wait_reason {
                        let (label, is_sync) = describe_wait_reason(reason);
                        if is_sync {
                            sync_waiting += 1;
                        }
                        *wait_reasons.entry(label).or_insert(0) += 1;
                    }
                }
            }

            let secs = elapsed.as_secs_f64();
            let ctx_switches = (any_ctx_delta && secs > 0.0).then_some((ctx_total, secs));
            (
                os_info,
                Some(ThreadIntervalStats {
                    ctx_switches,
                    observed_threads: samples.len() as u64,
                    sync_waiting_threads: sync_waiting,
                    wait_reasons,
                }),
                proc_cpu,
            )
        }
    }

    pub(super) struct TargetMemoryDetail {
        pub ws_mib: f64,
        pub peak_ws_mib: f64,
        pub commit_mib: f64,
        pub peak_commit_mib: f64,
        pub page_fault_count: u32,
    }

    pub(super) fn query_target_memory_detail(
        target: &NativeTargetHandles,
    ) -> Option<TargetMemoryDetail> {
        let mem = process_memory(target.best_handle()).ok()?;
        Some(TargetMemoryDetail {
            ws_mib: mem.working_set_bytes as f64 / MIB,
            peak_ws_mib: mem.peak_working_set_bytes as f64 / MIB,
            commit_mib: mem.pagefile_usage_bytes as f64 / MIB,
            peak_commit_mib: mem.peak_pagefile_usage_bytes as f64 / MIB,
            page_fault_count: mem.page_fault_count,
        })
    }

    pub(super) fn query_target_affinity(target: &NativeTargetHandles) -> Option<u64> {
        let aff = process_affinity(target.best_handle()).ok()?;
        u64::try_from(aff.process_mask).ok()
    }

    pub(super) fn query_target_priority(target: &NativeTargetHandles) -> Option<String> {
        let raw = process_priority(target.best_handle()).ok()?;
        Some(priority_class_name(raw))
    }

    pub(super) fn query_target_ecoqos(target: &NativeTargetHandles) -> Option<bool> {
        match process_ecoqos(target.best_handle()).ok()? {
            EcoQos::Enabled => Some(true),
            EcoQos::Disabled | EcoQos::SystemManaged => Some(false),
        }
    }

    pub(super) fn query_target_lock_memory(target: &NativeTargetHandles) -> Option<bool> {
        match lock_memory_privilege(&target.query_handle).ok()? {
            PrivilegeState::Enabled => Some(true),
            PrivilegeState::Disabled | PrivilegeState::Absent => Some(false),
        }
    }

    pub(super) fn capture_va_snapshot(target: &NativeTargetHandles) -> Option<VaSnapshot> {
        let handle = target.memory_handle.as_ref()?;
        let scan = scan_va_map(handle).ok()?;
        let complete = matches!(scan.stop, VaScanStop::Complete)
            && scan.failed_page_queries == 0
            && !scan.page_budget_exhausted;
        let va_map = VaMapBreakdown {
            private_rw_2m_mib: scan.private_rw.bytes_2m as f64 / MIB,
            private_rw_4k_mib: scan.private_rw.bytes_4k as f64 / MIB,
            jit_2m_mib: scan.private_jit.bytes_2m as f64 / MIB,
            jit_4k_mib: scan.private_jit.bytes_4k as f64 / MIB,
            mapped_2m_mib: scan.mapped.bytes_2m as f64 / MIB,
            mapped_4k_mib: scan.mapped.bytes_4k as f64 / MIB,
            image_2m_mib: scan.image.bytes_2m as f64 / MIB,
            image_4k_mib: scan.image.bytes_4k as f64 / MIB,
        };
        let total_2m_bytes = scan
            .private_rw
            .bytes_2m
            .saturating_add(scan.private_jit.bytes_2m)
            .saturating_add(scan.mapped.bytes_2m)
            .saturating_add(scan.image.bytes_2m)
            .saturating_add(scan.other.bytes_2m);
        let private_rw_reserved_bytes = scan
            .private_rw
            .bytes_4k
            .saturating_add(scan.private_rw.bytes_2m)
            .saturating_add(scan.private_rw.unknown_bytes);
        Some(VaSnapshot {
            va_map,
            private_rw_reserved_mib: private_rw_reserved_bytes as f64 / MIB,
            private_rw_huge_2mib_mib: scan.private_rw.bytes_2m as f64 / MIB,
            target_huge_mib: complete.then_some(total_2m_bytes as f64 / MIB),
            complete,
        })
    }

    pub(super) fn priority_class_name(raw: u32) -> String {
        match raw {
            IDLE_PRIORITY_CLASS => "IDLE_PRIORITY_CLASS".into(),
            BELOW_NORMAL_PRIORITY_CLASS => "BELOW_NORMAL_PRIORITY_CLASS".into(),
            NORMAL_PRIORITY_CLASS => "NORMAL_PRIORITY_CLASS".into(),
            ABOVE_NORMAL_PRIORITY_CLASS => "ABOVE_NORMAL_PRIORITY_CLASS".into(),
            HIGH_PRIORITY_CLASS => "HIGH_PRIORITY_CLASS".into(),
            REALTIME_PRIORITY_CLASS => "REALTIME_PRIORITY_CLASS".into(),
            other => format!("0x{other:X}"),
        }
    }

    fn describe_wait_reason(reason: WaitReason) -> (&'static str, bool) {
        match reason.0 {
            0 => ("Executive", true),
            1 => ("FreePage", false),
            2 => ("PageIn", false),
            3 => ("PoolAllocation", false),
            4 => ("DelayExecution", false),
            5 => ("Suspended", false),
            6 => ("UserRequest", true),
            7 => ("WrExecutive", true),
            8 => ("WrFreePage", false),
            9 => ("WrPageIn", false),
            10 => ("WrPoolAllocation", false),
            11 => ("WrDelayExecution", false),
            12 => ("WrSuspended", false),
            13 => ("WrUserRequest", true),
            14 => ("WrEventPair", true),
            15 => ("WrQueue", true),
            16 => ("WrLpcReceive", false),
            17 => ("WrLpcReply", false),
            18 => ("WrVirtualMemory", false),
            19 => ("WrPageOut", false),
            20 => ("WrRendezvous", true),
            21 => ("WrKeyedEvent", true),
            22 => ("WrTerminated", false),
            23 => ("WrProcessInSwap", false),
            24 => ("WrCpuRateControl", false),
            25 => ("WrCalloutStack", false),
            26 => ("WrKernel", false),
            27 => ("WrResource", true),
            28 => ("WrPushLock", true),
            29 => ("WrMutex", true),
            30 => ("WrQuantumEnd", false),
            31 => ("WrDispatchInt", false),
            32 => ("WrPreempted", false),
            33 => ("WrYieldExecution", false),
            34 => ("WrFastMutex", true),
            35 => ("WrGuardedMutex", true),
            36 => ("WrRundown", false),
            37 => ("WrAlertByThreadId", true),
            38 => ("WrDeferredPreempt", false),
            _ => ("OtherWait", false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        calibrate::{BranchConfig, MemoryTier, TierConfig, DEFAULT_SEED},
        headless::{run_headless_capture, CaptureRequest},
        pmu::contention::{
            apply_confirmed_eviction, classify_occupant, EvictionExecutor, PmcOccupant,
        },
    };
    use std::io::Cursor;

    struct FakeMonitor {
        exits_on_call: VecDeque<bool>,
    }

    impl FakeMonitor {
        fn new(seq: &[bool]) -> Self {
            Self {
                exits_on_call: seq.iter().copied().collect(),
            }
        }
    }

    impl TargetMonitor for FakeMonitor {
        fn check_exited(&mut self) -> Result<bool> {
            Ok(self.exits_on_call.pop_front().unwrap_or(false))
        }
    }

    enum ScriptStep {
        EmptyRunning,
        EmptyEof,
        Sample(Box<PmuSample>),
        Contention(PmcContentionReport),
    }

    impl ScriptStep {
        fn sample(sample: PmuSample) -> Self {
            Self::Sample(Box::new(sample))
        }
    }

    struct ScriptedPmuBackend {
        steps: VecDeque<ScriptStep>,
        running: bool,
    }

    impl ScriptedPmuBackend {
        fn new(steps: Vec<ScriptStep>) -> Self {
            Self {
                steps: steps.into(),
                running: false,
            }
        }
    }

    impl PmuBackend for ScriptedPmuBackend {
        fn start(&mut self) -> Result<()> {
            self.running = true;
            Ok(())
        }

        fn stop(&mut self) -> Result<()> {
            self.running = false;
            Ok(())
        }

        fn pause(&mut self) -> Result<()> {
            self.running = false;
            Ok(())
        }

        fn resume(&mut self) -> Result<()> {
            self.running = true;
            Ok(())
        }

        fn is_running(&self) -> bool {
            self.running
        }

        fn poll_sample(&mut self) -> Result<Option<PmuSample>> {
            if !self.running {
                return Ok(None);
            }
            match self.steps.pop_front() {
                Some(ScriptStep::EmptyRunning) => Ok(None),
                Some(ScriptStep::EmptyEof) | None => {
                    self.running = false;
                    Ok(None)
                }
                Some(ScriptStep::Sample(sample)) => Ok(Some(*sample)),
                Some(ScriptStep::Contention(report)) => {
                    self.running = false;
                    Err(anyhow::Error::new(LiveContentionError(report)))
                }
            }
        }
    }

    fn fixture_sample(timestamp_ms: u64, interval_sec: u64) -> PmuSample {
        PmuSample::new(
            timestamp_ms,
            Some(
                "cpu,inst,aperf,mperf,dc_dem_l3,dc_dem_dram\n\
                 0,3000000000,3000000000,3000000000,100000,50000\n\
                 1,3000000000,3000000000,3000000000,100000,50000\n"
                    .into(),
            ),
            Some("ccx,l3_access,l3_miss,l3_lat,l3_mtype\n0,500000,50000,100000,40000\n".into()),
            interval_sec,
            None,
        )
    }

    fn fast_calibration_config() -> CalibrationConfig {
        CalibrationConfig {
            seed: DEFAULT_SEED,
            tiers: vec![
                TierConfig {
                    tier: MemoryTier::L1,
                    working_set_bytes: 4 * 1024,
                    warmup_steps: 256,
                    steps_per_round: 2_048,
                    rounds: 3,
                },
                TierConfig {
                    tier: MemoryTier::L2,
                    working_set_bytes: 16 * 1024,
                    warmup_steps: 256,
                    steps_per_round: 2_048,
                    rounds: 3,
                },
                TierConfig {
                    tier: MemoryTier::L3,
                    working_set_bytes: 64 * 1024,
                    warmup_steps: 256,
                    steps_per_round: 2_048,
                    rounds: 3,
                },
                TierConfig {
                    tier: MemoryTier::Dram,
                    working_set_bytes: 256 * 1024,
                    warmup_steps: 256,
                    steps_per_round: 2_048,
                    rounds: 3,
                },
            ],
            branch: BranchConfig {
                pattern_len: 512,
                warmup_passes: 1,
                passes_per_round: 2,
                rounds: 3,
            },
        }
    }

    fn temp_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = env::temp_dir().join(format!(
            "zen2top-live-test-{name}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn temporary_empty_polls_wait_for_samples_and_stop_on_eof() {
        let backend = ScriptedPmuBackend::new(vec![
            ScriptStep::EmptyRunning,
            ScriptStep::EmptyRunning,
            ScriptStep::sample(fixture_sample(10_000, 1)),
            ScriptStep::EmptyRunning,
            ScriptStep::sample(fixture_sample(11_000, 1)),
            ScriptStep::EmptyEof,
        ]);
        let mut coordinator = PmuCoordinator::new(backend);
        let policy = PollPolicy {
            max_consecutive_empty_polls: 10,
            empty_poll_delay: Duration::ZERO,
        };
        let outcome = collect_live_pmu_session::<_, FakeMonitor>(
            &mut coordinator,
            None,
            None,
            None,
            5,
            1,
            policy,
        )
        .unwrap();

        match outcome {
            LivePmuLoopOutcome::Completed {
                samples,
                target_missing_or_exited,
                target_exited_early,
                ..
            } => {
                assert_eq!(samples.len(), 2);
                assert_eq!(samples[0].timestamp_ms, 10_000);
                assert_eq!(samples[1].timestamp_ms, 11_000);
                assert!(!target_missing_or_exited);
                assert!(!target_exited_early);
            }
            LivePmuLoopOutcome::Contention { .. } => panic!("unexpected contention"),
        }
        assert!(!coordinator.backend().is_running());
    }

    #[test]
    fn subsecond_live_capture_honors_duration_and_rejects_mismatched_interval() {
        let policy = PollPolicy {
            max_consecutive_empty_polls: 4,
            empty_poll_delay: Duration::ZERO,
        };
        let make_sample = |timestamp_ms, interval_ms| {
            fixture_sample(timestamp_ms, 1).with_interval_ms(interval_ms)
        };
        let mut coordinator = PmuCoordinator::new(ScriptedPmuBackend::new(
            (1..=101)
                .map(|i| ScriptStep::sample(make_sample(1_000 + i * 10, 10)))
                .collect(),
        ));
        let outcome = collect_live_pmu_session_ms::<_, FakeMonitor>(
            &mut coordinator,
            None,
            None,
            None,
            1,
            10,
            policy,
        )
        .unwrap();
        let LivePmuLoopOutcome::Completed { samples, .. } = outcome else {
            panic!("expected Completed");
        };
        assert_eq!(samples.len(), 100);
        assert_eq!(samples.last().unwrap().timestamp_ms, 2_000);
        assert!(!coordinator.backend().is_running());

        let mut coordinator =
            PmuCoordinator::new(ScriptedPmuBackend::new(vec![ScriptStep::sample(
                make_sample(1_016, 16),
            )]));
        let error = collect_live_pmu_session_ms::<_, FakeMonitor>(
            &mut coordinator,
            None,
            None,
            None,
            1,
            10,
            policy,
        )
        .unwrap_err();
        assert!(error
            .to_string()
            .contains("16 ms observed, 10 ms requested"));
        assert!(!coordinator.backend().is_running());
    }

    #[test]
    fn early_exit_before_vs_after_valid_pmu_samples() {
        let policy = PollPolicy {
            max_consecutive_empty_polls: 5,
            empty_poll_delay: Duration::ZERO,
        };

        // Case 1: target exits before first sample -> target_missing_or_exited = true (exit 2)
        let mut coord1 = PmuCoordinator::new(ScriptedPmuBackend::new(vec![ScriptStep::sample(
            fixture_sample(10_000, 1),
        )]));
        let mut mon1 = FakeMonitor::new(&[true]);
        let out1 = collect_live_pmu_session(&mut coord1, None, None, Some(&mut mon1), 5, 1, policy)
            .unwrap();
        match out1 {
            LivePmuLoopOutcome::Completed {
                samples,
                target_missing_or_exited,
                target_exited_early,
                ..
            } => {
                assert!(samples.is_empty());
                assert!(target_missing_or_exited);
                assert!(!target_exited_early);
            }
            _ => panic!("expected Completed"),
        }

        // Case 2: target alive for sample 1, exits right after -> preserve sample, exit 0 + exited_early
        let mut coord2 = PmuCoordinator::new(ScriptedPmuBackend::new(vec![
            ScriptStep::sample(fixture_sample(10_000, 1)),
            ScriptStep::sample(fixture_sample(11_000, 1)),
        ]));
        let mut mon2 = FakeMonitor::new(&[false, true]);
        let out2 = collect_live_pmu_session(&mut coord2, None, None, Some(&mut mon2), 5, 1, policy)
            .unwrap();
        match out2 {
            LivePmuLoopOutcome::Completed {
                samples,
                target_missing_or_exited,
                target_exited_early,
                ..
            } => {
                assert_eq!(samples.len(), 1);
                assert!(!target_missing_or_exited);
                assert!(target_exited_early);

                let req = CaptureRequest {
                    topology: Some(CcxTopology::from_cpu_ccx_pairs(&[(0, 0), (1, 0)])),
                    smt_pairs: vec![(0, 1)],
                    duration_sec: 5,
                    interval_sec: Some(1),
                    preset: "balanced".into(),
                    target_exited_early: true,
                    ..Default::default()
                };
                let mut replay = PmuCoordinator::new(ReplayPmuBackend::new(samples));
                let (code, report) =
                    run_headless_capture(&req, Some(&mut replay), None, None).unwrap();
                assert_eq!(code.as_i32(), 0);
                assert!(report.target.exited_early);
                assert_eq!(report.meta.sample_count, 1);
            }
            _ => panic!("expected Completed"),
        }
    }

    #[test]
    fn contention_from_pmu_backend_yields_structured_report_and_exit_3() {
        let occupant = classify_occupant(
            PmcOccupantKind::EtwPmcSession,
            "BusyEtw",
            None,
            None,
            Some("BusyEtw".into()),
        );
        let contention = PmcContentionReport {
            detected: true,
            occupants: vec![occupant],
            summary: "Busy PMCs".into(),
            remediation: "Close BusyEtw or use --no-pmu".into(),
        };
        let mut coord = PmuCoordinator::new(ScriptedPmuBackend::new(vec![ScriptStep::Contention(
            contention.clone(),
        )]));
        let out = collect_live_pmu_session::<_, FakeMonitor>(
            &mut coord,
            None,
            None,
            None,
            5,
            1,
            PollPolicy::default(),
        )
        .unwrap();
        match out {
            LivePmuLoopOutcome::Contention { report, .. } => {
                assert_eq!(report, contention);
                let req = CaptureRequest {
                    contention: Some(report),
                    ..Default::default()
                };
                let (code, capture) =
                    run_headless_capture::<ReplayPmuBackend>(&req, None, None, None).unwrap();
                assert_eq!(code.as_i32(), 3);
                assert_eq!(capture.meta.evidence_gate_reason, "pmc_contention");
                assert_eq!(capture.meta.pmc_contention, Some(contention));
            }
            _ => panic!("expected Contention"),
        }
    }

    #[test]
    fn uprof_discovery_respects_env_override_path_program_files_and_missing_error() {
        let root = temp_dir("uprof-discover");
        let env_exe = root.join("custom-uprof.exe");
        let path_dir = root.join("path-bin");
        let pf_root = root.join("pf");
        let old_ver = pf_root.join("AMD").join("AMDuProf_5.0").join("bin");
        let new_ver = pf_root.join("AMD").join("AMDuProf_6.0").join("bin");
        fs::create_dir_all(&path_dir).unwrap();
        fs::create_dir_all(&old_ver).unwrap();
        fs::create_dir_all(&new_ver).unwrap();
        fs::write(&env_exe, b"stub").unwrap();
        let path_exe = path_dir.join("AMDuProfPcm.exe");
        fs::write(&path_exe, b"stub").unwrap();
        let old_exe = old_ver.join("AMDuProfPcm.exe");
        let new_exe = new_ver.join("AMDuProfPcm.exe");
        fs::write(&old_exe, b"stub").unwrap();
        fs::write(&new_exe, b"stub").unwrap();

        // 1. Explicit env override wins.
        let found = discover_uprof_pcm_in(
            Some(env_exe.as_os_str()),
            Some(path_dir.as_os_str()),
            std::slice::from_ref(&pf_root),
        )
        .unwrap();
        assert_eq!(found, env_exe);

        // 2. Invalid env override errors cleanly without falling back.
        let missing = root.join("missing.exe");
        let err = discover_uprof_pcm_in(
            Some(missing.as_os_str()),
            Some(path_dir.as_os_str()),
            std::slice::from_ref(&pf_root),
        )
        .unwrap_err();
        assert!(err.to_string().contains("--no-pmu"));

        // 3. PATH wins over ProgramFiles.
        let found = discover_uprof_pcm_in(
            None,
            Some(path_dir.as_os_str()),
            std::slice::from_ref(&pf_root),
        )
        .unwrap();
        assert_eq!(found, path_exe);

        // 4. ProgramFiles prefers newer version.
        let found = discover_uprof_pcm_in(None, None, std::slice::from_ref(&pf_root)).unwrap();
        assert_eq!(found, new_exe);

        // 5. Missing everywhere returns actionable error.
        let err = discover_uprof_pcm_in(None, None, &[]).unwrap_err();
        assert!(err.to_string().contains("AMDuProfPcm.exe"));
        assert!(err.to_string().contains("--no-pmu"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn calibrate_persists_calibrated_config_and_rejects_output_alias() {
        let root = temp_dir("calibrate");
        let config_path = root.join("nested").join("config.toml");
        let mut stdout = Vec::new();
        let report = run_calibrate_with_config(
            &config_path,
            None,
            false,
            &fast_calibration_config(),
            &mut stdout,
        )
        .unwrap();
        assert!(report.l1.latency_ns > 0.0);
        let text = String::from_utf8(stdout).unwrap();
        assert!(text.contains("Saved calibration to"));
        let saved = parse_config(&fs::read_to_string(&config_path).unwrap()).unwrap();
        assert!(saved.calibrated);

        // Output alias between --json-report and --config must be rejected.
        let mut out2 = Vec::new();
        let err = run_calibrate_with_config(
            &config_path,
            Some(&config_path),
            false,
            &fast_calibration_config(),
            &mut out2,
        )
        .unwrap_err();
        assert!(err.to_string().contains("aliases config"));

        // JSON report to stdout works cleanly.
        let mut out3 = Vec::new();
        run_calibrate_with_config(
            &config_path,
            None,
            true,
            &fast_calibration_config(),
            &mut out3,
        )
        .unwrap();
        let decoded: CalibrationReport = serde_json::from_slice(&out3).unwrap();
        assert_eq!(decoded.schema_version, 1);

        let _ = fs::remove_dir_all(&root);
    }

    struct RecordingExecutor {
        evicted: Vec<String>,
    }

    impl EvictionExecutor for RecordingExecutor {
        fn evict_occupant(&mut self, occupant: &PmcOccupant) -> Result<()> {
            self.evicted.push(occupant.name.clone());
            Ok(())
        }
    }

    #[test]
    fn unlock_pmc_enforces_default_no_confirmed_eviction_and_critical_refusal() {
        let evictable = classify_occupant(
            PmcOccupantKind::EtwPmcSession,
            "TestPmcSession",
            None,
            None,
            Some("TestPmcSession".into()),
        );
        let report = PmcContentionReport {
            detected: true,
            occupants: vec![evictable.clone()],
            summary: "Test contention".into(),
            remediation: "Stop TestPmcSession".into(),
        };

        // 1. Default-No on empty, "n", EOF, garbage: zero evictions.
        for raw_input in ["\n", "n\n", "no\n", "", "maybe\n"] {
            let mut input = Cursor::new(raw_input.as_bytes());
            let mut output = Vec::new();
            let mut exec = RecordingExecutor {
                evicted: Vec::new(),
            };
            let outcome = run_unlock_pmc_flow(report.clone(), &mut input, &mut output, |state| {
                apply_confirmed_eviction(state, false, &mut exec)
            })
            .unwrap();
            assert_eq!(outcome.decision, EvictionDecision::Declined);
            assert!(outcome.had_evictable);
            assert!(exec.evicted.is_empty());
        }

        // 2. Explicit "y" confirms eviction.
        let mut input = Cursor::new(b"y\n".as_slice());
        let mut output = Vec::new();
        let mut exec = RecordingExecutor {
            evicted: Vec::new(),
        };
        let outcome = run_unlock_pmc_flow(report.clone(), &mut input, &mut output, |state| {
            apply_confirmed_eviction(state, false, &mut exec)
        })
        .unwrap();
        assert_eq!(outcome.decision, EvictionDecision::ConfirmedEvict);
        assert_eq!(exec.evicted, vec!["TestPmcSession"]);
        let rendered = String::from_utf8(output).unwrap();
        assert!(rendered.contains("TestPmcSession"));
        assert!(rendered.contains("Stop TestPmcSession"));

        // 3. Critical OS process present -> refused even if user types "yes".
        let critical = classify_occupant(
            PmcOccupantKind::CompetingProcess,
            "lsass.exe",
            Some(600),
            Some(r"C:\Windows\System32\lsass.exe".into()),
            None,
        );
        let mixed_report = PmcContentionReport {
            detected: true,
            occupants: vec![evictable, critical.clone()],
            summary: "Mixed contention".into(),
            remediation: "Manual action required".into(),
        };
        let mut input = Cursor::new(b"yes\n".as_slice());
        let mut output = Vec::new();
        let mut exec = RecordingExecutor {
            evicted: Vec::new(),
        };
        let outcome = run_unlock_pmc_flow(mixed_report, &mut input, &mut output, |state| {
            apply_confirmed_eviction(state, false, &mut exec)
        })
        .unwrap();
        assert_eq!(outcome.decision, EvictionDecision::RefusedCriticalProcess);
        assert!(exec.evicted.is_empty());

        // 4. Only critical/non-evictable occupant -> exits cleanly without prompting or evicting.
        let only_critical = PmcContentionReport {
            detected: true,
            occupants: vec![critical],
            summary: "Critical holder".into(),
            remediation: "Cannot evict".into(),
        };
        let mut input = Cursor::new(b"yes\n".as_slice());
        let mut output = Vec::new();
        let mut called = false;
        let outcome = run_unlock_pmc_flow(only_critical, &mut input, &mut output, |_| {
            called = true;
            Ok(EvictionDecision::ConfirmedEvict)
        })
        .unwrap();
        assert_eq!(outcome.decision, EvictionDecision::RefusedCriticalProcess);
        assert!(!outcome.had_evictable);
        assert!(!called);
    }

    #[test]
    fn interval_result_reuses_vectors_and_clears_stale_metrics() {
        let topology = DiscoveredTopology {
            ccx_topology: Some(CcxTopology::from_cpu_ccx_pairs(&[(0, 0), (1, 0)])),
            logical_cpus: Some(2),
            cpu_to_physical_core: BTreeMap::from([(0, 0), (1, 0)]),
            ..Default::default()
        };
        let mut sampler = LiveWin32Sampler::new(topology);
        let mut old = Win32EtwSummary {
            available_metrics: Vec::with_capacity(16),
            cpu_topology: Vec::with_capacity(4),
            gpu_3d_pct: Some(99.0),
            priority_class: "stale".into(),
            ..Default::default()
        };
        old.available_metrics.push("stale".into());
        let metrics_ptr = old.available_metrics.as_ptr();
        let topology_ptr = old.cpu_topology.as_ptr();
        let accum = CpuAccum {
            idle_sum: 25.0,
            user_sum: 60.0,
            kernel_sum: 15.0,
            count: 1,
            ..Default::default()
        };
        sampler.completed_intervals = 1;
        sampler.cpu_accums.insert(0, accum.clone());
        sampler.cpu_accums.insert(1, accum.clone());
        let result = sampler.take_interval_result_reusing(old);
        let summary = result.win32_etw;
        assert_eq!(
            summary.available_metrics,
            ["cpu_sys_pct", "cpu_topology", "cpu_usr_pct"]
        );
        assert_eq!(summary.cpu_topology.len(), 2);
        assert_eq!(summary.available_metrics.as_ptr(), metrics_ptr);
        assert_eq!(summary.cpu_topology.as_ptr(), topology_ptr);
        assert_eq!(summary.gpu_3d_pct, None);
        assert!(summary.priority_class.is_empty());

        sampler.completed_intervals = 1;
        sampler.cpu_accums.insert(0, accum);
        let result = sampler.take_interval_result_reusing(summary);
        assert_eq!(result.avg_c0_override_pct, Some(75.0));
        let summary = result.win32_etw;
        assert_eq!(summary.available_metrics, ["cpu_sys_pct", "cpu_usr_pct"]);
        assert!(summary.cpu_topology.is_empty());
        assert_eq!(summary.cpu_topology.as_ptr(), topology_ptr);

        let empty = sampler.take_interval_result_reusing(summary).win32_etw;
        assert_eq!(
            empty,
            Win32EtwSummary {
                logical_cpus: Some(2),
                ..Default::default()
            }
        );
        assert_eq!(empty.available_metrics.as_ptr(), metrics_ptr);
        assert_eq!(empty.cpu_topology.as_ptr(), topology_ptr);
    }

    #[cfg(windows)]
    #[test]
    fn live_windows_topology_and_memory_status_are_honest() {
        let topo = discover_topology();
        assert!(topo.logical_cpus.is_some_and(|n| n > 0));
        assert!(!topo.cpu_to_physical_core.is_empty());
        let mem = native::query_global_memory_status().expect("GlobalMemoryStatusEx");
        assert!(mem.free_ram_pct.is_some_and(|p| (0.0..=100.0).contains(&p)));
        assert!(mem.commit_pct.is_some_and(|p| (0.0..=100.0).contains(&p)));
        assert!(mem.total_ram_gib.is_some_and(|g| g > 0.0));
    }

    #[cfg(windows)]
    #[test]
    fn topology_builder_never_fabricates_ccx_when_l3_missing() {
        use crate::win32::topology::{CpuTopology, GroupMask, PhysicalCore};
        let raw = CpuTopology {
            physical_cores: vec![
                PhysicalCore {
                    masks: vec![GroupMask {
                        group: 0,
                        mask: 0b0011,
                    }],
                },
                PhysicalCore {
                    masks: vec![GroupMask {
                        group: 0,
                        mask: 0b1100,
                    }],
                },
            ],
            ccx_groups: Vec::new(),
            logical_processor_count: Some(4),
            warnings: vec!["No L3".into()],
        };
        let built = native::build_discovered_topology(&raw, &[4]);
        assert!(built.ccx_topology.is_none());
        assert_eq!(built.logical_cpus, Some(4));
        assert_eq!(built.smt_pairs, vec![(0, 1), (2, 3)]);
    }

    #[cfg(windows)]
    #[test]
    fn live_pmu_and_os_windows_align_in_headless_capture() {
        let topo = DiscoveredTopology {
            ccx_topology: Some(CcxTopology::from_cpu_ccx_pairs(&[(0, 0), (1, 0)])),
            smt_pairs: vec![(0, 1)],
            logical_cpus: Some(2),
            cpu_brand: None,
            cpu_family: None,
            cpu_to_physical_core: BTreeMap::from([(0, 0), (1, 0)]),
            group_cpu_to_logical: BTreeMap::from([((0, 0), 0), ((0, 1), 1)]),
            warnings: Vec::new(),
        };
        let mut sampler = LiveWin32Sampler::new(topo.clone());
        let mut coord = PmuCoordinator::new(ScriptedPmuBackend::new(vec![
            ScriptStep::sample(fixture_sample(10_000, 1)),
            ScriptStep::sample(fixture_sample(11_000, 1)),
            ScriptStep::EmptyEof,
        ]));
        let outcome = collect_live_pmu_session::<_, FakeMonitor>(
            &mut coord,
            Some(&mut sampler),
            None,
            None,
            2,
            1,
            PollPolicy {
                max_consecutive_empty_polls: 4,
                empty_poll_delay: Duration::ZERO,
            },
        )
        .unwrap();
        let LivePmuLoopOutcome::Completed {
            samples,
            win32_sample_count,
            win32_window_ms,
            ..
        } = outcome
        else {
            panic!("expected Completed");
        };
        assert_eq!(samples.len(), 2);
        assert_eq!(win32_sample_count, 2);
        assert_eq!(win32_window_ms, Some((9_000, 11_000)));

        let win32 = sampler.finalize();
        assert!(win32
            .win32_etw
            .available_metrics
            .iter()
            .any(|m| m == "free_ram_pct"));
        let req = CaptureRequest {
            topology: topo.ccx_topology,
            smt_pairs: topo.smt_pairs,
            duration_sec: 2,
            interval_sec: Some(1),
            preset: "balanced".into(),
            win32_etw: win32.win32_etw,
            win32_sample_count,
            win32_window_ms,
            ..Default::default()
        };
        let mut replay = PmuCoordinator::new(ReplayPmuBackend::new(samples));
        let (code, report) = run_headless_capture(&req, Some(&mut replay), None, None).unwrap();
        assert_eq!(code.as_i32(), 0);
        assert_eq!(report.meta.sample_count, 2);
        assert_eq!(report.summary.measurement_elapsed_sec, 2.0);
        assert!(report
            .win32_etw
            .available_metrics
            .iter()
            .any(|m| m == "free_ram_pct"));
        assert!(report
            .win32_etw
            .available_metrics
            .iter()
            .any(|m| m == "noisy_neighbors"));
    }

    #[test]
    fn noisy_neighbor_tracker_computes_system_cpu_pct_and_excludes_target_idle_system() {
        let mut tracker = NoisyNeighborTracker::default();
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_secs(2);
        let t2 = t1 + Duration::from_secs(2);

        let snap0 = vec![
            ProcessCpuEntry {
                pid: 0,
                creation_time_100ns: 1,
                name: "System Idle Process".into(),
                total_cpu_100ns: 0,
            },
            ProcessCpuEntry {
                pid: 4,
                creation_time_100ns: 1,
                name: "System".into(),
                total_cpu_100ns: 0,
            },
            ProcessCpuEntry {
                pid: 100,
                creation_time_100ns: 10,
                name: "synth_bench.exe".into(),
                total_cpu_100ns: 1_000_000,
            },
            ProcessCpuEntry {
                pid: 200,
                creation_time_100ns: 20,
                name: "synth_bench.exe".into(),
                total_cpu_100ns: 2_000_000,
            },
            ProcessCpuEntry {
                pid: 300,
                creation_time_100ns: 30,
                name: "bg_worker.exe".into(),
                total_cpu_100ns: 500_000,
            },
        ];
        tracker.record_baseline(&snap0, t0);

        // Over 4s on 12 logical CPUs (480_000_000 100ns-ticks total capacity):
        // - PID 100 (target) burns 4s CPU -> excluded
        // - PID 200 (helper) burns 8s CPU (2 full cores) -> 16.67% system CPU
        // - PID 300 burns 0.48s CPU -> 1.0% system CPU
        let snap1 = vec![
            ProcessCpuEntry {
                pid: 0,
                creation_time_100ns: 1,
                name: "System Idle Process".into(),
                total_cpu_100ns: 100_000_000,
            },
            ProcessCpuEntry {
                pid: 4,
                creation_time_100ns: 1,
                name: "System".into(),
                total_cpu_100ns: 50_000_000,
            },
            ProcessCpuEntry {
                pid: 100,
                creation_time_100ns: 10,
                name: "synth_bench.exe".into(),
                total_cpu_100ns: 21_000_000,
            },
            ProcessCpuEntry {
                pid: 200,
                creation_time_100ns: 20,
                name: "synth_bench.exe".into(),
                total_cpu_100ns: 42_000_000,
            },
            ProcessCpuEntry {
                pid: 300,
                creation_time_100ns: 30,
                name: "bg_worker.exe".into(),
                total_cpu_100ns: 2_900_000,
            },
        ];
        tracker.record_sample(&snap1, t1, &[100]);

        let snap2 = vec![
            ProcessCpuEntry {
                pid: 100,
                creation_time_100ns: 10,
                name: "synth_bench.exe".into(),
                total_cpu_100ns: 41_000_000,
            },
            ProcessCpuEntry {
                pid: 200,
                creation_time_100ns: 20,
                name: "synth_bench.exe".into(),
                total_cpu_100ns: 82_000_000,
            },
            ProcessCpuEntry {
                pid: 300,
                creation_time_100ns: 30,
                name: "bg_worker.exe".into(),
                total_cpu_100ns: 5_300_000,
            },
        ];
        tracker.record_sample(&snap2, t2, &[100]);

        let summary = tracker
            .take_summary(Some(12), &[100])
            .expect("measured noisy neighbors");
        assert_eq!(summary.len(), 2);
        assert_eq!(summary[0].0, "synth_bench.exe");
        assert_eq!(summary[0].1, 200);
        assert!((summary[0].2 - (80.0 / 480.0 * 100.0)).abs() < 0.05);
        assert_eq!(summary[1].0, "bg_worker.exe");
        assert_eq!(summary[1].1, 300);
        assert!((summary[1].2 - 1.0).abs() < 0.05);

        // Quiet interval with zero background CPU still yields Some(empty) so
        // `"noisy_neighbors"` is marked available and `win32.noisy_neighbor` can prove health.
        let t3 = t2 + Duration::from_secs(2);
        tracker.record_sample(&snap2, t3, &[100]);
        let quiet = tracker
            .take_summary(Some(12), &[100])
            .expect("quiet interval measured");
        assert!(quiet.is_empty());
    }
}
