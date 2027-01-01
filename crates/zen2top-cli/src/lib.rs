#![forbid(unsafe_code)]

mod headless;
mod ui;

use std::io;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Context;
use clap::{error::ErrorKind, Parser};
use zen2top_platform::{
    core::{
        packs::{resolve_packs_csv, resolve_preset, MetricPack},
        HeadlessExitCode,
    },
    live::{run_calibrate, run_unlock_pmc_live},
};

/// Native Windows 11 profiler for AMD Zen 2 hardware performance counters.
#[derive(Debug, Parser)]
#[command(name = "zen2top", version, about)]
struct Cli {
    /// List the canonical PMU presets as JSON.
    #[arg(long)]
    print_presets: bool,
    /// Write a capture report, or publish continuously without the TUI with --rtss or --traffic-monitor.
    #[arg(long)]
    headless: bool,
    /// Disable hardware PMU collection.
    #[arg(long)]
    no_pmu: bool,
    /// Publish live metrics to RTSS using fixed named Windows performance counters.
    #[arg(long, conflicts_with_all = ["calibrate", "unlock_pmc", "print_presets", "launch", "json_report", "save_baseline", "include_profiler", "symbols"])]
    rtss: bool,
    /// Publish live metrics to TrafficMonitor via shared memory.
    #[arg(long, conflicts_with_all = ["calibrate", "unlock_pmc", "print_presets", "launch", "json_report", "save_baseline", "include_profiler", "symbols"])]
    traffic_monitor: bool,
    /// Write a source-only RTSS OverlayEditor layout to a new .ovl file.
    #[arg(long, value_name = "FILE", conflicts_with_all = ["rtss", "traffic_monitor", "headless", "calibrate", "unlock_pmc", "print_presets"])]
    rtss_export_sources: Option<PathBuf>,
    /// Attach to a running process by executable name or PID.
    #[arg(long, conflicts_with = "launch")]
    target: Option<String>,
    /// Launch a child process to capture.
    #[arg(long, requires = "headless")]
    launch: Option<PathBuf>,
    /// Pin a launched child before it runs (Windows single processor group; hex 0x10 or decimal).
    #[arg(long, requires = "launch", conflicts_with = "target", value_parser = parse_affinity)]
    affinity: Option<u64>,
    /// Arguments to pass to the launched process after --.
    #[arg(last = true, requires = "launch")]
    launch_args: Vec<std::ffi::OsString>,
    /// Measure host latencies and save the calibration.
    #[arg(long, conflicts_with_all = ["headless", "unlock_pmc"])]
    calibrate: bool,
    /// Prompt interactively before evicting a PMC occupant.
    #[arg(long, conflicts_with_all = ["headless", "calibrate"])]
    unlock_pmc: bool,
    /// Zen 2 PMU preset slug.
    #[arg(long, value_parser = parse_preset)]
    preset: Option<String>,
    /// Comma-separated metric packs overriding the preset.
    #[arg(long, value_parser = parse_packs)]
    packs: Option<PackSelection>,
    /// Sampling interval in seconds (1); use --interval-ms for faster rates.
    #[arg(long, value_parser = parse_interval)]
    interval: Option<u64>,
    /// Sampling interval in milliseconds (125, 128, 144, 150, 160, 192, 200, 240, 250, 256, 300, 400, 500, 750, or 1000).
    /// Default: recommended interval for the selected preset. PMU multiplexing restricts available rates.
    #[arg(long, conflicts_with = "interval", value_parser = parse_interval_ms)]
    interval_ms: Option<u64>,
    /// Counter-weighted rolling smoothing window in samples (1-20; 1 = raw single sample).
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u8).range(1..=20))]
    smooth: u8,
    /// Compare the capture with a saved baseline.
    #[arg(long)]
    baseline: Option<PathBuf>,
    /// Save raw cumulative counters and capture metadata as a baseline.
    #[arg(long)]
    save_baseline: Option<PathBuf>,
    /// Load a .zen2sym.json symbol sidecar.
    #[arg(long)]
    symbols: Option<PathBuf>,
    /// Read configuration from a TOML file.
    #[arg(long)]
    config: Option<PathBuf>,
    /// Capture duration in seconds (default 15; RTSS/TrafficMonitor headless runs until stopped if omitted).
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
    duration: Option<u64>,
    /// Seconds to wait for a launched child before capture.
    #[arg(long, requires = "launch")]
    warmup: Option<u64>,
    /// Write JSON to this path. Omit or use - for stdout.
    #[arg(long)]
    json_report: Option<PathBuf>,
    /// Include the available function profiling data.
    #[arg(long)]
    include_profiler: bool,
}

fn parse_preset(input: &str) -> anyhow::Result<String> {
    Ok(resolve_preset(input)
        .with_context(|| format!("unknown preset {input:?}"))?
        .slug()
        .to_owned())
}

fn parse_interval(input: &str) -> anyhow::Result<u64> {
    let seconds = input.parse()?;
    anyhow::ensure!(
        seconds == 1,
        "expected 1 second; use --interval-ms for faster rates"
    );
    Ok(seconds)
}

fn parse_interval_ms(input: &str) -> anyhow::Result<u64> {
    let ms = input.parse()?;
    anyhow::ensure!(
        zen2top_platform::pmu::SAMPLING_INTERVALS_MS.contains(&ms),
        "expected one of {:?} milliseconds",
        zen2top_platform::pmu::SAMPLING_INTERVALS_MS
    );
    Ok(ms)
}

impl Cli {
    fn effective_preset(&self) -> Option<&str> {
        self.preset.as_deref().or_else(|| {
            ((self.rtss || self.traffic_monitor) && self.packs.is_none())
                .then_some(zen2top_platform::core::packs::PresetId::Rtss.slug())
        })
    }

    fn capture_duration(&self) -> u64 {
        self.duration.unwrap_or(15)
    }

    fn sampling_interval_ms(
        &self,
        packs: &[MetricPack],
        family: Option<u32>,
    ) -> anyhow::Result<u64> {
        use zen2top_platform::{
            core::packs::pack_core_pmcs_for_family,
            pmu::{
                recommended_sampling_interval_ms, sampling_interval_available,
                SAMPLING_INTERVALS_MS,
            },
        };
        let groups = pack_core_pmcs_for_family(packs, family)?.mux_groups;
        let ms = self
            .interval_ms
            .or(self.interval.map(|seconds| seconds * 1000))
            .unwrap_or_else(|| recommended_sampling_interval_ms(groups));
        anyhow::ensure!(
            self.no_pmu || sampling_interval_available(ms, groups),
            "PMU cannot use {ms} ms with {groups} core counter groups; available intervals: {:?}",
            SAMPLING_INTERVALS_MS
                .iter()
                .copied()
                .filter(|&value| sampling_interval_available(value, groups))
                .collect::<Vec<_>>()
        );
        Ok(ms)
    }
}

fn parse_affinity(input: &str) -> anyhow::Result<u64> {
    let mask = if let Some(hex) = input
        .strip_prefix("0x")
        .or_else(|| input.strip_prefix("0X"))
    {
        anyhow::ensure!(
            !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()),
            "expected a hexadecimal or decimal affinity mask"
        );
        u64::from_str_radix(hex, 16)?
    } else {
        anyhow::ensure!(
            !input.is_empty() && input.bytes().all(|b| b.is_ascii_digit()),
            "expected a hexadecimal or decimal affinity mask"
        );
        input.parse()?
    };
    anyhow::ensure!(mask != 0, "affinity mask must be nonzero");
    Ok(mask)
}

fn run(cli: Cli) -> anyhow::Result<HeadlessExitCode> {
    if let Some(path) = &cli.rtss_export_sources {
        #[cfg(windows)]
        {
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)
                .with_context(|| format!("create new RTSS source layout {}", path.display()))?;
            let layout = ui::rtss_metrics::source_layout();
            file.write_all(layout.as_bytes())
                .with_context(|| format!("write RTSS source layout {}", path.display()))?;
            println!("RTSS sources written to {}", path.display());
            return Ok(HeadlessExitCode::Ok);
        }
        #[cfg(not(windows))]
        anyhow::bail!("RTSS source export requires Windows: {}", path.display());
    }
    if cli.print_presets {
        println!(
            "{}",
            serde_json::to_string_pretty(&zen2top_platform::list_presets())?
        );
        return Ok(HeadlessExitCode::Ok);
    }
    if cli.calibrate {
        run_calibrate(
            cli.config.as_deref(),
            cli.json_report.as_deref(),
            &mut io::stdout().lock(),
        )?;
        return Ok(HeadlessExitCode::Ok);
    }
    if cli.unlock_pmc {
        run_unlock_pmc_live(&mut io::stdin().lock(), &mut io::stdout().lock())?;
        return Ok(HeadlessExitCode::Ok);
    }
    if cli.headless && !cli.rtss && !cli.traffic_monitor {
        return headless::run(cli);
    }
    ui::run(cli)
}

pub fn run_cli() -> ExitCode {
    #[cfg(all(windows, zen2top_pgo_training))]
    if let Ok(scenario) = std::env::var("ZEN2TOP_PGO_SCENARIO") {
        return match ui::pgo_training::run(&scenario) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("zen2top PGO training: {error:#}");
                ExitCode::FAILURE
            }
        };
    }

    let code = match Cli::try_parse() {
        Ok(cli) => run(cli).unwrap_or_else(|err| {
            eprintln!("zen2top: {err:#}");
            HeadlessExitCode::RuntimeError
        }),
        Err(error) => {
            let code = match error.kind() {
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion => HeadlessExitCode::Ok,
                _ => HeadlessExitCode::RuntimeError,
            };
            if let Err(write_error) = error.print() {
                eprintln!("zen2top: {write_error}");
                return ExitCode::FAILURE;
            }
            code
        }
    };
    ExitCode::from(code.as_i32() as u8)
}

#[cfg(test)]
#[path = "cli_tests.rs"]
mod tests;

#[derive(Clone, Debug)]
struct PackSelection(Vec<MetricPack>);

fn parse_packs(input: &str) -> anyhow::Result<PackSelection> {
    resolve_packs_csv(input).map(PackSelection)
}

#[cfg(feature = "window-ui")]
pub use ui::desktop::run_window;

// The instrumented GUI must exit before creating a platform or showing a dialog.
#[cfg(all(windows, feature = "window", zen2top_pgo_training))]
pub fn train_window() -> anyhow::Result<()> {
    ui::pgo_training::run("window")
}
