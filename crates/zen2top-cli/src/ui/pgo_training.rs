//! Instrumentation-only workload for the shared live PMU and UI paths.
//! Samples model the shape of a 6C/12T Zen 2 stream. They never reach OS publishers.

use std::{fmt::Write as _, hint::black_box};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{layout::Rect, TerminalOptions, Viewport};
use zen2top_platform::{
    core::{
        csv_parser::CcxTopology,
        packs::{PresetId, AMD_FAMILY_ZEN2},
    },
    live::LiveWin32Result,
    pmu::recommended_sampling_interval_ms,
    win32::traffic_monitor::{PipelineTelemetry, SharedTelemetry},
};

use super::*;

const LOGICAL_CPUS: usize = 12;

pub(crate) fn run(scenario: &str) -> anyhow::Result<()> {
    // Consecutive frames on each tab keep terminal diffs and history realistic.
    // Overview and Cache get most redraws. The remaining tabs stay warm.
    let (preset, frames): (_, &[(char, usize)]) = match scenario {
        "tui" | "window" => (
            PresetId::KitchenSink,
            &[
                ('1', 42),
                ('2', 28),
                ('3', 16),
                ('6', 8),
                ('4', 4),
                ('5', 3),
                ('7', 3),
                ('8', 2),
                ('1', 10),
            ],
        ),
        "overlay" => (PresetId::Rtss, &[('1', 44)]),
        _ => anyhow::bail!("unknown scenario {scenario:?}"),
    };
    let topology = fixture_topology();
    let enabled_packs = preset.packs().to_vec();
    let plan = pack_core_pmcs_for_family(&enabled_packs, topology.cpu_family)?;
    let interval_ms = recommended_sampling_interval_ms(plan.mux_groups);
    let config = Zen2Config::default();
    let smooth_samples = if scenario == "overlay" { 5 } else { 1 };
    let mut app = App::new(AppInit {
        config: config.clone(),
        enabled_packs: enabled_packs.clone(),
        no_pmu: false,
        interval_ms,
        target: TargetState::SystemWide,
        logical_cpus: topology.logical_cpus,
        active_baseline: None,
    });
    app.set_cpu_family(topology.cpu_family);
    app.smooth_samples = smooth_samples;
    let mut state = WorkerState::new(WorkerConfig {
        config,
        topology,
        enabled_packs,
        no_pmu: false,
        headless_rtss: scenario == "overlay",
        interval_ms,
        smooth_samples,
        baseline: None,
    });
    let core_names = std::iter::once("inst")
        .chain(["aperf", "mperf"])
        .chain(plan.core_events.iter().filter_map(|event| {
            let (_, rest) = event.split_once('/')?;
            rest.split_once("=(").map(|(name, _)| name)
        }))
        .collect::<BTreeSet<_>>();
    // Reuse a short sequence of CSV payloads to keep fixture formatting cheap.
    let rows = (0..8)
        .map(|tick| fixture_csv(&core_names, interval_ms, tick))
        .collect::<Vec<_>>();
    let origin_ms = state.baseline_not_before_ms;
    let mut terminal = (scenario == "tui")
        .then(|| {
            Terminal::with_options(
                CrosstermBackend::new(io::sink()),
                TerminalOptions {
                    viewport: Viewport::Fixed(Rect::new(0, 0, 140, 43)),
                },
            )
        })
        .transpose()?;
    let mut last_publish = None;
    let mut saw_advisor = false;
    for &(tab, count) in frames {
        if scenario != "overlay" {
            let _ = app.handle_key(KeyEvent::new(KeyCode::Char(tab), KeyModifiers::NONE));
            if app.open_modal.is_some() {
                let _ = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
            }
        }
        for frame_idx in 0..count {
            let (core, l3) = &rows[state.sample_count as usize % rows.len()];
            state.sample_count += 1;
            let timestamp = origin_ms + state.sample_count * interval_ms;
            let mut sample = PmuSample::new(
                timestamp,
                Some(core.clone()),
                Some(l3.clone()),
                1,
                Some(interval_ms),
            );
            state.elapsed_sec += sample.effective_interval_sec();
            let parsed = parse_worker_pmu(&state, &mut sample, None);
            state.observe_baseline_parsed(&sample, None, &parsed);
            let snapshot =
                build_live_snapshot_parsed(&mut state, fixture_win32(), parsed.ok(), false);
            saw_advisor |= snapshot.advisor.evidence_gate_passed;
            app.apply_worker_event(WorkerEvent::Snapshot(Box::new(snapshot)));
            if scenario != "overlay" {
                // Train selection and detail rendering in each primary metric view.
                if matches!(tab, '1' | '2') && count >= 12 {
                    let key = match frame_idx {
                        3 => Some(KeyCode::Down),
                        4 => Some(KeyCode::Enter),
                        8 => Some(KeyCode::Esc),
                        9 if tab == '1' => Some(KeyCode::Char('s')),
                        11 if tab == '1' => Some(KeyCode::Esc),
                        _ => None,
                    };
                    if let Some(key) = key {
                        let _ = app.handle_key(KeyEvent::new(key, KeyModifiers::NONE));
                    }
                }
                if let Some(terminal) = terminal.as_mut() {
                    terminal.draw(|frame| draw_ui(frame, &app))?;
                } else {
                    #[cfg(feature = "window-ui")]
                    desktop::train_frame(&mut app, frame_idx);
                    #[cfg(not(feature = "window-ui"))]
                    anyhow::bail!("window training needs the window feature");
                }
            } else {
                update_rtss(&app, true, &mut last_publish, |values| {
                    let legacy = black_box(SharedTelemetry::from_values(
                        values,
                        0,
                        interval_ms as u32,
                        timestamp,
                    ));
                    black_box(PipelineTelemetry::from_values(values, &legacy));
                    Ok(())
                })?;
            }
        }
    }
    anyhow::ensure!(
        app.snapshot.core_metrics.throughput.inst_per_sec_valid
            && app.snapshot.l3_hit_pct.is_some(),
        "replay did not produce valid PMU metrics"
    );
    anyhow::ensure!(
        saw_advisor,
        "replay did not pass the Advisor evidence gate: {}",
        app.snapshot.advisor.evidence_gate_reason
    );
    anyhow::ensure!(
        scenario != "overlay" || last_publish.is_some(),
        "no overlay update"
    );
    Ok(())
}

fn fixture_topology() -> DiscoveredTopology {
    let cpu_ccx = (0..LOGICAL_CPUS)
        .map(|cpu| (cpu, cpu / 6))
        .collect::<Vec<_>>();
    DiscoveredTopology {
        ccx_topology: Some(CcxTopology::from_cpu_ccx_pairs(&cpu_ccx)),
        smt_pairs: (0..LOGICAL_CPUS)
            .step_by(2)
            .map(|cpu| (cpu, cpu + 1))
            .collect(),
        logical_cpus: Some(LOGICAL_CPUS),
        cpu_family: Some(AMD_FAMILY_ZEN2),
        cpu_to_physical_core: (0..LOGICAL_CPUS)
            .map(|cpu| (cpu, (cpu / 2) as u32))
            .collect(),
        ..Default::default()
    }
}

fn fixture_win32() -> LiveWin32Result {
    let mut result = LiveWin32Result::default();
    result.win32_etw.cpu_topology = (0..LOGICAL_CPUS as u32)
        .map(|cpu| DiagnosticCpu {
            logical_cpu: cpu,
            physical_core: cpu / 2,
            ccx: cpu / 6,
            c0_pct: if cpu % 2 == 0 { 80.0 } else { 40.0 },
            dpc_pct: Some(0.1),
            irq_pct: Some(0.05),
        })
        .collect();
    result
        .win32_etw
        .available_metrics
        .push("cpu_topology".into());
    result
}

fn fixture_csv(names: &BTreeSet<&str>, interval_ms: u64, tick: usize) -> (String, String) {
    let mut core = format!(
        "cpu,{}\n",
        names.iter().copied().collect::<Vec<_>>().join(",")
    );
    for cpu in 0..LOGICAL_CPUS {
        write!(core, "{cpu}").expect("write to string");
        let activity = if cpu % 2 == 0 { 100 } else { 50 };
        let variation = (tick * 7 + cpu * 3) % 17;
        for &name in names {
            // Counts per millisecond at full activity. Vary cache pressure on
            // one CCX while keeping the run inside ordinary valid ranges.
            let rate = match name {
                "inst" => 2_500_000,
                "aperf" | "cycles" => 3_600_000,
                "mperf" => 3_500_000,
                "ret_uops" => 2_900_000,
                "oc_uops" => 2_350_000,
                "dec_uops" => 700_000,
                "fe_queue_empty" => 560_000 + variation * 4_000,
                "be_stall_ae" => 950_000 + variation * 2_000,
                "be_stall_af_all" => 1_200_000 + variation * 3_000,
                "be_retire" => 650_000,
                "be_int_agu" => 180_000,
                "be_int_misc" => 130_000,
                "be_load_queue" => 440_000,
                "be_store_queue" => 90_000,
                "be_fp_sched" => 75_000,
                "be_int_prf" => 120_000,
                "l2_dc_hit" | "l2_ic_hit" => 32_000,
                "branches" => 500_000,
                "l1_dc_access" => 900_000,
                "branch_miss" => 4_000 + variation * 240,
                "l1_dc_miss" | "l1_ic_miss" => 40_000,
                "dc_dem_l3" | "l2_dc_miss" | "l2_ic_miss" => 9_000 + variation * 50,
                "dc_dem_dram" if cpu >= 6 => 3_000 + variation * 100,
                _ => 800,
            };
            let value = rate as u64 * interval_ms * (activity + variation as u64) / 100;
            write!(core, ",{value}").expect("write to string");
        }
        core.push('\n');
    }
    let l3 = format!(
        "ccx,l3_access,l3_miss,l3_lat,l3_mtype\n0,{},120000,2400000,400000\n1,{},250000,3650000,500000\n",
        1_200_000 + tick * 507,
        1_350_000 + tick * 1139
    );
    (core, l3)
}
