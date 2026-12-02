//! Tab 2: observed cache misses, demand/prefetch fills and unified L3 latency.

use crossterm::event::KeyEvent;
use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};
use zen2top_platform::core::{
    csv_parser::{checked_ratio, checked_raw_count, CounterId},
    packs::MetricPack,
};

use super::{
    app::{App, LiveSnapshot, WorkerCommand},
    chrome::{render_h_rule, Theme},
};

pub fn handle_key(_app: &mut App, _key: KeyEvent, _cmds: &mut Vec<WorkerCommand>) -> bool {
    false
}

pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
        ])
        .split(area);

    let header = Line::from(Span::styled(" Cache & Memory", Theme::bright()));
    frame.render_widget(Paragraph::new(header).style(Theme::bg()), chunks[0]);
    render_h_rule(frame, chunks[1]);

    if app.no_pmu || app.pack_plan.is_none() {
        let message = if app.no_pmu {
            " No-PMU mode: cache counters inactive. Press m to enable PMU packs."
        } else {
            " PMU plan unavailable. Press m to select metric packs."
        };
        frame.render_widget(
            Paragraph::new(Span::styled(message, Theme::dim())).style(Theme::bg()),
            chunks[2],
        );
        return;
    }

    let snap = &app.snapshot;
    let c = &snap.core_counters;
    let mut lines = vec![
        Line::from(vec![
            Span::styled(" Unified L3 hit rate: ", Theme::dim()),
            Span::styled(
                format_observation(snap.l3_hit_pct.filter(|v| *v <= 100.0), "%", 1),
                Theme::bright(),
            ),
            Span::styled("  (CCX counters)", Theme::dim()),
        ]),
        Line::from(vec![
            Span::styled(" Measured L3 miss latency: ", Theme::dim()),
            Span::styled(
                format_observation(snap.l3_lat_cyc, " cyc", 1),
                Theme::bright(),
            ),
            Span::styled(" / ", Theme::dim()),
            Span::styled(
                format_observation(snap.l3_lat_ns, " ns", 1),
                Theme::bright(),
            ),
        ]),
    ];

    // Each event belongs to exactly one core PMC pack. Demand and prefetch
    // streams remain independent, including when a prefetch-only pack is active.
    let events = [
        (
            MetricPack::L1L2Ic,
            "L1 I-cache misses",
            CounterId::L1IcMiss,
            c.l1_ic_miss,
        ),
        (
            MetricPack::L1L2Ic,
            "L2 I-cache misses",
            CounterId::L2IcMiss,
            c.l2_ic_miss,
        ),
        (
            MetricPack::L1L2Dc,
            "L1 D-cache misses",
            CounterId::L1DcMiss,
            c.l1_dc_miss,
        ),
        (
            MetricPack::L1L2Dc,
            "L2 D-cache misses",
            CounterId::L2DcMiss,
            c.l2_dc_miss,
        ),
        (
            MetricPack::DcDemand,
            "Demand fills from L3",
            CounterId::DcDemL3,
            c.dc_dem_l3,
        ),
        (
            MetricPack::DcDemand,
            "Demand fills from DRAM",
            CounterId::DcDemDram,
            c.dc_dem_dram,
        ),
        (
            MetricPack::DcHwpf,
            "L1 HWPF fills from L3",
            CounterId::DcHwpfL3,
            c.dc_hwpf_l3,
        ),
        (
            MetricPack::DcHwpf,
            "L1 HWPF fills from DRAM",
            CounterId::DcHwpfDram,
            c.dc_hwpf_dram,
        ),
        (
            MetricPack::L2Hwpf,
            "L2 HWPF fills from L3",
            CounterId::L2PfL3,
            c.l2_pf_l3,
        ),
        (
            MetricPack::L2Hwpf,
            "L2 HWPF fills from DRAM",
            CounterId::L2PfDram,
            c.l2_pf_dram,
        ),
    ];
    let mut active = events
        .into_iter()
        .filter(|(pack, ..)| app.has_pack(*pack))
        .peekable();
    if active.peek().is_none() {
        lines.push(Line::from(Span::styled(
            " No cache PMU packs active. Press m to enable cache packs.",
            Theme::dim(),
        )));
    } else {
        lines.push(Line::from(Span::styled(
            format!(" {:<26} {:>12} {:>12}", "CACHE EVENT", "MPKI", "M events/s"),
            Theme::dim(),
        )));
        for (_, label, id, count) in active {
            let (mpki, rate) = event_metrics(snap, id, count);
            lines.push(Line::from(vec![
                Span::styled(format!(" {label:<26}"), Theme::fg_style()),
                Span::styled(
                    format!(" {:>12}", format_observation(mpki, "", 2)),
                    Theme::bright(),
                ),
                Span::styled(
                    format!(" {:>12}", format_observation(rate, "", 3)),
                    Theme::fg_style(),
                ),
            ]));
        }
    }
    frame.render_widget(Paragraph::new(lines).style(Theme::bg()), chunks[2]);
}

/// Normalize observed events by the same sampled instruction count used by
/// core metrics. Derive rate from the worker's measured-window throughput,
/// rather than the UI interval (which may have changed since this sample).
fn event_metrics(snap: &LiveSnapshot, id: CounterId, count: f64) -> (Option<f64>, Option<f64>) {
    let c = &snap.core_counters;
    if !c.has_counter(id)
        || !c.has_counter(CounterId::Inst)
        || checked_raw_count(count).is_err()
        || checked_raw_count(c.inst).is_err()
    {
        return (None, None);
    }
    let ratio = checked_ratio(count, c.inst);
    let mpki = ratio.map(|r| r * 1000.0);
    let tp = &snap.core_metrics.throughput;
    let rate = ratio
        .filter(|_| tp.inst_per_sec_valid)
        .map(|r| r * tp.inst_per_sec / 1e6);
    (mpki, rate)
}

fn format_observation(value: Option<f64>, unit: &str, precision: usize) -> String {
    value.filter(|v| v.is_finite() && *v >= 0.0).map_or_else(
        || "Unavailable".to_string(),
        |v| format!("{v:.precision$}{unit}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::app::{AppInit, TargetState};
    use ratatui::{backend::TestBackend, Terminal};
    use zen2top_platform::core::{
        config::Zen2Config, csv_parser::CoreCounters, metrics::compute_core_metrics,
    };

    fn app_with_packs(packs: &[MetricPack]) -> App {
        let mut app = App::new(AppInit {
            config: Zen2Config::default(),
            enabled_packs: packs.to_vec(),
            no_pmu: false,
            interval_sec: 5,
            target: TargetState::SystemWide,
            logical_cpus: Some(12),
            active_baseline: None,
        });
        let counters = CoreCounters {
            present: [
                CounterId::Inst,
                CounterId::L1IcMiss,
                CounterId::L2IcMiss,
                CounterId::L1DcMiss,
                CounterId::L2DcMiss,
                CounterId::DcDemL3,
                CounterId::DcDemDram,
                CounterId::DcHwpfL3,
                CounterId::DcHwpfDram,
                CounterId::L2PfL3,
                CounterId::L2PfDram,
            ]
            .into_iter()
            .collect(),
            inst: 2_000_000.0,
            l1_ic_miss: 100_000.0,
            l2_ic_miss: 20_000.0,
            l1_dc_miss: 80_000.0,
            l2_dc_miss: 30_000.0,
            dc_dem_l3: 50_000.0,
            dc_dem_dram: 10_000.0,
            dc_hwpf_l3: 40_000.0,
            dc_hwpf_dram: 0.0,
            l2_pf_l3: 60_000.0,
            l2_pf_dram: 4_000.0,
            ..CoreCounters::default()
        };
        // The worker's actual sample duration differs from the current UI
        // interval; rates must still be based on the sampled duration.
        app.snapshot.core_metrics = compute_core_metrics(&counters, &app.config, packs, None, 2.0);
        app.snapshot.core_counters = counters;
        app.snapshot.l3_hit_pct = Some(88.5);
        app.snapshot.l3_lat_cyc = Some(220.0);
        app.snapshot.l3_lat_ns = Some(55.0);
        app
    }

    fn render_text(app: &App) -> String {
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
        terminal
            .draw(|frame| {
                let area = frame.area();
                render(frame, area, app);
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        (0..24)
            .map(|y| {
                (0..100)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn assert_row(rendered: &str, label: &str, values: &str) {
        let row = rendered
            .lines()
            .find_map(|line| line.trim_start().strip_prefix(label))
            .unwrap_or_else(|| panic!("missing row: {label}"));
        assert_eq!(row.split_whitespace().collect::<Vec<_>>().join(" "), values);
    }

    #[test]
    fn every_cache_pack_renders_its_own_measured_events_only() {
        let cases = [
            (
                MetricPack::L1L2Ic,
                "L1 I-cache misses",
                "L2 I-cache misses",
                "50.00 0.050",
                "10.00 0.010",
            ),
            (
                MetricPack::L1L2Dc,
                "L1 D-cache misses",
                "L2 D-cache misses",
                "40.00 0.040",
                "15.00 0.015",
            ),
            (
                MetricPack::DcDemand,
                "Demand fills from L3",
                "Demand fills from DRAM",
                "25.00 0.025",
                "5.00 0.005",
            ),
            (
                MetricPack::DcHwpf,
                "L1 HWPF fills from L3",
                "L1 HWPF fills from DRAM",
                "20.00 0.020",
                "0.00 0.000",
            ),
            (
                MetricPack::L2Hwpf,
                "L2 HWPF fills from L3",
                "L2 HWPF fills from DRAM",
                "30.00 0.030",
                "2.00 0.002",
            ),
        ];
        for (pack, first, second, first_values, second_values) in cases {
            let app = app_with_packs(&[pack]);
            let rendered = render_text(&app);
            assert_row(&rendered, first, first_values);
            assert_row(&rendered, second, second_values);
            for (other_pack, other_first, other_second, _, _) in cases {
                if other_pack != pack {
                    assert!(
                        !rendered.contains(other_first),
                        "{other_first} unexpectedly visible"
                    );
                    assert!(
                        !rendered.contains(other_second),
                        "{other_second} unexpectedly visible"
                    );
                }
            }
            assert!(rendered.contains("88.5%"));
            assert!(rendered.contains("220.0 cyc / 55.0 ns"));
            assert!(!rendered.contains("0x"));
            assert!(!rendered.contains("--"));
        }
    }

    #[test]
    fn incomplete_observations_do_not_become_zero_or_hide_valid_l3_fields() {
        let mut app = app_with_packs(&[MetricPack::DcHwpf]);
        app.snapshot
            .core_counters
            .present
            .remove_counter(CounterId::DcHwpfL3);
        app.snapshot.l3_lat_ns = None;
        let rendered = render_text(&app);
        assert_row(
            &rendered,
            "L1 HWPF fills from L3",
            "Unavailable Unavailable",
        );
        assert_row(&rendered, "L1 HWPF fills from DRAM", "0.00 0.000");
        assert!(rendered.contains("88.5%"));
        assert!(rendered.contains("220.0 cyc / Unavailable"));

        app.snapshot.core_counters.inst = 0.0;
        let rendered = render_text(&app);
        assert_row(
            &rendered,
            "L1 HWPF fills from DRAM",
            "Unavailable Unavailable",
        );
    }

    #[test]
    fn non_cache_packs_keep_free_l3_metrics_but_no_pmu_hides_stale_data() {
        let mut app = app_with_packs(&[MetricPack::Branches]);
        let rendered = render_text(&app);
        assert!(rendered.contains("No cache PMU packs active"));
        assert!(rendered.contains("88.5%"));
        assert!(!rendered.contains("CACHE EVENT"));

        app.toggle_no_pmu();
        let rendered = render_text(&app);
        assert!(rendered.contains("No-PMU mode"));
        assert!(!rendered.contains("88.5%"));
        assert!(!rendered.contains("Measured L3 miss latency"));
        assert!(!rendered.contains("CACHE EVENT"));
    }
}
