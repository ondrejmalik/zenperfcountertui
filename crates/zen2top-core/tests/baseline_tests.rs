use zen2top_core::baseline::{
    compare_baselines, deserialize_baseline_json, serialize_baseline_json, BaselineSnapshot,
    RawCumulativeCounters, DEFAULT_BASE_MHZ,
};
use zen2top_core::packs::MetricPack;

fn sample_counters() -> RawCumulativeCounters {
    RawCumulativeCounters {
        cpu_ids: [0, 1].into_iter().collect(),
        present: [
            "inst",
            "aperf",
            "mperf",
            "cycles",
            "ret_uops",
            "l3_access",
            "l3_miss",
            "l3_lat",
            "l3_mtype",
            "dc_dem_l3",
            "dc_dem_dram",
            "dc_hwpf_l3",
            "dc_hwpf_dram",
            "l1_dc_access",
            "l1_dc_miss",
            "l2_dc_miss",
            "l1_ic_access",
            "l1_ic_fetch_miss",
            "l1_ic_miss",
            "l2_ic_miss",
            "l2_pf_l3",
            "l2_pf_dram",
            "branches",
            "branch_miss",
            "l1_itlb_hit",
            "l1_itlb_miss_l2_hit",
            "l2_itlb_miss",
            "l1_dtlb_miss_l2_hit",
            "l2_dtlb_miss",
            "dc_cross_ccx",
            "locks_serial",
            "dec_uops",
            "oc_uops",
            "stlf_interlock",
            "misal_access",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect(),
        inst: 10_000_000_000,
        aperf: 5_000_000_000,
        mperf: 4_000_000_000,
        cycles: 5_000_000_000,
        ret_uops: 12_000_000_000,
        l3_access: 100_000_000,
        l3_miss: 20_000_000,
        l3_lat: 40_000_000,
        l3_mtype: 16_000_000,
        dc_dem_l3: 5_000_000,
        dc_dem_dram: 2_000_000,
        dc_hwpf_l3: 3_000_000,
        dc_hwpf_dram: 1_000_000,
        l1_dc_access: 2_000_000_000,
        l1_dc_miss: 50_000_000,
        l2_dc_miss: 10_000_000,
        l1_ic_access: 1_000_000_000,
        l1_ic_fetch_miss: 8_000_000,
        l1_ic_miss: 8_000_000,
        l2_ic_miss: 2_000_000,
        l2_pf_l3: 4_000_000,
        l2_pf_dram: 1_500_000,
        branches: 1_000_000_000,
        branch_miss: 15_000_000,
        l1_itlb_hit: 900_000_000,
        l1_itlb_miss_l2_hit: 5_000_000,
        l2_itlb_miss: 500_000,
        l1_dtlb_miss_l2_hit: 12_000_000,
        l2_dtlb_miss: 1_000_000,
        dc_cross_ccx: 3_000_000,
        locks_serial: 250_000,
        dec_uops: 2_000_000_000,
        oc_uops: 8_000_000_000,
        stlf_interlock: 400_000,
        misal_access: 600_000,
        base_mhz: 3800.0,
    }
}

fn snapshot_with_counters(counters: RawCumulativeCounters) -> BaselineSnapshot {
    BaselineSnapshot {
        sample_count: 1,
        elapsed_sec: 1.0,
        counters,
        ..BaselineSnapshot::default()
    }
}

#[test]
fn json_round_trip_and_partial_legacy_deserialization() {
    let original = BaselineSnapshot {
        name: "run-01".to_string(),
        timestamp_utc: "2026-11-27T07:00:00Z".to_string(),
        elapsed_sec: 10.0,
        sample_count: 10,
        target_name: Some("game.exe".to_string()),
        affinity_mask: Some(0xFF),
        enabled_packs: vec![MetricPack::DcDemand, MetricPack::Branches],
        core_pmc_slots: 4,
        mux_groups: 1,
        ifeo_summary: "High".to_string(),
        note: "clean 0-mux".to_string(),
        counters: sample_counters(),
    };

    let json = serialize_baseline_json(&original).expect("serialize");
    let decoded = deserialize_baseline_json(&json).expect("deserialize");
    assert_eq!(original, decoded);

    // Partial legacy payload omitting core_pmc_slots, mux_groups, base_mhz, and most counters.
    // DcDemand(2) + L1L2Dc(2) + Branches(2) + ItlbFull(3) = 9 requested slots -> 2 mux bins,
    // with non-final 5-slot bin (ItlbFull + DcDemand) auto-padded to 6 slots -> 10 core_pmc_slots.
    let partial_json = r#"{
        "name": "legacy-partial",
        "enabled_packs": ["DcDemand", "L1L2Dc", "Branches", "ItlbFull"],
        "counters": {
            "inst": 2000000000,
            "aperf": 1000000000,
            "dc_dem_dram": 4000000
        }
    }"#;
    let partial = deserialize_baseline_json(partial_json).expect("deserialize partial");
    assert_eq!(partial.name, "legacy-partial");
    assert_eq!(partial.core_pmc_slots, 10);
    assert_eq!(partial.mux_groups, 2);
    assert_eq!(partial.counters.base_mhz, DEFAULT_BASE_MHZ);
    assert_eq!(partial.counters.dc_dem_dram, 4_000_000);
    assert_eq!(partial.counters.l3_access, 0);
    assert!(!partial.counters.has("l3_access"));
    assert!(!partial.is_measured());
}

#[test]
fn claimed_presence_requires_explicit_counter_value() {
    for name in ["inst", "l3_miss", "unknown_counter"] {
        let input = serde_json::json!({
            "sample_count": 1,
            "elapsed_sec": 1,
            "counters": {"present": [name, "aperf"], "cpu_ids": [0], "aperf": 100}
        });
        assert!(deserialize_baseline_json(&input.to_string()).is_err());
    }
    let measured_zero = r#"{"sample_count":1,"elapsed_sec":1,"counters":{"present":["inst","aperf"],"cpu_ids":[0],"inst":0,"aperf":100}}"#;
    assert!(deserialize_baseline_json(measured_zero)
        .unwrap()
        .is_measured());
}

#[test]
fn baseline_plan_metadata_matches_canonical_effective_plan() {
    let legacy = serde_json::json!({
        "enabled_packs": ["DcDemand", "L1L2Dc", "Branches", "ItlbFull"]
    });
    let baseline = deserialize_baseline_json(&legacy.to_string()).unwrap();
    assert_eq!((baseline.core_pmc_slots, baseline.mux_groups), (10, 2));
    assert!(!baseline.is_measured());

    for (field, invalid) in [
        ("core_pmc_slots", 9),
        ("core_pmc_slots", 0),
        ("mux_groups", 1),
        ("mux_groups", 0),
    ] {
        let mut payload = legacy.clone();
        payload[field] = serde_json::json!(invalid);
        assert!(
            deserialize_baseline_json(&payload.to_string()).is_err(),
            "{field}={invalid}"
        );
    }
    let mut partial = legacy.clone();
    partial["mux_groups"] = serde_json::json!(2);
    assert_eq!(
        deserialize_baseline_json(&partial.to_string()).unwrap(),
        baseline
    );
    let mut effective = legacy.clone();
    effective["enabled_packs"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!("ExactRetiring"));
    effective["core_pmc_slots"] = serde_json::json!(11);
    effective["mux_groups"] = serde_json::json!(2);
    assert!(deserialize_baseline_json(&effective.to_string()).is_ok());
    assert!(deserialize_baseline_json(r#"{"mux_groups":1,"core_pmc_slots":6}"#).is_err());

    let mut invalid = baseline;
    invalid.mux_groups = 1;
    assert!(serialize_baseline_json(&invalid).is_err());
}

#[test]
fn weighted_rates_derive_strictly_from_cumulative_totals() {
    // 10-sample window:
    // Sample 1: 1B inst, 1B aperf (IPC = 1.0), 10M DRAM misses (MPKI = 10.0)
    // Samples 2..=10 (9 samples): each 1B inst, 0.25B aperf (IPC = 4.0), 1M DRAM misses (MPKI = 1.0)
    // Total: 10B inst, 3.25B aperf, 19M DRAM misses.
    let cumulative = RawCumulativeCounters {
        present: ["inst", "aperf", "dc_dem_dram"]
            .into_iter()
            .map(str::to_owned)
            .collect(),
        inst: 10_000_000_000,
        aperf: 3_250_000_000,
        dc_dem_dram: 19_000_000,
        ..RawCumulativeCounters::default()
    };

    let rates = cumulative.derived_rates(&[MetricPack::DcDemand]);
    let expected_weighted_ipc = 10.0 / 3.25; // ~3.076923
    let naive_unweighted_mean_ipc = (1.0 + 9.0 * 4.0) / 10.0; // 3.7

    assert!((rates.ipc - expected_weighted_ipc).abs() < 1e-9);
    assert!((rates.ipc - naive_unweighted_mean_ipc).abs() > 0.5);

    let expected_weighted_mpki = 1.9; // 19M * 1000 / 10B
    assert!((rates.dem_dram_mpki.unwrap() - expected_weighted_mpki).abs() < 1e-9);
    // dram_mpki works on DcDemand alone (sums available demand + active HWPF DRAM counters).
    assert!((rates.dram_mpki.unwrap() - expected_weighted_mpki).abs() < 1e-9);
    // Inactive packs must return None.
    assert!(rates.hwpf_dram_mpki.is_none());
    assert!(rates.branch_miss_mpki.is_none());
}

#[test]
fn pack_intersection_filtering_skips_mismatched_packs() {
    let baseline = BaselineSnapshot {
        name: "base".to_string(),
        enabled_packs: vec![MetricPack::DcDemand, MetricPack::Branches],
        core_pmc_slots: 4,
        mux_groups: 1,
        counters: sample_counters(),
        sample_count: 10,
        elapsed_sec: 10.0,
        ..BaselineSnapshot::default()
    };
    let current = BaselineSnapshot {
        name: "curr".to_string(),
        enabled_packs: vec![MetricPack::DcDemand, MetricPack::OpCacheDecode],
        core_pmc_slots: 4,
        mux_groups: 1,
        counters: sample_counters(),
        sample_count: 10,
        elapsed_sec: 10.0,
        ..BaselineSnapshot::default()
    };

    let diff = compare_baselines(&baseline, &current);
    assert!(diff.deltas.iter().any(|d| d.key == "dem_dram_mpki"));
    assert!(diff.deltas.iter().any(|d| d.key == "dram_mpki"));
    assert!(diff.deltas.iter().any(|d| d.key == "l3_hit_mpki"));
    assert!(!diff.deltas.iter().any(|d| d.key == "branch_miss_mpki"));
    assert!(!diff.deltas.iter().any(|d| d.key == "opcache_hit_pct"));
    assert!(diff
        .skipped_metrics
        .contains(&"branch_miss_mpki".to_string()));
    assert!(diff
        .skipped_metrics
        .contains(&"branch_miss_pct".to_string()));
    assert!(diff
        .skipped_metrics
        .contains(&"opcache_hit_pct".to_string()));
}

#[test]
fn mux_warnings_and_clean_zero_mux_status() {
    let b_mux1 = BaselineSnapshot {
        name: "mux1".to_string(),
        enabled_packs: vec![MetricPack::DcDemand],
        core_pmc_slots: 2,
        mux_groups: 1,
        counters: sample_counters(),
        sample_count: 10,
        elapsed_sec: 10.0,
        ..BaselineSnapshot::default()
    };
    let c_mux2 = BaselineSnapshot {
        name: "mux2".to_string(),
        enabled_packs: vec![
            MetricPack::DcDemand,
            MetricPack::DcHwpf,
            MetricPack::Branches,
            MetricPack::L1L2Dc,
        ],
        core_pmc_slots: 10,
        mux_groups: 2,
        counters: sample_counters(),
        sample_count: 10,
        elapsed_sec: 10.0,
        ..BaselineSnapshot::default()
    };
    let diff_mismatch = compare_baselines(&b_mux1, &c_mux2);
    assert!(diff_mismatch.mux_diff_warning);
    assert!(diff_mismatch.mux_diff_reason.is_some());
    assert!(!diff_mismatch.small_delta_mux_warning);

    let mut c_mux2_small = c_mux2.clone();
    c_mux2_small.counters.inst = 10_150_000_000; // +1.5% IPC
    let diff_small_mux = compare_baselines(&c_mux2, &c_mux2_small);
    assert!(!diff_small_mux.mux_diff_warning);
    assert!(diff_small_mux.small_delta_mux_warning);
    assert!(diff_small_mux.small_delta_reason.is_some());

    let mut c_mux1_small = b_mux1.clone();
    c_mux1_small.counters.inst = 10_150_000_000; // +1.5% IPC
    let diff_clean = compare_baselines(&b_mux1, &c_mux1_small);
    assert!(!diff_clean.mux_diff_warning);
    assert!(diff_clean.mux_diff_reason.is_none());
    assert!(!diff_clean.small_delta_mux_warning);
    assert!(diff_clean.small_delta_reason.is_none());
}

#[test]
fn small_delta_warning_uses_only_defined_comparable_metrics() {
    let baseline = BaselineSnapshot {
        enabled_packs: vec![
            MetricPack::DcDemand,
            MetricPack::DcHwpf,
            MetricPack::Branches,
            MetricPack::L1L2Dc,
        ],
        core_pmc_slots: 10,
        mux_groups: 2,
        elapsed_sec: 1.0,
        sample_count: 1,
        counters: RawCumulativeCounters {
            cpu_ids: [0].into_iter().collect(),
            present: ["inst", "aperf", "branch_miss"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
            inst: 1_000,
            aperf: 1_000,
            branch_miss: 100,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut current = baseline.clone();
    current.counters.aperf = 2_000;
    current.counters.branch_miss = 101;
    let diff = compare_baselines(&baseline, &current);
    assert!(diff.small_delta_mux_warning);
    let reason = diff.small_delta_reason.unwrap();
    assert!(reason.contains("Branch Miss MPKI (+1.00%)"));
    assert!(!reason.contains("IPC"));
    assert!(!reason.contains("Branch Miss %"));

    for count in [97, 103, 104] {
        current.counters.branch_miss = count;
        assert!(!compare_baselines(&baseline, &current).small_delta_mux_warning);
    }
    current.counters.branch_miss = 99;
    assert!(compare_baselines(&baseline, &current).small_delta_mux_warning);
    current.counters.present.remove("branch_miss");
    assert!(!compare_baselines(&baseline, &current).small_delta_mux_warning);
    current.counters.present.insert("branch_miss".into());

    let mut zero_baseline = baseline.clone();
    zero_baseline.counters.branch_miss = 0;
    assert!(!compare_baselines(&zero_baseline, &current).small_delta_mux_warning);
    current.counters.cpu_ids = [1].into_iter().collect();
    assert!(!compare_baselines(&baseline, &current).small_delta_mux_warning);
    current.counters.cpu_ids = [0].into_iter().collect();
    current.mux_groups = 1;
    let invalid = compare_baselines(&baseline, &current);
    assert!(invalid.deltas.is_empty());
    assert!(!invalid.mux_diff_warning && !invalid.small_delta_mux_warning);

    current.enabled_packs = vec![MetricPack::Branches];
    current.core_pmc_slots = 2;
    let mismatch = compare_baselines(&baseline, &current);
    assert!(mismatch.mux_diff_warning && !mismatch.small_delta_mux_warning);
}

#[test]
fn composite_comparison_uses_common_constituents_and_zero_baseline_is_undefined() {
    let mut baseline = BaselineSnapshot {
        enabled_packs: vec![MetricPack::DcDemand],
        counters: sample_counters(),
        sample_count: 10,
        elapsed_sec: 10.0,
        ..Default::default()
    };
    baseline.counters.dc_dem_l3 = 0;
    let mut current = baseline.clone();
    current.enabled_packs.push(MetricPack::DcHwpf);
    current.counters.dc_dem_l3 = 100_000;
    let diff = compare_baselines(&baseline, &current);
    let dram = diff.deltas.iter().find(|d| d.key == "dram_mpki").unwrap();
    assert_eq!(dram.delta_pct, Some(0.0));
    let l3 = diff.deltas.iter().find(|d| d.key == "l3_hit_mpki").unwrap();
    assert_eq!(l3.delta_pct, None);
    assert!(l3.absolute_delta > 0.0);
    assert!(compare_baselines(&baseline, &BaselineSnapshot::default())
        .deltas
        .is_empty());

    // An unshared prefetch pack must not affect the composite, even if its counter is absent.
    current.counters.present.remove("dc_hwpf_dram");
    let diff = compare_baselines(&baseline, &current);
    assert_eq!(
        diff.deltas
            .iter()
            .find(|d| d.key == "dram_mpki")
            .unwrap()
            .delta_pct,
        Some(0.0)
    );
    // Once shared, an absent constituent invalidates the composite comparison.
    baseline.enabled_packs.push(MetricPack::DcHwpf);
    let diff = compare_baselines(&baseline, &current);
    assert!(!diff.deltas.iter().any(|d| d.key == "dram_mpki"));
    assert!(diff.skipped_metrics.iter().any(|key| key == "dram_mpki"));
}

#[test]
fn baseline_requires_identical_observed_cpu_scope_and_rejects_missing_identity() {
    let baseline = BaselineSnapshot {
        sample_count: 10,
        elapsed_sec: 10.0,
        affinity_mask: Some(0b11),
        enabled_packs: vec![MetricPack::DcDemand],
        counters: sample_counters(),
        ..Default::default()
    };
    let mut current = baseline.clone();
    assert!(baseline.same_cpu_scope(&current));
    assert!(!compare_baselines(&baseline, &current).deltas.is_empty());
    current.counters.cpu_ids = [0].into_iter().collect();
    assert!(!baseline.same_cpu_scope(&current));
    assert!(compare_baselines(&baseline, &current).deltas.is_empty());
    current.counters.cpu_ids.clear();
    assert!(!current.is_measured());
    assert!(compare_baselines(&current, &current).deltas.is_empty());
    current.counters.cpu_ids = [3].into_iter().collect();
    assert!(!current.is_measured());
}

#[test]
fn impossible_percentage_counters_are_unavailable() {
    let mut counts = sample_counters();
    counts.l3_access = 100;
    counts.l3_miss = 101;
    counts.branches = 100;
    counts.branch_miss = 101;
    let rates = counts.derived_rates(&[MetricPack::Branches]);
    assert!(!rates.has("l3_hit_pct"));
    assert_eq!(rates.branch_miss_pct, None);
}

#[test]
fn raw_baseline_counts_match_the_exact_csv_numeric_domain() {
    const LIMIT: u64 = 1 << 53;

    let mut valid_counts = sample_counters();
    valid_counts.inst = LIMIT - 1;
    valid_counts.aperf = LIMIT - 1;
    let valid = snapshot_with_counters(valid_counts);
    assert!(valid.is_measured());
    assert!(valid.counters.derived_rates(&[]).has("ipc"));
    let valid_json = serialize_baseline_json(&valid).expect("2^53 - 1 is exactly representable");
    assert!(deserialize_baseline_json(&valid_json)
        .expect("valid boundary round trip")
        .is_measured());

    for invalid_value in [LIMIT, LIMIT + 1] {
        let mut required_counts = sample_counters();
        required_counts.inst = invalid_value;
        let invalid_required = snapshot_with_counters(required_counts);
        assert!(!invalid_required.is_measured());
        assert!(invalid_required
            .counters
            .derived_rates(&[])
            .available
            .is_empty());
        assert!(serialize_baseline_json(&invalid_required).is_err());
        let raw_json = serde_json::to_string(&invalid_required)
            .expect("raw serde serialization bypasses the checked baseline API");
        assert!(deserialize_baseline_json(&raw_json).is_err());
        let diff = compare_baselines(&invalid_required, &valid);
        assert!(diff.deltas.is_empty());
        assert!(diff.skipped_metrics.iter().any(|metric| metric == "ipc"));

        let mut optional_counts = sample_counters();
        optional_counts.l3_miss = invalid_value;
        let invalid_optional = snapshot_with_counters(optional_counts);
        assert!(!invalid_optional.is_measured());
        assert!(invalid_optional
            .counters
            .derived_rates(&[])
            .available
            .is_empty());
        assert!(serialize_baseline_json(&invalid_optional).is_err());
        let raw_json = serde_json::to_string(&invalid_optional)
            .expect("raw serde serialization bypasses the checked baseline API");
        assert!(deserialize_baseline_json(&raw_json).is_err());
        assert!(compare_baselines(&invalid_optional, &valid)
            .deltas
            .is_empty());
    }

    // These snapshots differ only in an invalid instruction count. Both values round to the
    // same f64, so comparing them as measured observations would report a false zero IPC delta.
    let mut comparable = valid.clone();
    comparable.enabled_packs = vec![MetricPack::DcDemand];
    comparable.core_pmc_slots = 2;
    comparable.mux_groups = 1;

    let mut invalid_at_limit = comparable.clone();
    invalid_at_limit.counters.inst = LIMIT;
    let mut invalid_above_limit = comparable.clone();
    invalid_above_limit.counters.inst = LIMIT + 1;

    let invalid_pair = compare_baselines(&invalid_at_limit, &invalid_above_limit);
    assert!(invalid_pair.deltas.is_empty());
    assert!(invalid_pair
        .skipped_metrics
        .iter()
        .any(|metric| metric == "ipc"));

    for invalid_current in [&invalid_at_limit, &invalid_above_limit] {
        let diff = compare_baselines(&comparable, invalid_current);
        assert!(diff.deltas.is_empty());
        assert!(diff.skipped_metrics.iter().any(|metric| metric == "ipc"));
    }
}

#[test]
fn raw_baseline_validation_preserves_valid_zero_and_absent_legacy_fields() {
    let mut zero_counts = sample_counters();
    zero_counts.inst = 0;
    zero_counts.aperf = 1;
    zero_counts.cycles = 1;
    zero_counts.l3_miss = 0;
    let zero = snapshot_with_counters(zero_counts);
    assert!(zero.is_measured());
    let zero_rates = zero.counters.derived_rates(&[]);
    assert!(zero_rates.has("ipc"));
    assert_eq!(zero_rates.ipc, 0.0);
    assert!(serialize_baseline_json(&zero).is_ok());

    let legacy = BaselineSnapshot::default();
    let legacy_json =
        serialize_baseline_json(&legacy).expect("absent legacy counters remain valid");
    let decoded = deserialize_baseline_json(&legacy_json).expect("legacy round trip");
    assert!(decoded.counters.present.is_empty());
    assert!(!decoded.is_measured());
    assert!(decoded.counters.derived_rates(&[]).available.is_empty());

    let legacy_with_absent_out_of_range = snapshot_with_counters(RawCumulativeCounters {
        cpu_ids: [0, 1].into_iter().collect(),
        present: ["inst", "aperf"].into_iter().map(str::to_owned).collect(),
        inst: 100,
        aperf: 50,
        l3_miss: (1 << 53) + 1,
        ..RawCumulativeCounters::default()
    });
    let legacy_json = serialize_baseline_json(&legacy_with_absent_out_of_range)
        .expect("an absent out-of-range legacy counter is not an observation");
    let decoded = deserialize_baseline_json(&legacy_json)
        .expect("checked deserialization preserves an absent out-of-range legacy counter");
    assert!(!decoded.counters.has("l3_miss"));
    assert_eq!(decoded.counters.l3_miss, (1 << 53) + 1);
    assert!(decoded.is_measured());

    let rates = decoded.counters.derived_rates(&[]);
    assert!(rates.has("ipc"));
    assert_eq!(rates.ipc, 2.0);

    let mut current = decoded.clone();
    current.counters.inst = 200;
    let diff = compare_baselines(&decoded, &current);
    let ipc = diff
        .deltas
        .iter()
        .find(|delta| delta.key == "ipc")
        .expect("valid observed IPC remains comparable");
    assert_eq!(ipc.baseline, 2.0);
    assert_eq!(ipc.current, 4.0);
    assert_eq!(ipc.delta_pct, Some(100.0));
}

#[test]
fn l1_and_l2_hit_rates_derive_from_cumulative_totals_and_compare() {
    let base = BaselineSnapshot {
        name: "l1-base".into(),
        enabled_packs: vec![MetricPack::L1L2Dc, MetricPack::L1L2Ic, MetricPack::L1IcHit],
        elapsed_sec: 10.0,
        sample_count: 10,
        counters: sample_counters(),
        ..BaselineSnapshot::default()
    };
    let rates = base.counters.derived_rates(&base.enabled_packs);
    // sample_counters: l1_dc_access = 2B, l1_dc_miss = 50M -> 97.5% L1D hit; l2_dc_miss = 10M -> 80% L2D hit
    // l1_ic_access = 1B, l1_ic_fetch_miss = 8M -> 99.2% L1I hit; l1_ic_miss = 8M, l2_ic_miss = 2M -> 75% L2I hit
    assert!((rates.l1_dc_hit_pct.unwrap() - 97.5).abs() < 1e-9);
    assert!((rates.l2_dc_hit_pct.unwrap() - 80.0).abs() < 1e-9);
    assert!((rates.l1_ic_hit_pct.unwrap() - 99.2).abs() < 1e-9);
    assert!((rates.l2_ic_hit_pct.unwrap() - 75.0).abs() < 1e-9);

    let mut cur = base.clone();
    cur.counters.l1_dc_miss = 100_000_000; // 95.0%
    cur.counters.l1_ic_fetch_miss = 16_000_000; // 98.4%
    let diff = compare_baselines(&base, &cur);
    let l1d = diff
        .deltas
        .iter()
        .find(|d| d.key == "l1_dc_hit_pct")
        .expect("l1_dc_hit_pct delta");
    assert!((l1d.baseline - 97.5).abs() < 1e-9);
    assert!((l1d.current - 95.0).abs() < 1e-9);
    let l1i = diff
        .deltas
        .iter()
        .find(|d| d.key == "l1_ic_hit_pct")
        .expect("l1_ic_hit_pct delta");
    assert!((l1i.baseline - 99.2).abs() < 1e-9);
    assert!((l1i.current - 98.4).abs() < 1e-9);
}
