use super::*;

#[test]
fn cli_parses_headless_flags() {
    let cli = Cli::try_parse_from([
        "zen2top",
        "--headless",
        "--no-pmu",
        "--preset",
        "tlb-only",
        "--duration",
        "1",
        "--json-report",
        "-",
        "--launch",
        "child.exe",
        "--warmup",
        "2",
        "--interval",
        "1",
        "--packs",
        "branches,exact-retiring",
        "--",
        "--child-flag",
        "a b",
    ])
    .expect("CLI flags should parse");
    assert!(cli.headless);
    assert!(cli.no_pmu);
    assert_eq!(cli.preset.as_deref(), Some("tlb-only"));
    assert_eq!(cli.duration, Some(1));
    assert_eq!(cli.interval, Some(1));
    assert_eq!(cli.warmup, Some(2));
    assert_eq!(
        cli.packs.unwrap().0,
        [MetricPack::Branches, MetricPack::ExactRetiring]
    );
    assert_eq!(cli.launch_args, ["--child-flag", "a b"]);
}

#[test]
fn cli_print_presets_returns_ok() {
    let cli = Cli::try_parse_from(["zen2top", "--print-presets"]).expect("should parse");
    let code = run(cli).expect("--print-presets should succeed");
    assert_eq!(code, HeadlessExitCode::Ok);
}

#[test]
fn omitted_preset_preserves_configuration_and_zero_duration_is_invalid() {
    let cli = Cli::try_parse_from(["zen2top", "--headless", "--no-pmu"]).unwrap();
    assert!(cli.preset.is_none());
    assert_eq!(cli.capture_duration(), 15);
    assert!(Cli::try_parse_from(["zen2top", "--headless", "--duration", "0"]).is_err());
}

#[test]
fn practical_sampling_intervals_use_plan_defaults_and_reject_conflicts() {
    use zen2top_platform::{
        core::packs::{pack_core_pmcs_for_family, PresetId, AMD_FAMILY_ZEN2},
        pmu::{
            recommended_sampling_interval_ms, sampling_interval_available, SAMPLING_INTERVALS_MS,
        },
    };
    let default = Cli::try_parse_from(["zen2top"]).unwrap();
    let family = Some(AMD_FAMILY_ZEN2);
    for preset in PresetId::ALL {
        let packs = preset.packs();
        let groups = pack_core_pmcs_for_family(packs, family).unwrap().mux_groups;
        let recommended = default.sampling_interval_ms(packs, family).unwrap();
        assert_eq!(recommended, recommended_sampling_interval_ms(groups));
        assert!(sampling_interval_available(recommended, groups));
        for &ms in SAMPLING_INTERVALS_MS {
            let value = ms.to_string();
            let cli = Cli::try_parse_from(["zen2top", "--interval-ms", &value]).unwrap();
            assert_eq!(
                cli.sampling_interval_ms(packs, family).is_ok(),
                sampling_interval_available(ms, groups)
            );
            let os = Cli::try_parse_from(["zen2top", "--no-pmu", "--interval-ms", &value]).unwrap();
            assert_eq!(os.sampling_interval_ms(packs, family).unwrap(), ms);
        }
    }
    let legacy = Cli::try_parse_from(["zen2top", "--interval", "1"]).unwrap();
    assert_eq!(
        legacy
            .sampling_interval_ms(PresetId::KitchenSink.packs(), family)
            .unwrap(),
        1000
    );
    for invalid in ["0", "10", "100", "120", "501", "2000", "5000", "-10", "nan"] {
        assert!(Cli::try_parse_from(["zen2top", "--interval-ms", invalid]).is_err());
    }
    for invalid in ["2", "5"] {
        assert!(Cli::try_parse_from(["zen2top", "--interval", invalid]).is_err());
    }
    assert!(Cli::try_parse_from(["zen2top", "--interval", "1", "--interval-ms", "125"]).is_err());
}

#[test]
fn cli_parses_calibrate_and_unlock_pmc_and_rejects_conflicts() {
    let cal = Cli::try_parse_from([
        "zen2top",
        "--calibrate",
        "--config",
        "scratch.toml",
        "--json-report",
        "-",
    ])
    .expect("--calibrate should parse");
    assert!(cal.calibrate);
    assert_eq!(
        cal.config.as_deref(),
        Some(std::path::Path::new("scratch.toml"))
    );
    assert_eq!(cal.json_report.as_deref(), Some(std::path::Path::new("-")));

    let unlock =
        Cli::try_parse_from(["zen2top", "--unlock-pmc"]).expect("--unlock-pmc should parse");
    assert!(unlock.unlock_pmc);

    assert!(Cli::try_parse_from(["zen2top", "--calibrate", "--headless"]).is_err());
    assert!(Cli::try_parse_from(["zen2top", "--unlock-pmc", "--headless"]).is_err());
    assert!(Cli::try_parse_from(["zen2top", "--calibrate", "--unlock-pmc"]).is_err());
}

#[test]
fn rtss_flags_select_singleton_and_allow_headless_streaming() {
    assert!(!Cli::try_parse_from(["zen2top"]).unwrap().rtss);
    let rtss_default = Cli::try_parse_from(["zen2top", "--rtss"]).unwrap();
    assert!(rtss_default.rtss);
    assert_eq!(rtss_default.effective_preset(), Some("rtss"));
    let rtss_override =
        Cli::try_parse_from(["zen2top", "--rtss", "--preset", "kitchen-sink"]).unwrap();
    assert_eq!(rtss_override.effective_preset(), Some("kitchen-sink"));
    let rtss_packs = Cli::try_parse_from(["zen2top", "--rtss", "--packs", "Branches"]).unwrap();
    assert_eq!(rtss_packs.effective_preset(), None);
    let streaming = Cli::try_parse_from(["zen2top", "--rtss", "--headless"]).unwrap();
    assert!(streaming.rtss && streaming.headless);
    assert_eq!(streaming.effective_preset(), Some("rtss"));
    assert_eq!(streaming.duration, None);
    let bounded =
        Cli::try_parse_from(["zen2top", "--rtss", "--headless", "--duration", "3"]).unwrap();
    assert_eq!(bounded.duration, Some(3));
    assert!(Cli::try_parse_from(["zen2top", "--rtss-legacy"]).is_err());
    assert!(
        Cli::try_parse_from(["zen2top", "--rtss", "--headless", "--json-report", "-"]).is_err()
    );
    let export = Cli::try_parse_from(["zen2top", "--rtss-export-sources", "sources.ovl"]).unwrap();
    assert_eq!(
        export.rtss_export_sources.as_deref(),
        Some(std::path::Path::new("sources.ovl"))
    );
    for flag in ["--calibrate", "--unlock-pmc", "--print-presets"] {
        assert!(Cli::try_parse_from(["zen2top", "--rtss", flag]).is_err());
        assert!(
            Cli::try_parse_from(["zen2top", "--rtss-export-sources", "sources.ovl", flag]).is_err()
        );
    }
    assert!(Cli::try_parse_from([
        "zen2top",
        "--rtss-export-sources",
        "sources.ovl",
        "--headless"
    ])
    .is_err());
    assert!(
        Cli::try_parse_from(["zen2top", "--rtss", "--rtss-export-sources", "sources.ovl"]).is_err()
    );
}

#[test]
fn traffic_monitor_flags_mirror_rtss_and_allow_combining_with_rtss() {
    assert!(!Cli::try_parse_from(["zen2top"]).unwrap().traffic_monitor);
    let tm_default = Cli::try_parse_from(["zen2top", "--traffic-monitor"]).unwrap();
    assert!(tm_default.traffic_monitor);
    assert!(!tm_default.rtss);
    assert_eq!(tm_default.effective_preset(), Some("rtss"));
    let tm_override =
        Cli::try_parse_from(["zen2top", "--traffic-monitor", "--preset", "kitchen-sink"]).unwrap();
    assert_eq!(tm_override.effective_preset(), Some("kitchen-sink"));
    let tm_packs =
        Cli::try_parse_from(["zen2top", "--traffic-monitor", "--packs", "Branches"]).unwrap();
    assert_eq!(tm_packs.effective_preset(), None);
    let streaming = Cli::try_parse_from(["zen2top", "--traffic-monitor", "--headless"]).unwrap();
    assert!(streaming.traffic_monitor && streaming.headless);
    assert_eq!(streaming.duration, None);
    let combined =
        Cli::try_parse_from(["zen2top", "--rtss", "--traffic-monitor", "--headless"]).unwrap();
    assert!(combined.rtss && combined.traffic_monitor && combined.headless);
    assert_eq!(combined.effective_preset(), Some("rtss"));
    let bounded = Cli::try_parse_from([
        "zen2top",
        "--traffic-monitor",
        "--headless",
        "--duration",
        "5",
    ])
    .unwrap();
    assert_eq!(bounded.duration, Some(5));
    assert!(Cli::try_parse_from([
        "zen2top",
        "--traffic-monitor",
        "--headless",
        "--json-report",
        "-"
    ])
    .is_err());
    for flag in ["--calibrate", "--unlock-pmc", "--print-presets"] {
        assert!(Cli::try_parse_from(["zen2top", "--traffic-monitor", flag]).is_err());
    }
    assert!(Cli::try_parse_from([
        "zen2top",
        "--traffic-monitor",
        "--rtss-export-sources",
        "sources.ovl"
    ])
    .is_err());
}

#[test]
fn cli_smooth_flag_accepts_1_through_20_and_rejects_out_of_range() {
    assert_eq!(Cli::try_parse_from(["zen2top"]).unwrap().smooth, 1);
    for n in 1..=20 {
        let arg = n.to_string();
        let cli = Cli::try_parse_from(["zen2top", "--smooth", &arg]).unwrap();
        assert_eq!(cli.smooth, n);
    }
    for invalid in ["0", "21", "-1", "abc"] {
        assert!(Cli::try_parse_from(["zen2top", "--smooth", invalid]).is_err());
    }
}
