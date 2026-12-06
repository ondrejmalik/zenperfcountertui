//! Tab 1: Overview matching `prototype/js/render-overview.js` — Split-2 Braille graphs,
//! Two-Line Modeled CPI Stack (+ optional uArch/Decode bars), unified Stall Source table,
//! Micro-Arch sub-table, and 1-line OS summary footer.

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    layout::{Alignment, Constraint, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Cell, Paragraph, Row, Table},
    Frame,
};
use zen2top_platform::core::{
    baseline::DerivedBaselineRates,
    csv_parser::{checked_ratio, CoreCounters, CounterId},
    metrics::{CpiStack, RingBuffer, TierStall},
    packs::MetricPack,
};

use super::{
    app::{App, TargetState, WorkerCommand},
    braille::{render_braille_plot, split_two_graphs, BraillePlot},
    chrome::{format_delta_span, format_mib, format_rate, render_h_rule, severity_style, Theme},
};

pub fn handle_key(app: &mut App, key: KeyEvent, _cmds: &mut Vec<WorkerCommand>) -> bool {
    if key.code == KeyCode::Esc && app.overview_detail.take().is_some() {
        return true;
    }
    if !matches!(
        key.code,
        KeyCode::Up
            | KeyCode::Down
            | KeyCode::Char('j' | 'k')
            | KeyCode::Home
            | KeyCode::End
            | KeyCode::Enter
    ) {
        return false;
    }
    let stalls = build_stall_rows(app, None);
    let uarch = build_uarch_rows(app, None);
    let names: Vec<_> = stalls
        .iter()
        .map(|r| r.name)
        .chain(uarch.iter().map(|r| r.name))
        .collect();
    if names.is_empty() {
        return false;
    }
    if app.overview_detail.is_some() {
        return true;
    }
    let current = app
        .overview_selected
        .and_then(|name| names.iter().position(|&n| n == name));
    let index = match key.code {
        KeyCode::Up | KeyCode::Char('k') => current.unwrap_or(0).saturating_sub(1),
        KeyCode::Down | KeyCode::Char('j') => (current.unwrap_or(0) + 1).min(names.len() - 1),
        KeyCode::Home => 0,
        KeyCode::End => names.len() - 1,
        _ => current.unwrap_or(0),
    };
    app.overview_selected = Some(names[index]);
    if key.code == KeyCode::Enter {
        app.overview_detail = app.overview_selected;
    }
    true
}

fn observed(value: Option<f64>) -> Option<f64> {
    value.filter(|v| v.is_finite() && *v >= 0.0)
}

fn counter_obs(c: &CoreCounters, id: CounterId, value: f64) -> Option<f64> {
    (c.has_counter(id) && value.is_finite() && value >= 0.0).then_some(value)
}

fn mpki_of(c: &CoreCounters, id: CounterId, value: f64) -> Option<f64> {
    let inst = counter_obs(c, CounterId::Inst, c.inst).filter(|v| *v > 0.0)?;
    let v = counter_obs(c, id, value)?;
    checked_ratio(v * 1000.0, inst)
}

fn take(area: &mut Rect, height: u16) -> Rect {
    let height = height.min(area.height);
    let slice = Rect::new(area.x, area.y, area.width, height);
    area.y = area.y.saturating_add(height);
    area.height -= height;
    slice
}

fn text_line(frame: &mut Frame, area: Rect, line: Line<'_>) {
    if area.height > 0 && area.width > 0 {
        frame.render_widget(Paragraph::new(line).style(Theme::bg()), area);
    }
}

// Keep these in sync with the compact RTSS stall-stack palette.
const STALL_BR: Color = Color::Rgb(174, 136, 223);
const STALL_ITLB: Color = Color::Rgb(50, 201, 182);
const STALL_DTLB: Color = Color::Rgb(168, 214, 91);
const STALL_L2I: Color = Color::Rgb(142, 194, 245);
const STALL_L2D: Color = Color::Rgb(66, 132, 204);
const STALL_L2I_MISS: Color = Color::Rgb(245, 204, 128);
const STALL_LLC: Color = Color::Rgb(217, 151, 62);
const STALL_DRAM: Color = Color::Rgb(224, 100, 100);
const STALL_DIVIDER: Color = Color::Rgb(126, 141, 160);

#[derive(Clone, Copy, PartialEq, Eq)]
enum StallGroup {
    Branch,
    Translation,
    Fetch,
    Data,
    Auxiliary,
}

#[derive(Clone)]
struct StallRow {
    name: &'static str,
    short: &'static str,
    group: StallGroup,
    color: Color,
    mpki: Option<f64>,
    avg_mpki: Option<f64>,
    base_mpki: Option<f64>,
    cpi: Option<f64>,
    latency_cyc: Option<f64>,
    note: Option<&'static str>,
}

#[derive(Clone)]
struct UarchRow {
    name: &'static str,
    short: &'static str,
    unit: &'static str,
    live: Option<f64>,
    avg: Option<f64>,
    base: Option<f64>,
    higher_is_better: bool,
    bound_cpi: Option<f64>,
    bound_prefix: &'static str,
    hatched: bool,
    scale_max: f64,
    color: Color,
}

fn active_baseline_rates(app: &App) -> Option<DerivedBaselineRates> {
    let base = app.active_baseline.as_ref().filter(|b| b.is_measured())?;
    Some(base.counters.derived_rates(&base.enabled_packs))
}

fn build_stall_rows(app: &App, base: Option<&DerivedBaselineRates>) -> Vec<StallRow> {
    if app.no_pmu {
        return Vec::new();
    }
    let snap = &app.snapshot;
    let stack = &snap.core_metrics.cpi_stack;
    let cum = snap.cumulative_rates.as_ref();
    let c = &snap.core_counters;

    let mut rows = Vec::new();
    let push_tier = |rows: &mut Vec<StallRow>,
                     pack: MetricPack,
                     name: &'static str,
                     short: &'static str,
                     group: StallGroup,
                     color: Color,
                     tier: &TierStall,
                     avg_mpki: Option<f64>,
                     base_mpki: Option<f64>| {
        if app.has_pack(pack) {
            rows.push(StallRow {
                name,
                short,
                group,
                color,
                mpki: observed(tier.valid.then_some(tier.mpki)),
                avg_mpki: observed(avg_mpki),
                base_mpki: observed(base_mpki),
                cpi: observed(tier.valid.then_some(tier.cpi)),
                latency_cyc: observed(
                    (tier.valid && tier.latency_cyc > 0.0).then_some(tier.latency_cyc),
                ),
                note: None,
            });
        }
    };

    push_tier(
        &mut rows,
        MetricPack::DcDemand,
        "DRAM Demand",
        "DRAM",
        StallGroup::Data,
        STALL_DRAM,
        &stack.dram,
        cum.and_then(|r| r.dem_dram_mpki),
        base.and_then(|r| r.dem_dram_mpki),
    );
    // Family 17h has no independent PMCx043 umask 0x04 count.
    // Keep the row for supported families; never display it on Zen 1/2.
    if app.has_pack(MetricPack::CrossCcxLocks) && app.cpu_family != Some(0x17) {
        let ccx_mpki = mpki_of(c, CounterId::DcCrossCcx, c.dc_cross_ccx);
        let ccx_cpi = ccx_mpki.map(|m| (m / 1000.0) * app.config.latencies.cross_ccx);
        rows.push(StallRow {
            name: "Cross-CCX Fills",
            short: "CCX",
            group: StallGroup::Auxiliary,
            color: Theme::ORANGE,
            mpki: ccx_mpki,
            avg_mpki: cum.and_then(|r| r.dc_cross_ccx_mpki),
            base_mpki: base.and_then(|r| r.dc_cross_ccx_mpki),
            cpi: ccx_cpi,
            latency_cyc: ccx_cpi.map(|_| app.config.latencies.cross_ccx),
            note: Some("Auxiliary; excluded from stack"),
        });
    }
    push_tier(
        &mut rows,
        MetricPack::DcDemand,
        "Data: LLC/peer cache",
        "L3d",
        StallGroup::Data,
        STALL_LLC,
        &stack.l3_hit,
        cum.and_then(|r| r.l3_hit_mpki),
        base.and_then(|r| r.l3_hit_mpki),
    );
    push_tier(
        &mut rows,
        MetricPack::L1L2Dc,
        "L2d hit (est)",
        "L2d",
        StallGroup::Data,
        STALL_L2D,
        &stack.l2_dc,
        cum.and_then(|r| r.l2_dc_excl_mpki),
        base.and_then(|r| r.l2_dc_excl_mpki),
    );
    push_tier(
        &mut rows,
        MetricPack::L1L2Ic,
        "L2i hit (est)",
        "L2i",
        StallGroup::Fetch,
        STALL_L2I,
        &stack.l2_ic,
        cum.and_then(|r| {
            r.l1_ic_miss_mpki
                .zip(r.l2_ic_miss_mpki)
                .map(|(a, b)| (a - b).max(0.0))
        }),
        base.and_then(|r| {
            r.l1_ic_miss_mpki
                .zip(r.l2_ic_miss_mpki)
                .map(|(a, b)| (a - b).max(0.0))
        }),
    );
    push_tier(
        &mut rows,
        MetricPack::L1L2Ic,
        "L2i miss (L3 est)",
        "L2iM",
        StallGroup::Fetch,
        STALL_L2I_MISS,
        &stack.l2_ic_l3,
        cum.and_then(|r| r.l2_ic_miss_mpki),
        base.and_then(|r| r.l2_ic_miss_mpki),
    );
    push_tier(
        &mut rows,
        MetricPack::Branches,
        "Branch Mispredict",
        "BR",
        StallGroup::Branch,
        STALL_BR,
        &stack.branch,
        cum.and_then(|r| r.branch_miss_mpki),
        base.and_then(|r| r.branch_miss_mpki),
    );
    push_tier(
        &mut rows,
        MetricPack::DtlbFull,
        "L2 dTLB Walks",
        "dTLB",
        StallGroup::Translation,
        STALL_DTLB,
        &stack.l2_dtlb,
        cum.and_then(|r| r.l2_dtlb_mpki),
        base.and_then(|r| r.l2_dtlb_mpki),
    );
    push_tier(
        &mut rows,
        MetricPack::ItlbFull,
        "L2 iTLB Walks",
        "iTLB",
        StallGroup::Translation,
        STALL_ITLB,
        &stack.l2_itlb,
        cum.and_then(|r| r.l2_itlb_mpki),
        base.and_then(|r| r.l2_itlb_mpki),
    );

    rows.sort_by(|a, b| {
        b.cpi
            .unwrap_or(-1.0)
            .total_cmp(&a.cpi.unwrap_or(-1.0))
            .then_with(|| a.name.cmp(b.name))
    });
    rows
}

fn build_uarch_rows(app: &App, base: Option<&DerivedBaselineRates>) -> Vec<UarchRow> {
    if app.no_pmu {
        return Vec::new();
    }
    let c = &app.snapshot.core_counters;
    let cum = app.snapshot.cumulative_rates.as_ref();
    let lat = &app.config.latencies;
    let mut rows = Vec::new();

    if app.has_pack(MetricPack::CrossCcxLocks) {
        let live = mpki_of(c, CounterId::LocksSerial, c.locks_serial);
        let bound = live.map(|m| (m / 1000.0) * lat.lock_floor);
        let color = if live.is_some_and(|v| v >= 1.0) {
            Theme::YELLOW
        } else {
            Theme::ORANGE
        };
        rows.push(UarchRow {
            name: "Serialized Locks",
            short: "Lock",
            unit: "MPKI",
            live,
            avg: cum.and_then(|r| r.locks_serial_mpki),
            base: base.and_then(|r| r.locks_serial_mpki),
            higher_is_better: false,
            bound_cpi: bound,
            bound_prefix: "≥",
            hatched: true,
            scale_max: 1.8,
            color,
        });
    }
    if app.has_pack(MetricPack::StlfSplits) {
        let stlf = mpki_of(c, CounterId::StlfInterlock, c.stlf_interlock);
        let splits = mpki_of(c, CounterId::MisalAccess, c.misal_access);
        rows.push(UarchRow {
            name: "STLF Interlocks",
            short: "STLF",
            unit: "MPKI",
            live: stlf,
            avg: cum.and_then(|r| r.stlf_interlock_mpki),
            base: base.and_then(|r| r.stlf_interlock_mpki),
            higher_is_better: false,
            bound_cpi: stlf.map(|m| (m / 1000.0) * lat.stlf_penalty),
            bound_prefix: "≤",
            hatched: true,
            scale_max: 6.0,
            color: if stlf.is_some_and(|v| v >= 3.0) {
                Theme::YELLOW
            } else {
                Theme::MAGENTA
            },
        });
        rows.push(UarchRow {
            name: "Cache-Line Splits",
            short: "Split",
            unit: "MPKI",
            live: splits,
            avg: cum.and_then(|r| r.misal_access_mpki),
            base: base.and_then(|r| r.misal_access_mpki),
            higher_is_better: false,
            bound_cpi: splits.map(|m| (m / 1000.0) * lat.line_split_penalty),
            bound_prefix: "≤",
            hatched: true,
            scale_max: 30.0,
            color: if splits.is_some_and(|v| v >= 20.0) {
                Theme::YELLOW
            } else {
                Theme::CYAN
            },
        });
    }
    if app.has_pack(MetricPack::OpCacheDecode) {
        let oc = counter_obs(c, CounterId::OcUops, c.oc_uops);
        let dec = counter_obs(c, CounterId::DecUops, c.dec_uops);
        let opcache_pct = oc
            .zip(dec)
            .and_then(|(o, d)| checked_ratio(o * 100.0, o + d))
            .map(|v| v.clamp(0.0, 100.0));
        let legacy_pct = opcache_pct.map(|v| (100.0 - v).clamp(0.0, 100.0));
        let avg_oc = cum.and_then(|r| r.opcache_hit_pct);
        let avg_leg = avg_oc.map(|v| (100.0 - v).clamp(0.0, 100.0));
        let base_oc = base.and_then(|r| r.opcache_hit_pct);
        let base_leg = base_oc.map(|v| (100.0 - v).clamp(0.0, 100.0));
        rows.push(UarchRow {
            name: "Legacy Decode %",
            short: "Leg",
            unit: "%",
            live: legacy_pct,
            avg: avg_leg,
            base: base_leg,
            higher_is_better: false,
            bound_cpi: None,
            bound_prefix: "",
            hatched: false,
            scale_max: 50.0,
            color: if legacy_pct.is_some_and(|v| v >= 30.0) {
                Theme::RED
            } else {
                Theme::ORANGE
            },
        });
        rows.push(UarchRow {
            name: "Op-Cache Hit %",
            short: "OpC",
            unit: "%",
            live: opcache_pct,
            avg: avg_oc,
            base: base_oc,
            higher_is_better: true,
            bound_cpi: None,
            bound_prefix: "",
            hatched: false,
            scale_max: 100.0,
            color: if opcache_pct.is_some_and(|v| v <= 70.0) {
                Theme::YELLOW
            } else {
                Theme::GREEN
            },
        });
    }
    rows
}

/// Keep the graph's identity in sync with the table's demand/fetch dominance rule.
fn top_stall_row(rows: &[StallRow]) -> Option<&StallRow> {
    let demand = rows
        .iter()
        .find(|r| r.group != StallGroup::Fetch && r.cpi.is_some_and(|v| v > 0.0));
    let fetch = rows
        .iter()
        .find(|r| r.group == StallGroup::Fetch && r.cpi.is_some_and(|v| v > 0.0));
    match (demand, fetch) {
        (Some(d), Some(f)) if f.cpi.unwrap_or(0.0) < d.cpi.unwrap_or(0.0) * 1.5 => Some(d),
        (_, Some(f)) => Some(f),
        (d, None) => d,
    }
}

pub(super) fn record_history(app: &mut App) {
    let stalls = build_stall_rows(app, None);
    let uarch = build_uarch_rows(app, None);
    let observations: Vec<_> = stalls
        .iter()
        .map(|r| (r.name, r.mpki))
        .chain(uarch.iter().map(|r| (r.name, observed(r.live))))
        .collect();
    app.history.push_overview(&observations);
}

struct RowMetric {
    name: &'static str,
    unit: &'static str,
    live: Option<f64>,
    avg: Option<f64>,
    base: Option<f64>,
    color: Color,
    higher_is_better: bool,
    note: Option<&'static str>,
}

impl From<&StallRow> for RowMetric {
    fn from(row: &StallRow) -> Self {
        Self {
            name: row.name,
            unit: "MPKI",
            live: row.mpki,
            avg: row.avg_mpki,
            base: row.base_mpki,
            color: row.color,
            higher_is_better: false,
            note: row.note,
        }
    }
}

impl From<&UarchRow> for RowMetric {
    fn from(row: &UarchRow) -> Self {
        Self {
            name: row.name,
            unit: row.unit,
            live: observed(row.live),
            avg: observed(row.avg),
            base: observed(row.base),
            color: row.color,
            higher_is_better: row.higher_is_better,
            note: None,
        }
    }
}

fn render_metric_plot(frame: &mut Frame, area: Rect, app: &App, metric: &RowMetric, title: &str) {
    let empty = RingBuffer::new(1);
    let history = app.history.overview(metric.name).unwrap_or(&empty);
    let fmt = |v: Option<f64>| v.map_or_else(|| "N/A".into(), |v| format!("{v:.2}"));
    let mut stats = vec![Span::styled(
        fmt(metric.live),
        Style::default()
            .fg(metric.color)
            .add_modifier(Modifier::BOLD),
    )];
    if metric.base.is_some() {
        stats.push(Span::raw(" "));
        stats.push(format_delta_span(
            metric.live,
            metric.base,
            metric.higher_is_better,
        ));
    }
    stats.push(Span::styled(
        format!(" │ session avg {}", fmt(metric.avg)),
        Theme::dim(),
    ));
    render_braille_plot(
        frame,
        area,
        BraillePlot {
            title,
            stats,
            history,
            enabled: true,
            color: metric.color,
            min_val: Some(0.0),
            min_span: if metric.unit == "%" { 2.0 } else { 0.2 },
            baseline: metric.base,
            axis_decimals: None,
        },
    );
}

fn render_detail(frame: &mut Frame, mut area: Rect, app: &App, metric: RowMetric) {
    let fmt =
        |v: Option<f64>| v.map_or_else(|| "N/A".into(), |v| format!("{v:.3} {}", metric.unit));
    text_line(
        frame,
        take(&mut area, 1),
        Line::styled(
            format!(" {} — Esc: back to Overview", metric.name),
            Theme::bright(),
        ),
    );
    text_line(
        frame,
        take(&mut area, 1),
        Line::from(vec![
            Span::styled(
                format!(
                    " Live {} │ Session avg {} │ Baseline {} ",
                    fmt(metric.live),
                    fmt(metric.avg),
                    fmt(metric.base)
                ),
                Theme::fg_style(),
            ),
            format_delta_span(metric.live, metric.base, metric.higher_is_better),
        ]),
    );
    if let Some(note) = metric.note {
        text_line(frame, take(&mut area, 1), Line::styled(note, Theme::dim()));
    }
    text_line(
        frame,
        take(&mut area, 1),
        Line::styled(
            " Chart average: mean of visible observations; gaps are unavailable samples.",
            Theme::dim(),
        ),
    );
    render_h_rule(frame, take(&mut area, 1));
    let title = format!("{} history ({})", metric.name, metric.unit);
    render_metric_plot(frame, area, app, &metric, &title);
}

pub fn render(frame: &mut Frame, mut area: Rect, app: &App) {
    if area.height == 0 || area.width == 0 {
        return;
    }

    let base_rates = active_baseline_rates(app);
    let stall_rows = build_stall_rows(app, base_rates.as_ref());
    let uarch_rows = build_uarch_rows(app, base_rates.as_ref());

    if let Some(name) = app.overview_detail {
        let metric = stall_rows
            .iter()
            .find(|r| r.name == name)
            .map(RowMetric::from)
            .or_else(|| {
                uarch_rows
                    .iter()
                    .find(|r| r.name == name)
                    .map(RowMetric::from)
            });
        if let Some(metric) = metric {
            render_detail(frame, area, app, metric);
            return;
        }
    }
    // At very small heights, make the explicitly selected list row reachable.
    if app.overview_selected.is_some() && area.height < 16 {
        render_tables(frame, area, app, &stall_rows, &uarch_rows);
        return;
    }

    let pmu = !app.no_pmu;
    let has_any_tier = stall_rows
        .iter()
        .any(|r| stack_order(r).is_some() && r.cpi.is_some());
    let has_decode = pmu
        && app.has_pack(MetricPack::OpCacheDecode)
        && uarch_rows
            .iter()
            .any(|r| r.name == "Op-Cache Hit %" && r.live.is_some());
    let cache_hits = if pmu {
        CacheHitRates::from_app(app)
    } else {
        CacheHitRates::default()
    };
    let cache_hit_rows = if pmu && has_any_tier {
        cache_hits.row_count(area.width)
    } else if pmu && !has_any_tier {
        cache_hits.l1_l2_row_count(area.width)
    } else {
        0
    };
    let has_uarch_bar = pmu
        && uarch_rows
            .iter()
            .any(|r| r.bound_cpi.is_some_and(|v| v > 0.0005));

    let has_group_rail = area.height >= 20
        && stall_rows
            .iter()
            .any(|r| stack_order(r).is_some() && r.cpi.is_some_and(|v| v > 0.0));
    // Reserve a second, aligned line for the group boundary ticks and shares.
    let stack_height = 3u16
        + u16::from(has_group_rail)
        + u16::from(has_uarch_bar)
        + u16::from(has_decode)
        + cache_hit_rows;
    let footer_height = u16::from(area.height >= 8) * 2;
    let table_min = if area.height >= 16 { 5u16 } else { 0u16 };
    let desired_graph_h = ((usize::from(area.height) * 30) / 100).clamp(5, 10) as u16;
    let avail_for_graphs = area
        .height
        .saturating_sub(stack_height + footer_height + table_min + 2);
    let graph_height = desired_graph_h
        .min(avail_for_graphs)
        .max(if area.height >= 9 { 3 } else { 0 });

    if graph_height > 0 {
        render_graphs(
            frame,
            take(&mut area, graph_height),
            app,
            &stall_rows,
            &uarch_rows,
            base_rates.as_ref(),
        );
        render_h_rule(frame, take(&mut area, 1));
    }

    let cpi_h = stack_height.min(area.height);
    let cpi_area = take(&mut area, cpi_h);
    render_cpi_stack(
        frame,
        cpi_area,
        app,
        &stall_rows,
        &uarch_rows,
        StackTracks {
            decode: has_decode,
            cache_hits,
            group_rail: has_group_rail,
        },
    );

    if area.height >= 2 {
        render_h_rule(frame, take(&mut area, 1));
    }

    let table_height = area.height.saturating_sub(footer_height);
    if table_height > 0 {
        render_tables(
            frame,
            take(&mut area, table_height),
            app,
            &stall_rows,
            &uarch_rows,
        );
    }

    if area.height >= 2 {
        render_h_rule(frame, take(&mut area, 1));
    }
    if area.height > 0 {
        render_footer(frame, take(&mut area, 1), app);
    }
}

fn render_graphs(
    frame: &mut Frame,
    area: Rect,
    app: &App,
    stall_rows: &[StallRow],
    uarch_rows: &[UarchRow],
    base: Option<&DerivedBaselineRates>,
) {
    let (left, right) = split_two_graphs(frame, area);
    let pmu = !app.no_pmu;
    let snap = &app.snapshot;
    let tp = &snap.core_metrics.throughput;
    let ret = &snap.core_metrics.retiring;
    let cum = snap.cumulative_rates.as_ref();

    // Left Graph: IPC + Retiring % + avg + Inst/s + Cyc/s
    let ipc_val = observed((pmu && tp.ipc_valid).then_some(tp.ipc));
    let ipc_color = match ipc_val {
        Some(v) if v >= 1.20 => Theme::GREEN,
        Some(v) if v >= 0.85 => Theme::CYAN,
        Some(_) => Theme::YELLOW,
        None => Theme::FG_DIM,
    };
    let mut ipc_stats = Vec::new();
    if pmu {
        let ipc_str = ipc_val.map_or_else(|| "N/A".to_string(), |v| format!("{v:.2}"));
        ipc_stats.push(Span::styled(
            ipc_str,
            Style::default().fg(ipc_color).add_modifier(Modifier::BOLD),
        ));
        let base_ipc = base.and_then(|b| b.available.contains("ipc").then_some(b.ipc));
        if let Some(base_ipc) = base_ipc {
            ipc_stats.push(Span::raw(" "));
            ipc_stats.push(format_delta_span(ipc_val, Some(base_ipc), true));
        }
        let ret_str = observed(ret.valid.then_some(ret.pct)).map_or_else(
            || "N/A".to_string(),
            |v| format!("{}{v:.1}%", if ret.exact { "" } else { "~" }),
        );
        ipc_stats.push(Span::styled(" │ ", Theme::muted()));
        ipc_stats.push(Span::styled("Ret ", Theme::dim()));
        ipc_stats.push(Span::styled(ret_str, Theme::bright()));
        if let Some(avg) = cum
            .and_then(|r| r.available.contains("ipc").then_some(r.ipc))
            .or(ipc_val)
        {
            ipc_stats.push(Span::styled(" │ ", Theme::muted()));
            ipc_stats.push(Span::styled(format!("avg {avg:.2}"), Theme::dim()));
        }
        if let Some(ips) = observed(tp.inst_per_sec_valid.then_some(tp.inst_per_sec)) {
            ipc_stats.push(Span::styled(" │ ", Theme::muted()));
            ipc_stats.push(Span::styled(
                format!("Inst {}", format_rate(ips)),
                Theme::dim(),
            ));
        }
        if let Some(cps) = observed(tp.cyc_per_sec_valid.then_some(tp.cyc_per_sec)) {
            ipc_stats.push(Span::styled(" ", Theme::muted()));
            ipc_stats.push(Span::styled(
                format!("Cyc {}", format_rate(cps)),
                Theme::dim(),
            ));
        }
    } else {
        ipc_stats.push(Span::styled("N/A (No-PMU Win32-Only)", Theme::dim()));
    }

    render_braille_plot(
        frame,
        left,
        BraillePlot {
            title: "IPC",
            stats: ipc_stats,
            history: &app.history.ipc,
            enabled: pmu,
            color: ipc_color,
            min_val: Some(0.4),
            min_span: 0.15,
            baseline: base
                .and_then(|b| b.available.contains("ipc").then_some(b.ipc))
                .filter(|_| pmu),
            axis_decimals: Some(2),
        },
    );

    // Right graph follows the marked stall; fall back to a measured micro-arch row
    // or L3 miss latency when no positive stall estimate exists.
    let top_row = top_stall_row(stall_rows);
    if pmu {
        if let Some(top) = top_row {
            let title = format!("Top Stall: {} MPKI", top.name);
            render_metric_plot(frame, right, app, &RowMetric::from(top), &title);
        } else if let Some(row) = uarch_rows
            .iter()
            .filter(|r| observed(r.live).is_some())
            .max_by(|a, b| {
                a.bound_cpi
                    .unwrap_or(-1.0)
                    .total_cmp(&b.bound_cpi.unwrap_or(-1.0))
            })
        {
            let title = format!("Micro-Arch: {} ({})", row.name, row.unit);
            render_metric_plot(frame, right, app, &RowMetric::from(row), &title);
        } else {
            let lat = observed(snap.l3_lat_ns);
            let avg = cum
                .and_then(|r| r.available.contains("l3_lat_ns").then_some(r.l3_lat_ns))
                .or(lat);
            let base_lat =
                base.and_then(|r| r.available.contains("l3_lat_ns").then_some(r.l3_lat_ns));
            let mut stats = Vec::new();
            let lat_s = lat.map_or_else(|| "N/A".to_string(), |v| format!("{v:.1} ns"));
            let lat_style = lat.map_or_else(Theme::dim, |v| severity_style(v, 55.0, 70.0, false));
            stats.push(Span::styled(lat_s, lat_style.add_modifier(Modifier::BOLD)));
            if base_lat.is_some() {
                stats.push(Span::raw(" "));
                stats.push(format_delta_span(lat, base_lat, false));
            }
            if let Some(a) = avg {
                stats.push(Span::styled(" │ ", Theme::muted()));
                stats.push(Span::styled(format!("avg {a:.1} ns"), Theme::dim()));
            }
            render_braille_plot(
                frame,
                right,
                BraillePlot {
                    title: "L3 Miss Latency (ns)",
                    stats,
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
    } else {
        render_braille_plot(
            frame,
            right,
            BraillePlot {
                title: "Top Stall MPKI",
                stats: vec![Span::styled("N/A (No-PMU)", Theme::dim())],
                history: &RingBuffer::new(1),
                enabled: false,
                color: Theme::FG_MUTED,
                min_val: Some(0.0),
                min_span: 0.15,
                baseline: None,
                axis_decimals: None,
            },
        );
    }
}

fn bar_segment(width: usize, label: &str, bg: Color, fg: Color) -> Span<'static> {
    if width == 0 {
        return Span::raw("");
    }
    let style = Style::default().fg(fg).bg(bg).add_modifier(Modifier::BOLD);
    let label_len = label.chars().count();
    let text = if !label.is_empty() && label_len + 2 <= width {
        let left_pad = (width - label_len) / 2;
        let right_pad = width - label_len - left_pad;
        format!("{}{label}{}", " ".repeat(left_pad), " ".repeat(right_pad))
    } else if !label.is_empty() && label_len <= width {
        let right_pad = width - label_len;
        format!("{label}{}", " ".repeat(right_pad))
    } else {
        " ".repeat(width)
    };
    Span::styled(text, style)
}

fn hatched_segment(width: usize, label: &str, fg: Color, bg: Color) -> Span<'static> {
    if width == 0 {
        return Span::raw("");
    }
    let style = Style::default().fg(fg).bg(bg).add_modifier(Modifier::BOLD);
    let label_len = label.chars().count();
    let text = if !label.is_empty() && label_len + 4 <= width {
        let left_pad = (width - label_len - 2) / 2;
        let right_pad = width - label_len - 2 - left_pad;
        format!("{} {label} {}", "▒".repeat(left_pad), "▒".repeat(right_pad))
    } else if !label.is_empty() && label_len <= width {
        let right_pad = width - label_len;
        format!("{label}{}", "▒".repeat(right_pad))
    } else {
        "▒".repeat(width)
    };
    Span::styled(text, style)
}

/// Keep the modeled stack and overlay in the same fixed semantic order.
fn stack_order(row: &StallRow) -> Option<usize> {
    ["BR", "iTLB", "dTLB", "L2i", "L2iM", "L2d", "L3d", "DRAM"]
        .iter()
        .position(|short| *short == row.short)
}

fn stall_group_label(group: StallGroup) -> (&'static str, Color) {
    match group {
        StallGroup::Branch => ("BR", STALL_BR),
        StallGroup::Translation => ("TLB", STALL_ITLB),
        StallGroup::Fetch => ("FETCH", STALL_L2I),
        StallGroup::Data => ("DATA", STALL_LLC),
        StallGroup::Auxiliary => ("AUX", STALL_DIVIDER),
    }
}

/// Dominant modeled pressure, not a measured exclusive pipeline bottleneck.
fn dominant_pressure(
    groups: &[(&'static str, f64, Color); 4],
) -> Option<(&'static str, f64, Color)> {
    let total: f64 = groups.iter().map(|(_, cpi, _)| cpi).sum();
    let &(label, max, color) = groups.iter().max_by(|a, b| a.1.total_cmp(&b.1))?;
    if total <= 0.0 || !total.is_finite() {
        return None;
    }
    let ties = groups
        .iter()
        .filter(|(_, cpi, _)| (*cpi - max).abs() <= max * 1e-9)
        .count();
    Some(if ties > 1 {
        ("MIXED", max / total * 100.0, Theme::FG)
    } else {
        (label, max / total * 100.0, color)
    })
}

#[derive(Clone, Copy, Default)]
struct CacheHitRates {
    l1d: Option<f64>,
    l2d: Option<f64>,
    l3: Option<f64>,
    l1i: Option<f64>,
    l2i: Option<f64>,
}

impl CacheHitRates {
    fn from_app(app: &App) -> Self {
        let c = &app.snapshot.core_counters;
        let ratio_hit = |miss_id, miss_val, acc_id, acc_val| {
            counter_obs(c, miss_id, miss_val)
                .zip(counter_obs(c, acc_id, acc_val))
                .and_then(|(m, a)| checked_ratio(m * 100.0, a))
                .map(|m| (100.0 - m).clamp(0.0, 100.0))
        };
        let has_dc = app.has_pack(MetricPack::L1L2Dc);
        let has_ic = app.has_pack(MetricPack::L1L2Ic);
        let has_l1i = app.has_pack(MetricPack::L1IcHit);
        Self {
            l1d: has_dc
                .then(|| {
                    ratio_hit(
                        CounterId::L1DcMiss,
                        c.l1_dc_miss,
                        CounterId::L1DcAccess,
                        c.l1_dc_access,
                    )
                })
                .flatten(),
            l2d: has_dc
                .then(|| {
                    ratio_hit(
                        CounterId::L2DcMiss,
                        c.l2_dc_miss,
                        CounterId::L1DcMiss,
                        c.l1_dc_miss,
                    )
                })
                .flatten(),
            l3: observed(app.snapshot.l3_hit_pct).map(|v| v.clamp(0.0, 100.0)),
            l1i: has_l1i
                .then(|| {
                    ratio_hit(
                        CounterId::L1IcFetchMiss,
                        c.l1_ic_fetch_miss,
                        CounterId::L1IcAccess,
                        c.l1_ic_access,
                    )
                })
                .flatten(),
            l2i: has_ic
                .then(|| {
                    ratio_hit(
                        CounterId::L2IcMiss,
                        c.l2_ic_miss,
                        CounterId::L1IcMiss,
                        c.l1_ic_miss,
                    )
                })
                .flatten(),
        }
    }

    fn pair_rows(a: Option<f64>, b: Option<f64>, width: u16) -> u16 {
        match (a.is_some(), b.is_some()) {
            (true, true) => {
                if width >= 96 {
                    1
                } else {
                    2
                }
            }
            (true, false) | (false, true) => 1,
            (false, false) => 0,
        }
    }

    fn l1_l2_row_count(self, width: u16) -> u16 {
        Self::pair_rows(self.l1d, self.l1i, width) + Self::pair_rows(self.l2d, self.l2i, width)
    }

    fn row_count(self, width: u16) -> u16 {
        self.l1_l2_row_count(width) + u16::from(self.l3.is_some())
    }
}

fn cache_hit_bar_spans(
    label: &str,
    short: &str,
    bar_w: usize,
    hit_pct: f64,
    miss_warn_pct: f64,
    show_summary: bool,
) -> Vec<Span<'static>> {
    let hit = hit_pct.clamp(0.0, 100.0);
    let miss = (100.0 - hit).clamp(0.0, 100.0);
    let hit_w = ((hit / 100.0) * bar_w as f64).round() as usize;
    let miss_w = bar_w.saturating_sub(hit_w);
    let miss_color = if miss >= miss_warn_pct {
        Theme::RED
    } else {
        Theme::YELLOW
    };
    let hit_lbl = if hit_w >= short.len() + 10 {
        format!("{short} Hit {hit:.1}%")
    } else if hit_w >= short.len() + 6 {
        format!("{short} {hit:.0}%")
    } else if hit_w >= 5 {
        format!("{hit:.0}%")
    } else {
        String::new()
    };
    let miss_lbl = if miss_w >= 12 {
        format!("Miss {miss:.1}%")
    } else if miss_w >= 5 {
        format!("{miss:.0}%")
    } else {
        String::new()
    };
    let mut spans = vec![
        Span::styled(format!(" {label:<7} {hit:>5.1}% "), Theme::dim()),
        bar_segment(hit_w, &hit_lbl, Theme::GREEN, Theme::BG),
        bar_segment(miss_w, &miss_lbl, miss_color, Theme::BG),
    ];
    if show_summary {
        spans.push(Span::styled(
            format!("  Hit {hit:.1}% │ Miss {miss:.1}%"),
            Theme::dim(),
        ));
    }
    spans
}

fn l3_hit_bar_line(bar_w: usize, hit_pct: Option<f64>, show_fallback_hint: bool) -> Line<'static> {
    if let Some(hit) = hit_pct {
        return Line::from(cache_hit_bar_spans("L3 Hit", "L3", bar_w, hit, 20.0, true));
    }
    let mut l3_spans = vec![Span::styled(" L3 Hit     N/A ", Theme::dim())];
    if show_fallback_hint {
        l3_spans.push(Span::styled(
            " Press 'm' to enable CPI stall packs",
            Theme::dim(),
        ));
    }
    Line::from(l3_spans)
}

fn render_cache_hit_pair(
    frame: &mut Frame,
    area: &mut Rect,
    total_w: usize,
    bar_w: usize,
    left: (&str, &str, Option<f64>, f64),
    right: (&str, &str, Option<f64>, f64),
) {
    if area.height == 0 {
        return;
    }
    match (left.2, right.2) {
        (Some(lv), Some(rv)) if total_w >= 96 => {
            let prefix_w = 16usize;
            let sep_w = 3usize;
            let half_total = total_w.saturating_sub(sep_w) / 2;
            let half_bar = half_total.saturating_sub(prefix_w).max(6);
            let mut spans = cache_hit_bar_spans(left.0, left.1, half_bar, lv, left.3, false);
            spans.push(Span::styled(" │ ", Theme::muted()));
            spans.extend(cache_hit_bar_spans(
                right.0, right.1, half_bar, rv, right.3, false,
            ));
            text_line(frame, take(area, 1), Line::from(spans));
        }
        (Some(lv), Some(rv)) => {
            text_line(
                frame,
                take(area, 1),
                Line::from(cache_hit_bar_spans(left.0, left.1, bar_w, lv, left.3, true)),
            );
            if area.height > 0 {
                text_line(
                    frame,
                    take(area, 1),
                    Line::from(cache_hit_bar_spans(
                        right.0, right.1, bar_w, rv, right.3, true,
                    )),
                );
            }
        }
        (Some(lv), None) => {
            text_line(
                frame,
                take(area, 1),
                Line::from(cache_hit_bar_spans(left.0, left.1, bar_w, lv, left.3, true)),
            );
        }
        (None, Some(rv)) => {
            text_line(
                frame,
                take(area, 1),
                Line::from(cache_hit_bar_spans(
                    right.0, right.1, bar_w, rv, right.3, true,
                )),
            );
        }
        (None, None) => {}
    }
}

#[derive(Clone, Copy)]
struct StackTracks {
    decode: bool,
    cache_hits: CacheHitRates,
    group_rail: bool,
}

fn render_cpi_stack(
    frame: &mut Frame,
    mut area: Rect,
    app: &App,
    stall_rows: &[StallRow],
    uarch_rows: &[UarchRow],
    tracks: StackTracks,
) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let pmu = !app.no_pmu;
    let stack: &CpiStack = &app.snapshot.core_metrics.cpi_stack;
    let actual = observed((pmu && stack.actual_cpi_valid).then_some(stack.actual_cpi));

    if !pmu {
        text_line(
            frame,
            take(&mut area, 1),
            Line::from(vec![
                Span::styled(" Modeled CPI Stack", Theme::bright()),
                Span::styled(
                    " │ Hardware PMCs disabled (--no-pmu); Group A Win32 diagnostics active",
                    Theme::dim(),
                ),
            ]),
        );
        text_line(
            frame,
            take(&mut area, 1),
            Line::styled(
                " Actual   N/A (press 'm' to enable Metric Packs)",
                Theme::muted(),
            ),
        );
        text_line(
            frame,
            take(&mut area, 1),
            Line::styled(" Modeled  N/A", Theme::muted()),
        );
        return;
    }

    let mut ordered: Vec<&StallRow> = stall_rows
        .iter()
        .filter(|r| stack_order(r).is_some() && r.cpi.is_some())
        .collect();
    ordered.sort_by_key(|r| stack_order(r));
    let group_cpi = |group| {
        ordered
            .iter()
            .filter(|r| r.group == group)
            .filter_map(|r| r.cpi)
            .sum::<f64>()
            + 0.0
    };
    let branch_cpi = group_cpi(StallGroup::Branch);
    let tlb_cpi = group_cpi(StallGroup::Translation);
    let fetch_cpi = group_cpi(StallGroup::Fetch);
    let data_cpi = group_cpi(StallGroup::Data);
    let has_any_tier = !ordered.is_empty();
    let modeled = has_any_tier.then_some(branch_cpi + tlb_cpi + fetch_cpi + data_cpi);
    let complete = stack.modeled_complete && modeled.is_some();
    let hidden_lower_bound = !complete && actual.zip(modeled).is_some_and(|(a, m)| m - a > 0.005);
    let hidden = if complete || hidden_lower_bound {
        actual.zip(modeled).map(|(a, m)| (m - a).max(0.0))
    } else {
        None
    };
    let hidden_pct = hidden
        .zip(modeled)
        .and_then(|(h, m)| checked_ratio(h * 100.0, m));
    let partial = modeled.is_some() && !complete;

    let groups = [
        ("BR", branch_cpi, STALL_BR),
        ("TLB", tlb_cpi, STALL_ITLB),
        ("FETCH", fetch_cpi, STALL_L2I),
        ("DATA", data_cpi, STALL_LLC),
    ];
    // Put the dominant group first, so it remains visible on narrow terminals.
    // The title and model-bound qualifier explicitly distinguish estimates.
    let mut left_hdr = vec![Span::styled(" Model bound: ", Theme::bright())];
    if let Some((label, share, color)) = dominant_pressure(&groups) {
        left_hdr.push(Span::styled(
            if label == "MIXED" {
                label.to_string()
            } else {
                format!("{label} {share:.0}%")
            },
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ));
    } else {
        left_hdr.push(Span::styled(
            if complete { "NONE" } else { "N/A" },
            Theme::muted(),
        ));
    }
    if partial {
        left_hdr.push(Span::styled(" (partial)", Theme::muted()));
    }
    left_hdr.push(Span::styled(" │ Exc ", Theme::dim()));
    let hidden_str = match (hidden_pct, hidden_lower_bound) {
        (Some(p), true) => format!("≥{p:.0}%"),
        (Some(p), false) => format!("~{p:.0}%"),
        (None, _) => "N/A".into(),
    };
    left_hdr.push(Span::styled(hidden_str.clone(), Theme::cyan()));

    let build_legend = |fetch_label: &'static str| {
        let mut legend = Vec::new();
        for (group, label) in [
            (StallGroup::Branch, "Branch:"),
            (StallGroup::Translation, "TLB:"),
            (StallGroup::Fetch, fetch_label),
            (StallGroup::Data, "Data:"),
        ] {
            let group_rows: Vec<_> = ordered
                .iter()
                .filter(|r| r.group == group && r.cpi.is_some_and(|v| v > 0.0005))
                .collect();
            if group_rows.is_empty() {
                continue;
            }
            if !legend.is_empty() {
                legend.push(Span::raw("  "));
            }
            legend.push(Span::styled(label, Theme::muted()));
            for r in group_rows {
                legend.push(Span::raw(" "));
                legend.push(Span::styled("█", Style::default().fg(r.color)));
                legend.push(Span::styled(r.short, Theme::dim()));
            }
        }
        legend
    };
    let total_w = usize::from(area.width);
    let lw: usize = left_hdr.iter().map(|s| s.content.chars().count()).sum();
    let full_legend = build_legend("Fetch (incl. PF):");
    let compact_legend = build_legend("Fetch:");
    let chosen_legend = if !full_legend.is_empty()
        && lw
            + full_legend
                .iter()
                .map(|s| s.content.chars().count())
                .sum::<usize>()
            + 3
            <= total_w
    {
        Some(full_legend)
    } else if !compact_legend.is_empty()
        && lw
            + compact_legend
                .iter()
                .map(|s| s.content.chars().count())
                .sum::<usize>()
            + 3
            <= total_w
    {
        Some(compact_legend)
    } else {
        None
    };
    if let Some(legend) = chosen_legend {
        let rw: usize = legend.iter().map(|s| s.content.chars().count()).sum();
        left_hdr.push(Span::raw(" ".repeat(total_w - lw - rw - 1)));
        left_hdr.extend(legend);
    }
    text_line(frame, take(&mut area, 1), Line::from(left_hdr));

    // Both rows share the exact same origin and absolute CPI/cell ratio (AG-07).
    let uarch_total: f64 = uarch_rows.iter().filter_map(|r| r.bound_cpi).sum();
    let max_scale = actual
        .unwrap_or(0.0)
        .max(modeled.unwrap_or(0.0))
        .max(uarch_total)
        .max(0.01);
    let mut group_summary = Vec::new();
    if !tracks.group_rail {
        for (label, value, color) in groups {
            if let Some(share) = modeled
                .and_then(|m| checked_ratio(value * 100.0, m))
                .filter(|p| *p > 0.0)
            {
                let prefix = if group_summary.is_empty() {
                    " "
                } else {
                    " │ "
                };
                group_summary.push(Span::styled(
                    format!("{prefix}{label} "),
                    Style::default().fg(color),
                ));
                group_summary.push(Span::styled(format!("{share:.0}%"), Theme::fg_style()));
            }
        }
    }
    let prefix_w = 17usize; // includes actual CPI marker
    let suffix_reserve = group_summary
        .iter()
        .map(|s| s.content.chars().count())
        .sum::<usize>()
        .max(22)
        + 2;
    let bar_w = total_w
        .saturating_sub(prefix_w + suffix_reserve)
        .max(8)
        .min(total_w.saturating_sub(prefix_w));
    let to_cells = |v: f64| -> usize {
        if max_scale > 0.0 && bar_w > 0 {
            ((v / max_scale) * bar_w as f64)
                .round()
                .clamp(0.0, bar_w as f64) as usize
        } else {
            0
        }
    };

    // Track 1: Actual CPI (with embedded "Actual X.XX" label) + │ marker + hatched OoO/MLP overlap
    let actual_cells = to_cells(actual.unwrap_or(0.0));
    let modeled_cells = to_cells(modeled.unwrap_or(0.0));
    let ooo_cells = if hidden.is_some_and(|h| h > 0.0) && modeled_cells > actual_cells {
        modeled_cells - actual_cells
    } else {
        0
    };
    let actual_val_str = actual.map_or_else(|| "N/A".into(), |v| format!("{v:.2}"));
    let actual_bar_label = match actual {
        Some(v) if actual_cells >= 13 => format!("Actual {v:.2}"),
        Some(v) if actual_cells >= 5 => format!("{v:.2}"),
        _ => String::new(),
    };
    let mut actual_spans = vec![
        Span::styled(format!(" Actual  {actual_val_str:>6} "), Theme::dim()),
        bar_segment(
            actual_cells,
            &actual_bar_label,
            Color::Rgb(205, 214, 224),
            Theme::BG,
        ),
    ];
    if actual_cells > 0 {
        actual_spans.push(Span::styled("│", Theme::bright()));
    }
    if ooo_cells > 0 {
        let ooo_label = if ooo_cells >= 12 {
            format!("Exc {hidden_str}")
        } else if ooo_cells >= hidden_str.chars().count() {
            hidden_str.clone()
        } else {
            String::new()
        };
        actual_spans.push(hatched_segment(
            ooo_cells,
            &ooo_label,
            Theme::CYAN,
            Color::Rgb(20, 38, 46),
        ));
    }
    let used_actual = actual_cells + usize::from(actual_cells > 0) + ooo_cells;
    let pad_actual = (bar_w + 1).saturating_sub(used_actual);
    if pad_actual > 0 {
        actual_spans.push(Span::raw(" ".repeat(pad_actual)));
    }
    text_line(frame, take(&mut area, 1), Line::from(actual_spans));

    // Track 2: Branch → translation → instruction fetch → demand data.
    let total_mod = ordered.iter().filter_map(|r| r.cpi).sum::<f64>();
    if ordered.is_empty() && !has_any_tier {
        // Free-Base fallback: show L3 Hit% vs Miss% bar when no stall packs are active.
        text_line(
            frame,
            take(&mut area, 1),
            l3_hit_bar_line(bar_w, observed(app.snapshot.l3_hit_pct), true),
        );
    } else {
        let modeled_val_str = modeled.map_or_else(|| "N/A".into(), |v| format!("~{v:.2}"));
        let prefix = format!(" Modeled {modeled_val_str:>6} ");
        let mut mod_spans = vec![Span::styled(prefix.clone(), Theme::dim())];
        let mut group_runs: Vec<(StallGroup, usize)> = Vec::new();
        let mut drawn = 0usize;
        if total_mod > 0.0 && modeled_cells > 0 {
            // Largest-remainder rounding so segment widths sum cleanly to `modeled_cells`.
            let raw: Vec<f64> = ordered
                .iter()
                .map(|r| (r.cpi.unwrap_or(0.0) / total_mod) * modeled_cells as f64)
                .collect();
            let mut widths: Vec<usize> = raw.iter().map(|w| w.floor() as usize).collect();
            let mut rem = modeled_cells.saturating_sub(widths.iter().sum());
            let mut order: Vec<(usize, f64)> = raw
                .iter()
                .enumerate()
                .map(|(i, w)| (i, w - widths[i] as f64))
                .collect();
            order.sort_by(|a, b| b.1.total_cmp(&a.1));
            for (i, _) in order {
                if rem == 0 {
                    break;
                }
                widths[i] += 1;
                rem -= 1;
            }
            for (row, w) in ordered.iter().zip(widths) {
                if w == 0 {
                    continue;
                }
                let divider = group_runs
                    .last()
                    .is_some_and(|(group, _)| *group != row.group);
                if let Some((_, width)) = group_runs
                    .last_mut()
                    .filter(|(group, _)| *group == row.group)
                {
                    *width += w;
                } else {
                    group_runs.push((row.group, w));
                }
                if divider {
                    mod_spans.push(Span::styled(
                        "│",
                        Style::default().fg(Theme::BG).bg(row.color),
                    ));
                }
                let content_w = w - usize::from(divider);
                let pct = ((row.cpi.unwrap_or(0.0) / total_mod) * 100.0).round() as u32;
                let full_lbl = format!("{} {pct}%", row.short);
                let pct_lbl = format!("{pct}%");
                let seg_lbl = if content_w >= full_lbl.len() + 2 {
                    full_lbl
                } else if content_w >= row.short.len() {
                    row.short.to_string()
                } else if content_w >= pct_lbl.len() {
                    pct_lbl
                } else {
                    String::new()
                };
                mod_spans.push(bar_segment(content_w, &seg_lbl, row.color, Theme::BG));
                drawn += w;
            }
        }
        let pad_mod = (bar_w + 1).saturating_sub(drawn);
        if pad_mod > 0 {
            mod_spans.push(Span::raw(" ".repeat(pad_mod)));
        }
        mod_spans.extend(group_summary);
        text_line(frame, take(&mut area, 1), Line::from(mod_spans));
        if tracks.group_rail && area.height > 0 {
            let mut rail = vec![Span::raw(" ".repeat(prefix.chars().count()))];
            for (i, (group, width)) in group_runs.iter().enumerate() {
                let (label, color) = stall_group_label(*group);
                let is_boundary = i > 0;
                if is_boundary {
                    rail.push(Span::styled("┴", Style::default().fg(STALL_DIVIDER)));
                }
                let inner = width - usize::from(is_boundary);
                let share = checked_ratio(group_cpi(*group) * 100.0, total_mod).unwrap_or(0.0);
                let full = format!("{label} {share:.0}%");
                let name = if full.len() + 2 <= inner {
                    full.as_str()
                } else if label.len() + 2 <= inner {
                    label
                } else {
                    ""
                };
                let remaining = inner.saturating_sub(name.len());
                let left = remaining / 2;
                let right = remaining - left;
                rail.push(Span::styled(
                    format!("{}{name}{}", "─".repeat(left), "─".repeat(right)),
                    Style::default().fg(color),
                ));
            }
            text_line(frame, take(&mut area, 1), Line::from(rail));
        }
    }

    // Optional Track 3: Scale-matched hatched overlapping uArch bounds with embedded short names
    let active_bounds: Vec<&UarchRow> = uarch_rows
        .iter()
        .filter(|r| r.bound_cpi.is_some_and(|v| v > 0.0005))
        .collect();
    if !active_bounds.is_empty() && area.height > 0 {
        let mut spans = vec![Span::styled(" uArch    (est) ", Theme::dim())];
        let mut used = 0usize;
        for r in &active_bounds {
            let w = to_cells(r.bound_cpi.unwrap_or(0.0)).max(1);
            let clipped = w.min(bar_w.saturating_sub(used));
            if clipped > 0 {
                let lbl = if clipped >= r.short.len() {
                    r.short
                } else {
                    ""
                };
                spans.push(hatched_segment(
                    clipped,
                    lbl,
                    r.color,
                    Color::Rgb(24, 28, 36),
                ));
                used += clipped;
            }
        }
        let pad = (bar_w + 1).saturating_sub(used);
        if pad > 0 {
            spans.push(Span::raw(" ".repeat(pad)));
        }
        spans.push(Span::styled(
            format!(" ~{uarch_total:.2} (overlaps above)"),
            Theme::dim(),
        ));
        text_line(frame, take(&mut area, 1), Line::from(spans));
    }

    // Optional Track 4: Op-Cache vs Legacy Decode bar with embedded labels
    if tracks.decode && area.height > 0 {
        if let Some(op_row) = uarch_rows.iter().find(|r| r.name == "Op-Cache Hit %") {
            if let Some(op_pct) = op_row.live {
                let leg_pct = (100.0 - op_pct).clamp(0.0, 100.0);
                let op_w = ((op_pct / 100.0) * bar_w as f64).round() as usize;
                let leg_w = bar_w.saturating_sub(op_w);
                let leg_color = if leg_pct >= 30.0 {
                    Theme::RED
                } else {
                    Theme::ORANGE
                };
                let op_lbl = if op_w >= 16 {
                    format!("Op-Cache {op_pct:.1}%")
                } else if op_w >= 9 {
                    format!("OpC {op_pct:.0}%")
                } else if op_w >= 4 {
                    format!("{op_pct:.0}%")
                } else {
                    String::new()
                };
                let leg_lbl = if leg_w >= 14 {
                    format!("Legacy {leg_pct:.1}%")
                } else if leg_w >= 9 {
                    format!("Leg {leg_pct:.0}%")
                } else if leg_w >= 4 {
                    format!("{leg_pct:.0}%")
                } else {
                    String::new()
                };
                let spans = vec![
                    Span::styled(format!(" Decode  {op_pct:>5.1}% "), Theme::dim()),
                    bar_segment(op_w, &op_lbl, Theme::GREEN, Theme::BG),
                    bar_segment(leg_w, &leg_lbl, leg_color, Theme::BG),
                    Span::styled(
                        format!("  OpC {op_pct:.1}% │ Leg {leg_pct:.1}%"),
                        Theme::dim(),
                    ),
                ];
                text_line(frame, take(&mut area, 1), Line::from(spans));
            }
        }
    }

    // Dedicated Cache Hit/Miss tracks in the stall stack:
    // D-Cache L1D / L2D / L3 (all 3 levels) paired with I-Cache L1I / L2I (the 2 possible levels).
    let ch = tracks.cache_hits;
    render_cache_hit_pair(
        frame,
        &mut area,
        total_w,
        bar_w,
        ("L1D Hit", "L1D", ch.l1d, 10.0),
        ("L1I Hit", "L1I", ch.l1i, 10.0),
    );
    render_cache_hit_pair(
        frame,
        &mut area,
        total_w,
        bar_w,
        ("L2D Hit", "L2D", ch.l2d, 40.0),
        ("L2I Hit", "L2I", ch.l2i, 40.0),
    );
    if has_any_tier && ch.l3.is_some() && area.height > 0 {
        text_line(
            frame,
            take(&mut area, 1),
            l3_hit_bar_line(bar_w, ch.l3, false),
        );
    }
}

fn render_tables(
    frame: &mut Frame,
    mut area: Rect,
    app: &App,
    stall_rows: &[StallRow],
    uarch_rows: &[UarchRow],
) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    if app.no_pmu {
        text_line(
            frame,
            take(&mut area, 1),
            Line::styled(
                " Hardware PMCs disabled (--no-pmu). Zero-PMC Win32 telemetry active on Tabs 1, 4, 5, 6. Press 'm' for packs.",
                Theme::dim(),
            ),
        );
        return;
    }

    let bar_len = ((usize::from(area.width) * 24) / 100).clamp(12, 34);
    let col_widths = [
        Constraint::Percentage(30),
        Constraint::Percentage(11),
        Constraint::Percentage(11),
        Constraint::Percentage(11),
        Constraint::Percentage(11),
        Constraint::Percentage(26),
    ];

    let selected = app
        .overview_selected
        .filter(|name| {
            stall_rows.iter().any(|r| r.name == *name) || uarch_rows.iter().any(|r| r.name == *name)
        })
        .or_else(|| stall_rows.first().map(|r| r.name))
        .or_else(|| uarch_rows.first().map(|r| r.name));
    let selected_stall = stall_rows.iter().position(|r| Some(r.name) == selected);
    let selected_uarch = uarch_rows.iter().position(|r| Some(r.name) == selected);
    let full_stall_height = (stall_rows.len() as u16 + 1).min(area.height);
    // Reserve room for the selected micro-arch row when the full stall list
    // would otherwise consume the entire viewport.
    let stall_height = if stall_rows.is_empty() {
        0
    } else if selected_uarch.is_some() && area.height < full_stall_height + 3 {
        let spare = area
            .height
            .saturating_sub((uarch_rows.len() as u16 + 1).min(area.height) + 1);
        if spare >= 2 {
            spare.min(full_stall_height)
        } else {
            0
        }
    } else {
        full_stall_height
    };
    if stall_height > 0 {
        let max_cpi = stall_rows
            .iter()
            .filter_map(|r| r.cpi)
            .fold(0.05_f64, f64::max);
        let top_name = top_stall_row(stall_rows).map(|row| row.name);

        let header = Row::new([
            Cell::from(Line::from(Span::styled("    STALL SOURCE", Theme::dim()))),
            Cell::from(
                Line::from(Span::styled("LIVE MPKI", Theme::dim())).alignment(Alignment::Right),
            ),
            Cell::from(Line::from(Span::styled("AVG", Theme::dim())).alignment(Alignment::Right)),
            Cell::from(
                Line::from(Span::styled("vs BASE", Theme::dim())).alignment(Alignment::Right),
            ),
            Cell::from(
                Line::from(Span::styled("EST CPI", Theme::dim())).alignment(Alignment::Right),
            ),
            Cell::from(Line::from(Span::styled("  IMPACT BAR", Theme::dim()))),
        ])
        .height(1);

        let visible = usize::from(stall_height.saturating_sub(1));
        let offset = selected_stall.map_or(0, |i| (i + 1).saturating_sub(visible));
        let table_rows: Vec<Row<'static>> = stall_rows
            .iter()
            .skip(offset)
            .take(visible)
            .map(|row| {
                let is_top = Some(row.name) == top_name;
                let is_selected = Some(row.name) == selected;
                let row_bg = if is_top || is_selected {
                    Theme::BG_ROW_HI
                } else {
                    Theme::BG
                };
                let prefix = if is_top {
                    Span::styled(
                        if is_selected { "›>> " } else { " >> " },
                        Theme::red().bg(row_bg).add_modifier(Modifier::BOLD),
                    )
                } else if is_selected {
                    Span::styled(" ›  ", Theme::bright().bg(row_bg))
                } else {
                    Span::styled("    ", Theme::muted().bg(row_bg))
                };
                let fmt_mpki = |v: Option<f64>| {
                    v.map_or_else(
                        || "N/A".to_string(),
                        |x| {
                            if x < 1.0 {
                                format!("{x:.3}")
                            } else {
                                format!("{x:.2}")
                            }
                        },
                    )
                };
                let live_s = fmt_mpki(row.mpki);
                let avg_s = fmt_mpki(row.avg_mpki.or(row.mpki));
                let cpi_s = row.cpi.map_or_else(
                    || "N/A".to_string(),
                    |v| {
                        if row.group == StallGroup::Fetch {
                            format!("~{v:.3}")
                        } else {
                            format!("{v:.3}")
                        }
                    },
                );
                let delta = format_delta_span(row.mpki, row.base_mpki, false);
                let delta_style = delta.style.bg(row_bg);

                let filled = row
                    .cpi
                    .map(|c| {
                        ((c / max_cpi) * bar_len as f64)
                            .round()
                            .clamp(0.0, bar_len as f64) as usize
                    })
                    .unwrap_or(0);
                let filled = if row.cpi.is_some_and(|c| c > 0.0) {
                    filled.max(1)
                } else {
                    0
                };
                let bar_style = if is_top {
                    Style::default().fg(row.color).bg(row_bg)
                } else {
                    Theme::dim().bg(row_bg)
                };
                let name_style = if is_top {
                    Theme::bright().bg(row_bg)
                } else {
                    Theme::fg_style().bg(row_bg)
                };
                let cpi_style = if is_top {
                    Style::default()
                        .fg(row.color)
                        .bg(row_bg)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Theme::fg_style().bg(row_bg)
                };

                let mut name_spans = vec![prefix, Span::styled(row.name, name_style)];
                if let Some(lat) = row.latency_cyc {
                    let lat_s = if lat >= 100.0 {
                        format!(" ({lat:.0}c)")
                    } else {
                        format!(" ({lat:.1}c)")
                    };
                    name_spans.push(Span::styled(lat_s, Theme::dim().bg(row_bg)));
                }
                Row::new([
                    Cell::from(Line::from(name_spans)),
                    Cell::from(
                        Line::from(Span::styled(live_s, name_style)).alignment(Alignment::Right),
                    ),
                    Cell::from(
                        Line::from(Span::styled(avg_s, Theme::dim().bg(row_bg)))
                            .alignment(Alignment::Right),
                    ),
                    Cell::from(
                        Line::from(Span::styled(delta.content.into_owned(), delta_style))
                            .alignment(Alignment::Right),
                    ),
                    Cell::from(
                        Line::from(Span::styled(cpi_s, cpi_style)).alignment(Alignment::Right),
                    ),
                    Cell::from(if let Some(note) = row.note {
                        Line::from(vec![
                            Span::styled("  ", Style::default().bg(row_bg)),
                            Span::styled(note, Theme::dim().bg(row_bg)),
                        ])
                    } else {
                        Line::from(vec![
                            Span::styled("  ", Style::default().bg(row_bg)),
                            Span::styled("█".repeat(filled), bar_style),
                            Span::styled("·".repeat(bar_len - filled), Theme::muted().bg(row_bg)),
                        ])
                    }),
                ])
                .style(Style::default().bg(row_bg))
            })
            .collect();

        let table = Table::new(table_rows, col_widths)
            .header(header)
            .column_spacing(1)
            .style(Theme::bg());
        frame.render_widget(table, take(&mut area, stall_height));
    }

    let separator = u16::from(stall_height > 0);
    if !uarch_rows.is_empty() && area.height >= 2 + separator {
        if separator > 0 {
            render_h_rule(frame, take(&mut area, 1));
        }
        let header = Row::new([
            Cell::from(Line::from(Span::styled(
                "    MICRO-ARCH & CONTENTION",
                Theme::dim(),
            ))),
            Cell::from(Line::from(Span::styled("LIVE", Theme::dim())).alignment(Alignment::Right)),
            Cell::from(Line::from(Span::styled("AVG", Theme::dim())).alignment(Alignment::Right)),
            Cell::from(
                Line::from(Span::styled("vs BASE", Theme::dim())).alignment(Alignment::Right),
            ),
            Cell::from(
                Line::from(Span::styled("BOUND CPI", Theme::dim())).alignment(Alignment::Right),
            ),
            Cell::from(Line::from(Span::styled("  IMPACT BAR", Theme::dim()))),
        ])
        .height(1);

        let table_h = ((uarch_rows.len() + 1) as u16).min(area.height);
        let visible = usize::from(table_h.saturating_sub(1));
        let offset = selected_uarch.map_or(0, |i| (i + 1).saturating_sub(visible));
        let table_rows: Vec<Row<'static>> = uarch_rows
            .iter()
            .skip(offset)
            .take(visible)
            .map(|row| {
                let is_selected = Some(row.name) == selected;
                let fmt_val = |v: Option<f64>| {
                    v.map_or_else(
                        || "N/A".to_string(),
                        |x| {
                            if row.unit == "%" {
                                format!("{x:.1}%")
                            } else if x < 1.0 {
                                format!("{x:.3}")
                            } else {
                                format!("{x:.2}")
                            }
                        },
                    )
                };
                let live_s = fmt_val(row.live);
                let avg_s = fmt_val(row.avg.or(row.live));
                let bound_s = row.bound_cpi.map_or_else(
                    || "--".to_string(),
                    |v| format!("{}{v:.3}", row.bound_prefix),
                );
                let delta = format_delta_span(row.live, row.base, row.higher_is_better);
                let filled = row
                    .live
                    .map(|v| {
                        ((v / row.scale_max) * bar_len as f64)
                            .round()
                            .clamp(0.0, bar_len as f64) as usize
                    })
                    .unwrap_or(0);
                let filled = if row.live.is_some_and(|v| v > 0.0) {
                    filled.max(1)
                } else {
                    0
                };
                let glyph = if row.hatched { "▒" } else { "█" };
                Row::new([
                    Cell::from(Line::from(vec![
                        Span::styled(if is_selected { " ›  " } else { "    " }, Theme::bright()),
                        Span::styled(row.name, Theme::fg_style()),
                    ])),
                    Cell::from(
                        Line::from(Span::styled(live_s, Theme::fg_style()))
                            .alignment(Alignment::Right),
                    ),
                    Cell::from(
                        Line::from(Span::styled(avg_s, Theme::dim())).alignment(Alignment::Right),
                    ),
                    Cell::from(Line::from(delta).alignment(Alignment::Right)),
                    Cell::from(
                        Line::from(Span::styled(bound_s, Theme::dim())).alignment(Alignment::Right),
                    ),
                    Cell::from(Line::from(vec![
                        Span::raw("  "),
                        Span::styled(glyph.repeat(filled), Style::default().fg(row.color)),
                        Span::styled("·".repeat(bar_len - filled), Theme::muted()),
                    ])),
                ])
                .style(if is_selected {
                    Style::default().bg(Theme::BG_ROW_HI)
                } else {
                    Theme::bg()
                })
            })
            .collect();

        let table = Table::new(table_rows, col_widths)
            .header(header)
            .column_spacing(1)
            .style(Theme::bg());
        frame.render_widget(table, take(&mut area, table_h));
    } else if stall_rows.is_empty() && area.height > 0 {
        text_line(
            frame,
            take(&mut area, 1),
            Line::styled(
                " Active packs have no Overview stall rows. Free Base IPC, CPI, GHz, C0%, and L3 Latency remain live. Press 'm' for packs.",
                Theme::dim(),
            ),
        );
    }
}

fn render_footer(frame: &mut Frame, area: Rect, app: &App) {
    let snap = &app.snapshot;
    let os = &snap.win32_etw;
    let has = |key: &str| os.available_metrics.iter().any(|k| k == key);
    let fmt_pct =
        |v: Option<f64>| observed(v).map_or_else(|| "N/A".to_string(), |x| format!("{x:.1}%"));
    let usr = has("cpu_usr_pct").then_some(os.cpu_usr_pct);
    let sys = has("cpu_sys_pct").then_some(os.cpu_sys_pct);
    let gpu = os.gpu_3d_pct;
    let c0 = snap.avg_c0_pct.filter(|_| !app.no_pmu);

    let mut left: Vec<Span<'static>> = Vec::new();
    match &app.target {
        TargetState::Attached { .. } => {
            let total_cpu = usr.zip(sys).map(|(u, s)| (u + s).min(100.0));
            left.push(Span::styled(" CPU ", Theme::dim()));
            left.push(Span::styled(fmt_pct(total_cpu), Theme::bright()));
            left.push(Span::styled(" (usr ", Theme::dim()));
            left.push(Span::styled(fmt_pct(usr), Theme::fg_style()));
            left.push(Span::styled(" / sys ", Theme::dim()));
            left.push(Span::styled(
                fmt_pct(sys),
                if sys.is_some_and(|v| v >= 15.0) {
                    Theme::yellow().add_modifier(Modifier::BOLD)
                } else {
                    Theme::fg_style()
                },
            ));
            left.push(Span::styled(")", Theme::dim()));
            if let Some(g) = observed(gpu) {
                left.push(Span::styled(" │ ", Theme::muted()));
                left.push(Span::styled("GPU ", Theme::dim()));
                left.push(Span::styled(
                    format!("{g:.0}%"),
                    severity_style(g, 97.0, 98.5, false),
                ));
            }
            let ps = &os.present_etw;
            if ps.fps.is_finite() && ps.fps > 0.0 && ps.frametime_avg_ms > 0.0 {
                let composed = ps.flip_mode.contains("Composed");
                left.push(Span::styled(" │ ", Theme::muted()));
                left.push(Span::styled("FPS ", Theme::dim()));
                left.push(Span::styled(
                    format!("{:.1}", ps.fps),
                    if composed {
                        Theme::yellow().add_modifier(Modifier::BOLD)
                    } else {
                        Theme::green().add_modifier(Modifier::BOLD)
                    },
                ));
                left.push(Span::styled(
                    format!(" ({:.1} ms", ps.frametime_avg_ms),
                    Theme::fg_style(),
                ));
                if ps.frametime_p99_ms > 0.0 {
                    left.push(Span::styled(" / 1%L ", Theme::dim()));
                    left.push(Span::styled(
                        format!("{:.1} ms", ps.frametime_p99_ms),
                        if ps.frametime_p99_ms >= 16.7 {
                            Theme::yellow()
                        } else {
                            Theme::dim()
                        },
                    ));
                }
                left.push(Span::styled(")", Theme::dim()));
            }
            if has("soft_page_faults_per_sec") {
                left.push(Span::styled(" │ ", Theme::muted()));
                left.push(Span::styled("Faults ", Theme::dim()));
                left.push(Span::styled(
                    format!("{:.0}/s", os.soft_page_faults_per_sec),
                    severity_style(os.soft_page_faults_per_sec, 500.0, 2000.0, false),
                ));
            }
            if let Some(ws) = observed(os.target_ws_mib) {
                let huge = observed(os.target_huge_mib).unwrap_or(0.0);
                left.push(Span::styled(" │ ", Theme::muted()));
                left.push(Span::styled("RAM 2M ", Theme::dim()));
                left.push(Span::styled(
                    format_mib(huge),
                    if huge > 0.0 {
                        Theme::green().add_modifier(Modifier::BOLD)
                    } else {
                        Theme::yellow()
                    },
                ));
                left.push(Span::styled(" / 4K ", Theme::dim()));
                left.push(Span::styled(format_mib(ws), Theme::fg_style()));
            }
            left.push(Span::styled(" │ ", Theme::muted()));
            left.push(Span::styled("C0 ", Theme::dim()));
            left.push(Span::styled(fmt_pct(c0), Theme::fg_style()));
        }
        _ => {
            let cpus = app
                .logical_cpus
                .map_or_else(|| "?".into(), |n| format!("{n}T"));
            left.push(Span::styled(" Scope ", Theme::dim()));
            left.push(Span::styled(
                format!("System-Wide ({cpus})"),
                Theme::bright(),
            ));
            left.push(Span::styled(" │ ", Theme::muted()));
            left.push(Span::styled(
                format!("CPU usr {} / sys {}", fmt_pct(usr), fmt_pct(sys)),
                Theme::dim(),
            ));
            if let Some(g) = observed(gpu) {
                left.push(Span::styled(" │ ", Theme::muted()));
                left.push(Span::styled("GPU ", Theme::dim()));
                left.push(Span::styled(
                    format!("{g:.0}%"),
                    severity_style(g, 97.0, 98.5, false),
                ));
            }
            if has("hard_page_faults_per_sec") {
                left.push(Span::styled(" │ ", Theme::muted()));
                left.push(Span::styled(
                    format!("Hard Faults {:.1}/s", os.hard_page_faults_per_sec),
                    Theme::dim(),
                ));
            }
            left.push(Span::styled(" │ ", Theme::muted()));
            left.push(Span::styled(format!("C0 {}", fmt_pct(c0)), Theme::dim()));
        }
    }

    let right_text = format!("Elapsed {:.1}s ", snap.elapsed_sec.max(0.0));
    let total_w = usize::from(area.width);
    let lw: usize = left.iter().map(|s| s.content.chars().count()).sum();
    let rw = right_text.chars().count();
    if lw + rw < total_w {
        left.push(Span::raw(" ".repeat(total_w - lw - rw)));
        left.push(Span::styled(right_text, Theme::dim()));
    }
    text_line(frame, area, Line::from(left));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::{
        app::{AppInit, TargetState},
        draw_ui,
    };
    use crossterm::event::{KeyCode, KeyModifiers};
    use ratatui::{backend::TestBackend, buffer::Buffer, Terminal};
    use zen2top_platform::core::{
        config::Zen2Config,
        metrics::{CcxSummary, SmtPair, SmtPairState},
        packs::PresetId,
    };

    fn app() -> App {
        App::new(AppInit {
            config: Zen2Config::default(),
            enabled_packs: PresetId::Rtss.packs().to_vec(),
            no_pmu: false,
            interval_ms: 1000,
            target: TargetState::SystemWide,
            logical_cpus: Some(12),
            active_baseline: None,
        })
    }

    fn render_buf(app: &App, width: u16, height: u16) -> Buffer {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| draw_ui(frame, app)).unwrap();
        terminal.backend().buffer().clone()
    }

    fn rows(buf: &Buffer) -> Vec<String> {
        (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect())
            .collect()
    }

    #[test]
    fn kpis_distinguish_zero_missing_exact_and_estimated() {
        let mut app = app();
        let metrics = &mut app.snapshot.core_metrics;
        metrics.throughput.ipc = 1.42;
        metrics.throughput.ipc_valid = true;
        metrics.throughput.inst_per_sec_valid = true;
        metrics.throughput.cyc_per_sec = 2.5e9;
        metrics.throughput.cyc_per_sec_valid = true;
        metrics.retiring.pct = 27.2;
        metrics.retiring.valid = true;
        app.snapshot.eff_ghz = Some(4.2);
        let text = rows(&render_buf(&app, 140, 28)).join("\n");
        assert!(text.contains("1.42"));
        assert!(text.contains("Ret ~27.2%"));
        assert!(text.contains("Inst 0/s"));
        assert!(text.contains("Cyc 2.50G/s"));
        assert!(text.contains("4.20 GHz"));
        app.snapshot.core_metrics.retiring.exact = true;
        assert!(rows(&render_buf(&app, 140, 28))
            .join("\n")
            .contains("Ret 27.2%"));
        app.snapshot.core_metrics.throughput.ipc_valid = false;
        assert!(rows(&render_buf(&app, 140, 28)).join("\n").contains("IPC"));
    }

    fn tier(mpki: f64, cpi: f64) -> TierStall {
        TierStall {
            valid: true,
            mpki,
            cpi,
            ..TierStall::default()
        }
    }

    #[test]
    fn overview_selection_follows_metric_identity_and_reaches_uarch() {
        let mut app = app();
        app.enabled_packs = PresetId::KitchenSink.packs().to_vec();
        app.set_cpu_family(None);
        app.snapshot.core_metrics.cpi_stack.dram = tier(6.0, 1.5);
        app.snapshot.core_metrics.cpi_stack.branch = tier(29.4, 0.5);
        let press = |app: &mut App, code| {
            app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
        };
        press(&mut app, KeyCode::Home);
        assert_eq!(app.overview_selected, Some("DRAM Demand"));
        app.snapshot.core_metrics.cpi_stack.branch.cpi = 2.0;
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.overview_detail, Some("DRAM Demand"));
        let detail = rows(&render_buf(&app, 80, 24)).join("\n");
        assert!(detail.contains("DRAM Demand"));
        assert!(detail.contains("Live 6.000 MPKI"));
        assert!(detail.contains("Baseline N/A"));
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.overview_detail, None);
        assert_eq!(app.overview_selected, Some("DRAM Demand"));
        press(&mut app, KeyCode::End);
        assert_eq!(app.overview_selected, Some("Op-Cache Hit %"));
        let list = rows(&render_buf(&app, 80, 24)).join("\n");
        assert!(list.contains("Op-Cache Hit %"), "{list}");
        press(&mut app, KeyCode::Enter);
        let detail = rows(&render_buf(&app, 80, 24)).join("\n");
        assert!(detail.contains("Op-Cache Hit % history (%)"), "{detail}");
    }

    #[test]
    fn overview_history_preserves_independent_series_across_rank_changes() {
        let mut app = app();
        app.enabled_packs = PresetId::KitchenSink.packs().to_vec();
        app.set_cpu_family(None);
        app.snapshot.core_metrics.cpi_stack.dram = tier(6.0, 1.5);
        app.snapshot.core_metrics.cpi_stack.branch = tier(29.4, 0.5);
        app.snapshot.core_metrics.cpi_stack.l2_ic = tier(100.0, 1.6);
        record_history(&mut app);
        let stalls = build_stall_rows(&app, None);
        assert_eq!(top_stall_row(&stalls).unwrap().name, "DRAM Demand");
        app.snapshot.core_metrics.cpi_stack.branch = tier(40.0, 2.5);
        app.snapshot.core_metrics.cpi_stack.dram = tier(3.0, 0.75);
        record_history(&mut app);
        let stalls = build_stall_rows(&app, None);
        assert_eq!(top_stall_row(&stalls).unwrap().name, "Branch Mispredict");
        assert_eq!(
            app.history.overview("DRAM Demand").unwrap().to_vec(),
            vec![Some(6.0), Some(3.0)]
        );
        assert_eq!(
            app.history.overview("Branch Mispredict").unwrap().to_vec(),
            vec![Some(29.4), Some(40.0)]
        );
        assert_eq!(
            app.history.overview("Op-Cache Hit %").unwrap().latest(),
            None
        );
    }

    #[test]
    fn modeled_stack_order_is_stable_across_impact_changes() {
        let mut app = app();
        app.enabled_packs = PresetId::KitchenSink.packs().to_vec();
        let expected = ["BR", "iTLB", "dTLB", "L2i", "L2iM", "L2d", "L3d", "DRAM"];
        for cpi in [0.1, 10.0] {
            app.snapshot.core_metrics.cpi_stack.dram = tier(1.0, cpi);
            let rows = build_stall_rows(&app, None);
            let mut ordered: Vec<_> = rows.iter().filter(|r| stack_order(r).is_some()).collect();
            ordered.sort_by_key(|r| stack_order(r));
            assert_eq!(
                ordered.iter().map(|r| r.short).collect::<Vec<_>>(),
                expected
            );
            assert!(ordered.iter().all(|r| r.group != StallGroup::Auxiliary));
        }
    }

    #[test]
    fn rendered_model_segments_have_fixed_semantic_order() {
        let mut app = app();
        app.enabled_packs = PresetId::KitchenSink.packs().to_vec();
        let s = &mut app.snapshot.core_metrics.cpi_stack;
        s.actual_cpi = 1.0;
        s.actual_cpi_valid = true;
        s.modeled_complete = true;
        s.branch = tier(1.0, 0.4);
        s.l2_itlb = tier(1.0, 0.6);
        s.l2_dtlb = tier(1.0, 0.5);
        s.l2_ic = tier(1.0, 0.3);
        s.l2_ic_l3 = tier(1.0, 0.8);
        s.l2_dc = tier(1.0, 0.4);
        s.l3_hit = tier(1.0, 0.9);
        s.dram = tier(1.0, 1.0);
        let buf = render_buf(&app, 180, 34);
        let text = rows(&buf);
        let y = text
            .iter()
            .position(|row| row.starts_with(" Actual "))
            .map(|y| y + 1)
            .unwrap() as u16;
        let expected = [
            STALL_BR,
            STALL_ITLB,
            STALL_DTLB,
            STALL_L2I,
            STALL_L2I_MISS,
            STALL_L2D,
            STALL_LLC,
            STALL_DRAM,
        ];
        let mut colors = Vec::new();
        for x in 0..buf.area.width {
            let color = buf[(x, y)].bg;
            if expected.contains(&color) && colors.last() != Some(&color) {
                colors.push(color);
            }
        }
        assert_eq!(colors, expected);
        let boundaries: Vec<_> = (0..buf.area.width)
            .filter(|&x| buf[(x, y)].symbol() == "│" && expected.contains(&buf[(x, y)].bg))
            .collect();
        assert_eq!(boundaries.len(), 3);
        for x in boundaries {
            assert_eq!(buf[(x, y + 1)].symbol(), "┴");
            assert_eq!(buf[(x, y + 1)].fg, STALL_DIVIDER);
        }
        assert!(text.join("\n").contains("Model bound: DATA 47%"));
    }

    #[test]
    fn dominant_model_pressure_uses_group_sum_and_discloses_partial() {
        let mut app = app();
        app.enabled_packs = PresetId::KitchenSink.packs().to_vec();
        let s = &mut app.snapshot.core_metrics.cpi_stack;
        s.branch = tier(1.0, 0.8);
        s.l2_itlb = tier(1.0, 0.5);
        s.l2_dtlb = tier(1.0, 0.5);
        let text = rows(&render_buf(&app, 120, 30)).join("\n");
        assert!(text.contains("Model bound: TLB 56% (partial)"), "{text}");
        let s = &mut app.snapshot.core_metrics.cpi_stack;
        s.branch.cpi = 1.0;
        let text = rows(&render_buf(&app, 120, 30)).join("\n");
        assert!(text.contains("Model bound: MIXED (partial)"), "{text}");
        let s = &mut app.snapshot.core_metrics.cpi_stack;
        s.branch.cpi = 0.0;
        s.l2_itlb.cpi = 0.0;
        s.l2_dtlb.cpi = 0.0;
        let text = rows(&render_buf(&app, 120, 30)).join("\n");
        assert!(text.contains("Model bound: N/A (partial)"), "{text}");
    }

    #[test]
    fn missing_actual_cpi_never_displays_overlap_hatch() {
        let mut app = app();
        app.snapshot.core_metrics.cpi_stack.dram = tier(6.0, 1.5);
        app.snapshot.core_metrics.cpi_stack.modeled_complete = true;
        app.snapshot.core_metrics.cpi_stack.actual_cpi_valid = false;
        let buf = render_buf(&app, 128, 30);
        let text = rows(&buf);
        assert!(text.join("\n").contains("Exc N/A"));
        let actual_row = text
            .iter()
            .position(|row| row.starts_with(" Actual "))
            .unwrap();
        assert!(
            (0..buf.area.width).all(|x| buf[(x, actual_row as u16)].bg != Color::Rgb(20, 38, 46))
        );
    }

    #[test]
    fn cpi_rows_share_scale_and_stall_table_highlights_top_bottleneck() {
        let mut app = app();
        let stack = &mut app.snapshot.core_metrics.cpi_stack;
        stack.actual_cpi = 1.0;
        stack.actual_cpi_valid = true;
        stack.branch = tier(29.4, 0.5);
        stack.dram = tier(6.0, 1.5);
        stack.l2_ic = tier(0.0, 0.0);
        stack.l2_itlb = tier(0.0, 0.0);
        stack.l2_dc = tier(0.0, 0.0);
        stack.l3_hit = tier(0.0, 0.0);
        stack.l2_dtlb = tier(0.0, 0.0);
        stack.modeled_complete = true;
        stack.hidden_ooo_mlp = 1.0;
        let buf = render_buf(&app, 128, 30);
        let text = rows(&buf);
        let joined = text.join("\n");
        assert!(joined.contains("Exc ~50%"));
        assert!(joined.contains("BR 25%"));
        assert!(joined.contains("STALL SOURCE"));
        assert!(joined.contains(">> DRAM Demand"));
        let actual_row = text
            .iter()
            .position(|row| row.starts_with(" Actual "))
            .unwrap();
        let modeled_row = actual_row + 1;
        assert!(
            text[actual_row].contains("Actual 1.00"),
            "{}",
            text[actual_row]
        );
        assert!(
            text[actual_row].contains("Exc ~50%"),
            "{}",
            text[actual_row]
        );
        assert!(
            text[modeled_row].contains("DRAM 75%"),
            "{}",
            text[modeled_row]
        );
        assert!(
            text[modeled_row].contains("BR 25%"),
            "{}",
            text[modeled_row]
        );
        let a = (0..buf.area.width)
            .filter(|&x| buf[(x, actual_row as u16)].bg == Color::Rgb(205, 214, 224))
            .count();
        let m = (0..buf.area.width)
            .filter(|&x| {
                let bg = buf[(x, modeled_row as u16)].bg;
                bg == STALL_BR || bg == STALL_DRAM
            })
            .count();
        assert!(a > 0 && m.abs_diff(a * 2) <= 2, "a={a} m={m}");
    }

    #[test]
    fn global_ccx_toggle_renders_above_tabs_and_preserves_no_pmu() {
        let mut app = app();
        app.snapshot.smt_pairs = vec![
            SmtPair {
                core_index: 3,
                cpu_a: 6,
                cpu_b: 7,
                c0_a: Some(88.0),
                c0_b: Some(16.0),
                ipc_a: Some(1.42),
                ipc_b: Some(0.8),
                state: SmtPairState::BothActive,
            },
            SmtPair {
                core_index: 4,
                cpu_a: 8,
                cpu_b: 9,
                c0_a: Some(0.5),
                c0_b: Some(40.0),
                ipc_a: Some(0.0),
                ipc_b: Some(1.10),
                state: SmtPairState::SingleThread,
            },
        ];
        app.snapshot.ccx_summary.push(CcxSummary {
            ccx_id: 1,
            cpu_count: 6,
            ipc: Some(1.1),
            dram_mpki: Some(2.2),
            ..CcxSummary::default()
        });
        app.snapshot.ccx_summary.insert(
            0,
            CcxSummary {
                ccx_id: 0,
                cpu_count: 6,
                ipc: Some(1.25),
                dram_mpki: Some(1.8),
                ..CcxSummary::default()
            },
        );
        app.snapshot.smt_pairs.insert(
            0,
            SmtPair {
                core_index: 0,
                cpu_a: 0,
                cpu_b: 1,
                ipc_a: Some(1.30),
                ipc_b: Some(0.0),
                c0_a: Some(72.0),
                c0_b: Some(1.0),
                state: SmtPairState::SingleThread,
            },
        );
        app.snapshot.smt_pairs.insert(
            1,
            SmtPair {
                core_index: 1,
                cpu_a: 2,
                cpu_b: 3,
                ipc_a: Some(1.15),
                ipc_b: Some(0.95),
                c0_a: Some(60.0),
                c0_b: Some(30.0),
                state: SmtPairState::BothActive,
            },
        );
        let off = rows(&render_buf(&app, 120, 28)).join("\n");
        assert!(!off.contains("CCX / SMT Strip"));
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
        let on_rows = rows(&render_buf(&app, 120, 28));
        let on = on_rows.join("\n");
        assert!(on.contains("CCX / SMT Strip"), "{on}");
        assert!(on.contains("CCX0"), "{on}");
        assert!(on.contains("CCX1"), "{on}");
        let ccx0_line = on_rows.iter().find(|r| r.contains("P0 ")).unwrap();
        let ccx1_line = on_rows.iter().find(|r| r.contains("P3 ")).unwrap();
        // Wide 2-row layout: P0 and P1 share Row 1, P3 and P4 share Row 2.
        assert!(ccx0_line.contains("P1 "), "{ccx0_line}");
        assert!(ccx1_line.contains("P4 "), "{ccx1_line}");
        assert!(ccx1_line.contains("1.42(88%) ⇄ 0.80(16%)"), "{ccx1_line}");
        assert!(ccx1_line.contains("idle │ 1.10(40%)"), "{ccx1_line}");
        // First core column separators align vertically between Row 1 (P0) and Row 2 (P3).
        let p0_sep_col = ccx0_line
            .char_indices()
            .filter(|(_, c)| *c == '│' || *c == '⇄')
            .nth(1)
            .map(|(byte_idx, _)| ccx0_line[..byte_idx].chars().count())
            .unwrap();
        let p3_sep_col = ccx1_line
            .char_indices()
            .filter(|(_, c)| *c == '│' || *c == '⇄')
            .nth(1)
            .map(|(byte_idx, _)| ccx1_line[..byte_idx].chars().count())
            .unwrap();
        assert_eq!(
            p0_sep_col, p3_sep_col,
            "Wide 2-row SMT separators must align vertically across CCX rows"
        );
        render_buf(&app, 40, 8);
    }

    #[test]
    fn overview_renders_l2_ic_miss_and_hides_zen2_cross_ccx() {
        let mut app = App::new(AppInit {
            config: Zen2Config::default(),
            enabled_packs: PresetId::Balanced.packs().to_vec(),
            no_pmu: false,
            interval_ms: 1000,
            target: TargetState::SystemWide,
            logical_cpus: Some(12),
            active_baseline: None,
        });
        app.cpu_family = Some(0x17);
        app.snapshot.core_counters.inst = 1_000_000_000.0;
        app.snapshot.core_counters.dc_cross_ccx = 2_000_000.0;
        app.snapshot
            .core_counters
            .present
            .insert_counter(CounterId::Inst);
        app.snapshot
            .core_counters
            .present
            .insert_counter(CounterId::DcCrossCcx);
        let stack = &mut app.snapshot.core_metrics.cpi_stack;
        stack.actual_cpi = 1.86;
        stack.actual_cpi_valid = true;
        stack.l2_ic = TierStall {
            valid: true,
            mpki: 25.0,
            latency_cyc: 12.0,
            cpi: 0.30,
        };
        stack.l2_ic_l3 = TierStall {
            valid: true,
            mpki: 12.93,
            latency_cyc: 41.5,
            cpi: 0.537,
        };

        let text = rows(&render_buf(&app, 140, 34)).join("\n");
        assert!(
            text.contains("L2i miss (L3 est) (41.5c)"),
            "missing L2→L3 I-Cache row with active cycle multiplier: {text}"
        );
        assert!(
            text.contains("~0.537"),
            "Fetch tier EST CPI must display estimate prefix: {text}"
        );
        assert!(
            text.contains("Fetch (incl. PF):"),
            "L2I/L3I must be grouped under Fetch rather than Flush: {text}"
        );
        assert!(
            text.contains("L2iM"),
            "missing L2i miss legend/bar tag: {text}"
        );
        assert!(
            !text.contains("Cross-CCX Fills"),
            "unsupported Zen 2 Cross-CCX row must be absent: {text}"
        );

        // Partial stack with modeled > actual shows >= lower bound for OoO/MLP overlap,
        // and pure demand DRAM keeps the >> highlight unless Fetch dominates >= 1.5x.
        let stack = &mut app.snapshot.core_metrics.cpi_stack;
        stack.dram = TierStall {
            valid: true,
            mpki: 5.0,
            latency_cyc: 293.0,
            cpi: 1.465,
        };
        stack.l2_ic_l3.cpi = 1.60; // > DRAM but < 1.5x DRAM: DRAM must stay >> dominant.
        stack.modeled_complete = false;
        let partial_text = rows(&render_buf(&app, 148, 34)).join("\n");
        assert!(
            partial_text.contains("Exc ≥"),
            "partial stack with modeled > actual must show >= lower bound: {partial_text}"
        );
        assert!(
            partial_text.contains(">> DRAM Demand (293c)"),
            "pure demand DRAM must stay >> dominant over moderately larger Fetch upper bound: {partial_text}"
        );

        // On Family 19h (Zen 3+), non-zero Cross-CCX Fills renders its numeric MPKI/CPI.
        app.cpu_family = Some(0x19);
        app.snapshot.core_counters.dc_cross_ccx = 2_000_000.0;
        let zen3_text = rows(&render_buf(&app, 140, 34)).join("\n");
        assert!(
            zen3_text.contains("Cross-CCX Fills"),
            "Zen 3 should render Cross-CCX row: {zen3_text}"
        );
    }

    #[test]
    fn stall_stack_renders_all_dcache_and_icache_hit_bars_around_l3() {
        let mut app = app();
        app.enabled_packs = PresetId::KitchenSink.packs().to_vec();
        app.set_cpu_family(Some(0x17));
        app.snapshot.l3_hit_pct = Some(86.4);
        app.snapshot.core_metrics.cpi_stack.actual_cpi = 1.2;
        app.snapshot.core_metrics.cpi_stack.actual_cpi_valid = true;
        app.snapshot.core_metrics.cpi_stack.dram = tier(4.0, 0.9);
        app.snapshot.core_counters.present = [
            CounterId::Inst,
            CounterId::L1DcAccess,
            CounterId::L1DcMiss,
            CounterId::L2DcMiss,
            CounterId::L1IcAccess,
            CounterId::L1IcFetchMiss,
            CounterId::L1IcMiss,
            CounterId::L2IcMiss,
        ]
        .into_iter()
        .collect();
        app.snapshot.core_counters.inst = 1_000_000.0;
        app.snapshot.core_counters.l1_dc_access = 200_000.0;
        app.snapshot.core_counters.l1_dc_miss = 5_000.0; // L1D 97.5%
        app.snapshot.core_counters.l2_dc_miss = 1_000.0; // L2D 80.0%
        app.snapshot.core_counters.l1_ic_access = 100_000.0;
        app.snapshot.core_counters.l1_ic_fetch_miss = 8_000.0; // L1I 92.0%
        app.snapshot.core_counters.l1_ic_miss = 8_000.0;
        app.snapshot.core_counters.l2_ic_miss = 2_000.0; // L2I 75.0%

        let ks_text = rows(&render_buf(&app, 140, 36)).join("\n");
        assert!(
            ks_text.contains("Modeled"),
            "Kitchen Sink must render Modeled stack: {ks_text}"
        );
        for expected in [
            "L1D Hit  97.5%",
            "L2D Hit  80.0%",
            "L2I Hit  75.0%",
            "L3 Hit   86.4%",
            "Miss 13.6%",
        ] {
            assert!(
                ks_text.contains(expected),
                "Kitchen Sink stall stack missing {expected}: {ks_text}"
            );
        }
        assert!(
            !ks_text.contains("L1I Hit"),
            "Kitchen Sink (4-Mux) must omit optional L1I Hit bar: {ks_text}"
        );

        // RTSS preset (4-Mux) includes all 3 D-Cache hit rates + both L1I/L2I I-Cache hit rates.
        app.enabled_packs = PresetId::Rtss.packs().to_vec();
        app.set_cpu_family(Some(0x17));
        let rtss_text = rows(&render_buf(&app, 140, 36)).join("\n");
        for expected in [
            "L1D Hit  97.5%",
            "L1I Hit  92.0%",
            "L2D Hit  80.0%",
            "L2I Hit  75.0%",
            "L3 Hit   86.4%",
        ] {
            assert!(
                rtss_text.contains(expected),
                "RTSS stall stack missing {expected}: {rtss_text}"
            );
        }
    }
}
