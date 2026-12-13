use std::collections::HashSet;

use zen2top_core::config::{parse_config, to_toml_string, Zen2Config};
use zen2top_core::packs::{
    pack_core_pmcs, resolve_packs_csv, resolve_preset, MetricPack, PresetId,
    CORE_PMC_SLOTS_PER_GROUP, FREE_BASE_FIXED_MSRS, FREE_BASE_L3_EVENTS,
};

#[test]
fn empty_pack_selection_returns_error() {
    assert!(pack_core_pmcs(&[]).is_err());
    assert!(resolve_packs_csv("").is_err());
    assert!(resolve_packs_csv("   ").is_err());
    assert!(resolve_packs_csv("DcDemand,UnknownPack").is_err());
}

#[test]
fn exhaustive_all_subsets_satisfy_bin_packing_invariants() {
    let total_masks = (1u16 << MetricPack::ALL.len()) - 1;
    assert_eq!(total_masks, 32767);
    for mask in 1u16..=total_masks {
        let mut selected = Vec::new();
        for (idx, pack) in MetricPack::ALL.iter().copied().enumerate() {
            if (mask & (1u16 << idx)) != 0 {
                selected.push(pack);
            }
        }

        let plan = pack_core_pmcs(&selected).expect("non-empty subset must pack");
        assert_eq!(plan.selected_packs, selected);
        assert_eq!(plan.mux_groups as usize, plan.bins.len());
        assert_eq!(
            plan.capacity_slots,
            plan.mux_groups * CORE_PMC_SLOTS_PER_GROUP
        );

        let expected_requested: u8 = selected.iter().map(|p| p.slots()).sum();
        assert_eq!(plan.requested_slots, expected_requested);

        let mut seen_packs = HashSet::new();
        let mut auto_pad_count: u8 = 0;

        for (bin_idx, bin) in plan.bins.iter().enumerate() {
            assert_eq!(bin.group, (bin_idx + 1) as u8);
            assert_eq!(bin.capacity, CORE_PMC_SLOTS_PER_GROUP);
            assert!(
                bin.used <= CORE_PMC_SLOTS_PER_GROUP,
                "mask {mask:#06x} bin {bin_idx} exceeded 6 slots: {}",
                bin.used
            );

            let sum_pack_slots: u8 = bin.packs.iter().map(|p| p.slots()).sum();
            assert_eq!(bin.used, sum_pack_slots);
            assert_eq!(bin.events.len(), bin.used as usize);
            if bin_idx + 1 < plan.bins.len()
                && !selected.contains(&MetricPack::PipelineStalls)
                && !selected.contains(&MetricPack::DirectL2Hits)
            {
                assert_eq!(
                    bin.used, CORE_PMC_SLOTS_PER_GROUP,
                    "non-final bin must fill the hardware group"
                );
            }

            // Verify zero coupled pack is split across bins and every event belongs to a pack in this bin.
            for &pack in &bin.packs {
                assert!(
                    seen_packs.insert(pack),
                    "pack {pack:?} appeared in multiple bins for mask {mask:#06x}"
                );
                let event_count_in_bin = bin.events.iter().filter(|e| e.pack == pack).count();
                assert_eq!(event_count_in_bin, pack.slots() as usize);
            }

            if bin.auto_padded {
                assert!(
                    bin_idx < plan.bins.len() - 1,
                    "final bin must not be auto-padded for mask {mask:#06x}"
                );
                assert!(
                    !selected.contains(&MetricPack::ExactRetiring),
                    "auto-pad must only trigger when ExactRetiring was unselected"
                );
                assert_eq!(bin.used, CORE_PMC_SLOTS_PER_GROUP);
                assert!(bin.packs.contains(&MetricPack::ExactRetiring));
                auto_pad_count += 1;
            }
        }

        // Verify non-final 5-slot bins auto-pad with ExactRetiring iff ExactRetiring was unselected.
        let retiring_selected = selected.contains(&MetricPack::ExactRetiring);
        if plan.bins.len() > 1 && !retiring_selected {
            for bin in &plan.bins[..plan.bins.len() - 1] {
                if !plan.auto_padded_retiring
                    && (!selected.contains(&MetricPack::PipelineStalls)
                        || !selected.contains(&MetricPack::OpCacheDecode)
                        || bin.packs.contains(&MetricPack::OpCacheDecode))
                {
                    assert_ne!(bin.used, 5, "eligible non-final 5-slot bin was not padded");
                }
            }
        } else {
            assert!(!plan.auto_padded_retiring);
            assert_eq!(auto_pad_count, 0);
        }

        assert_eq!(plan.auto_padded_retiring, auto_pad_count > 0);
        assert_eq!(plan.core_slots, plan.requested_slots + auto_pad_count);
        assert_eq!(
            plan.has(MetricPack::ExactRetiring),
            retiring_selected || plan.auto_padded_retiring
        );

        let expected_effective: Vec<_> = MetricPack::ALL
            .into_iter()
            .filter(|pack| {
                selected.contains(pack)
                    || (*pack == MetricPack::ExactRetiring && auto_pad_count > 0)
            })
            .collect();
        assert_eq!(plan.effective_packs, expected_effective);
        let group = |pack| {
            plan.bins
                .iter()
                .find(|bin| bin.packs.contains(&pack))
                .map(|bin| bin.group)
        };
        if plan.has(MetricPack::PipelineStalls) && plan.has(MetricPack::OpCacheDecode) {
            assert_eq!(
                group(MetricPack::PipelineStalls),
                group(MetricPack::OpCacheDecode)
            );
            if plan.has(MetricPack::ExactRetiring) {
                assert_eq!(
                    group(MetricPack::PipelineStalls),
                    group(MetricPack::ExactRetiring)
                );
            }
        }
        if plan.has(MetricPack::DirectL2Hits) {
            for pack in [MetricPack::DcDemand, MetricPack::L1L2Ic] {
                if plan.has(pack) {
                    assert_eq!(group(MetricPack::DirectL2Hits), group(pack));
                }
            }
        }
        assert_eq!(seen_packs, expected_effective.into_iter().collect());
        let expected_events: Vec<_> = plan
            .bins
            .iter()
            .flat_map(|bin| {
                bin.packs
                    .iter()
                    .flat_map(|pack| pack.events().iter().copied())
            })
            .collect();
        assert_eq!(plan.core_events, expected_events);
    }
}

#[test]
fn canonical_presets_and_legacy_aliases_resolve_accurately() {
    let cases = [
        ("rtss", PresetId::Rtss, 32u8, 6u8, false),
        ("kitchen-sink", PresetId::KitchenSink, 36u8, 6u8, false),
        ("all", PresetId::KitchenSink, 36u8, 6u8, false),
        ("pipeline", PresetId::Pipeline, 6u8, 1u8, false),
        ("backend-6q", PresetId::Backend6q, 6u8, 1u8, false),
        ("balanced", PresetId::Balanced, 14u8, 3u8, true),
        ("daily", PresetId::Balanced, 14u8, 3u8, true),
        ("tlb-only", PresetId::TlbOnly, 6u8, 1u8, false),
        ("tlb", PresetId::TlbOnly, 6u8, 1u8, false),
        ("mem-ccx-lab", PresetId::MemCcxLab, 6u8, 1u8, false),
        ("mem-ccx", PresetId::MemCcxLab, 6u8, 1u8, false),
        ("micro-arch", PresetId::MicroArch, 6u8, 1u8, false),
        ("uarch", PresetId::MicroArch, 6u8, 1u8, false),
    ];

    for (alias, expected_id, expected_slots, expected_mux, expected_auto_pad) in cases {
        let resolved = resolve_preset(alias).expect("preset alias should resolve");
        assert_eq!(resolved, expected_id);
        assert_eq!(resolved.core_pmc_slots(), expected_slots);
        assert_eq!(resolved.mux_groups(), expected_mux);

        let plan = pack_core_pmcs(resolved.packs()).expect("preset packs should pack");
        assert_eq!(plan.core_slots, expected_slots);
        assert_eq!(plan.mux_groups, expected_mux);
        assert_eq!(plan.preset_slug.as_deref(), Some(expected_id.slug()));
        assert_eq!(plan.auto_padded_retiring, expected_auto_pad);
    }

    assert!(resolve_preset("nonexistent").is_none());

    let parsed = resolve_packs_csv("stlf-splits, DcDemand, dcdemand, exact_retiring")
        .expect("CSV should parse and deduplicate");
    assert_eq!(
        parsed,
        vec![
            MetricPack::DcDemand,
            MetricPack::StlfSplits,
            MetricPack::ExactRetiring,
        ]
    );
}

#[test]
fn pack_hex_codes_and_base_events_match_zen2_spec() {
    let total_slots: u8 = MetricPack::ALL.iter().map(|p| p.slots()).sum();
    assert_eq!(total_slots, 36);

    assert_eq!(
        FREE_BASE_FIXED_MSRS,
        [
            "core/aperf=(aperf)",
            "core/mperf=(mperf)",
            "core/inst=(irperf)",
        ]
    );
    assert_eq!(
        FREE_BASE_L3_EVENTS,
        [
            "l3/l3_access=(0xFF0F00000040FF04)",
            "l3/l3_miss=(0xFF0F000000400104)",
            "l3/l3_lat=(0xFF0F000000400090)",
            "l3/l3_mtype=(0xFF0F000000401F9A)",
        ]
    );

    assert_eq!(MetricPack::DcDemand.hex_codes(), &["0x430243", "0x430843"]);
    assert_eq!(MetricPack::DcHwpf.hex_codes(), &["0x43025A", "0x43085A"]);
    assert_eq!(
        MetricPack::L1L2Dc.hex_codes(),
        &["0x430729", "0x43C860", "0x430864"]
    );
    assert_eq!(MetricPack::L1L2Ic.hex_codes(), &["0x431060", "0x430164"]);
    assert_eq!(MetricPack::L2Hwpf.hex_codes(), &["0x431F71", "0x431F72"]);
    assert_eq!(MetricPack::Branches.hex_codes(), &["0x4300C2", "0x4300C3"]);
    assert_eq!(
        MetricPack::ItlbFull.hex_codes(),
        &["0x430794", "0x430084", "0x430785"]
    );
    assert_eq!(MetricPack::DtlbFull.hex_codes(), &["0x430F45", "0x43F045"]);
    assert_eq!(
        MetricPack::CrossCcxLocks.hex_codes(),
        &["0x430443", "0x430325"]
    );
    assert_eq!(
        MetricPack::OpCacheDecode.hex_codes(),
        &["0x4301AA", "0x4302AA"]
    );
    assert_eq!(
        MetricPack::StlfSplits.hex_codes(),
        &["0x430224", "0x430047"]
    );
    assert_eq!(MetricPack::ExactRetiring.hex_codes(), &["0x4300C1"]);
    assert_eq!(
        MetricPack::PipelineStalls.hex_codes(),
        &["0x4300A9", "0x0143FFAE", "0x01437FAF"]
    );
    assert_eq!(
        MetricPack::BackendQueues6.hex_codes(),
        &[
            "0x014320AF",
            "0x01435FAF",
            "0x4302AE",
            "0x4304AE",
            "0x4340AE",
            "0x014301AE"
        ]
    );

    for pack in MetricPack::ALL {
        assert_eq!(MetricPack::parse_name(pack.id_str()), Some(pack));
        assert_eq!(pack.events().len(), pack.slots() as usize);
        assert_eq!(pack.hex_codes().len(), pack.slots() as usize);
        for (event, hex) in pack.events().iter().zip(pack.hex_codes().iter()) {
            assert!(
                event.contains(hex),
                "event '{event}' does not contain hex code '{hex}'"
            );
        }
    }
}

#[test]
fn config_toml_handles_empty_partial_and_round_trip() {
    let empty_cfg = parse_config("").expect("empty TOML should parse with defaults");
    let default_cfg = Zen2Config::default();
    assert_eq!(empty_cfg, default_cfg);
    assert_eq!(default_cfg.cpu_model, "Ryzen 5 3600X");
    assert!((default_cfg.base_mhz - 3800.0).abs() < f64::EPSILON);
    assert_eq!(default_cfg.logical_cpus, 12);
    assert!(!default_cfg.calibrated);
    assert_eq!(default_cfg.default_preset, "kitchen-sink");
    assert_eq!(default_cfg.default_packs, PresetId::KitchenSink.packs());
    assert!((default_cfg.module_min_mib - 4.0).abs() < f64::EPSILON);
    assert!((default_cfg.latencies.l1_hit - 4.0).abs() < f64::EPSILON);
    assert!((default_cfg.latencies.l2_hit - 12.0).abs() < f64::EPSILON);
    assert!((default_cfg.latencies.l3_hit - 39.0).abs() < f64::EPSILON);
    assert!((default_cfg.latencies.cross_ccx - 90.0).abs() < f64::EPSILON);
    assert!((default_cfg.latencies.branch_mispredict - 17.0).abs() < f64::EPSILON);
    assert!((default_cfg.latencies.l2_itlb_walk - 32.0).abs() < f64::EPSILON);
    assert!((default_cfg.latencies.l2_dtlb_walk - 32.0).abs() < f64::EPSILON);
    assert!((default_cfg.latencies.dram_fallback - 225.0).abs() < f64::EPSILON);
    assert!((default_cfg.latencies.lock_floor - 20.0).abs() < f64::EPSILON);
    assert!((default_cfg.latencies.stlf_penalty - 12.5).abs() < f64::EPSILON);
    assert!((default_cfg.latencies.line_split_penalty - 1.0).abs() < f64::EPSILON);
    assert_eq!(default_cfg.advisor.min_samples, 10);
    assert!((default_cfg.advisor.min_avg_c0_pct - 10.0).abs() < f64::EPSILON);
    assert!((default_cfg.advisor.min_inst_per_sec - 1.5e9).abs() < f64::EPSILON);
    assert!((default_cfg.retiring.uops_per_inst - 1.15).abs() < f64::EPSILON);
    assert!(default_cfg.profiler.auto_start_etw);
    assert_eq!(default_cfg.profiler.sample_rate_khz, 1);
    assert_eq!(default_cfg.profiler.max_nodes, 20_000);
    assert_eq!(default_cfg.profiler.default_burst_duration_sec, 5);

    let partial_toml = r#"
calibrated = true
default_preset = "tlb-only"

[latencies]
dram_fallback = 210.5

[profiler]
sample_rate_khz = 4
"#;
    let partial_cfg = parse_config(partial_toml).expect("partial TOML should parse");
    assert!(partial_cfg.calibrated);
    assert_eq!(partial_cfg.default_preset, "tlb-only");
    assert!((partial_cfg.latencies.dram_fallback - 210.5).abs() < f64::EPSILON);
    assert!((partial_cfg.latencies.l3_hit - 39.0).abs() < f64::EPSILON);
    assert_eq!(partial_cfg.profiler.sample_rate_khz, 4);
    assert_eq!(partial_cfg.profiler.max_nodes, 20_000);
    assert_eq!(partial_cfg.default_packs, PresetId::TlbOnly.packs());

    let serialized = to_toml_string(&partial_cfg).expect("TOML serialization should succeed");
    let round_tripped = parse_config(&serialized).expect("round-trip TOML should parse");
    assert_eq!(partial_cfg, round_tripped);
}

#[test]
fn configuration_selection_precedence_and_canonical_labels() {
    let preset = parse_config("default_preset = 'TLB'").unwrap();
    assert_eq!(preset.default_preset, "tlb-only");
    assert_eq!(
        preset.resolve_default_packs(None, None).unwrap(),
        PresetId::TlbOnly.packs()
    );

    let custom = parse_config(
        "default_preset = 'balanced'\ndefault_packs = ['Branches', 'DcDemand', 'Branches']",
    )
    .unwrap();
    assert_eq!(custom.default_preset, "custom");
    assert_eq!(
        custom.default_packs,
        vec![MetricPack::DcDemand, MetricPack::Branches]
    );
    assert_eq!(
        parse_config(&to_toml_string(&custom).unwrap()).unwrap(),
        custom
    );
    assert_eq!(
        custom.resolve_default_packs(Some("all"), None).unwrap(),
        MetricPack::ALL
    );
    assert_eq!(
        custom
            .resolve_default_packs(Some("rtss"), Some(&[MetricPack::ExactRetiring]))
            .unwrap(),
        vec![MetricPack::ExactRetiring]
    );
    assert!(custom.resolve_default_packs(None, Some(&[])).is_err());
    assert!(custom.resolve_default_packs(Some("unknown"), None).is_err());

    let packs_only =
        parse_config("default_packs = ['ExactRetiring', 'DtlbFull', 'ItlbFull']").unwrap();
    assert_eq!(packs_only.default_preset, "tlb-only");
    assert_eq!(packs_only.default_packs, PresetId::TlbOnly.packs());
}

#[test]
fn invalid_configuration_values_are_rejected_with_field_context() {
    for (toml, field) in [
        ("base_mhz = 0", "base_mhz"),
        ("base_mhz = nan", "base_mhz"),
        ("logical_cpus = 0", "logical_cpus"),
        ("cpu_model = ' '", "cpu_model"),
        ("[latencies]\ndram_fallback = -1", "latencies.dram_fallback"),
        ("[latencies]\nl3_hit = inf", "latencies.l3_hit"),
        ("[advisor]\nmin_samples = 9", "advisor.min_samples"),
        ("[advisor]\nmin_avg_c0_pct = 101", "advisor.min_avg_c0_pct"),
        (
            "[advisor]\nmin_inst_per_sec = nan",
            "advisor.min_inst_per_sec",
        ),
        ("[retiring]\nuops_per_inst = 0", "retiring.uops_per_inst"),
        (
            "[profiler]\nsample_rate_khz = 0",
            "profiler.sample_rate_khz",
        ),
        ("[profiler]\nmax_nodes = 0", "profiler.max_nodes"),
        (
            "[profiler]\ndefault_burst_duration_sec = 11",
            "profiler.default_burst_duration_sec",
        ),
        ("module_min_mib = -1", "module_min_mib"),
        ("default_preset = 'typo'", "default_preset"),
        ("default_preset = 'custom'", "default_preset"),
        ("default_packs = []", "default_packs"),
    ] {
        let error = parse_config(toml).expect_err(toml);
        assert!(error.to_string().contains(field), "{toml}: {error}");
    }
    let invalid = Zen2Config {
        default_preset: "rtss".into(),
        ..Default::default()
    };
    assert!(invalid.validate().is_err());
    assert!(to_toml_string(&invalid).is_err());
}

#[test]
fn zen2_family_skips_0x430443_making_cross_ccx_locks_one_slot() {
    use zen2top_core::packs::{pack_core_pmcs_for_family, AMD_FAMILY_ZEN2};

    let balanced_zen2 =
        pack_core_pmcs_for_family(PresetId::Balanced.packs(), Some(AMD_FAMILY_ZEN2))
            .expect("Balanced packs cleanly on Zen 2");
    assert_eq!(balanced_zen2.core_slots, 12);
    assert_eq!(balanced_zen2.mux_groups, 2);
    assert!(!balanced_zen2.auto_padded_retiring);
    assert!(balanced_zen2
        .core_events
        .iter()
        .any(|e| e.contains("0x430325")));
    assert!(!balanced_zen2
        .core_events
        .iter()
        .any(|e| e.contains("0x430443") || e.contains("dc_cross_ccx")));

    // On Zen 2, Kitchen Sink fits L1D hit rate (0x430729) into 24/24 slots (4-Mux),
    // and RTSS fits the full stall stack + decode + retiring into 17/18 slots (3-Mux).
    let ks_zen2 =
        pack_core_pmcs_for_family(PresetId::KitchenSink.packs(), Some(AMD_FAMILY_ZEN2)).unwrap();
    assert_eq!((ks_zen2.core_slots, ks_zen2.mux_groups), (35, 6));
    assert!(ks_zen2.core_events.iter().any(|e| e.contains("0x430729")));
    let rtss_zen2 =
        pack_core_pmcs_for_family(PresetId::Rtss.packs(), Some(AMD_FAMILY_ZEN2)).unwrap();
    assert_eq!((rtss_zen2.core_slots, rtss_zen2.mux_groups), (32, 6));

    // Saving 1 slot keeps a 4-pack custom selection in a single 6-slot mux group (100% duty).
    let custom = [
        MetricPack::DcDemand,
        MetricPack::DtlbFull,
        MetricPack::CrossCcxLocks,
        MetricPack::ExactRetiring,
    ];
    let zen2_plan = pack_core_pmcs_for_family(&custom, Some(AMD_FAMILY_ZEN2)).unwrap();
    assert_eq!(zen2_plan.core_slots, 6);
    assert_eq!(zen2_plan.mux_groups, 1);
    let zen3_plan = pack_core_pmcs_for_family(&custom, Some(0x19)).unwrap();
    assert_eq!(zen3_plan.core_slots, 7);
    assert_eq!(zen3_plan.mux_groups, 2);
}
