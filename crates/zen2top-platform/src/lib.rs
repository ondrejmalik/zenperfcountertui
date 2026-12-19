//! Platform layer seam for `zen2top`.
//!
//! Exposes hardware/OS telemetry backends (PMU, Win32, ETW, Allocators, Symbols,
//! Latency Calibration) and re-exports `zen2top_core` so `zen2top-cli` (`product`)
//! never bypasses the `platform` layer into `core` internals.

pub use zen2top_core as core;

pub mod allocator;
pub mod calibrate;
pub mod etw;
pub mod headless;
pub mod headless_host;
pub mod live;
pub mod pmu;
pub mod symbols;
#[cfg(windows)]
pub mod win32;

pub use headless::{
    run_headless_capture, run_no_pmu_capture, CaptureRequest, HeadlessCaptureReport,
};

use crate::core::PresetSummary;

/// Returns canonical presets with the host's effective PMC slot counts.
pub fn list_presets() -> Vec<PresetSummary> {
    core::canonical_presets_for_family(live::discover_topology().cpu_family)
}
