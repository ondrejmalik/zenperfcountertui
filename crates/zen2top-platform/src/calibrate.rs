//! Single-threaded host latency and branch misprediction microbenchmark (`--calibrate`).
//!
//! Measures L1, L2, L3, and unloaded DRAM pointer-chase latencies (in nanoseconds)
//! using cache-line-strided Sattolo cyclic rings that defeat hardware stream and
//! stride prefetchers, plus a predictable-vs-unpredictable 50/50 branch penalty
//! microbenchmark.

use std::fmt::Write as _;
use std::hint::black_box;
use std::time::Instant;

use anyhow::{bail, ensure};
use serde::{Deserialize, Serialize};

use crate::core::config::Zen2Config;

/// Expected CPU cache-line stride in bytes (x86-64 / AMD Zen 2).
pub const CACHE_LINE_BYTES: usize = 64;

/// Default L1 working set (16 KiB, fits inside Zen 2's 32 KiB L1D).
pub const DEFAULT_L1_BYTES: usize = 16 * 1024;
/// Default L2 working set (256 KiB, fits inside Zen 2's 512 KiB L2).
pub const DEFAULT_L2_BYTES: usize = 256 * 1024;
/// Default L3 working set (4 MiB: 8x Zen 2's 512 KiB L2, 50% of 2,048-entry 4-way L2 dTLB,
/// and 25% of 16 MiB CCX L3 so a full random single-cycle permutation avoids both L2 hits
/// and 4K dTLB page-walk / live-CCX eviction inflation).
pub const DEFAULT_L3_BYTES: usize = 4 * 1024 * 1024;
/// Default unloaded DRAM working set (128 MiB, exceeds 32 MiB total L3).
pub const DEFAULT_DRAM_BYTES: usize = 128 * 1024 * 1024;

/// Deterministic default PRNG seed (`"ZEN2CALI"`).
pub const DEFAULT_SEED: u64 = 0x5A45_4E32_4341_4C49;

/// Schema version for serialized [`CalibrationReport`] JSON payloads.
pub const CALIBRATION_SCHEMA_VERSION: u32 = 1;

/// Minimum reported latency floor (ns) if a coarse OS timer reports zero elapsed time.
const MIN_REPORTED_NS: f64 = 1e-3;

/// Cache-line-aligned direct pointer-chase node (64 bytes on 64-bit targets)
/// so the inner chase compiles to a single `mov reg, [reg]` without complex-addressing AGU overhead.
#[repr(C, align(64))]
struct PtrNode {
    next: *const PtrNode,
    #[cfg(target_pointer_width = "64")]
    _pad: [usize; 7],
    #[cfg(target_pointer_width = "32")]
    _pad: [usize; 15],
}

impl PtrNode {
    const fn null() -> Self {
        Self {
            next: std::ptr::null(),
            #[cfg(target_pointer_width = "64")]
            _pad: [0; 7],
            #[cfg(target_pointer_width = "32")]
            _pad: [0; 15],
        }
    }
}

/// Deterministic SplitMix64 PRNG for reproducible rings and branch patterns.
#[derive(Debug, Clone)]
struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn next_usize(&mut self, upper_exclusive: usize) -> usize {
        debug_assert!(upper_exclusive > 0);
        (self.next_u64() % (upper_exclusive as u64)) as usize
    }
}

/// Memory hierarchy tier measured by the pointer-chase microbenchmark.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryTier {
    L1,
    L2,
    L3,
    Dram,
}

impl MemoryTier {
    /// Human-readable short display label.
    pub const fn label(self) -> &'static str {
        match self {
            Self::L1 => "L1",
            Self::L2 => "L2",
            Self::L3 => "L3",
            Self::Dram => "DRAM",
        }
    }

    const fn seed_salt(self) -> u64 {
        match self {
            Self::L1 => 0x01,
            Self::L2 => 0x02,
            Self::L3 => 0x03,
            Self::Dram => 0x04,
        }
    }
}

/// Configuration for a single memory hierarchy tier measurement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TierConfig {
    pub tier: MemoryTier,
    pub working_set_bytes: usize,
    pub warmup_steps: usize,
    pub steps_per_round: usize,
    pub rounds: usize,
}

/// Configuration for the random branch misprediction microbenchmark.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchConfig {
    pub pattern_len: usize,
    pub warmup_passes: usize,
    pub passes_per_round: usize,
    pub rounds: usize,
}

/// Full configuration for [`run_calibration_with_config`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalibrationConfig {
    pub seed: u64,
    pub tiers: Vec<TierConfig>,
    pub branch: BranchConfig,
}

impl Default for CalibrationConfig {
    fn default() -> Self {
        Self {
            seed: DEFAULT_SEED,
            tiers: vec![
                TierConfig {
                    tier: MemoryTier::L1,
                    working_set_bytes: DEFAULT_L1_BYTES,
                    warmup_steps: 32_768,
                    steps_per_round: 200_000,
                    rounds: 9,
                },
                TierConfig {
                    tier: MemoryTier::L2,
                    working_set_bytes: DEFAULT_L2_BYTES,
                    warmup_steps: 32_768,
                    steps_per_round: 120_000,
                    rounds: 9,
                },
                TierConfig {
                    tier: MemoryTier::L3,
                    working_set_bytes: DEFAULT_L3_BYTES,
                    warmup_steps: 131_072,
                    steps_per_round: 64_000,
                    rounds: 9,
                },
                TierConfig {
                    tier: MemoryTier::Dram,
                    working_set_bytes: DEFAULT_DRAM_BYTES,
                    warmup_steps: 16_384,
                    steps_per_round: 24_000,
                    rounds: 7,
                },
            ],
            branch: BranchConfig {
                pattern_len: 16_384,
                warmup_passes: 4,
                passes_per_round: 8,
                rounds: 5,
            },
        }
    }
}

impl CalibrationConfig {
    /// Validate configuration invariants before running measurements.
    pub fn validate(&self) -> anyhow::Result<()> {
        let mut seen = [false; 4];
        for tier in &self.tiers {
            ensure!(
                tier.working_set_bytes >= CACHE_LINE_BYTES,
                "{} working_set_bytes ({}) must be at least {CACHE_LINE_BYTES} bytes",
                tier.tier.label(),
                tier.working_set_bytes
            );
            let node_count = tier.working_set_bytes / CACHE_LINE_BYTES;
            ensure!(
                u32::try_from(node_count).is_ok(),
                "{} node_count ({node_count}) exceeds u32::MAX",
                tier.tier.label()
            );
            ensure!(
                tier.steps_per_round > 0,
                "{} steps_per_round must be positive",
                tier.tier.label()
            );
            ensure!(
                tier.rounds > 0,
                "{} rounds must be positive",
                tier.tier.label()
            );
            let slot = match tier.tier {
                MemoryTier::L1 => 0,
                MemoryTier::L2 => 1,
                MemoryTier::L3 => 2,
                MemoryTier::Dram => 3,
            };
            ensure!(
                !seen[slot],
                "duplicate calibration tier configuration for {}",
                tier.tier.label()
            );
            seen[slot] = true;
        }
        ensure!(
            seen.iter().all(|present| *present),
            "calibration config must include all four memory tiers (L1, L2, L3, DRAM)"
        );
        ensure!(
            self.branch.pattern_len >= 2,
            "branch pattern_len must be at least 2"
        );
        ensure!(
            self.branch.passes_per_round > 0,
            "branch passes_per_round must be positive"
        );
        ensure!(self.branch.rounds > 0, "branch rounds must be positive");
        Ok(())
    }
}

/// Measured latency statistics for one memory tier.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TierLatencyResult {
    pub tier: MemoryTier,
    pub working_set_bytes: usize,
    pub node_count: usize,
    pub steps_per_round: usize,
    pub rounds: usize,
    /// Median access latency across measured rounds (ns).
    pub latency_ns: f64,
    /// Minimum access latency across measured rounds (ns).
    pub min_ns: f64,
    /// Maximum access latency across measured rounds (ns).
    pub max_ns: f64,
}

/// Measured branch misprediction statistics (predictable vs. 50/50 random branch).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BranchCalibrationResult {
    pub pattern_len: usize,
    pub branches_per_round: usize,
    pub rounds: usize,
    /// Median cost per branch on a sorted predictable pattern (ns).
    pub predictable_ns_per_branch: f64,
    /// Median cost per branch on a 50/50 random unpredictable pattern (ns).
    pub unpredictable_ns_per_branch: f64,
    /// Non-negative latency delta per branch (`unpredictable - predictable`, ns).
    pub delta_ns_per_branch: f64,
    /// Estimated penalty per mispredicted branch (`2.0 * delta_ns_per_branch`, ns).
    pub mispredict_penalty_ns: f64,
}

/// Complete structured host latency calibration report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CalibrationReport {
    pub schema_version: u32,
    pub seed: u64,
    pub cache_line_bytes: usize,
    pub total_elapsed_ms: f64,
    /// Actual core clock frequency (GHz) measured on the pinned calibration core via a
    /// 1-cycle dependent integer chain; falls back to `config.base_mhz / 1000.0` when `None`.
    #[serde(default)]
    pub measured_core_ghz: Option<f64>,
    pub l1: TierLatencyResult,
    pub l2: TierLatencyResult,
    pub l3: TierLatencyResult,
    pub dram: TierLatencyResult,
    pub branch: BranchCalibrationResult,
}

impl CalibrationReport {
    /// Returns all four memory tier results in hierarchy order (L1, L2, L3, DRAM).
    pub fn tiers(&self) -> [&TierLatencyResult; 4] {
        [&self.l1, &self.l2, &self.l3, &self.dram]
    }

    /// Render a concise, vertically aligned human-readable summary.
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        let clock_note = self
            .measured_core_ghz
            .map_or_else(String::new, |ghz| format!(", core: {ghz:.2} GHz"));
        let _ = writeln!(
            out,
            "zen2top Host Latency Calibration (cache line: {} B, elapsed: {:.1} ms{clock_note})",
            self.cache_line_bytes, self.total_elapsed_ms
        );
        let _ = writeln!(
            out,
            "{:<6} {:>10} {:>10} {:>10} {:>10}",
            "Tier", "Size", "Latency", "Min", "Max"
        );
        for tier in self.tiers() {
            let _ = writeln!(
                out,
                "{:<6} {:>10} {:>7.2} ns {:>7.2} ns {:>7.2} ns",
                tier.tier.label(),
                format_bytes(tier.working_set_bytes),
                tier.latency_ns,
                tier.min_ns,
                tier.max_ns,
            );
        }
        let _ = writeln!(
            out,
            "Branch predictable: {:.2} ns/br | unpredictable: {:.2} ns/br | delta: {:.2} ns/br | est. mispredict penalty: {:.2} ns",
            self.branch.predictable_ns_per_branch,
            self.branch.unpredictable_ns_per_branch,
            self.branch.delta_ns_per_branch,
            self.branch.mispredict_penalty_ns,
        );
        out
    }

    /// Serialize this report to pretty-printed JSON.
    pub fn to_json_pretty(&self) -> anyhow::Result<String> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    /// Convert measured nanosecond latencies into cycle estimates using `measured_core_ghz`
    /// when available (actual boosted core clock during calibration), else `config.base_mhz`,
    /// and mark `config.calibrated = true`.
    pub fn apply_to_config(&self, config: &mut Zen2Config) -> anyhow::Result<()> {
        ensure!(
            config.base_mhz.is_finite() && config.base_mhz > 0.0,
            "config.base_mhz must be finite and positive"
        );
        let ghz = self
            .measured_core_ghz
            .filter(|g| g.is_finite() && *g > 0.5 && *g < 10.0)
            .unwrap_or(config.base_mhz / 1000.0);
        let to_cycles = |ns: f64, name: &str| -> anyhow::Result<f64> {
            ensure!(
                ns.is_finite() && ns > 0.0,
                "{name} latency_ns must be finite and positive"
            );
            Ok((ns * ghz).max(0.1))
        };

        config.latencies.l1_hit = to_cycles(self.l1.latency_ns, "l1")?;
        config.latencies.l2_hit = to_cycles(self.l2.latency_ns, "l2")?;
        config.latencies.l3_hit = to_cycles(self.l3.latency_ns, "l3")?;
        config.latencies.dram_fallback = to_cycles(self.dram.latency_ns, "dram")?;
        if self.branch.mispredict_penalty_ns.is_finite() && self.branch.mispredict_penalty_ns > 0.0
        {
            config.latencies.branch_mispredict = (self.branch.mispredict_penalty_ns * ghz).max(0.1);
        }
        config.calibrated = true;
        config.validate()?;
        Ok(())
    }
}

/// Generate a single-cycle randomized pointer-chase ring over `0..node_count` using
/// Sattolo's algorithm.
///
/// Starting at index `0` and repeatedly stepping `idx = ring[idx] as usize` visits
/// every element in `0..node_count` exactly once before returning to `0`, defeating
/// sequential and fixed-stride hardware prefetchers with zero short sub-cycles.
pub fn generate_pointer_chase_ring(node_count: usize, seed: u64) -> anyhow::Result<Vec<u32>> {
    ensure!(node_count >= 1, "node_count must be at least 1");
    let count_u32 = u32::try_from(node_count)
        .map_err(|_| anyhow::anyhow!("node_count ({node_count}) exceeds u32::MAX"))?;

    let mut ring: Vec<u32> = (0..count_u32).collect();
    let mut rng = SplitMix64::new(seed);
    for i in (1..node_count).rev() {
        let j = rng.next_usize(i);
        ring.swap(i, j);
    }
    Ok(ring)
}

/// Generate paired `(predictable, unpredictable)` 50/50 branch patterns of length `len`.
///
/// Both vectors contain the exact same multiset of `0` and `1` bytes so both runs
/// execute identical branch bodies the exact same number of times; `predictable`
/// groups all `0`s before all `1`s while `unpredictable` is deterministically
/// Fisher-Yates shuffled.
pub fn generate_branch_patterns(len: usize, seed: u64) -> anyhow::Result<(Vec<u8>, Vec<u8>)> {
    ensure!(len >= 2, "branch pattern length must be at least 2");
    let zeros = len / 2;
    let ones = len - zeros;

    let mut predictable = Vec::with_capacity(len);
    predictable.resize(zeros, 0);
    predictable.resize(zeros + ones, 1);

    let mut unpredictable = predictable.clone();
    let mut rng = SplitMix64::new(seed);
    for i in (1..len).rev() {
        let j = rng.next_usize(i + 1);
        unpredictable.swap(i, j);
    }

    Ok((predictable, unpredictable))
}

/// Generate a TLB-clean cyclic ring over `0..node_count` partitioned into
/// contiguous `window_nodes` blocks (each Sattolo-shuffled internally and chained
/// into one full cycle). For L3 calibration (8 MiB = 2,048 4 KiB pages), a 2 MiB
/// window (512 pages) exceeds 512 KiB L2 by 4x while staying comfortably within
/// Zen 2's 2,048-entry 4-way L2 dTLB so page-table walks do not inflate L3 hit latency.
pub fn generate_windowed_chase_ring(
    node_count: usize,
    window_nodes: usize,
    seed: u64,
) -> anyhow::Result<Vec<u32>> {
    ensure!(node_count >= 1, "node_count must be at least 1");
    ensure!(window_nodes >= 1, "window_nodes must be at least 1");
    if node_count <= window_nodes {
        return generate_pointer_chase_ring(node_count, seed);
    }
    let _ = u32::try_from(node_count)
        .map_err(|_| anyhow::anyhow!("node_count ({node_count}) exceeds u32::MAX"))?;

    let mut ring = vec![0u32; node_count];
    let mut windows = Vec::new();
    let mut start = 0usize;
    let mut w_idx = 0u64;
    while start < node_count {
        let len = (node_count - start).min(window_nodes);
        let sub =
            generate_pointer_chase_ring(len, seed ^ w_idx.wrapping_mul(0x9E37_79B9_7F4A_7C15))?;
        for (offset, next) in sub.into_iter().enumerate() {
            ring[start + offset] = (start + next as usize) as u32;
        }
        windows.push((start, len));
        start += len;
        w_idx += 1;
    }

    // Splice consecutive single-cycle windows into one full Hamiltonian cycle.
    // For each window i, find the node pointing back to window_start[i] and
    // redirect it to window_start[(i + 1) % num_windows].
    let num_windows = windows.len();
    for i in 0..num_windows {
        let (w_start, w_len) = windows[i];
        let next_start = windows[(i + 1) % num_windows].0 as u32;
        let tail = (w_start..w_start + w_len)
            .find(|&idx| ring[idx] == w_start as u32)
            .ok_or_else(|| anyhow::anyhow!("window sub-cycle missing return edge"))?;
        ring[tail] = next_start;
    }

    Ok(ring)
}

#[cfg(windows)]
mod affinity {
    use std::os::windows::io::RawHandle;

    const THREAD_PRIORITY_HIGHEST: i32 = 2;
    const THREAD_PRIORITY_ERROR_RETURN: i32 = i32::MAX;

    // SAFETY: These declarations match the documented kernel32 Win32 ABI.
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> RawHandle;
        fn GetCurrentThread() -> RawHandle;
        fn GetProcessAffinityMask(
            process: RawHandle,
            process_mask: *mut usize,
            system_mask: *mut usize,
        ) -> i32;
        fn SetThreadAffinityMask(thread: RawHandle, mask: usize) -> usize;
        fn GetThreadPriority(thread: RawHandle) -> i32;
        fn SetThreadPriority(thread: RawHandle, priority: i32) -> i32;
    }

    /// Temporarily pins the current thread to one logical CPU at elevated priority for
    /// calibration and restores its prior affinity mask and priority on drop.
    pub(super) struct CorePinGuard {
        previous_mask: Option<usize>,
        previous_priority: Option<i32>,
    }

    impl CorePinGuard {
        pub(super) fn pin_single_core() -> Self {
            let mut process_mask = 0usize;
            let mut system_mask = 0usize;
            // SAFETY: GetCurrentProcess returns a valid pseudo-handle; output pointers are writable.
            let ok = unsafe {
                GetProcessAffinityMask(GetCurrentProcess(), &mut process_mask, &mut system_mask)
            };
            let previous_mask = if ok != 0 && process_mask != 0 {
                let single_cpu = 1usize << process_mask.trailing_zeros();
                // SAFETY: GetCurrentThread returns a valid pseudo-handle; single_cpu is a valid bit in process_mask.
                let prev = unsafe { SetThreadAffinityMask(GetCurrentThread(), single_cpu) };
                (prev != 0).then_some(prev)
            } else {
                None
            };
            // SAFETY: GetCurrentThread returns a valid pseudo-handle; THREAD_PRIORITY_HIGHEST is a standard Win32 priority.
            let previous_priority = unsafe {
                let th = GetCurrentThread();
                let prev = GetThreadPriority(th);
                if prev != THREAD_PRIORITY_ERROR_RETURN
                    && SetThreadPriority(th, THREAD_PRIORITY_HIGHEST) != 0
                {
                    Some(prev)
                } else {
                    None
                }
            };
            Self {
                previous_mask,
                previous_priority,
            }
        }
    }

    impl Drop for CorePinGuard {
        fn drop(&mut self) {
            if let Some(prev) = self.previous_priority {
                // SAFETY: Restoring the exact priority previously returned by GetThreadPriority.
                unsafe {
                    SetThreadPriority(GetCurrentThread(), prev);
                }
            }
            if let Some(prev) = self.previous_mask {
                // SAFETY: Restoring the exact non-zero mask previously returned by SetThreadAffinityMask.
                unsafe {
                    SetThreadAffinityMask(GetCurrentThread(), prev);
                }
            }
        }
    }
}

/// Run the default host latency and branch misprediction calibration benchmark.
pub fn run_calibration() -> anyhow::Result<CalibrationReport> {
    run_calibration_with_config(&CalibrationConfig::default())
}

/// Run the host latency and branch misprediction calibration benchmark with custom parameters.
pub fn run_calibration_with_config(
    config: &CalibrationConfig,
) -> anyhow::Result<CalibrationReport> {
    config.validate()?;
    let started = Instant::now();

    #[cfg(windows)]
    let _core_pin = affinity::CorePinGuard::pin_single_core();

    // Active warmup spin so the OS scheduler wakes the core and settles boost frequency.
    warmup_core();
    let measured_core_ghz = measure_core_clock_ghz();

    let mut l1 = None;
    let mut l2 = None;
    let mut l3 = None;
    let mut dram = None;

    for tier_cfg in &config.tiers {
        let tier_seed = config.seed
            ^ tier_cfg
                .tier
                .seed_salt()
                .wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let measured = measure_tier(tier_cfg, tier_seed)?;
        match tier_cfg.tier {
            MemoryTier::L1 => l1 = Some(measured),
            MemoryTier::L2 => l2 = Some(measured),
            MemoryTier::L3 => l3 = Some(measured),
            MemoryTier::Dram => dram = Some(measured),
        }
    }

    let branch_seed = config.seed ^ 0xB4A4_C400_5EED_1234;
    let branch = measure_branch(&config.branch, branch_seed)?;

    let (Some(l1), Some(l2), Some(l3), Some(dram)) = (l1, l2, l3, dram) else {
        bail!("missing one or more calibrated memory tiers");
    };

    let total_elapsed_ms = (started.elapsed().as_secs_f64() * 1_000.0).max(MIN_REPORTED_NS * 1e-6);

    Ok(CalibrationReport {
        schema_version: CALIBRATION_SCHEMA_VERSION,
        seed: config.seed,
        cache_line_bytes: CACHE_LINE_BYTES,
        total_elapsed_ms,
        measured_core_ghz,
        l1,
        l2,
        l3,
        dram,
        branch,
    })
}

#[inline(never)]
fn warmup_core() {
    let mut acc: u64 = 0x1234_5678_9ABC_DEF0;
    for i in 0..64_000u64 {
        acc = acc.wrapping_mul(6364136223846793005).wrapping_add(i | 1);
    }
    black_box(acc);
}

/// Measures actual boosted core frequency (GHz) on x86_64 using a 1-cycle-latency dependent
/// integer `add` chain (unlike `rdtsc` / `QueryThreadCycleTime`, which run at invariant base
/// clock on AMD Zen 2). Returns `None` on non-x86_64 or debug-unoptimized readings out of range.
#[inline(never)]
fn measure_core_clock_ghz() -> Option<f64> {
    #[cfg(target_arch = "x86_64")]
    {
        const ITERS: u64 = 500_000;
        const OPS_PER_ITER: u64 = 16;
        let ops = (ITERS * OPS_PER_ITER) as f64;
        let mut best_ghz = 0.0_f64;
        for _ in 0..5 {
            let t0 = Instant::now();
            let mut x: u64 = 1;
            for _ in 0..ITERS {
                // SAFETY: Pure register-only `add` instructions on a single general-purpose
                // register with no memory accesses or stack modifications.
                unsafe {
                    std::arch::asm!(
                        "add {x}, 1", "add {x}, 1", "add {x}, 1", "add {x}, 1",
                        "add {x}, 1", "add {x}, 1", "add {x}, 1", "add {x}, 1",
                        "add {x}, 1", "add {x}, 1", "add {x}, 1", "add {x}, 1",
                        "add {x}, 1", "add {x}, 1", "add {x}, 1", "add {x}, 1",
                        x = inout(reg) x,
                        options(pure, nomem, nostack)
                    );
                }
            }
            black_box(x);
            let ns = t0.elapsed().as_secs_f64() * 1e9;
            if ns > 0.0 {
                let ghz = ops / ns;
                if ghz.is_finite() && ghz > best_ghz {
                    best_ghz = ghz;
                }
            }
        }
        // Reject implausible readings (e.g. unoptimized debug loop overhead < 1.5 GHz).
        (1.5..=8.0).contains(&best_ghz).then_some(best_ghz)
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        None
    }
}

#[inline(never)]
fn chase_pointer_ring(
    nodes: &[PtrNode],
    mut cursor: *const PtrNode,
    steps: usize,
) -> *const PtrNode {
    debug_assert!(!nodes.is_empty());
    let chunks = steps / 8;
    let rem = steps % 8;
    // SAFETY: Every `PtrNode::next` pointer in `nodes` was initialized to point to a valid
    // element of `nodes`, which remains immutably borrowed for the entire loop.
    unsafe {
        for _ in 0..chunks {
            cursor = (*cursor).next;
            cursor = (*cursor).next;
            cursor = (*cursor).next;
            cursor = (*cursor).next;
            cursor = (*cursor).next;
            cursor = (*cursor).next;
            cursor = (*cursor).next;
            cursor = (*cursor).next;
        }
        for _ in 0..rem {
            cursor = (*cursor).next;
        }
    }
    black_box(cursor)
}

fn measure_tier(cfg: &TierConfig, seed: u64) -> anyhow::Result<TierLatencyResult> {
    let node_count = cfg.working_set_bytes / CACHE_LINE_BYTES;
    let ring = generate_pointer_chase_ring(node_count, seed)?;
    let mut nodes: Vec<PtrNode> = (0..node_count).map(|_| PtrNode::null()).collect();
    let base = nodes.as_ptr();
    for (idx, next_idx) in ring.into_iter().enumerate() {
        // SAFETY: `next_idx < node_count == nodes.len()`, so `base.add(next_idx)` stays inside `nodes`.
        nodes[idx].next = unsafe { base.add(next_idx as usize) };
    }
    let actual_bytes = nodes.len() * CACHE_LINE_BYTES;

    let mut cursor = nodes.as_ptr();
    if cfg.warmup_steps > 0 {
        cursor = chase_pointer_ring(&nodes, cursor, cfg.warmup_steps);
    }

    let mut samples = Vec::with_capacity(cfg.rounds);
    for _ in 0..cfg.rounds {
        let t0 = Instant::now();
        cursor = chase_pointer_ring(&nodes, cursor, cfg.steps_per_round);
        let elapsed_ns = t0.elapsed().as_secs_f64() * 1e9;
        let ns_per_access = (elapsed_ns / (cfg.steps_per_round as f64)).max(MIN_REPORTED_NS);
        samples.push(ns_per_access);
    }
    black_box(cursor);

    // Use lower-quartile (p25) for memory tiers so background CCX eviction or OS interrupts
    // during live in-TUI calibration do not inflate unloaded cache hit latency.
    let (latency_ns, min_ns, max_ns) = summarize_lower_quartile(&mut samples)?;
    Ok(TierLatencyResult {
        tier: cfg.tier,
        working_set_bytes: actual_bytes,
        node_count,
        steps_per_round: cfg.steps_per_round,
        rounds: cfg.rounds,
        latency_ns,
        min_ns,
        max_ns,
    })
}

#[inline(never)]
fn run_branch_passes(pattern: &[u8], passes: usize) -> u64 {
    let mut acc: u64 = 1;
    for _ in 0..passes {
        for &flag in pattern {
            // Opaque call/barrier only inside the taken branch prevents LLVM from
            // flattening the branch into a cmov without serializing every iteration.
            if flag != 0 {
                acc = acc.wrapping_add(1);
                black_box(&mut acc);
            }
        }
    }
    black_box(acc)
}

fn measure_branch(cfg: &BranchConfig, seed: u64) -> anyhow::Result<BranchCalibrationResult> {
    let (predictable, unpredictable) = generate_branch_patterns(cfg.pattern_len, seed)?;
    let branches_per_round = cfg
        .pattern_len
        .checked_mul(cfg.passes_per_round)
        .ok_or_else(|| anyhow::anyhow!("branch count overflow"))?;

    if cfg.warmup_passes > 0 {
        black_box(run_branch_passes(&predictable, cfg.warmup_passes));
        black_box(run_branch_passes(&unpredictable, cfg.warmup_passes));
    }

    let mut pred_samples = Vec::with_capacity(cfg.rounds);
    let mut unpred_samples = Vec::with_capacity(cfg.rounds);

    // Interleave rounds (P, U) to reduce drift from thermal or frequency changes.
    for _ in 0..cfg.rounds {
        let t_pred = Instant::now();
        black_box(run_branch_passes(&predictable, cfg.passes_per_round));
        let pred_ns = ((t_pred.elapsed().as_secs_f64() * 1e9) / (branches_per_round as f64))
            .max(MIN_REPORTED_NS);
        pred_samples.push(pred_ns);

        let t_unpred = Instant::now();
        black_box(run_branch_passes(&unpredictable, cfg.passes_per_round));
        let unpred_ns = ((t_unpred.elapsed().as_secs_f64() * 1e9) / (branches_per_round as f64))
            .max(MIN_REPORTED_NS);
        unpred_samples.push(unpred_ns);
    }

    let (predictable_ns_per_branch, _, _) = summarize_samples(&mut pred_samples)?;
    let (unpredictable_ns_per_branch, _, _) = summarize_samples(&mut unpred_samples)?;
    let delta_ns_per_branch = (unpredictable_ns_per_branch - predictable_ns_per_branch).max(0.0);
    let mispredict_penalty_ns = delta_ns_per_branch * 2.0;

    Ok(BranchCalibrationResult {
        pattern_len: cfg.pattern_len,
        branches_per_round,
        rounds: cfg.rounds,
        predictable_ns_per_branch,
        unpredictable_ns_per_branch,
        delta_ns_per_branch,
        mispredict_penalty_ns,
    })
}

fn summarize_lower_quartile(samples: &mut [f64]) -> anyhow::Result<(f64, f64, f64)> {
    ensure!(!samples.is_empty(), "cannot summarize empty sample slice");
    samples.sort_by(f64::total_cmp);
    let min = samples[0];
    let max = samples[samples.len() - 1];
    let p25 = samples[samples.len() / 4];
    Ok((p25, min, max))
}

fn summarize_samples(samples: &mut [f64]) -> anyhow::Result<(f64, f64, f64)> {
    ensure!(!samples.is_empty(), "cannot summarize empty sample slice");
    samples.sort_by(f64::total_cmp);
    let min = samples[0];
    let max = samples[samples.len() - 1];
    let mid = samples.len() / 2;
    let median = if samples.len() % 2 == 1 {
        samples[mid]
    } else {
        (samples[mid - 1] + samples[mid]) * 0.5
    };
    Ok((median, min, max))
}

fn format_bytes(bytes: usize) -> String {
    const KIB: usize = 1024;
    const MIB: usize = 1024 * 1024;
    if bytes >= MIB && bytes % MIB == 0 {
        format!("{} MiB", bytes / MIB)
    } else if bytes >= KIB && bytes % KIB == 0 {
        format!("{} KiB", bytes / KIB)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chase_node_is_exact_cache_line_size() {
        assert_eq!(std::mem::size_of::<PtrNode>(), CACHE_LINE_BYTES);
        assert_eq!(std::mem::align_of::<PtrNode>(), CACHE_LINE_BYTES);
    }

    #[test]
    fn pointer_chase_ring_is_single_full_cycle_with_no_subcycles() {
        for &count in &[1usize, 2, 7, 16, 256, 4096] {
            let ring = generate_pointer_chase_ring(count, DEFAULT_SEED).unwrap();
            assert_eq!(ring.len(), count);

            let mut visited = vec![false; count];
            let mut idx = 0usize;
            for step in 0..count {
                assert!(
                    !visited[idx],
                    "node {idx} visited twice at step {step} for count={count}"
                );
                visited[idx] = true;
                let next = ring[idx] as usize;
                if count > 1 {
                    assert_ne!(next, idx, "self-loop at node {idx} for count={count}");
                }
                idx = next;
            }
            assert_eq!(idx, 0, "ring must return to 0 after exactly {count} steps");
            assert!(
                visited.into_iter().all(|v| v),
                "ring must visit all {count} nodes"
            );
        }
    }

    #[test]
    fn windowed_chase_ring_is_single_full_cycle_across_all_windows() {
        for &(count, window) in &[(16usize, 4usize), (100, 32), (256, 64), (17, 5), (32, 64)] {
            let ring = generate_windowed_chase_ring(count, window, DEFAULT_SEED).unwrap();
            assert_eq!(ring.len(), count);
            let mut visited = vec![false; count];
            let mut idx = 0usize;
            for step in 0..count {
                assert!(
                    !visited[idx],
                    "node {idx} visited twice at step {step} (count={count}, window={window})"
                );
                visited[idx] = true;
                idx = ring[idx] as usize;
            }
            assert_eq!(idx, 0);
            assert!(visited.into_iter().all(|v| v));
        }
        assert!(generate_windowed_chase_ring(0, 4, DEFAULT_SEED).is_err());
        assert!(generate_windowed_chase_ring(8, 0, DEFAULT_SEED).is_err());
    }

    #[test]
    fn pointer_chase_ring_is_deterministic_for_same_seed_and_rejects_zero() {
        let a = generate_pointer_chase_ring(512, 42).unwrap();
        let b = generate_pointer_chase_ring(512, 42).unwrap();
        let c = generate_pointer_chase_ring(512, 43).unwrap();
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert!(generate_pointer_chase_ring(0, 42).is_err());
    }

    #[test]
    fn branch_patterns_preserve_exact_fifty_fifty_balance_and_determinism() {
        let (pred_a, unpred_a) = generate_branch_patterns(1024, 99).unwrap();
        let (pred_b, unpred_b) = generate_branch_patterns(1024, 99).unwrap();
        assert_eq!(pred_a, pred_b);
        assert_eq!(unpred_a, unpred_b);
        assert_ne!(pred_a, unpred_a);

        let pred_ones = pred_a.iter().filter(|&&b| b == 1).count();
        let unpred_ones = unpred_a.iter().filter(|&&b| b == 1).count();
        assert_eq!(pred_ones, 512);
        assert_eq!(unpred_ones, 512);
        assert!(pred_a[..512].iter().all(|&b| b == 0));
        assert!(pred_a[512..].iter().all(|&b| b == 1));
        assert!(generate_branch_patterns(1, 99).is_err());
    }

    #[test]
    fn calibration_config_validation_rejects_incomplete_or_invalid_inputs() {
        assert!(CalibrationConfig::default().validate().is_ok());

        let mut missing_tier = CalibrationConfig::default();
        missing_tier.tiers.pop();
        assert!(missing_tier.validate().is_err());

        let mut small_ws = CalibrationConfig::default();
        small_ws.tiers[0].working_set_bytes = 32;
        assert!(small_ws.validate().is_err());

        let mut bad_branch = CalibrationConfig::default();
        bad_branch.branch.pattern_len = 1;
        assert!(bad_branch.validate().is_err());
    }

    #[test]
    fn report_json_round_trip_format_text_and_config_application() {
        let report = CalibrationReport {
            schema_version: CALIBRATION_SCHEMA_VERSION,
            seed: DEFAULT_SEED,
            cache_line_bytes: CACHE_LINE_BYTES,
            total_elapsed_ms: 214.5,
            measured_core_ghz: None,
            l1: TierLatencyResult {
                tier: MemoryTier::L1,
                working_set_bytes: DEFAULT_L1_BYTES,
                node_count: DEFAULT_L1_BYTES / CACHE_LINE_BYTES,
                steps_per_round: 200_000,
                rounds: 5,
                latency_ns: 1.05,
                min_ns: 1.01,
                max_ns: 1.12,
            },
            l2: TierLatencyResult {
                tier: MemoryTier::L2,
                working_set_bytes: DEFAULT_L2_BYTES,
                node_count: DEFAULT_L2_BYTES / CACHE_LINE_BYTES,
                steps_per_round: 120_000,
                rounds: 5,
                latency_ns: 3.20,
                min_ns: 3.10,
                max_ns: 3.45,
            },
            l3: TierLatencyResult {
                tier: MemoryTier::L3,
                working_set_bytes: DEFAULT_L3_BYTES,
                node_count: DEFAULT_L3_BYTES / CACHE_LINE_BYTES,
                steps_per_round: 64_000,
                rounds: 5,
                latency_ns: 10.40,
                min_ns: 10.10,
                max_ns: 10.90,
            },
            dram: TierLatencyResult {
                tier: MemoryTier::Dram,
                working_set_bytes: DEFAULT_DRAM_BYTES,
                node_count: DEFAULT_DRAM_BYTES / CACHE_LINE_BYTES,
                steps_per_round: 24_000,
                rounds: 5,
                latency_ns: 72.50,
                min_ns: 70.20,
                max_ns: 75.80,
            },
            branch: BranchCalibrationResult {
                pattern_len: 16_384,
                branches_per_round: 131_072,
                rounds: 5,
                predictable_ns_per_branch: 0.90,
                unpredictable_ns_per_branch: 3.15,
                delta_ns_per_branch: 2.25,
                mispredict_penalty_ns: 4.50,
            },
        };

        let json = report.to_json_pretty().unwrap();
        let decoded: CalibrationReport = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, report);

        let text = report.format_text();
        assert!(text.contains("zen2top Host Latency Calibration"));
        assert!(text.contains("L1"));
        assert!(text.contains("16 KiB"));
        assert!(text.contains("256 KiB"));
        assert!(text.contains("4 MiB"));
        assert!(text.contains("128 MiB"));
        assert!(text.contains("72.50 ns"));
        assert!(text.contains("est. mispredict penalty: 4.50 ns"));

        let mut cfg = Zen2Config::default();
        assert!(!cfg.calibrated);
        report.apply_to_config(&mut cfg).unwrap();
        assert!(cfg.calibrated);
        assert!((cfg.latencies.l1_hit - 1.05 * 3.8).abs() < 1e-9);
        assert!((cfg.latencies.l2_hit - 3.20 * 3.8).abs() < 1e-9);
        assert!((cfg.latencies.l3_hit - 10.40 * 3.8).abs() < 1e-9);
        assert!((cfg.latencies.dram_fallback - 72.50 * 3.8).abs() < 1e-9);
        assert!((cfg.latencies.branch_mispredict - 4.50 * 3.8).abs() < 1e-9);

        // When measured_core_ghz is recorded (boosted core clock), cycle conversion uses it over base_mhz.
        let mut boosted = report;
        boosted.measured_core_ghz = Some(4.20);
        let mut cfg_boost = Zen2Config::default();
        boosted.apply_to_config(&mut cfg_boost).unwrap();
        assert!((cfg_boost.latencies.l3_hit - 10.40 * 4.20).abs() < 1e-9);
        assert!(boosted.format_text().contains("core: 4.20 GHz"));
    }

    #[test]
    fn fast_smoke_calibration_completes_quickly_with_finite_positive_latencies() {
        let smoke_cfg = CalibrationConfig {
            seed: DEFAULT_SEED,
            tiers: vec![
                TierConfig {
                    tier: MemoryTier::L1,
                    working_set_bytes: 4 * 1024,
                    warmup_steps: 1_024,
                    steps_per_round: 8_192,
                    rounds: 3,
                },
                TierConfig {
                    tier: MemoryTier::L2,
                    working_set_bytes: 32 * 1024,
                    warmup_steps: 1_024,
                    steps_per_round: 8_192,
                    rounds: 3,
                },
                TierConfig {
                    tier: MemoryTier::L3,
                    working_set_bytes: 128 * 1024,
                    warmup_steps: 1_024,
                    steps_per_round: 8_192,
                    rounds: 3,
                },
                TierConfig {
                    tier: MemoryTier::Dram,
                    working_set_bytes: 512 * 1024,
                    warmup_steps: 1_024,
                    steps_per_round: 8_192,
                    rounds: 3,
                },
            ],
            branch: BranchConfig {
                pattern_len: 4_096,
                warmup_passes: 1,
                passes_per_round: 2,
                rounds: 3,
            },
        };

        let report = run_calibration_with_config(&smoke_cfg).unwrap();
        assert_eq!(report.schema_version, CALIBRATION_SCHEMA_VERSION);
        assert!(report.total_elapsed_ms.is_finite() && report.total_elapsed_ms > 0.0);
        assert!(
            report.total_elapsed_ms < 3_000.0,
            "smoke calibration took too long: {:.1} ms",
            report.total_elapsed_ms
        );
        for tier in report.tiers() {
            assert!(tier.latency_ns.is_finite() && tier.latency_ns > 0.0);
            assert!(tier.min_ns <= tier.latency_ns && tier.latency_ns <= tier.max_ns);
        }
        assert!(
            report.branch.predictable_ns_per_branch.is_finite()
                && report.branch.predictable_ns_per_branch > 0.0
        );
        assert!(
            report.branch.unpredictable_ns_per_branch.is_finite()
                && report.branch.unpredictable_ns_per_branch > 0.0
        );
        assert!(
            report.branch.mispredict_penalty_ns.is_finite()
                && report.branch.mispredict_penalty_ns >= 0.0
        );

        let text = report.format_text();
        assert!(text.contains("L1"));
        assert!(text.contains("DRAM"));
        assert!(text.contains("Branch"));
    }

    #[test]
    fn default_calibration_finishes_under_three_seconds_with_valid_report() {
        let report = run_calibration().unwrap();
        assert!(
            report.total_elapsed_ms < 3_000.0,
            "default calibration exceeded 3s budget: {:.1} ms\n{}",
            report.total_elapsed_ms,
            report.format_text()
        );
        for tier in report.tiers() {
            assert!(tier.latency_ns.is_finite() && tier.latency_ns > 0.0);
        }
        assert!(
            report.dram.latency_ns > report.l1.latency_ns,
            "expected DRAM latency ({:.2} ns) > L1 latency ({:.2} ns)\n{}",
            report.dram.latency_ns,
            report.l1.latency_ns,
            report.format_text()
        );
        let mut cfg = Zen2Config::default();
        report.apply_to_config(&mut cfg).unwrap();
        assert!(cfg.calibrated);
    }
}
