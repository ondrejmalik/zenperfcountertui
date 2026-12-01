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
        "5",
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
    assert_eq!(cli.duration, 1);
    assert_eq!(cli.interval, Some(5));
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
    assert!(Cli::try_parse_from(["zen2top", "--headless", "--duration", "0"]).is_err());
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
