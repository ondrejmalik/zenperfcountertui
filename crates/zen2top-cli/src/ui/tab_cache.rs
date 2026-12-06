//! Tab 2: Cache & Memory matching `prototype/js/render-tabs.js` — active-pack-only
//! CACHE HIERARCHY table, Always-On Free Base L3 summary strip, and Split-2 Braille graphs
//! (DRAM MPKI │ L3 Miss Latency ns).

use crossterm::event::KeyEvent;
use ratatui::{
    layout::{Alignment, Constraint, Rect},
    style::Modifier,
    text::{Line, Span},
    widgets::{Cell, Paragraph, Row, Table},
    Frame,
};
use zen2top_platform::core::{
    baseline::DerivedBaselineRates,
    csv_parser::{checked_ratio, checked_raw_count, CounterId},
    packs::MetricPack,
};

use super::{
    app::{App, LiveSnapshot, WorkerCommand},
    braille::{render_braille_plot, split_two_graphs, BraillePlot},
    chrome::{format_delta_span, format_rate, render_h_rule, severity_style, Theme},
};

pub fn handle_key(_app: &mut App, _key: KeyEvent, _cmds: &mut Vec<WorkerCommand>) -> bool {
    false
}

fn observed(value: Option<f64>) -> Option<f64> {
    value.filter(|v| v.is_finite() && *v >= 0.0)
}

fn take(area: &mut Rect, height: u16) -> Rect {
    let height = height.min(area.height);
    let slice = Rect::new(area.x, area.y, area.width, height);
    area.y = area.y.saturating_add(height);
    area.height -= height;
    slice
}

fn active_baseline_rates(app: &App) -> Option<DerivedBaselineRates> {
    let base = app.active_baseline.as_ref().filter(|b| b.is_measured())?;
    Some(base.counters.derived_rates(&base.enabled_packs))
}

fn counter_mpki(snap: &LiveSnapshot, id: CounterId, count: f64) -> Option<f64> {
    let c = &snap.core_counters;
    if !c.has_counter(id)
        || !c.has_counter(CounterId::Inst)
        || checked_raw_count(count).is_err()
        || checked_raw_count(c.inst).is_err()
    {
        return None;
    }
    checked_ratio(count * 1000.0, c.inst)
}

fn hit_pct(
    snap: &LiveSnapshot,
    miss_id: CounterId,
    miss: f64,
    access_id: CounterId,
    access: f64,
) -> Option<f64> {
    let c = &snap.core_counters;
    if !c.has_counter(miss_id)
        || !c.has_counter(access_id)
        || checked_raw_count(miss).is_err()
        || checked_raw_count(access).is_err()
    {
        return None;
    }
    checked_ratio(miss * 100.0, access).map(|m| (100.0 - m).clamp(0.0, 100.0))
}

fn mpki_to_rate(snap: &LiveSnapshot, mpki: Option<f64>) -> Option<f64> {
    let tp = &snap.core_metrics.throughput;
    if !tp.inst_per_sec_valid {
        return None;
    }
    mpki.map(|m| m * (tp.inst_per_sec / 1000.0))
}

struct CacheRow {
    label: &'static str,
    rate: Option<f64>,
    demand: Option<f64>,
    hwpf: Option<f64>,
    total: Option<f64>,
    base_total: Option<f64>,
    is_dram_like: bool,
    note: String,
}

fn fmt_mpki(v: Option<f64>) -> String {
    observed(v).map_or_else(|| "N/A".to_string(), |x| format!("{x:.2}"))
}

fn fmt_opt_mpki(v: Option<f64>) -> String {
    observed(v).map_or_else(|| "·".to_string(), |x| format!("{x:.2}"))
}

pub fn render(frame: &mut Frame, mut area: Rect, app: &App) {
    if area.height == 0 || area.width == 0 {
        return;
    }

    if app.no_pmu || app.pack_plan.is_none() {
        let header = Line::from(Span::styled(" Cache & Memory", Theme::bright()));
        frame.render_widget(
            Paragraph::new(header).style(Theme::bg()),
            take(&mut area, 1),
        );
        render_h_rule(frame, take(&mut area, 1));
        let message = if app.no_pmu {
            " Cache & CCX L3 counters inactive in No-PMU mode. Press 'm' to enable Metric Packs."
        } else {
            " PMU plan unavailable. Press 'm' to select metric packs."
        };
        frame.render_widget(
            Paragraph::new(Span::styled(message, Theme::dim())).style(Theme::bg()),
            area,
        );
        return;
    }

    let snap = &app.snapshot;
    let c = &snap.core_counters;
    let base = active_baseline_rates(app);
    let cum = snap.cumulative_rates.as_ref();

    let has_l1l2_ic = app.has_pack(MetricPack::L1L2Ic);
    let has_l1_ic_hit = app.has_pack(MetricPack::L1IcHit);
    let has_l1l2_dc = app.has_pack(MetricPack::L1L2Dc);
    let has_dc_dem = app.has_pack(MetricPack::DcDemand);
    let has_dc_hwpf = app.has_pack(MetricPack::DcHwpf);
    let has_l2_hwpf = app.has_pack(MetricPack::L2Hwpf);

    let l1_dc_hit = has_l1l2_dc
        .then(|| {
            hit_pct(
                snap,
                CounterId::L1DcMiss,
                c.l1_dc_miss,
                CounterId::L1DcAccess,
                c.l1_dc_access,
            )
        })
        .flatten();
    let l2_dc_hit = has_l1l2_dc
        .then(|| {
            hit_pct(
                snap,
                CounterId::L2DcMiss,
                c.l2_dc_miss,
                CounterId::L1DcMiss,
                c.l1_dc_miss,
            )
        })
        .flatten();
    let l1_ic_hit = has_l1_ic_hit
        .then(|| {
            hit_pct(
                snap,
                CounterId::L1IcFetchMiss,
                c.l1_ic_fetch_miss,
                CounterId::L1IcAccess,
                c.l1_ic_access,
            )
        })
        .flatten();
    let l2_ic_hit = has_l1l2_ic
        .then(|| {
            hit_pct(
                snap,
                CounterId::L2IcMiss,
                c.l2_ic_miss,
                CounterId::L1IcMiss,
                c.l1_ic_miss,
            )
        })
        .flatten();

    let mut rows: Vec<CacheRow> = Vec::new();

    if has_l1l2_ic {
        let l1 = counter_mpki(snap, CounterId::L1IcMiss, c.l1_ic_miss);
        let l2 = counter_mpki(snap, CounterId::L2IcMiss, c.l2_ic_miss);
        let note = match (l1_ic_hit, l2_ic_hit) {
            (Some(h1), _) => format!("Hit {h1:.1}% │ L2->L3 {}", fmt_mpki(l2)),
            (None, Some(h2)) => format!("L2 Hit {h2:.1}% │ L2->L3 {}", fmt_mpki(l2)),
            (None, None) => format!("L2->L3: {} MPKI", fmt_mpki(l2)),
        };
        rows.push(CacheRow {
            label: "L1 -> L2 I-Cache",
            rate: mpki_to_rate(snap, l1),
            demand: l1,
            hwpf: None,
            total: l1,
            base_total: base.as_ref().and_then(|b| b.l1_ic_miss_mpki),
            is_dram_like: false,
            note,
        });
    } else if has_l1_ic_hit {
        let l1_fetch = counter_mpki(snap, CounterId::L1IcFetchMiss, c.l1_ic_fetch_miss);
        rows.push(CacheRow {
            label: "L1 I-Cache Fetch",
            rate: mpki_to_rate(snap, l1_fetch),
            demand: l1_fetch,
            hwpf: None,
            total: l1_fetch,
            base_total: None,
            is_dram_like: false,
            note: l1_ic_hit.map_or_else(|| "N/A".into(), |h| format!("Hit {h:.1}%")),
        });
    }
    if has_l1l2_dc {
        let l1 = counter_mpki(snap, CounterId::L1DcMiss, c.l1_dc_miss);
        let l2 = counter_mpki(snap, CounterId::L2DcMiss, c.l2_dc_miss);
        let note = match (l1_dc_hit, l2_dc_hit) {
            (Some(h1), _) => format!("Hit {h1:.1}% │ L2->L3 {}", fmt_mpki(l2)),
            (None, Some(h2)) => format!("L2 Hit {h2:.1}% │ L2->L3 {}", fmt_mpki(l2)),
            (None, None) => format!("L2->L3: {} MPKI", fmt_mpki(l2)),
        };
        rows.push(CacheRow {
            label: "L1 -> L2 D-Cache",
            rate: mpki_to_rate(snap, l1),
            demand: l1,
            hwpf: None,
            total: l1,
            base_total: None,
            is_dram_like: false,
            note,
        });
    }
    if has_dc_dem || has_dc_hwpf {
        let dem_l3 = if has_dc_dem {
            counter_mpki(snap, CounterId::DcDemL3, c.dc_dem_l3)
        } else {
            None
        };
        let dem_dram = if has_dc_dem {
            counter_mpki(snap, CounterId::DcDemDram, c.dc_dem_dram)
        } else {
            None
        };
        let hwpf_l3 = if has_dc_hwpf {
            counter_mpki(snap, CounterId::DcHwpfL3, c.dc_hwpf_l3)
        } else {
            None
        };
        let hwpf_dram = if has_dc_hwpf {
            counter_mpki(snap, CounterId::DcHwpfDram, c.dc_hwpf_dram)
        } else {
            None
        };
        let tot_l3 = match (dem_l3, hwpf_l3) {
            (Some(a), Some(b)) => Some(a + b),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        let tot_dram = match (dem_dram, hwpf_dram) {
            (Some(a), Some(b)) => Some(a + b),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        let l3_note = match (dem_l3, dem_dram) {
            (Some(l3), Some(dr)) if l3 + dr > 0.0 => {
                format!("{:.1}% of DC fills", (l3 / (l3 + dr)) * 100.0)
            }
            _ if has_dc_hwpf && !has_dc_dem => "L1 HWPF only".into(),
            _ => "N/A".into(),
        };
        let dram_note = match (dem_dram, hwpf_dram) {
            (Some(d), Some(h)) if d + h > 0.0 => format!("{:.0}% Demand", (d / (d + h)) * 100.0),
            (Some(_), None) => "Demand only".into(),
            (None, Some(_)) => "L1 HWPF only".into(),
            _ => "N/A".into(),
        };
        rows.push(CacheRow {
            label: "D-Cache -> L3 Hit",
            rate: mpki_to_rate(snap, tot_l3),
            demand: dem_l3,
            hwpf: hwpf_l3,
            total: tot_l3,
            base_total: base.as_ref().and_then(|b| b.l3_hit_mpki),
            is_dram_like: false,
            note: l3_note,
        });
        rows.push(CacheRow {
            label: "D-Cache -> DRAM",
            rate: mpki_to_rate(snap, tot_dram),
            demand: dem_dram,
            hwpf: hwpf_dram,
            total: tot_dram,
            base_total: base.as_ref().and_then(|b| b.dram_mpki),
            is_dram_like: true,
            note: dram_note,
        });
    }
    if has_l2_hwpf {
        let pf_l3 = counter_mpki(snap, CounterId::L2PfL3, c.l2_pf_l3);
        let pf_dram = counter_mpki(snap, CounterId::L2PfDram, c.l2_pf_dram);
        let (l3_note, dram_note) = match (pf_l3, pf_dram) {
            (Some(a), Some(b)) if a + b > 0.0 => (
                format!("{:.1}% L3 hit", (a / (a + b)) * 100.0),
                format!("{:.1}% DRAM", (b / (a + b)) * 100.0),
            ),
            _ => ("N/A".into(), "N/A".into()),
        };
        rows.push(CacheRow {
            label: "L2 HWPF -> L3",
            rate: mpki_to_rate(snap, pf_l3),
            demand: None,
            hwpf: pf_l3,
            total: pf_l3,
            base_total: None,
            is_dram_like: false,
            note: l3_note,
        });
        rows.push(CacheRow {
            label: "L2 HWPF -> DRAM",
            rate: mpki_to_rate(snap, pf_dram),
            demand: None,
            hwpf: pf_dram,
            total: pf_dram,
            base_total: base.as_ref().and_then(|b| b.l2_pf_dram_mpki),
            is_dram_like: true,
            note: dram_note,
        });
    }

    // Always-On Free Base Unified CCX L3 Miss row.
    let l3_miss_mpki = observed(snap.l3_miss)
        .filter(|_| c.has_counter(CounterId::Inst) && c.inst > 0.0)
        .and_then(|m| checked_ratio(m * 1000.0, c.inst));
    let l3_miss_rate = observed(snap.l3_miss).and_then(|m| {
        if snap.l3_interval_sec > 0.0 {
            checked_ratio(m, snap.l3_interval_sec)
        } else {
            mpki_to_rate(snap, l3_miss_mpki)
        }
    });
    let l3_hit = observed(snap.l3_hit_pct.filter(|v| *v <= 100.0));
    rows.push(CacheRow {
        label: "Unified CCX L3 Miss",
        rate: l3_miss_rate,
        demand: None,
        hwpf: None,
        total: l3_miss_mpki,
        base_total: None,
        is_dram_like: true,
        note: l3_hit.map_or_else(|| "CCX Free Base".into(), |h| format!("Hit {h:.1}%")),
    });

    // Render full-width spacious 7-column CACHE HIERARCHY Table matching prototype.
    let table_lines_needed = (rows.len() + 1) as u16;
    let header = Row::new([
        Cell::from(Line::from(Span::styled(" CACHE HIERARCHY", Theme::dim()))),
        Cell::from(Line::from(Span::styled("RATE", Theme::dim())).alignment(Alignment::Right)),
        Cell::from(Line::from(Span::styled("DEMAND", Theme::dim())).alignment(Alignment::Right)),
        Cell::from(Line::from(Span::styled("HWPF", Theme::dim())).alignment(Alignment::Right)),
        Cell::from(
            Line::from(Span::styled("TOTAL MPKI", Theme::dim())).alignment(Alignment::Right),
        ),
        Cell::from(Line::from(Span::styled("vs BASE", Theme::dim())).alignment(Alignment::Right)),
        Cell::from(Line::from(Span::styled("  SHARE / HIT", Theme::dim()))),
    ])
    .height(1);

    let table_rows: Vec<Row<'static>> = rows
        .iter()
        .map(|r| {
            let rate_s = r.rate.map_or_else(|| "N/A".to_string(), format_rate);
            let dem_s = fmt_opt_mpki(r.demand);
            let hwpf_s = fmt_opt_mpki(r.hwpf);
            let tot_s = fmt_mpki(r.total);
            let tot_style = if r.is_dram_like {
                r.total
                    .map_or_else(Theme::dim, |v| severity_style(v, 1.5, 3.2, false))
            } else {
                Theme::bright()
            };
            let delta = format_delta_span(r.total, r.base_total, false);
            Row::new([
                Cell::from(Line::from(Span::styled(
                    format!(" {}", r.label),
                    Theme::fg_style(),
                ))),
                Cell::from(
                    Line::from(Span::styled(rate_s, Theme::dim())).alignment(Alignment::Right),
                ),
                Cell::from(
                    Line::from(Span::styled(dem_s, Theme::fg_style())).alignment(Alignment::Right),
                ),
                Cell::from(
                    Line::from(Span::styled(hwpf_s, Theme::fg_style())).alignment(Alignment::Right),
                ),
                Cell::from(Line::from(Span::styled(tot_s, tot_style)).alignment(Alignment::Right)),
                Cell::from(Line::from(delta).alignment(Alignment::Right)),
                Cell::from(Line::from(Span::styled(
                    format!("  {}", r.note),
                    Theme::dim(),
                ))),
            ])
        })
        .collect();

    let table_h = table_lines_needed.min(area.height);
    let widths = if area.width >= 104 {
        [
            Constraint::Percentage(24),
            Constraint::Percentage(11),
            Constraint::Percentage(10),
            Constraint::Percentage(10),
            Constraint::Percentage(11),
            Constraint::Percentage(11),
            Constraint::Percentage(23),
        ]
    } else {
        [
            Constraint::Percentage(28),
            Constraint::Percentage(12),
            Constraint::Percentage(10),
            Constraint::Percentage(10),
            Constraint::Percentage(13),
            Constraint::Percentage(11),
            Constraint::Percentage(16),
        ]
    };
    let table = Table::new(table_rows, widths)
        .header(header)
        .column_spacing(1)
        .style(Theme::bg());
    frame.render_widget(table, take(&mut area, table_h));

    // L1/L2 Hit Rate summary strip (when L1/L2 cache packs are active)
    if (has_l1l2_dc || has_l1_ic_hit || has_l1l2_ic) && area.height > 1 {
        let mut l1_spans: Vec<Span<'static>> = Vec::new();
        let push_sep = |spans: &mut Vec<Span<'static>>| {
            if !spans.is_empty() {
                spans.push(Span::styled(" │ ", Theme::muted()));
            }
        };
        if has_l1l2_dc {
            push_sep(&mut l1_spans);
            l1_spans.push(Span::styled(" L1D Hit Rate: ", Theme::dim()));
            l1_spans.push(Span::styled(
                l1_dc_hit.map_or_else(|| "N/A".into(), |v| format!("{v:.1}%")),
                l1_dc_hit.map_or_else(Theme::dim, |v| severity_style(v, 90.0, 80.0, true)),
            ));
            if let Some(h2) = l2_dc_hit {
                l1_spans.push(Span::styled(format!(" (L2D {h2:.1}%)"), Theme::dim()));
            }
        }
        if has_l1_ic_hit {
            push_sep(&mut l1_spans);
            let prefix = if l1_spans.is_empty() {
                " L1I Hit Rate: "
            } else {
                "L1I Hit Rate: "
            };
            l1_spans.push(Span::styled(prefix, Theme::dim()));
            l1_spans.push(Span::styled(
                l1_ic_hit.map_or_else(|| "N/A".into(), |v| format!("{v:.1}%")),
                l1_ic_hit.map_or_else(Theme::dim, |v| severity_style(v, 90.0, 80.0, true)),
            ));
            if let Some(h2) = l2_ic_hit {
                l1_spans.push(Span::styled(format!(" (L2I {h2:.1}%)"), Theme::dim()));
            }
        } else if has_l1l2_ic {
            push_sep(&mut l1_spans);
            let prefix = if l1_spans.is_empty() {
                " L1I Hit: "
            } else {
                "L1I Hit: "
            };
            l1_spans.push(Span::styled(prefix, Theme::dim()));
            if let Some(h2) = l2_ic_hit {
                l1_spans.push(Span::styled(
                    format!("enable L1I Hit (+Mux) via 'm' (L2I {h2:.1}%)"),
                    Theme::muted(),
                ));
            } else {
                l1_spans.push(Span::styled(
                    "enable L1I Hit (+Mux) via 'm'",
                    Theme::muted(),
                ));
            }
        }
        frame.render_widget(
            Paragraph::new(Line::from(l1_spans)).style(Theme::bg()),
            take(&mut area, 1),
        );
    }

    // L3 Summary strip
    if area.height > 0 {
        let l3_acc_rate = observed(snap.l3_access).and_then(|a| {
            if snap.l3_interval_sec > 0.0 {
                checked_ratio(a, snap.l3_interval_sec)
            } else {
                None
            }
        });
        let lat_cyc = observed(snap.l3_lat_cyc);
        let lat_ns = observed(snap.l3_lat_ns);
        let lat_style = lat_cyc
            .map_or_else(Theme::dim, |v| severity_style(v, 220.0, 270.0, false))
            .add_modifier(Modifier::BOLD);
        let mut left = vec![
            Span::styled(" Unified L3 Hit Rate: ", Theme::dim()),
            Span::styled(
                l3_hit.map_or_else(|| "N/A".into(), |v| format!("{v:.1}%")),
                Theme::bright(),
            ),
            Span::styled(" │ ", Theme::muted()),
            Span::styled("L3 Access: ", Theme::dim()),
            Span::styled(
                l3_acc_rate.map_or_else(|| "N/A".into(), format_rate),
                Theme::fg_style(),
            ),
            Span::styled(" │ ", Theme::muted()),
            Span::styled("Measured L3 Miss Latency: ", Theme::dim()),
            Span::styled(
                match (lat_cyc, lat_ns) {
                    (Some(c), Some(n)) => format!("{c:.0} cyc ({n:.1} ns)"),
                    (Some(c), None) => format!("{c:.0} cyc"),
                    (None, Some(n)) => format!("{n:.1} ns"),
                    (None, None) => "N/A".into(),
                },
                lat_style,
            ),
        ];
        let right = "Always-On Free Base (CCX, 0-Mux) ";
        let lw: usize = left.iter().map(|s| s.content.chars().count()).sum();
        let rw = right.chars().count();
        if lw + rw + 2 <= usize::from(area.width) {
            left.push(Span::raw(" ".repeat(usize::from(area.width) - lw - rw)));
            left.push(Span::styled(right, Theme::dim()));
        }
        frame.render_widget(
            Paragraph::new(Line::from(left)).style(Theme::bg()),
            take(&mut area, 1),
        );
    }

    if area.height < 3 {
        return;
    }
    render_h_rule(frame, take(&mut area, 1));

    // Bottom Split-2 Braille Graphs: DRAM MPKI │ L3 Miss Latency (ns)
    let (left, right) = split_two_graphs(frame, area);

    let dram_val = observed(
        (has_dc_dem && snap.core_metrics.cpi_stack.dram.valid)
            .then_some(snap.core_metrics.cpi_stack.dram.mpki),
    );
    let avg_dram = cum.and_then(|r| r.dem_dram_mpki).or(dram_val);
    let base_dram = base.as_ref().and_then(|b| b.dem_dram_mpki);
    let dram_stats = if has_dc_dem {
        let mut s = vec![Span::styled(
            dram_val.map_or_else(|| "N/A".into(), |v| format!("{v:.2}")),
            dram_val
                .map_or_else(Theme::dim, |v| severity_style(v, 1.5, 3.0, false))
                .add_modifier(Modifier::BOLD),
        )];
        if base_dram.is_some() {
            s.push(Span::raw(" "));
            s.push(format_delta_span(dram_val, base_dram, false));
        }
        if let Some(avg) = avg_dram {
            s.push(Span::styled(" │ ", Theme::muted()));
            s.push(Span::styled(format!("avg {avg:.2}"), Theme::dim()));
        }
        s
    } else {
        vec![Span::styled("N/A (enable DcDemand via 'm')", Theme::dim())]
    };
    render_braille_plot(
        frame,
        left,
        BraillePlot {
            title: "DRAM MPKI",
            stats: dram_stats,
            history: &app.history.dram_mpki,
            enabled: has_dc_dem,
            color: if has_dc_dem {
                Theme::RED
            } else {
                Theme::FG_MUTED
            },
            min_val: Some(0.0),
            min_span: 0.2,
            baseline: base_dram.filter(|_| has_dc_dem),
            axis_decimals: Some(2),
        },
    );

    let lat_ns = observed(snap.l3_lat_ns);
    let avg_lat = cum
        .and_then(|r| r.available.contains("l3_lat_ns").then_some(r.l3_lat_ns))
        .or(lat_ns);
    let base_lat = base
        .as_ref()
        .and_then(|b| b.available.contains("l3_lat_ns").then_some(b.l3_lat_ns));
    let mut lat_stats = vec![Span::styled(
        lat_ns.map_or_else(|| "N/A".into(), |v| format!("{v:.1} ns")),
        lat_ns
            .map_or_else(Theme::dim, |v| severity_style(v, 55.0, 70.0, false))
            .add_modifier(Modifier::BOLD),
    )];
    if base_lat.is_some() {
        lat_stats.push(Span::raw(" "));
        lat_stats.push(format_delta_span(lat_ns, base_lat, false));
    }
    if let Some(avg) = avg_lat {
        lat_stats.push(Span::styled(" │ ", Theme::muted()));
        lat_stats.push(Span::styled(format!("avg {avg:.1} ns"), Theme::dim()));
    }
    render_braille_plot(
        frame,
        right,
        BraillePlot {
            title: "L3 Miss Latency (ns)",
            stats: lat_stats,
            history: &app.history.l3_lat_ns,
            enabled: true,
            color: Theme::YELLOW,
            min_val: Some(25.0),
            min_span: 5.0,
            baseline: base_lat,
            axis_decimals: Some(0),
        },
    );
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
            interval_ms: 1000,
            target: TargetState::SystemWide,
            logical_cpus: Some(12),
            active_baseline: None,
        });
        let counters = CoreCounters {
            present: [
                CounterId::Inst,
                CounterId::L1DcAccess,
                CounterId::L1IcAccess,
                CounterId::L1IcFetchMiss,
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
            l1_dc_access: 2_000_000.0,
            l1_ic_access: 1_000_000.0,
            l1_ic_fetch_miss: 90_000.0,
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
        app.snapshot.core_metrics = compute_core_metrics(&counters, &app.config, packs, None, 2.0);
        app.snapshot.core_counters = counters;
        app.snapshot.l3_hit_pct = Some(88.5);
        app.snapshot.l3_lat_cyc = Some(220.0);
        app.snapshot.l3_lat_ns = Some(55.0);
        app.snapshot.l3_access = Some(40_000_000.0);
        app.snapshot.l3_miss = Some(4_600_000.0);
        app.snapshot.l3_interval_sec = 1.0;
        app.history.dram_mpki.push(5.0);
        app.history.l3_lat_ns.push(55.0);
        app
    }

    fn render_text(app: &App) -> String {
        let mut terminal = Terminal::new(TestBackend::new(120, 26)).unwrap();
        terminal
            .draw(|frame| {
                let area = frame.area();
                render(frame, area, app);
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        (0..26)
            .map(|y| {
                (0..120)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn active_cache_packs_render_hierarchy_l3_summary_and_braille_graphs() {
        let app = app_with_packs(&[
            MetricPack::L1L2Ic,
            MetricPack::L1IcHit,
            MetricPack::L1L2Dc,
            MetricPack::DcDemand,
            MetricPack::DcHwpf,
            MetricPack::L2Hwpf,
        ]);
        let rendered = render_text(&app);
        for expected in [
            "CACHE HIERARCHY",
            "L1 -> L2 I-Cache",
            "L1 -> L2 D-Cache",
            "L1D Hit Rate: 96.0%",
            "L1I Hit Rate: 91.0%",
            "D-Cache -> L3 Hit",
            "D-Cache -> DRAM",
            "L2 HWPF -> L3",
            "L2 HWPF -> DRAM",
            "Unified CCX L3 Miss",
            "88.5%",
            "220 cyc (55.0 ns)",
            "DRAM MPKI",
            "L3 Miss Latency (ns)",
        ] {
            assert!(
                rendered.contains(expected),
                "missing {expected}:\n{rendered}"
            );
        }
        assert!(!rendered.contains("0x"));
        assert!(rendered
            .chars()
            .any(|c| ('\u{2801}'..='\u{28ff}').contains(&c)));
    }

    #[test]
    fn disabled_packs_are_omitted_and_no_pmu_hides_stale_data() {
        let mut app = app_with_packs(&[MetricPack::Branches]);
        let rendered = render_text(&app);
        assert!(rendered.contains("Unified CCX L3 Miss"));
        assert!(!rendered.contains("L1 -> L2 I-Cache"));
        assert!(!rendered.contains("D-Cache -> DRAM"));
        assert!(rendered.contains("88.5%"));

        app.toggle_no_pmu();
        let rendered = render_text(&app);
        assert!(rendered.contains("No-PMU mode"));
        assert!(!rendered.contains("88.5%"));
    }
}
