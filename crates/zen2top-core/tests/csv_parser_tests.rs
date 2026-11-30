use std::collections::BTreeMap;

use zen2top_core::csv_parser::{
    parse_report_core_csv, parse_report_l3_csv, CcxTopology, CounterId, CounterSet,
    CsvSampleOptions,
};
use zen2top_core::packs::MetricPack;

fn approx_eq(a: f64, b: f64, eps: f64) {
    assert!(
        (a - b).abs() <= eps,
        "expected {a} to be within {eps} of {b}"
    );
}

#[test]
fn parses_multicore_amduprof_headers_and_ccx_splits() {
    let csv = "\
# AMDuProf core sample
core,core/dc_dem_dram=(0x430843),core/aperf=(aperf),core/mperf=(mperf),core/inst=(irperf),core/ret_uops=(0x4300C1)
Core 0,100,4000000000,3800000000,6000000000,7200000000
Core 1,200,2000000000,1900000000,2000000000,2400000000
Core 6,50,3800000000,3800000000,7600000000,8000000000

";
    let opts = CsvSampleOptions {
        affinity_mask: None,
        base_mhz: 3800.0,
        interval_sec: 1.0,
        topology: CcxTopology::zen2_ryzen_3600x(),
    };
    let parsed = parse_report_core_csv(csv, &opts).expect("valid core csv");
    assert_eq!(parsed.per_cpu.len(), 3);
    assert_eq!(parsed.ccx_totals.len(), 2);

    // Core 0: IPC = 6e9 / 4e9 = 1.5, CPI = 4/6 = 0.6667, Eff GHz = (4e9/3.8e9)*3.8 = 4.0, C0% = 100.0
    let c0 = &parsed.per_cpu[0];
    assert_eq!(c0.cpu_id, 0);
    assert_eq!(c0.ccx_id, 0);
    approx_eq(c0.counters.dc_dem_dram, 100.0, 1e-9);
    approx_eq(c0.ipc, 1.5, 1e-6);
    approx_eq(c0.actual_cpi, 4.0 / 6.0, 1e-6);
    approx_eq(c0.eff_ghz, 4.0, 1e-6);
    approx_eq(c0.c0_pct, 100.0, 1e-6);

    // Core 1: C0% = (1.9e9 / 3.8e9) * 100 = 50.0
    approx_eq(parsed.per_cpu[1].c0_pct, 50.0, 1e-6);

    // CCX0 aggregate (Core 0 + Core 1): inst=8e9, aperf=6e9, mperf=5.7e9, avg C0%=75.0
    let ccx0 = &parsed.ccx_totals[0];
    assert_eq!(ccx0.ccx_id, Some(0));
    assert_eq!(ccx0.cpu_count, 2);
    approx_eq(ccx0.counters.dc_dem_dram, 300.0, 1e-9);
    approx_eq(ccx0.ipc, 8.0 / 6.0, 1e-6);
    approx_eq(ccx0.eff_ghz, 4.0, 1e-6);
    approx_eq(ccx0.c0_pct, 75.0, 1e-6);

    // CCX1 aggregate (Core 6): inst=7.6e9, aperf=3.8e9, mperf=3.8e9, IPC=2.0, Eff GHz=3.8
    let ccx1 = &parsed.ccx_totals[1];
    assert_eq!(ccx1.ccx_id, Some(1));
    assert_eq!(ccx1.cpu_count, 1);
    approx_eq(ccx1.ipc, 2.0, 1e-6);
    approx_eq(ccx1.eff_ghz, 3.8, 1e-6);

    // Total aggregate
    assert_eq!(parsed.total.cpu_count, 3);
    approx_eq(parsed.total.counters.inst, 15_600_000_000.0, 1e-3);
    approx_eq(parsed.total.counters.aperf, 9_800_000_000.0, 1e-3);
    approx_eq(parsed.total.c0_pct, (100.0 + 50.0 + 100.0) / 3.0, 1e-6);
}

#[test]
fn affinity_mask_excludes_ccx1_cpus() {
    let csv = "\
cpu,aperf,mperf,inst
0,1000,1000,1500
5,1000,1000,1500
6,1000,1000,2000
11,1000,1000,2000
";
    let opts = CsvSampleOptions {
        affinity_mask: Some(0x003F), // CPUs 0..=5 only (CCX0)
        base_mhz: 3800.0,
        interval_sec: 1.0,
        topology: CcxTopology::zen2_ryzen_3600x(),
    };
    let parsed = parse_report_core_csv(csv, &opts).expect("valid core csv");
    assert_eq!(parsed.per_cpu.len(), 2);
    assert_eq!(parsed.ccx_totals.len(), 1);
    assert_eq!(parsed.ccx_totals[0].ccx_id, Some(0));
    assert_eq!(parsed.per_cpu[0].cpu_id, 0);
    assert_eq!(parsed.per_cpu[1].cpu_id, 5);
}

#[test]
fn zero_denominators_never_produce_nan_or_inf() {
    let csv = "\
cpu,aperf,mperf,cycles,inst
0,0,0,0,0
";
    let opts = CsvSampleOptions {
        affinity_mask: None,
        base_mhz: 3800.0,
        interval_sec: 1.0,
        topology: CcxTopology::from_cpu_ccx_pairs(&[(0, 0)]),
    };
    let parsed = parse_report_core_csv(csv, &opts).expect("valid zero csv");
    let r = &parsed.per_cpu[0];
    assert!(!r.valid.ipc && !r.valid.actual_cpi && !r.valid.eff_ghz);
    assert!(r.valid.c0_pct && r.c0_pct == 0.0);

    let l3_csv = "ccx,l3_access,l3_miss,l3_lat,l3_mtype\nCCX 0,0,0,0,0\n";
    let l3 = parse_report_l3_csv(l3_csv, 0.0).expect("valid zero l3 csv");
    assert!(!l3.total.hit_valid && !l3.total.lat_cyc_valid && !l3.total.lat_ns_valid);
}

#[test]
fn parses_dual_ccx_l3_csv_and_computes_hit_and_latency() {
    let csv = "\
ccx,l3/l3_access=(0xFF0F00000040FF04),l3/l3_miss=(0xFF0F000000400104),l3/l3_lat=(0xFF0F000000400090),l3/l3_mtype=(0xFF0F000000401F9A)
CCX 0,1000,100,500,100
CCX 1,3000,300,1500,300
";
    let parsed = parse_report_l3_csv(csv, 4.0).expect("valid l3 csv");
    assert_eq!(parsed.per_ccx.len(), 2);
    // CCX0: hit = 90%, lat_cyc = (500 * 16) / 100 = 80.0, lat_ns = 80.0 / 4.0 = 20.0
    approx_eq(parsed.per_ccx[0].l3_hit_pct, 90.0, 1e-6);
    approx_eq(parsed.per_ccx[0].lat_cyc, 80.0, 1e-6);
    approx_eq(parsed.per_ccx[0].lat_ns, 20.0, 1e-6);
    // Unified total: access=4000, miss=400 -> 90%, lat=2000, mtype=400 -> 80 cyc / 20 ns
    approx_eq(parsed.total.l3_hit_pct, 90.0, 1e-6);
    approx_eq(parsed.total.lat_cyc, 80.0, 1e-6);
    approx_eq(parsed.total.lat_ns, 20.0, 1e-6);
}

#[test]
fn empty_csv_returns_error() {
    let opts = CsvSampleOptions::default();
    assert!(parse_report_core_csv("  \n# only comments\n", &opts).is_err());
    assert!(parse_report_l3_csv("", 4.0).is_err());
}

#[test]
fn malformed_or_ambiguous_counter_input_is_rejected() {
    let opts = CsvSampleOptions::default();
    for csv in [
        "garbage\n42",
        "aperf,mperf,inst\n1,2,3",
        "cpu,core,aperf,mperf,inst\n0,0,1,2,3",
        "cpu,aperf,mperf,inst\n0,1,2",
        "cpu,aperf,mperf,inst\nfoo 1,1,2,3",
        "cpu,aperf,mperf,inst\n0,1,2,NaN",
        "cpu,aperf,mperf,inst\n0,1,2,-1",
        "cpu,aperf,mperf,inst\n0,1,2,3\n0,4,5,6",
        "cpu,aperf,mperf,inst,irperf\n0,1,2,3,3",
    ] {
        assert!(parse_report_core_csv(csv, &opts).is_err(), "{csv}");
    }
    assert!(parse_report_l3_csv("ccx,l3_access,l3_miss\n0,10", 4.0).is_err());
    assert!(parse_report_l3_csv("l3_access\n10", 4.0).is_err());
    assert!(parse_report_l3_csv("ccx\n0", 4.0).is_err());
    assert!(parse_report_l3_csv("ccx,ccx_id,l3_access\n0,0,10", 4.0).is_err());
    let core = parse_report_core_csv("cpu,aperf,mperf,inst,ret_uops\n0,1,2,3,0", &opts).unwrap();
    assert!(core.total.counters.has("ret_uops"));
    assert!(!core.total.counters.has("branch_miss"));
}

#[test]
fn explicit_event_identity_and_namespace_must_match() {
    let options = CsvSampleOptions::default();
    for header in [
        "cpu,inst,aperf,mperf,core/branch_miss=(0xDEADBEEF)",
        "cpu,inst,aperf,mperf,core/branch_miss=(0x4300C2)",
        "cpu,l3/inst,aperf,mperf,branch_miss",
        "cpu,inst=(bogus),aperf,mperf,branch_miss",
        "cpu,inst,aperf,mperf,core/branch_miss=(0x4300C3",
        "cpu=(cpu),inst,aperf,mperf,branch_miss",
    ] {
        assert!(
            parse_report_core_csv(&format!("{header}\n0,100,100,100,1"), &options).is_err(),
            "{header}"
        );
    }
    let valid = parse_report_core_csv(
        "cpu,core/inst=(irperf),aperf,mperf,core/custom_alias=(0x4300C3)\n0,100,100,100,1",
        &options,
    )
    .unwrap();
    assert_eq!(valid.total.counters.branch_miss, 1.0);
    assert!(parse_report_l3_csv("ccx,core/l3_access,l3_miss\n0,100,1", 4.0).is_err());
    assert!(parse_report_l3_csv("ccx,l3/l3_access=(0xBAD),l3_miss\n0,100,1", 4.0).is_err());
}

#[test]
fn raw_counts_are_exact_integers_including_decimal_and_scientific_syntax() {
    let options = CsvSampleOptions::default();
    for count in [
        "0.4",
        "9007199254740993",
        "1e30",
        "1000000000000000.01",
        "1e-1",
    ] {
        let csv = format!("cpu,inst,aperf,mperf\n0,{count},1,1");
        assert!(parse_report_core_csv(&csv, &options).is_err(), "{count}");
    }
    let valid =
        parse_report_core_csv("cpu,inst,aperf,mperf\n0,1.25e3,100.00,0e-4", &options).unwrap();
    assert_eq!(valid.total.counters.inst, 1250.0);
    assert_eq!(valid.total.counters.aperf, 100.0);
    assert_eq!(valid.total.counters.mperf, 0.0);
    assert!(parse_report_core_csv(
        "cpu,inst,aperf,mperf\n0,4503599627370496,1,1\n1,4503599627370496,1,1",
        &options
    )
    .is_err());
    assert!(parse_report_l3_csv("ccx,l3_access\n0,0.5", 4.0).is_err());
    assert!(zen2top_core::csv_parser::checked_raw_count(1.5).is_err());
    assert!(zen2top_core::csv_parser::checked_raw_count(f64::INFINITY).is_err());
    assert_eq!(zen2top_core::csv_parser::checked_raw_count(0.0).unwrap(), 0);
}

#[test]
fn impossible_l3_hit_ratio_is_not_certified_as_zero() {
    let l3 = parse_report_l3_csv("ccx,l3_access,l3_miss\n0,100,101", 4.0).unwrap();
    assert!(!l3.total.hit_valid);
    assert!(!l3.per_ccx[0].hit_valid);
    let mixed = parse_report_l3_csv("ccx,l3_access,l3_miss\n0,100,101\n1,100,0", 4.0).unwrap();
    assert!(!mixed.total.hit_valid);
    assert!(!mixed.total.has("l3_miss"));
    assert!(mixed.per_ccx[1].hit_valid);
}

#[test]
fn impossible_branch_pair_stays_unavailable_across_cpus() {
    let csv = "cpu,inst,aperf,mperf,branches,branch_miss\n0,1000,1000,1000,100,101\n1,1000,1000,1000,100,0";
    let parsed = parse_report_core_csv(csv, &CsvSampleOptions::default()).unwrap();
    assert!(!parsed.total.counters.has("branch_miss"));
    assert!(parsed.per_cpu[1].counters.has("branch_miss"));
}

#[test]
fn quoted_and_unquoted_samples_have_identical_observations() {
    let opts = CsvSampleOptions::default();
    let plain = parse_report_core_csv(
        "cpu,inst,aperf,mperf,branch_miss\n0,1000,1000,1000,0\n1,2000,1000,1000,1",
        &opts,
    )
    .unwrap();
    let quoted = parse_report_core_csv(
        "\"CPU\", \"CORE/INST=(IRPERF)\",\"aperf\",\"mperf\",\"custom,\"\"alias=(0x4300C3)\"\r\n \"CoRe 0\" , \"+001000\" ,\"1e3\",\"1000.0\",\"0\"\r\n\"logical CPU 1\",2000,1000,1000,1",
        &opts,
    ).unwrap();
    assert_eq!(quoted, plain);
    assert!(quoted.total.counters.has_counter(CounterId::BranchMiss));
    assert!(!quoted.total.counters.has_counter(CounterId::Branches));
    assert_eq!(
        parse_report_l3_csv("ccx,l3_access,l3_miss\n0,100,5", 4.0).unwrap(),
        parse_report_l3_csv(
            "\"CCX\",\"L3/l3_access=(0xFF0F00000040FF04)\",\"l3_miss\"\n\"CCX 0\",\"100\",5",
            4.0
        )
        .unwrap()
    );
}

#[test]
fn malformed_quotes_widths_and_integer_syntax_still_fail() {
    let opts = CsvSampleOptions::default();
    for row in [
        "0,\"1,2,3",
        "0,1\"2,2,3",
        "0,\"1\"x,2,3",
        "0,\"1\"\"2\",2,3",
        "0,1,2,3,",
        "0,1,2,",
        "0,++1,2,3",
        "0,-0,2,3",
        "0,18446744073709551616,2,3",
        "0,9007199254740992,2,3",
        "0,9007199254740991.0000000001,2,3",
    ] {
        assert!(
            parse_report_core_csv(&format!("cpu,inst,aperf,mperf\n{row}"), &opts).is_err(),
            "{row}"
        );
    }
    let maximum = parse_report_core_csv(
        "cpu,inst,aperf,mperf\n0,+0009007199254740991,1.,.1e1",
        &opts,
    )
    .unwrap();
    assert_eq!(maximum.total.counters.inst, 9007199254740991.0);
    assert_eq!(maximum.total.counters.aperf, 1.0);
    assert_eq!(maximum.total.counters.mperf, 1.0);
    for csv in [
        "ccx,l3_access\n0,\"1\"x",
        "ccx,l3_access\n0,1,",
        "ccx,l3_access\n0,1\n0,2",
        "ccx,l3_access,l3/alias=(0xff0f00000040ff04)\n0,1,2",
    ] {
        assert!(parse_report_l3_csv(csv, 4.0).is_err(), "{csv}");
    }
}

#[test]
fn counter_set_keeps_canonical_json_and_intersection_semantics() {
    use CounterId::*;
    let mut set: CounterSet = [Inst, StlfInterlock, Aperf, BranchMiss, Branches, Inst]
        .into_iter()
        .collect();
    assert_eq!(
        serde_json::to_string(&set).unwrap(),
        r#"["aperf","branch_miss","branches","inst","stlf_interlock"]"#
    );
    let other: CounterSet = [Inst, StlfInterlock, L3Access].into_iter().collect();
    set.intersect_assign(other);
    assert_eq!(set.names().collect::<Vec<_>>(), ["inst", "stlf_interlock"]);
    set.union_assign(other);
    assert!(set.contains_counter(L3Access));
    set.remove_counter(StlfInterlock);
    assert_eq!(
        serde_json::from_str::<CounterSet>(&serde_json::to_string(&set).unwrap()).unwrap(),
        set
    );
    assert!(serde_json::from_str::<CounterSet>(r#"["inst","unknown"]"#).is_err());
    assert!(serde_json::from_str::<CounterSet>(r#"["irperf"]"#).is_err());
    assert!(serde_json::from_str::<CounterSet>("1").is_err());
    assert!(!set.contains("unknown"));
    let parsed = parse_report_core_csv(
        "cpu,inst,aperf,mperf\n0,0,1,1",
        &CsvSampleOptions::default(),
    )
    .unwrap();
    let mut value = serde_json::to_value(&parsed.total.counters).unwrap();
    value.as_object_mut().unwrap().remove("present");
    let legacy: zen2top_core::csv_parser::CoreCounters = serde_json::from_value(value).unwrap();
    assert!(legacy.present.is_empty());
    assert_eq!(parsed.total.counters.inst, 0.0);
    assert!(parsed.total.counters.has_counter(Inst));
}

#[test]
fn decimal_scaling_handles_long_mantissas_without_rounding() {
    let opts = CsvSampleOptions::default();
    let zeros = "0".repeat(128);
    for (count, expected) in [
        (
            format!("{zeros}9007199254740991{zeros}e-128"),
            9007199254740991.0,
        ),
        (format!("0.{zeros}123000e131"), 123.0),
        (format!("123.{zeros}"), 123.0),
        ("0e2147483647".into(), 0.0),
        ("0e-2147483648".into(), 0.0),
        ("9007199254740991000.000e-3".into(), 9007199254740991.0),
    ] {
        let csv = format!("cpu,inst,aperf,mperf\n0,{count},1,1");
        let parsed = parse_report_core_csv(&csv, &opts).unwrap();
        assert_eq!(parsed.total.counters.inst, expected, "{count}");
    }
    for count in [
        format!("9007199254740991{zeros}1e-129"),
        format!("9007199254740992{zeros}e-128"),
        format!("0.{zeros}1e128"),
        "1e2147483647".into(),
        "1e-2147483648".into(),
        "0e2147483648".into(),
        "1.0.0".into(),
    ] {
        let csv = format!("ccx,l3_access\n0,{count}");
        assert!(parse_report_l3_csv(&csv, 4.0).is_err(), "{count}");
    }
    assert!(parse_report_core_csv("cpu,inst,aperf,mperf,l3_access\n0,1,1,1,1", &opts).is_err());
    assert!(parse_report_l3_csv("ccx,inst\n0,1", 4.0).is_err());
}

#[test]
fn every_canonical_counter_has_distinct_availability_and_stable_json() {
    let names = [
        "aperf",
        "branch_miss",
        "branches",
        "cycles",
        "dc_cross_ccx",
        "dc_dem_dram",
        "dc_dem_l3",
        "dc_hwpf_dram",
        "dc_hwpf_l3",
        "dec_uops",
        "inst",
        "l1_dc_miss",
        "l1_dtlb_miss_l2_hit",
        "l1_ic_miss",
        "l1_itlb_hit",
        "l1_itlb_miss_l2_hit",
        "l2_dc_miss",
        "l2_dtlb_miss",
        "l2_ic_miss",
        "l2_itlb_miss",
        "l2_pf_dram",
        "l2_pf_l3",
        "l3_access",
        "l3_lat",
        "l3_miss",
        "l3_mtype",
        "locks_serial",
        "misal_access",
        "mperf",
        "oc_uops",
        "ret_uops",
        "stlf_interlock",
    ];
    let mut all = CounterSet::default();
    for name in names {
        let id = CounterId::from_name(name).unwrap();
        assert_eq!(id.name(), name);
        let singleton: CounterSet = [id].into_iter().collect();
        assert_eq!(singleton.names().collect::<Vec<_>>(), [name]);
        for other in names {
            assert_eq!(singleton.contains(other), other == name);
        }
        assert!(all.insert_counter(id), "duplicate counter bit: {name}");
    }
    assert_eq!(all.names().collect::<Vec<_>>(), names);
    assert_eq!(serde_json::to_value(all).unwrap(), serde_json::json!(names));
    for name in names {
        let id = CounterId::from_name(name).unwrap();
        let mut intersection = all;
        intersection.intersect_assign([id].into_iter().collect());
        assert_eq!(intersection.names().collect::<Vec<_>>(), [name]);
        intersection.remove_counter(id);
        assert!(intersection.is_empty());
    }
}

#[test]
fn raw_count_conversion_preserves_exact_domain_boundaries() {
    use zen2top_core::csv_parser::checked_raw_count;
    for (value, expected) in [
        (-0.0, 0),
        (0.0, 0),
        (1.0, 1),
        (9007199254740991.0, 9007199254740991),
    ] {
        assert_eq!(checked_raw_count(value).unwrap(), expected);
    }
    for value in [
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        -1.0,
        0.5,
        f64::from_bits(1),
        9007199254740992.0,
        f64::MAX,
    ] {
        assert!(checked_raw_count(value).is_err(), "invalid count {value:?}");
    }
}

#[test]
fn every_metric_pack_event_code_matches_the_core_parser_identity() {
    let mut event_by_counter = BTreeMap::<&'static str, &'static str>::new();

    for pack in MetricPack::ALL {
        let events = pack.events();
        let hex_codes = pack.hex_codes();
        assert_eq!(
            events.len(),
            hex_codes.len(),
            "{} event/code pairs",
            pack.id_str()
        );

        for (event, declared_code) in events.iter().zip(hex_codes) {
            let body = event
                .strip_prefix("core/")
                .expect("pack events use the core namespace");
            let (name, assigned) = body
                .split_once("=(")
                .expect("pack event includes an explicit code");
            let assigned = assigned
                .strip_suffix(')')
                .expect("pack event code closes its parentheses");
            assert_eq!(assigned, declared_code, "{} code accessor", pack.id_str());

            let id = CounterId::from_name(name)
                .unwrap_or_else(|| panic!("{} has unknown counter name {name}", pack.id_str()));
            if let Some(existing) = event_by_counter.insert(id.name(), *event) {
                assert_eq!(
                    existing,
                    *event,
                    "shared {} declarations must retain one canonical event",
                    id.name()
                );
            }
        }
    }

    let event_headers = event_by_counter.values().copied().collect::<Vec<_>>();
    let header = format!("cpu,aperf,mperf,cycles,inst,{}", event_headers.join(","));
    let mut row = vec!["0", "100", "100", "100", "100"];
    row.extend(std::iter::repeat("1").take(event_headers.len()));
    let csv = format!("{header}\n{}\n", row.join(","));
    let parsed = parse_report_core_csv(&csv, &CsvSampleOptions::default())
        .expect("all canonical pack event/code pairs should parse together");

    for name in event_by_counter.keys() {
        let id = CounterId::from_name(name).expect("canonical counter name");
        assert!(
            parsed.total.counters.has_counter(id),
            "parser omitted declared pack counter {name}"
        );
    }

    let uppercase_headers = event_headers
        .iter()
        .map(|event| event.to_ascii_uppercase())
        .collect::<Vec<_>>();
    let uppercase_header = format!(
        "cpu,aperf,mperf,cycles,inst,{}",
        uppercase_headers.join(",")
    );
    let uppercase_csv = format!("{uppercase_header}\n{}\n", row.join(","));
    let uppercase = parse_report_core_csv(&uppercase_csv, &CsvSampleOptions::default())
        .expect("event namespace, names and hexadecimal codes are case-normalized");
    for name in event_by_counter.keys() {
        let id = CounterId::from_name(name).expect("canonical counter name");
        assert!(uppercase.total.counters.has_counter(id), "uppercase {name}");
    }

    let fixed_alias = "cpu,aperf,mperf,cycles,core/inst=(irperf)\n0,100,100,100,100\n";
    let alias = parse_report_core_csv(fixed_alias, &CsvSampleOptions::default())
        .expect("irperf remains the canonical fixed instruction counter alias");
    assert!(alias.total.counters.has_counter(CounterId::Inst));
    assert!(event_by_counter.contains_key(CounterId::RetUops.name()));

    let mismatched = "cpu,aperf,mperf,cycles,inst,core/branches=(0x4300c3)\n0,100,100,100,100,1\n";
    assert!(
        parse_report_core_csv(mismatched, &CsvSampleOptions::default()).is_err(),
        "a known name paired with another counter's code must be rejected"
    );

    let duplicate = "cpu,aperf,mperf,cycles,inst,core/branches=(0x4300c2),core/branches=(0x4300c2)\n0,100,100,100,100,1,1\n";
    assert!(
        parse_report_core_csv(duplicate, &CsvSampleOptions::default()).is_err(),
        "duplicate declarations must not create an extra counter"
    );
}
