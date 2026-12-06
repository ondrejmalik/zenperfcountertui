#![forbid(unsafe_code)]

//! Pure platform-independent core domain layer for `zen2top`.
//!
//! Owns configuration schemas, AMD Zen 2 PMU packs and 6-slot bin-packing,
//! CSV parsing, Exclusive CPI Stack & Retiring % math, raw-cumulative baselines,
//! the pure evidence-gated `DiagnosticEngine`, and headless JSON v1 schemas.

pub mod baseline;
pub mod config;
pub mod csv_parser;
pub mod diagnostics;
pub mod metrics;
pub mod packs;

use serde::{Deserialize, Serialize};

/// Current schema version for `--headless --json-report` output.
pub const HEADLESS_SCHEMA_VERSION: u32 = 1;

/// Deterministic process exit codes for `zen2top --headless` (see `AGENTS.md` §3.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum HeadlessExitCode {
    /// Capture completed and JSON report written.
    Ok = 0,
    /// CLI argument error or unrecoverable runtime failure.
    RuntimeError = 1,
    /// Target process not found or exited before producing valid samples.
    TargetUnavailable = 2,
    /// PMC hardware is occupied; `--headless` never silently evicts.
    PmcContention = 3,
}

impl HeadlessExitCode {
    pub const fn as_i32(self) -> i32 {
        self as i32
    }
}

/// Summary metadata for one canonical Zen 2 PMU quick preset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresetSummary {
    pub slug: String,
    pub display_name: String,
    pub packs: Vec<packs::MetricPack>,
    pub core_pmc_slots: u8,
    pub mux_groups: u8,
}

/// Returns the canonical quick presets and their actual bin-packing metadata.
pub fn canonical_presets() -> Vec<PresetSummary> {
    canonical_presets_for_family(None)
}

/// Returns preset metadata using the same family-specific event plan as capture.
pub fn canonical_presets_for_family(cpu_family: Option<u32>) -> Vec<PresetSummary> {
    packs::PresetId::ALL
        .into_iter()
        .map(|preset| {
            let plan = packs::pack_core_pmcs_for_family(preset.packs(), cpu_family)
                .expect("canonical preset contains a nonempty selection");
            PresetSummary {
                slug: preset.slug().to_string(),
                display_name: preset.display_name().to_string(),
                packs: plan.selected_packs,
                core_pmc_slots: plan.core_slots,
                mux_groups: plan.mux_groups,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_presets_match_spec_slugs_and_slot_counts() {
        let presets = canonical_presets();
        assert_eq!(presets.len(), 7);
        let slugs: Vec<&str> = presets.iter().map(|p| p.slug.as_str()).collect();
        assert_eq!(
            slugs,
            vec![
                "rtss",
                "kitchen-sink",
                "kitchen-sink-l1i",
                "balanced",
                "tlb-only",
                "mem-ccx-lab",
                "micro-arch",
            ]
        );
        for (preset, (slots, groups)) in
            presets
                .iter()
                .zip([(19, 4), (25, 5), (27, 5), (14, 3), (6, 1), (6, 1), (6, 1)])
        {
            assert_eq!(preset.core_pmc_slots, slots);
            assert_eq!(preset.mux_groups, groups);
            assert_eq!(
                preset.packs,
                packs::resolve_preset(&preset.slug).unwrap().packs()
            );
        }
    }

    #[test]
    fn family_specific_presets_match_capture_plans() {
        for family in [None, Some(0x17), Some(0x19)] {
            let presets = canonical_presets_for_family(family);
            for preset in presets {
                let plan = packs::pack_core_pmcs_for_family(&preset.packs, family).unwrap();
                assert_eq!(preset.core_pmc_slots, plan.core_slots);
                assert_eq!(preset.mux_groups, plan.mux_groups);
            }
        }
        let zen2 = canonical_presets_for_family(Some(0x17));
        let kitchen_sink = zen2.iter().find(|p| p.slug == "kitchen-sink").unwrap();
        assert_eq!(
            (kitchen_sink.core_pmc_slots, kitchen_sink.mux_groups),
            (24, 4)
        );
        let kitchen_sink_l1i = zen2.iter().find(|p| p.slug == "kitchen-sink-l1i").unwrap();
        assert_eq!(
            (kitchen_sink_l1i.core_pmc_slots, kitchen_sink_l1i.mux_groups),
            (26, 5)
        );
    }

    #[test]
    fn exit_codes_match_documented_contract() {
        assert_eq!(HeadlessExitCode::Ok.as_i32(), 0);
        assert_eq!(HeadlessExitCode::RuntimeError.as_i32(), 1);
        assert_eq!(HeadlessExitCode::TargetUnavailable.as_i32(), 2);
        assert_eq!(HeadlessExitCode::PmcContention.as_i32(), 3);
    }
}
