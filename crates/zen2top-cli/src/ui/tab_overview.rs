//! Tab 1: Overview — measured pipeline stalls alongside modeled miss pressure,
//! independent resource gauges, and selectable per-metric histories.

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
    csv_parser::{checked_ratio, checked_raw_count, CoreCounters, CounterId},
    metrics::{CpiStack, RingBuffer, StallGearLock, TierStall},
    packs::MetricPack,
};

use super::{
    app::{App, TargetState, WorkerCommand},
    braille::{render_braille_plot, render_cycle_pair, split_two_graphs, BraillePlot},
    chrome::{
        delta_pct_style, format_delta_span, format_mib, format_rate, render_h_rule, severity_style,
        Theme,
    },
    text_arena::{self, text},
};

pub fn handle_key(app: &mut App, key: KeyEvent, cmds: &mut Vec<WorkerCommand>) -> bool {
    if key.code == KeyCode::Esc && app.overview_detail.take().is_some() {
        return true;
    }
    if key.code == KeyCode::Char('g') && app.overview_detail.is_none() {
        app.stall_gear_lock = app.stall_gear_lock.cycle_tui();
        cmds.push(WorkerCommand::SetStallGearLock(app.stall_gear_lock));
        app.set_status(format!("Stall scale: {}", app.stall_gear_lock.label()));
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
    if app.overview_detail.is_some() {
        return true;
    }
    let pipeline = pipeline_rows(app);
    let extra = overview_extra_rows(app);
    let stalls = build_stall_rows(app, None);
    let uarch = build_uarch_rows(app, None);
    let names: Vec<_> = stalls
        .iter()
        .map(|r| r.name)
        .chain(
            pipeline
                .iter()
                .filter(|row| row.enabled)
                .map(|row| row.name),
        )
        .chain(extra.iter().filter(|row| row.enabled).map(|row| row.name))
        .chain(uarch.iter().map(|r| r.name))
        .collect();
    if names.is_empty() {
        return false;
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

// Unified Opposing Bookends palette (synced with RTSS overlay & TrafficMonitor).
const STALL_BR: Color = Color::Rgb(179, 136, 255);
const STALL_ITLB: Color = Color::Rgb(79, 209, 197);
const STALL_DTLB: Color = Color::Rgb(154, 230, 110);
const STALL_L2I: Color = Color::Rgb(94, 196, 242);
const STALL_L2I_MISS: Color = Color::Rgb(240, 196, 108);
const STALL_L2D: Color = Color::Rgb(126, 232, 184);
const STALL_LLC: Color = Color::Rgb(224, 140, 46);
const STALL_DRAM: Color = Color::Rgb(224, 87, 87);
const STALL_TRACK_BG: Color = Color::Rgb(11, 13, 17);
const STALL_L2I_HATCH_BG: Color = Color::Rgb(18, 42, 56);
const STALL_L2D_HATCH_BG: Color = Color::Rgb(20, 52, 40);
const STALL_GHOST_FETCH: Color = Color::Rgb(165, 243, 252);
const STALL_GHOST_DATA: Color = Color::Rgb(254, 205, 211);
const STALL_TICK: Color = Color::Rgb(58, 66, 82);
const GEAR_FAST: Color = Color::Rgb(110, 231, 183);
const GEAR_MID: Color = Color::Rgb(125, 211, 252);
const GEAR_HEAVY: Color = Color::Rgb(252, 211, 77);
const GEAR_CLIP: Color = Color::Rgb(253, 164, 175);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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

// All of these observations are separate event rates. In particular, the
// backend union is bounded, not a sum of the AE and AF stall counters.
pub(super) const PIPELINE_SUMMARY_LEN: usize = 4;
pub(super) const PIPELINE_METRIC_COUNT: usize = PIPELINE_SUMMARY_LEN + 6;

#[derive(Clone, Copy)]
pub(super) struct PipelineRow {
    pub(super) name: &'static str,
    pub(super) short: &'static str,
    pub(super) live: Option<f64>,
    pub(super) enabled: bool,
    pub(super) prefix: &'static str,
    pub(super) note: &'static str,
}

pub(super) fn pipeline_rows(app: &App) -> [PipelineRow; PIPELINE_METRIC_COUNT] {
    let pipeline = &app.snapshot.core_metrics.pipeline_stalls;
    let queues = &app.snapshot.core_metrics.backend_queues6;
    let stalls_enabled = !app.no_pmu && app.has_pack(MetricPack::PipelineStalls);
    let spec_enabled = stalls_enabled
        && app.has_pack(MetricPack::OpCacheDecode)
        && app.has_pack(MetricPack::ExactRetiring);
    let queues_enabled = !app.no_pmu && app.has_pack(MetricPack::BackendQueues6);
    let pmu_available = app.snapshot.pmu_unavailable_reason.is_none();
    let row = |name, short, live, enabled, prefix, note| PipelineRow {
        name,
        short,
        live: if enabled && pmu_available {
            observed(live).filter(|value| *value <= 100.0)
        } else {
            None
        },
        enabled,
        prefix,
        note,
    };
    [
        row(
            "Frontend queue empty",
            "FE empty",
            pipeline.frontend_pct,
            stalls_enabled,
            "",
            "Measured instruction queue empty cycles / active cycles; not frontend slots lost.",
        ),
        row(
            "Backend token stalls (lower)",
            "BE lo",
            pipeline.backend_lower_pct,
            stalls_enabled,
            "≥",
            "Lower bound on covered dispatch stalls: documented AE/FF and AF/08 may overlap.",
        ),
        row(
            "Backend token stalls (upper)",
            "BE hi",
            pipeline.backend_upper_pct,
            stalls_enabled,
            "≤",
            "Upper bound on covered dispatch stalls, not all backend-bound cycles.",
        ),
        row(
            "Speculation ops proxy",
            "SPEC ops",
            pipeline.speculation_ops_pct,
            spec_enabled,
            "",
            "Dispatched versus retired operation evidence; not a percentage of lost cycles.",
        ),
        row(
            "Integer misc token stall",
            "INT misc",
            queues.int_misc_pct,
            queues_enabled,
            "",
            "Cycles dispatch stalled on documented integer miscellaneous tokens.",
        ),
        row(
            "ALU token stall",
            "ALU tokens",
            queues.alu_pct,
            queues_enabled,
            "",
            "Cycles dispatch stalled on ALU tokens; not integer scheduler occupancy.",
        ),
        row(
            "FP scheduler stall",
            "FP sched",
            queues.fp_sched_pct,
            queues_enabled,
            "",
            "Cycles dispatch stalled on floating-point scheduling resources.",
        ),
        row(
            "Load queue stall",
            "Load queue",
            queues.load_queue_pct,
            queues_enabled,
            "",
            "Cycles dispatch stalled on load queue resources; not queue occupancy.",
        ),
        row(
            "Store queue stall",
            "Store queue",
            queues.store_queue_pct,
            queues_enabled,
            "",
            "Cycles dispatch stalled on store queue resources; not queue occupancy.",
        ),
        row(
            "Physical register stall",
            "PRF",
            queues.prf_pct,
            queues_enabled,
            "",
            "Cycles dispatch stalled on physical register resources.",
        ),
    ]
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
        "L3",
        StallGroup::Data,
        STALL_LLC,
        &stack.l3_hit,
        cum.and_then(|r| r.l3_hit_mpki),
        base.and_then(|r| r.l3_hit_mpki),
    );
    push_tier(
        &mut rows,
        MetricPack::L1L2Dc,
        "L1d→L2 fill",
        "L2",
        StallGroup::Data,
        STALL_L2D,
        &stack.l2_dc,
        cum.and_then(|r| r.l2_dc_excl_mpki),
        base.and_then(|r| r.l2_dc_excl_mpki),
    );
    push_tier(
        &mut rows,
        MetricPack::L1L2Ic,
        "L1i→L2 fill",
        "L2",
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
        "L3+",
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

    if app.snapshot.pmu_unavailable_reason.is_some() {
        for row in &mut rows {
            row.mpki = None;
            row.cpi = None;
            row.latency_cyc = None;
        }
    }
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
    if app.snapshot.pmu_unavailable_reason.is_some() {
        for row in &mut rows {
            row.live = None;
            row.bound_cpi = None;
        }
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

thread_local! {
    static OBSERVATIONS: std::cell::RefCell<Vec<(&'static str, Option<f64>)>> =
        std::cell::RefCell::new(Vec::with_capacity(32));
}

pub(super) fn record_history(app: &mut App) {
    let stalls = build_stall_rows(app, None);
    let uarch = build_uarch_rows(app, None);
    let pipeline = pipeline_rows(app);
    let extra = overview_extra_rows(app);
    OBSERVATIONS.with_borrow_mut(|observations| {
        observations.clear();
        observations.extend(stalls.iter().map(|r| (r.name, r.mpki)));
        observations.extend(uarch.iter().map(|r| (r.name, observed(r.live))));
        observations.extend(
            pipeline
                .iter()
                .filter(|r| r.enabled)
                .map(|r| (r.name, r.live)),
        );
        observations.extend(extra.iter().filter(|r| r.enabled).map(|r| (r.name, r.live)));
        app.history.push_overview(observations);
    });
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
    prefix: &'static str,
    average_label: &'static str,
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
            prefix: "",
            average_label: "Session avg",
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
            prefix: "",
            average_label: "Session avg",
        }
    }
}

impl PipelineRow {
    fn metric(self, app: &App) -> RowMetric {
        RowMetric {
            name: self.name,
            unit: "%",
            live: self.live,
            avg: app.history.overview(self.name).and_then(RingBuffer::mean),
            base: None,
            color: Theme::CYAN,
            higher_is_better: false,
            note: Some(self.note),
            prefix: self.prefix,
            average_label: "Window avg",
        }
    }
}

fn render_metric_plot(frame: &mut Frame, area: Rect, app: &App, metric: &RowMetric, title: &str) {
    let empty = RingBuffer::new(1);
    let history = app.history.overview(metric.name).unwrap_or(&empty);
    let fmt =
        |v: Option<f64>| v.map_or_else(|| "N/A".into(), |v| format!("{}{v:.2}", metric.prefix));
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
        format!(" │ {} {}", metric.average_label, fmt(metric.avg)),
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
    let fmt = |v: Option<f64>| {
        v.map_or_else(
            || "N/A".into(),
            |v| format!("{}{v:.3} {}", metric.prefix, metric.unit),
        )
    };
    text_line(
        frame,
        take(&mut area, 1),
        Line::styled(format!(" {} — Esc: back", metric.name), Theme::bright()),
    );
    text_line(
        frame,
        take(&mut area, 1),
        Line::from(vec![
            Span::styled(
                format!(
                    " Live {} │ {} {} │ Baseline {} ",
                    fmt(metric.live),
                    metric.average_label,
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

pub(super) fn pipeline_value(arena: &bumpalo::Bump, row: PipelineRow) -> &str {
    match row.live {
        Some(value) => text!(arena, "{}{value:.1}%", row.prefix),
        None => "N/A",
    }
}

#[derive(Clone, Copy)]
struct ExtraRow {
    name: &'static str,
    unit: &'static str,
    live: Option<f64>,
    enabled: bool,
    prefix: &'static str,
    note: &'static str,
}

impl ExtraRow {
    fn metric(self, app: &App) -> RowMetric {
        RowMetric {
            name: self.name,
            unit: self.unit,
            live: self.live,
            avg: app.history.overview(self.name).and_then(RingBuffer::mean),
            base: None,
            color: Theme::CYAN,
            higher_is_better: false,
            note: Some(self.note),
            prefix: self.prefix,
            average_label: "Window avg",
        }
    }
}

fn overview_extra_rows(app: &App) -> [ExtraRow; 11] {
    let snap = &app.snapshot;
    let c = &snap.core_counters;
    let m = &snap.core_metrics;
    let pmu = !app.no_pmu && snap.pmu_unavailable_reason.is_none();
    let row = |name, unit, value, enabled, prefix, note| ExtraRow {
        name,
        unit,
        live: if enabled && pmu {
            observed(value)
        } else {
            None
        },
        enabled,
        prefix,
        note,
    };
    let count =
        |id, value| (c.has_counter(id) && checked_raw_count(value).is_ok()).then_some(value);
    let demand = count(CounterId::DcDemDram, c.dc_dem_dram);
    let hwpf = count(CounterId::DcHwpfDram, c.dc_hwpf_dram);
    let l2_hwpf = count(CounterId::L2PfDram, c.l2_pf_dram);
    let demand_pct = demand
        .zip(hwpf)
        .zip(l2_hwpf)
        .and_then(|((d, h), l2)| checked_ratio(d * 100.0, d + h + l2));
    let pf_enabled = app.has_pack(MetricPack::DcDemand)
        && app.has_pack(MetricPack::DcHwpf)
        && app.has_pack(MetricPack::L2Hwpf);
    [
        row(
            "Actual CPI",
            "cycles/inst",
            m.cpi_stack
                .actual_cpi_valid
                .then_some(m.cpi_stack.actual_cpi),
            !app.no_pmu,
            "",
            "Measured cycles per retired instruction.",
        ),
        row(
            "IPC",
            "inst/cycle",
            m.throughput.ipc_valid.then_some(m.throughput.ipc),
            !app.no_pmu,
            "",
            "Measured retired instructions per active cycle.",
        ),
        row(
            "Retiring",
            "%",
            m.retiring.valid.then_some(m.retiring.pct),
            !app.no_pmu,
            if m.retiring.exact { "" } else { "~" },
            "Macro-op retirement rate; estimated when the exact event is unavailable.",
        ),
        row(
            "Effective frequency",
            "GHz",
            snap.eff_ghz,
            !app.no_pmu,
            "",
            "Observed effective frequency.",
        ),
        row(
            "Sampled active",
            "%",
            snap.avg_c0_pct,
            !app.no_pmu,
            "",
            "Sampled-scope active percentage; not a physical core count.",
        ),
        row(
            "L2i Hit",
            "%",
            cache_hit_pct(
                c,
                CounterId::L1IcMiss,
                c.l1_ic_miss,
                CounterId::L2IcMiss,
                c.l2_ic_miss,
            ),
            app.has_pack(MetricPack::L1L2Ic),
            "",
            "Instruction fills served by L2 relative to L1i misses.",
        ),
        row(
            "L3 Hit",
            "%",
            snap.l3_hit_pct,
            !app.no_pmu,
            "",
            "Observed shared L3 hit rate.",
        ),
        row(
            "L2d Hit",
            "%",
            cache_hit_pct(
                c,
                CounterId::L1DcMiss,
                c.l1_dc_miss,
                CounterId::L2DcMiss,
                c.l2_dc_miss,
            ),
            app.has_pack(MetricPack::L1L2Dc),
            "",
            "Data fills served by L2 relative to L1d misses.",
        ),
        row(
            "L1d Hit",
            "%",
            cache_hit_pct(
                c,
                CounterId::L1DcAccess,
                c.l1_dc_access,
                CounterId::L1DcMiss,
                c.l1_dc_miss,
            ),
            app.has_pack(MetricPack::L1L2Dc),
            "",
            "Observed L1 data cache hit rate.",
        ),
        row(
            "DRAM Demand share",
            "%",
            demand_pct,
            pf_enabled,
            "",
            "Demand share of counted DRAM demand, L1 HWPF and L2 HWPF fill events; not stall cycles or bandwidth.",
        ),
        row(
            "DRAM HWPF share",
            "%",
            demand_pct.map(|v| 100.0 - v),
            pf_enabled,
            "",
            "L1 and L2 hardware-prefetch share of counted DRAM fill events; not prefetch accuracy.",
        ),
    ]
}

pub(super) fn render_pipeline_detail(frame: &mut Frame, area: Rect, app: &App, name: &str) -> bool {
    if let Some(row) = pipeline_rows(app)
        .into_iter()
        .find(|row| row.enabled && row.name == name)
    {
        render_detail(frame, area, app, row.metric(app));
        true
    } else {
        false
    }
}

fn selected_style(selected: bool, color: Color) -> Style {
    let style = Style::default().fg(color);
    if selected {
        style.bg(Theme::BG_ROW_HI).add_modifier(Modifier::BOLD)
    } else {
        style
    }
}

fn render_kpis(
    frame: &mut Frame,
    area: Rect,
    app: &App,
    extra: &[ExtraRow],
    pipeline: &[PipelineRow],
) {
    text_arena::with_text_arena(|arena| {
        let fmt = |row: ExtraRow, precision: usize| {
            row.live
                .map_or("N/A", |v| text!(arena, "{}{v:.precision$}", row.prefix))
        };
        let fe = pipeline[0];
        let be = pipeline[1];
        let spec = pipeline[3];
        let mut spans = vec![
            Span::styled(" CPI ", Theme::dim()),
            Span::styled(
                fmt(extra[0], 2),
                selected_style(app.overview_selected == Some(extra[0].name), Theme::CYAN),
            ),
            Span::styled("  IPC ", Theme::dim()),
            Span::styled(
                fmt(extra[1], 2),
                selected_style(app.overview_selected == Some(extra[1].name), Theme::FG),
            ),
            Span::styled("  Ret ", Theme::dim()),
            Span::styled(
                text!(
                    arena,
                    "{}{}",
                    fmt(extra[2], 1),
                    if extra[2].live.is_some() { "%" } else { "" }
                ),
                selected_style(app.overview_selected == Some(extra[2].name), Theme::GREEN),
            ),
            Span::styled(
                text!(arena, "  {} GHz", fmt(extra[3], 2)),
                Theme::fg_style(),
            ),
            Span::styled(
                text!(
                    arena,
                    "  Active {}{}",
                    fmt(extra[4], 0),
                    if extra[4].live.is_some() { "%" } else { "" }
                ),
                Theme::dim(),
            ),
        ];
        if area.width >= 85 {
            spans.extend([
                Span::styled(
                    text!(arena, "   FE {}", pipeline_value(arena, fe)),
                    Theme::yellow(),
                ),
                Span::styled(
                    text!(arena, "  BE partial {}", pipeline_value(arena, be)),
                    Style::default().fg(Theme::RED),
                ),
                Span::styled(
                    text!(arena, "  SPEC ops {}", pipeline_value(arena, spec)),
                    Style::default().fg(Theme::MAGENTA),
                ),
            ]);
        }
        text_line(frame, area, Line::from(spans));
    });
}

/// Paint an independent percentage track. The backend can carry both a solid
/// lower bound and a hatched additional range up to the observed union upper bound.
fn rate_track(
    frame: &mut Frame,
    area: Rect,
    lower: Option<f64>,
    upper: Option<f64>,
    color: Color,
    reverse: bool,
) {
    if area.is_empty() {
        return;
    }
    let count = usize::from(area.width);
    let filled = |value: f64| (value.clamp(0.0, 100.0) * count as f64 / 100.0).round() as usize;
    let lo = lower.map(filled).unwrap_or(0);
    let hi = upper.map(filled).unwrap_or(lo).max(lo);
    let buf = frame.buffer_mut();
    for x in 0..count {
        let from_edge = if reverse { count - x - 1 } else { x };
        let cell = &mut buf[(area.x + x as u16, area.y)];
        if from_edge < lo {
            cell.set_char(' ')
                .set_style(Style::default().fg(Theme::BG).bg(color));
        } else if from_edge < hi {
            cell.set_char('▒')
                .set_style(Style::default().fg(color).bg(STALL_TRACK_BG));
        } else {
            cell.set_char(if lower.is_none() && upper.is_none() {
                ' '
            } else {
                '·'
            })
            .set_style(Style::default().fg(Theme::FG_DIM).bg(STALL_TRACK_BG));
        }
    }
}

fn render_measured(frame: &mut Frame, mut area: Rect, app: &App, p: &[PipelineRow]) {
    text_arena::with_text_arena(|arena| {
        let title = if area.width >= 95 {
            " MEASURED STALLS │ overlapping cycles; BE partial observed AE/AF union │ 0..100%"
        } else {
            " MEASURED STALLS │ BE partial; independent cycles"
        };
        text_line(
            frame,
            take(&mut area, 1),
            Line::styled(title, Theme::bright()),
        );
        let mut labels = vec![
            Span::styled(
                text!(arena, " FE empty {}", pipeline_value(arena, p[0])),
                selected_style(app.overview_selected == Some(p[0].name), Theme::YELLOW),
            ),
            Span::styled("   │   ", Theme::dim()),
            Span::styled(
                text!(arena, "BE lo {} ", pipeline_value(arena, p[1])),
                selected_style(app.overview_selected == Some(p[1].name), Theme::RED),
            ),
            Span::styled(
                text!(arena, "BE hi {}", pipeline_value(arena, p[2])),
                selected_style(app.overview_selected == Some(p[2].name), Theme::RED),
            ),
        ];
        if !p[0].enabled && area.width >= 75 {
            labels.push(Span::styled("   m: enable PipelineStalls", Theme::dim()));
        }
        text_line(frame, take(&mut area, 1), Line::from(labels));
        let bar = take(&mut area, 1);
        let half = bar.width.saturating_sub(1) / 2;
        rate_track(
            frame,
            Rect::new(bar.x, bar.y, half, bar.height),
            p[0].live,
            None,
            Theme::YELLOW,
            false,
        );
        rate_track(
            frame,
            Rect::new(
                bar.x + half + 1,
                bar.y,
                bar.width.saturating_sub(half + 1),
                bar.height,
            ),
            p[1].live,
            p[2].live,
            Theme::RED,
            true,
        );
        let spec = take(&mut area, 1);
        let label_width = spec.width.min(20);
        text_line(
            frame,
            Rect::new(spec.x, spec.y, label_width, spec.height),
            Line::styled(
                text!(arena, " SPEC ops {}", pipeline_value(arena, p[3])),
                selected_style(app.overview_selected == Some(p[3].name), Theme::MAGENTA),
            ),
        );
        rate_track(
            frame,
            Rect::new(
                spec.x + label_width,
                spec.y,
                spec.width - label_width,
                spec.height,
            ),
            p[3].live,
            None,
            Theme::MAGENTA,
            true,
        );
    });
}

/// Label and colored halves use the same observed ratio; unavailable ratios
/// retain a blank track and explicit N/A instead of looking like zero.
fn render_ratio(
    frame: &mut Frame,
    mut area: Rect,
    labels: (&str, &str),
    value: Option<f64>,
    colors: (Color, Color),
    mpki: Option<(Option<f64>, Option<f64>)>,
) {
    text_arena::with_text_arena(|arena| {
        let left = value.map_or("N/A", |v| text!(arena, "{v:.0}%"));
        let right = value.map_or("N/A", |v| text!(arena, "{:.0}%", 100.0 - v));
        let mpki = mpki.filter(|_| area.width >= 48);
        let left = mpki
            .and_then(|m| m.0)
            .map_or(left, |m| text!(arena, "{left} ({m:.1}/k)"));
        let right = mpki
            .and_then(|m| m.1)
            .map_or(right, |m| text!(arena, "{right} ({m:.1}/k)"));
        text_line(
            frame,
            take(&mut area, 1),
            Line::from(vec![
                Span::styled(
                    text!(arena, " {} {left}", labels.0),
                    Style::default().fg(colors.0),
                ),
                Span::styled("  /  ", Theme::dim()),
                Span::styled(
                    text!(arena, "{} {right}", labels.1),
                    Style::default().fg(if colors.1 == Theme::BG_ROW_HI {
                        Theme::FG
                    } else {
                        colors.1
                    }),
                ),
            ]),
        );
        let bar = take(&mut area, 1);
        if bar.is_empty() {
            return;
        }
        let split = value.map(|v| (v / 100.0 * f64::from(bar.width)).round() as u16);
        let buf = frame.buffer_mut();
        for x in 0..bar.width {
            let style = split.map_or(Style::default().fg(Theme::FG_DIM).bg(STALL_TRACK_BG), |n| {
                Style::default().bg(if x < n { colors.0 } else { colors.1 })
            });
            buf[(bar.x + x, bar.y)]
                .set_char(if split.is_some() { ' ' } else { '·' })
                .set_style(style);
        }
    });
}

fn render_resources(frame: &mut Frame, mut area: Rect, app: &App, p: &[PipelineRow]) {
    if area.is_empty() {
        return;
    }
    text_line(
        frame,
        take(&mut area, 1),
        Line::styled(
            if area.width >= 80 {
                " BACKEND RESOURCE PRESSURE │ % dispatch-stall cycles, independent/overlap; ROB N/A"
            } else {
                " BACKEND RESOURCE PRESSURE │ ROB N/A"
            },
            Theme::bright(),
        ),
    );
    if !p.iter().any(|r| r.enabled) {
        text_line(
            frame,
            take(&mut area, 1),
            Line::styled(
                " m: enable Backend 6Q for per-resource stall histories",
                Theme::dim(),
            ),
        );
        return;
    }
    let columns = if area.width >= 62 { 2 } else { 1 };
    let visible = usize::from(area.height) * columns;
    // Mirror load/store queues against ALU/FP resources; INT misc replaces
    // the prototype's unsupported ROB occupancy.
    let ordered = [3, 1, 4, 2, 0, 5];
    let selected = ordered
        .iter()
        .position(|&i| app.overview_selected == Some(p[i].name));
    let start = selected.map_or(0, |i| {
        (i + 1).saturating_sub(visible).div_ceil(columns) * columns
    });
    text_arena::with_text_arena(|arena| {
        for (i, &source) in ordered.iter().skip(start).take(visible).enumerate() {
            let row = &p[source];
            let w = area.width / columns as u16;
            let x = area.x + (i % columns) as u16 * w;
            let y = area.y + (i / columns) as u16;
            let color = match row.live {
                Some(v) if v >= 40.0 => Theme::RED,
                Some(v) if v >= 20.0 => Theme::YELLOW,
                _ => Theme::CYAN,
            };
            let value = pipeline_value(arena, *row);
            let track = Rect::new(x, y, w.saturating_sub(1), 1);
            if track.is_empty() {
                continue;
            }
            rate_track(frame, track, row.live, None, color, false);
            let selected = app.overview_selected == Some(row.name);
            let buf = frame.buffer_mut();
            // The gauge fill runs underneath both labels, with contrast based
            // on each cell's background. Keep the two labels from colliding.
            let value_width = value.chars().count().min(usize::from(track.width));
            let value_start = usize::from(track.width).saturating_sub(value_width + 1);
            let label = text!(arena, "{}{}", if selected { "› " } else { "  " }, row.short);
            for (offset, ch) in label
                .chars()
                .take(value_start.saturating_sub(1))
                .enumerate()
                .chain(
                    value
                        .chars()
                        .take(value_width)
                        .enumerate()
                        .map(|(i, ch)| (value_start + i, ch)),
                )
            {
                let cell = &mut buf[(x + offset as u16, y)];
                let fg = if cell.bg == color {
                    Theme::BG
                } else {
                    Theme::FG_BRIGHT
                };
                cell.set_char(ch)
                    .set_style(Style::default().fg(fg).add_modifier(Modifier::BOLD));
            }
        }
    });
}

pub fn render(frame: &mut Frame, mut area: Rect, app: &App) {
    if area.is_empty() {
        return;
    }

    let pipeline = pipeline_rows(app);
    let extra = overview_extra_rows(app);
    let base_rates = active_baseline_rates(app);
    let stall_rows = build_stall_rows(app, base_rates.as_ref());
    let uarch_rows = build_uarch_rows(app, base_rates.as_ref());

    if let Some(name) = app.overview_detail {
        if render_pipeline_detail(frame, area, app, name) {
            return;
        }
        let metric = stall_rows
            .iter()
            .find(|r| r.name == name)
            .map(RowMetric::from)
            .or_else(|| {
                uarch_rows
                    .iter()
                    .find(|r| r.name == name)
                    .map(RowMetric::from)
            })
            .or_else(|| {
                extra
                    .iter()
                    .find(|r| r.enabled && r.name == name)
                    .map(|r| r.metric(app))
            });
        if let Some(metric) = metric {
            render_detail(frame, area, app, metric);
            return;
        }
    }
    // A selected metric remains reachable even when its visual panel is cropped.
    let selected = app.overview_selected.and_then(|name| {
        stall_rows
            .iter()
            .find(|r| r.name == name)
            .map(RowMetric::from)
            .or_else(|| {
                pipeline
                    .iter()
                    .find(|r| r.enabled && r.name == name)
                    .map(|r| r.metric(app))
            })
            .or_else(|| {
                uarch_rows
                    .iter()
                    .find(|r| r.name == name)
                    .map(RowMetric::from)
            })
            .or_else(|| {
                extra
                    .iter()
                    .find(|r| r.enabled && r.name == name)
                    .map(|r| r.metric(app))
            })
    });
    let selected_height = u16::from(selected.is_some());
    let total_height = area.height;
    let has_tiers = stall_rows
        .iter()
        .any(|r| stack_order(r).is_some() && r.cpi.is_some());
    let two_row_bar = has_tiers && area.height >= 23;
    let pressure_height = if app.no_pmu {
        3
    } else if has_tiers {
        4 + u16::from(two_row_bar)
    } else {
        2
    };
    let resource_height = if pipeline[PIPELINE_SUMMARY_LEN..].iter().any(|r| r.enabled) {
        if area.width >= 62 {
            4
        } else {
            7
        }
    } else {
        2
    };
    let pair_height = if area.width >= 62 { 2 } else { 4 };
    let verdict_height = if app.snapshot.advisor.evidence_gate_passed {
        2
    } else {
        1
    };
    let footer_height = u16::from(total_height >= 24);
    let divider_height = u16::from(total_height >= 23);
    let table_reserve = if total_height >= 24 { 4 } else { 0 };
    let available_graph = total_height.saturating_sub(
        1 + 4
            + pressure_height
            + pair_height
            + resource_height
            + verdict_height
            + selected_height
            + footer_height
            + divider_height,
    );
    let graph_height = available_graph
        .saturating_sub(table_reserve)
        .clamp(3, 7)
        .min(available_graph);
    render_kpis(frame, take(&mut area, 1), app, &extra, &pipeline);
    if graph_height >= 2 {
        render_graphs(
            frame,
            take(&mut area, graph_height),
            app,
            &pipeline,
            base_rates.as_ref(),
        );
    }
    if total_height >= 23 {
        render_h_rule(frame, take(&mut area, 1));
    }
    let keep = selected_height + verdict_height + footer_height;
    let measured_h = area.height.saturating_sub(keep).min(4);
    render_measured(frame, take(&mut area, measured_h), app, &pipeline);

    let pheight = area.height.saturating_sub(keep).min(pressure_height);
    render_cpi_stack(
        frame,
        take(&mut area, pheight),
        app,
        &stall_rows,
        &uarch_rows,
        StackTracks {
            decode: false,
            two_row_bar,
            summary_strip: has_tiers,
            lower_divider: false,
        },
    );
    let pairs = area.height.saturating_sub(keep).min(pair_height);
    let mut pair_area = take(&mut area, pairs);
    let op = uarch_rows
        .iter()
        .find(|r| r.name == "Op-Cache Hit %")
        .and_then(|r| r.live);
    let counters = &app.snapshot.core_counters;
    let dram_mpki = extra[9].live.map(|_| {
        (
            mpki_of(counters, CounterId::DcDemDram, counters.dc_dem_dram),
            mpki_of(counters, CounterId::DcHwpfDram, counters.dc_hwpf_dram)
                .zip(mpki_of(counters, CounterId::L2PfDram, counters.l2_pf_dram))
                .map(|(a, b)| a + b),
        )
    });
    if pair_area.width >= 62 {
        let (left, right) = split_two_graphs(frame, pair_area);
        render_ratio(
            frame,
            left,
            ("OpCache", "Legacy"),
            op,
            (Theme::CYAN, Theme::BG_ROW_HI),
            None,
        );
        render_ratio(
            frame,
            right,
            ("DRAM Demand", "HWPF"),
            extra[9].live,
            (Theme::RED, Theme::BLUE),
            dram_mpki,
        );
    } else {
        render_ratio(
            frame,
            take(&mut pair_area, 2),
            ("OpCache", "Legacy"),
            op,
            (Theme::CYAN, Theme::BG_ROW_HI),
            None,
        );
        render_ratio(
            frame,
            take(&mut pair_area, 2),
            ("DRAM Demand", "HWPF"),
            extra[9].live,
            (Theme::RED, Theme::BLUE),
            dram_mpki,
        );
    }

    let rh = area.height.saturating_sub(keep).min(resource_height);
    render_resources(
        frame,
        take(&mut area, rh),
        app,
        &pipeline[PIPELINE_SUMMARY_LEN..],
    );

    // The full legacy MPKI/latency/average/baseline table remains available in
    // the space after the prototype panels, and each metric is selectable.
    let table_height = area.height.saturating_sub(keep);
    if table_height > 0 {
        render_tables(
            frame,
            take(&mut area, table_height),
            app,
            &stall_rows,
            &uarch_rows,
        );
    }
    if let Some(metric) = selected {
        text_arena::with_text_arena(|arena| {
            let value = metric.live.map_or("N/A", |v| {
                text!(arena, "{}{v:.2} {}", metric.prefix, metric.unit)
            });
            text_line(
                frame,
                take(&mut area, 1),
                Line::styled(
                    text!(
                        arena,
                        " › {}  {}  │ ↑↓ select · Enter history",
                        metric.name,
                        value
                    ),
                    Theme::bright().bg(Theme::BG_ROW_HI),
                ),
            );
        });
    }
    let advisor = &app.snapshot.advisor;
    text_arena::with_text_arena(|arena| {
        if advisor.evidence_gate_passed && area.height >= 2 {
            text_line(
                frame,
                take(&mut area, 1),
                Line::styled(
                    text!(arena, " Verdict: {}", advisor.verdict_label),
                    Theme::bright(),
                ),
            );
            if area.height > 0 {
                text_line(
                    frame,
                    take(&mut area, 1),
                    Line::styled(text!(arena, " Proof: {}", advisor.proof), Theme::dim()),
                );
            }
        } else {
            text_line(
                frame,
                take(&mut area, 1),
                Line::styled(
                    " Verdict: awaiting sufficient measured evidence",
                    Theme::dim(),
                ),
            );
        }
    });
    if area.height > 0 {
        render_footer(frame, take(&mut area, 1), app);
    }
}

fn render_graphs(
    frame: &mut Frame,
    area: Rect,
    app: &App,
    pipeline: &[PipelineRow],
    base: Option<&DerivedBaselineRates>,
) {
    let (left, right) = split_two_graphs(frame, area);
    let pmu = !app.no_pmu && app.snapshot.pmu_unavailable_reason.is_none();
    let snap = &app.snapshot;
    let tp = &snap.core_metrics.throughput;
    let cum = snap.cumulative_rates.as_ref();

    // Left Graph: IPC + Retiring % + avg + Inst/s + Cyc/s
    let ipc_val = observed((pmu && tp.ipc_valid).then_some(tp.ipc));
    let ipc_color = if ipc_val.is_some() {
        Theme::GREEN
    } else {
        Theme::FG_DIM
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

    text_arena::with_text_arena(|arena| {
        let history = |row: PipelineRow| {
            if row.enabled {
                app.history.overview(row.name)
            } else {
                None
            }
        };
        let fe = pipeline[0];
        let be = pipeline[1];
        render_cycle_pair(
            frame,
            right,
            history(fe),
            history(be),
            vec![
                Span::styled(
                    text!(arena, "FE {}", pipeline_value(arena, fe)),
                    Theme::yellow(),
                ),
                Span::styled("  ", Theme::dim()),
                Span::styled(
                    text!(arena, "BE lo {}", pipeline_value(arena, be)),
                    Style::default().fg(Theme::RED),
                ),
            ],
        );
    });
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

/// Keep the modeled stack tiers in a fixed semantic order across opposing groups.
/// Fetch (outer -> inner): `L3+`, `L2`; Data (inner -> outer): `L2`, `L3`, `DRAM`;
/// Control rail: `iTLB`, `dTLB`, `BR`.
fn stack_order(row: &StallRow) -> Option<usize> {
    match (row.group, row.short) {
        (StallGroup::Fetch, "L3+") => Some(0),
        (StallGroup::Fetch, "L2") => Some(1),
        (StallGroup::Data, "L2") => Some(2),
        (StallGroup::Data, "L3") => Some(3),
        (StallGroup::Data, "DRAM") => Some(4),
        (StallGroup::Translation, "iTLB") => Some(5),
        (StallGroup::Translation, "dTLB") => Some(6),
        (StallGroup::Branch, "BR") => Some(7),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct BarCell {
    ch: char,
    fg: Color,
    bg: Color,
    bold: bool,
}

impl BarCell {
    const fn new(ch: char, fg: Color, bg: Color, bold: bool) -> Self {
        Self { ch, fg, bg, bold }
    }
}

fn cells_to_spans(cells: &[BarCell]) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut i = 0;
    while i < cells.len() {
        let first = cells[i];
        let mut text = String::new();
        while i < cells.len()
            && cells[i].fg == first.fg
            && cells[i].bg == first.bg
            && cells[i].bold == first.bold
        {
            text.push(cells[i].ch);
            i += 1;
        }
        let mut style = Style::default().fg(first.fg).bg(first.bg);
        if first.bold {
            style = style.add_modifier(Modifier::BOLD);
        }
        spans.push(Span::styled(text, style));
    }
    spans
}

fn paint_centered_label(
    cells: &mut [BarCell],
    start: usize,
    width: usize,
    label: &str,
    fg: Color,
    bg: Color,
    bold: bool,
) {
    let chars: Vec<char> = label.chars().collect();
    if chars.is_empty() || chars.len() > width || start + width > cells.len() {
        return;
    }
    let offset = start + (width - chars.len()) / 2;
    for (idx, ch) in chars.into_iter().enumerate() {
        cells[offset + idx] = BarCell::new(ch, fg, bg, bold);
    }
}

fn cache_hit_pct(
    c: &CoreCounters,
    access_id: CounterId,
    access: f64,
    miss_id: CounterId,
    miss: f64,
) -> Option<f64> {
    let total = counter_obs(c, access_id, access)?;
    let misses = counter_obs(c, miss_id, miss)?;
    let miss_pct = checked_ratio(misses * 100.0, total)?;
    Some((100.0 - miss_pct).clamp(0.0, 100.0))
}

fn resolve_tui_gear(app: &App, demand: f64) -> (f64, bool) {
    let ceiling = if let Some(locked) = app.stall_gear_lock.ceiling() {
        locked
    } else if app.snapshot.stall_dynamics.valid {
        app.snapshot.stall_dynamics.gear_ceiling_tui
    } else if demand <= 0.85 {
        1.0
    } else if demand <= 2.35 {
        2.5
    } else {
        4.0
    };
    let clipped = demand > ceiling;
    (ceiling, clipped)
}

fn gear_color(ceiling: f64, clipped: bool) -> Color {
    if clipped {
        GEAR_CLIP
    } else if ceiling <= 1.0 {
        GEAR_FAST
    } else if ceiling <= 2.5 {
        GEAR_MID
    } else {
        GEAR_HEAVY
    }
}

fn spans_width(spans: &[Span<'_>]) -> usize {
    spans.iter().map(|s| s.content.chars().count()).sum()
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

fn l3_hit_bar_line(bar_w: usize, hit_pct: Option<f64>) -> Line<'static> {
    if let Some(hit) = hit_pct {
        let hit = hit.clamp(0.0, 100.0);
        let miss = (100.0 - hit).clamp(0.0, 100.0);
        let hit_w = ((hit / 100.0) * bar_w as f64).round() as usize;
        let miss_w = bar_w.saturating_sub(hit_w);
        let miss_color = if miss >= 20.0 {
            Theme::RED
        } else {
            Theme::YELLOW
        };
        let hit_lbl = if hit_w >= 14 {
            format!("L3 Hit {hit:.1}%")
        } else if hit_w >= 8 {
            format!("L3 {hit:.0}%")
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
        return Line::from(vec![
            Span::styled(format!(" L3 Hit  {hit:>5.1}% "), Theme::dim()),
            bar_segment(hit_w, &hit_lbl, Theme::GREEN, Theme::BG),
            bar_segment(miss_w, &miss_lbl, miss_color, Theme::BG),
            Span::styled(format!("  Hit {hit:.1}% │ Miss {miss:.1}%"), Theme::dim()),
        ]);
    }
    Line::from(vec![
        Span::styled(" L3 Hit     N/A ", Theme::dim()),
        Span::styled(" Press 'm' to enable CPI stall packs", Theme::dim()),
    ])
}

#[derive(Clone, Copy)]
struct StackTracks {
    decode: bool,
    two_row_bar: bool,
    summary_strip: bool,
    lower_divider: bool,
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
    let actual = observed(
        (pmu && app.snapshot.pmu_unavailable_reason.is_none() && stack.actual_cpi_valid)
            .then_some(stack.actual_cpi),
    );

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

    let ordered: Vec<&StallRow> = stall_rows
        .iter()
        .filter(|r| stack_order(r).is_some() && r.cpi.is_some())
        .collect();
    let tier_cpi = |group: StallGroup, short: &str| -> Option<f64> {
        ordered
            .iter()
            .find(|r| r.group == group && r.short == short)
            .and_then(|r| r.cpi)
    };
    let f_l3p = tier_cpi(StallGroup::Fetch, "L3+");
    let f_l2 = tier_cpi(StallGroup::Fetch, "L2");
    let d_l2 = tier_cpi(StallGroup::Data, "L2");
    let d_l3 = tier_cpi(StallGroup::Data, "L3");
    let d_dr = tier_cpi(StallGroup::Data, "DRAM");
    let t_itlb = tier_cpi(StallGroup::Translation, "iTLB");
    let t_dtlb = tier_cpi(StallGroup::Translation, "dTLB");
    let c_br = tier_cpi(StallGroup::Branch, "BR");

    let fetch_cpi = f_l3p.unwrap_or(0.0) + f_l2.unwrap_or(0.0);
    let data_cpi = d_l2.unwrap_or(0.0) + d_l3.unwrap_or(0.0) + d_dr.unwrap_or(0.0);
    let tlb_cpi = t_itlb.unwrap_or(0.0) + t_dtlb.unwrap_or(0.0);
    let branch_cpi = c_br.unwrap_or(0.0);

    let has_any_tier = !ordered.is_empty();
    let modeled = has_any_tier.then_some(branch_cpi + tlb_cpi + fetch_cpi + data_cpi);
    let total_mod = modeled.unwrap_or(0.0);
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

    let demand = (fetch_cpi + data_cpi).max(tlb_cpi + branch_cpi);
    let (gear_ceiling, clipped) = resolve_tui_gear(app, demand);
    let effective_span = gear_ceiling.max(demand).max(0.01);
    let g_color = gear_color(gear_ceiling, clipped);
    let gear_tag = match (clipped, app.stall_gear_lock != StallGearLock::Auto) {
        (true, _) => format!("[{gear_ceiling:.1}c!]"),
        (false, true) => format!("[{gear_ceiling:.1}c L]"),
        (false, false) => format!("[{gear_ceiling:.1}c]"),
    };

    let groups = [
        ("BR", branch_cpi, STALL_BR),
        ("TLB", tlb_cpi, STALL_DTLB),
        ("FETCH", fetch_cpi, STALL_L2I_MISS),
        ("DATA", data_cpi, STALL_DRAM),
    ];

    // Row 1: Header Summary + Gear Badge + Actual/Exc + Bound + Served-By Legend
    let mut left_hdr = vec![Span::styled(" MISS PRESSURE · Stalls ", Theme::bright())];
    let modeled_str = modeled.map_or_else(|| "N/A".into(), |v| format!("~{v:.2}c"));
    left_hdr.push(Span::styled(modeled_str, Theme::bright()));
    if has_any_tier {
        left_hdr.push(Span::raw(" "));
        left_hdr.push(Span::styled(
            gear_tag,
            Style::default().fg(g_color).add_modifier(Modifier::BOLD),
        ));
    }
    left_hdr.push(Span::styled(" │ Actual ", Theme::dim()));
    let actual_str = actual.map_or_else(|| "N/A".into(), |v| format!("{v:.2}c"));
    left_hdr.push(Span::styled(actual_str, Theme::fg_style()));
    let hidden_str = match (hidden_pct, hidden_lower_bound) {
        (Some(p), true) => format!("Exc ≥{p:.0}%"),
        (Some(p), false) => format!("Exc ~{p:.0}%"),
        (None, _) => "Exc N/A".into(),
    };
    left_hdr.push(Span::styled(format!(" ({hidden_str})"), Theme::cyan()));
    left_hdr.push(Span::styled(" │ Bound: ", Theme::dim()));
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

    let build_legend = |compact: bool| -> Vec<Span<'static>> {
        if !has_any_tier {
            return Vec::new();
        }
        let mut leg = Vec::new();
        if f_l3p.is_some() || f_l2.is_some() {
            leg.push(Span::styled(
                if compact { "F→" } else { "Fetch→ " },
                Theme::muted(),
            ));
            if f_l3p.is_some() {
                leg.push(Span::styled("█", Style::default().fg(STALL_L2I_MISS)));
                leg.push(Span::styled("L3+", Theme::dim()));
            }
            if f_l2.is_some() {
                if f_l3p.is_some() {
                    leg.push(Span::raw(" "));
                }
                leg.push(Span::styled("▄", Style::default().fg(STALL_L2I)));
                leg.push(Span::styled("L2", Theme::dim()));
            }
        }
        if d_l2.is_some() || d_l3.is_some() || d_dr.is_some() {
            if !leg.is_empty() {
                leg.push(Span::raw("  "));
            }
            leg.push(Span::styled(
                if compact { "D←" } else { "Data← " },
                Theme::muted(),
            ));
            let mut first = true;
            for (present, glyph, lbl, col) in [
                (d_l2.is_some(), "▄", "L2", STALL_L2D),
                (d_l3.is_some(), "█", "L3", STALL_LLC),
                (
                    d_dr.is_some(),
                    "█",
                    if compact { "DR" } else { "DRAM" },
                    STALL_DRAM,
                ),
            ] {
                if present {
                    if !first {
                        leg.push(Span::raw(" "));
                    }
                    leg.push(Span::styled(glyph, Style::default().fg(col)));
                    leg.push(Span::styled(lbl, Theme::dim()));
                    first = false;
                }
            }
        }
        if !compact && (t_itlb.is_some() || t_dtlb.is_some() || c_br.is_some()) {
            if !leg.is_empty() {
                leg.push(Span::raw("  "));
            }
            leg.push(Span::styled("Ctrl: ", Theme::muted()));
            let mut first = true;
            for (present, lbl, col) in [
                (t_itlb.is_some(), "iTLB", STALL_ITLB),
                (t_dtlb.is_some(), "dTLB", STALL_DTLB),
                (c_br.is_some(), "BR", STALL_BR),
            ] {
                if present {
                    if !first {
                        leg.push(Span::raw(" "));
                    }
                    leg.push(Span::styled("▀", Style::default().fg(col)));
                    leg.push(Span::styled(lbl, Theme::dim()));
                    first = false;
                }
            }
        }
        leg
    };

    let total_w = usize::from(area.width);
    let lw = spans_width(&left_hdr);
    let full_leg = build_legend(false);
    let compact_leg = build_legend(true);
    let chosen_leg = if !full_leg.is_empty() && lw + spans_width(&full_leg) + 3 <= total_w {
        Some(full_leg)
    } else if !compact_leg.is_empty() && lw + spans_width(&compact_leg) + 3 <= total_w {
        Some(compact_leg)
    } else {
        None
    };
    if let Some(leg) = chosen_leg {
        let rw = spans_width(&leg);
        left_hdr.push(Span::raw(" ".repeat(total_w - lw - rw - 1)));
        left_hdr.extend(leg);
    }
    text_line(frame, take(&mut area, 1), Line::from(left_hdr));

    let prefix_w = 17usize; // " FETCH →   0.71c "
    let suffix_w = 19usize; // "  0.27c ← DATA     "
    let bar_w = total_w
        .saturating_sub(prefix_w + suffix_w)
        .max(8)
        .min(total_w.saturating_sub(prefix_w));
    let to_cells = |v: f64| -> usize {
        if effective_span > 0.0 && bar_w > 0 && v.is_finite() && v > 0.0 {
            ((v / effective_span) * bar_w as f64)
                .round()
                .clamp(0.0, bar_w as f64) as usize
        } else {
            0
        }
    };

    if !has_any_tier {
        // Free-Base fallback: show L3 Hit% vs Miss% bar when no stall packs are active.
        text_line(
            frame,
            take(&mut area, 1),
            l3_hit_bar_line(
                bar_w,
                observed(
                    app.snapshot
                        .l3_hit_pct
                        .filter(|_| app.snapshot.pmu_unavailable_reason.is_none()),
                ),
            ),
        );
    } else {
        // Allocate non-overlapping opposing widths on the shared absolute-CPI span.
        let mut w_fetch = to_cells(fetch_cpi);
        let mut w_data = to_cells(data_cpi);
        if w_fetch + w_data > bar_w {
            let sum = (fetch_cpi + data_cpi).max(1e-9);
            w_fetch = ((fetch_cpi / sum) * bar_w as f64).round() as usize;
            w_fetch = w_fetch.min(bar_w);
            w_data = bar_w.saturating_sub(w_fetch);
        }
        let w_f_deep = if f_l3p.is_some_and(|v| v > 0.0) {
            to_cells(f_l3p.unwrap_or(0.0)).min(w_fetch)
        } else {
            0
        };
        let w_f_l2 = w_fetch.saturating_sub(w_f_deep);

        let w_d_dr = if d_dr.is_some_and(|v| v > 0.0) {
            to_cells(d_dr.unwrap_or(0.0)).min(w_data)
        } else {
            0
        };
        let w_d_l3 = if d_l3.is_some_and(|v| v > 0.0) {
            to_cells(d_l3.unwrap_or(0.0)).min(w_data.saturating_sub(w_d_dr))
        } else {
            0
        };
        let w_d_l2 = w_data.saturating_sub(w_d_dr + w_d_l3);

        let pct_of = |v: f64| -> u32 {
            if total_mod > 0.0 {
                ((v / total_mod) * 100.0).round() as u32
            } else {
                0
            }
        };

        let mut top_cells = vec![BarCell::new(' ', STALL_TICK, STALL_TRACK_BG, false); bar_w];
        let mut bot_cells = vec![BarCell::new(' ', STALL_TICK, STALL_TRACK_BG, false); bar_w];

        // Subtle absolute-CPI ruler notches in empty dark headroom (0.25c / 0.5c / 1.0c).
        let step = if gear_ceiling <= 1.0 {
            0.25
        } else if gear_ceiling <= 2.5 {
            0.5
        } else {
            1.0
        };
        let mut tick_v = step;
        while tick_v < gear_ceiling - 0.001 {
            let x = ((tick_v / effective_span) * bar_w as f64).round() as usize;
            if x > 0 && x + 1 < bar_w {
                let tick_cell = BarCell::new('┆', STALL_TICK, STALL_TRACK_BG, false);
                top_cells[x] = tick_cell;
                bot_cells[x] = tick_cell;
            }
            tick_v += step;
        }

        // Center headroom hint when comfortable dark gap separates FETCH and DATA.
        let gap_start = w_fetch;
        let gap_end = bar_w.saturating_sub(w_data);
        let gap_w = gap_end.saturating_sub(gap_start);
        if !clipped && gap_w * 4 >= bar_w && gap_w >= 16 {
            let free_cpi = (gear_ceiling - (fetch_cpi + data_cpi)).max(0.0);
            let hint = format!("◄ {free_cpi:.2}c headroom ►");
            if hint.chars().count() + 2 <= gap_w {
                paint_centered_label(
                    &mut top_cells,
                    gap_start,
                    gap_w,
                    &hint,
                    Color::Rgb(92, 104, 124),
                    STALL_TRACK_BG,
                    false,
                );
            }
        }

        // Left-anchored FETCH: full-height Gold L3+ on outer left wall.
        for x in 0..w_f_deep {
            let solid = BarCell::new(' ', Theme::BG, STALL_L2I_MISS, true);
            top_cells[x] = solid;
            bot_cells[x] = solid;
        }
        if w_f_deep > 0 {
            let p = pct_of(f_l3p.unwrap_or(0.0));
            let full = format!("L3+ {p}%");
            let short = format!("{p}%");
            let lbl = if w_f_deep >= full.len() {
                full.as_str()
            } else if w_f_deep >= short.len() {
                short.as_str()
            } else {
                ""
            };
            paint_centered_label(
                &mut top_cells,
                0,
                w_f_deep,
                lbl,
                Theme::BG,
                STALL_L2I_MISS,
                true,
            );
        }

        // Left-anchored FETCH inner L2 spill: step-down hatched in 2-row mode, ▄ half-block in 1-row,
        // prioritizing inline percentages whenever the segment fits them.
        for x in w_f_deep..w_fetch {
            if tracks.two_row_bar {
                bot_cells[x] = BarCell::new('▒', STALL_L2I, STALL_L2I_HATCH_BG, false);
            } else {
                top_cells[x] = BarCell::new('▄', STALL_L2I, STALL_TRACK_BG, false);
            }
        }
        if w_f_l2 > 0 {
            let p = pct_of(f_l2.unwrap_or(0.0));
            let full = format!("L2 {p}%");
            let short = format!("{p}%");
            let lbl = if w_f_l2 >= full.len() {
                full.as_str()
            } else if w_f_l2 >= short.len() {
                short.as_str()
            } else if tracks.two_row_bar && w_f_l2 >= 2 {
                "L2"
            } else {
                ""
            };
            let target_row = if tracks.two_row_bar {
                &mut bot_cells
            } else {
                &mut top_cells
            };
            paint_centered_label(
                target_row,
                w_f_deep,
                w_f_l2,
                lbl,
                Theme::BG,
                STALL_L2I,
                true,
            );
        }

        // Right-anchored DATA: outer right wall DRAM (Rose), then L3 (Orange), then inner L2 (Peach).
        let dr_start = bar_w.saturating_sub(w_d_dr);
        for x in dr_start..bar_w {
            let solid = BarCell::new(' ', Theme::BG, STALL_DRAM, true);
            top_cells[x] = solid;
            bot_cells[x] = solid;
        }
        if w_d_dr > 0 {
            let p = pct_of(d_dr.unwrap_or(0.0));
            let full = format!("DR {p}%");
            let short = format!("{p}%");
            let lbl = if w_d_dr >= full.len() {
                full.as_str()
            } else if w_d_dr >= short.len() {
                short.as_str()
            } else {
                ""
            };
            paint_centered_label(
                &mut top_cells,
                dr_start,
                w_d_dr,
                lbl,
                Theme::BG,
                STALL_DRAM,
                true,
            );
        }

        let l3_start = dr_start.saturating_sub(w_d_l3);
        for x in l3_start..dr_start {
            let solid = BarCell::new(' ', Theme::BG, STALL_LLC, true);
            top_cells[x] = solid;
            bot_cells[x] = solid;
        }
        if w_d_l3 > 0 {
            let p = pct_of(d_l3.unwrap_or(0.0));
            let full = format!("L3 {p}%");
            let short = format!("{p}%");
            let lbl = if w_d_l3 >= full.len() {
                full.as_str()
            } else if w_d_l3 >= short.len() {
                short.as_str()
            } else {
                ""
            };
            paint_centered_label(
                &mut top_cells,
                l3_start,
                w_d_l3,
                lbl,
                Theme::BG,
                STALL_LLC,
                true,
            );
        }

        let d_l2_start = l3_start.saturating_sub(w_d_l2);
        for x in d_l2_start..l3_start {
            if tracks.two_row_bar {
                bot_cells[x] = BarCell::new('▒', STALL_L2D, STALL_L2D_HATCH_BG, false);
            } else {
                top_cells[x] = BarCell::new('▄', STALL_L2D, STALL_TRACK_BG, false);
            }
        }
        if w_d_l2 > 0 {
            let p = pct_of(d_l2.unwrap_or(0.0));
            let full = format!("L2 {p}%");
            let short = format!("{p}%");
            let lbl = if w_d_l2 >= full.len() {
                full.as_str()
            } else if w_d_l2 >= short.len() {
                short.as_str()
            } else if tracks.two_row_bar && w_d_l2 >= 2 {
                "L2"
            } else {
                ""
            };
            let target_row = if tracks.two_row_bar {
                &mut bot_cells
            } else {
                &mut top_cells
            };
            paint_centered_label(
                target_row,
                d_l2_start,
                w_d_l2,
                lbl,
                Theme::BG,
                STALL_L2D,
                true,
            );
        }

        // 5-second rolling-average Ghost Ticks (┃ cyan for FETCH, ┃ rose for DATA).
        let dyn_state = &app.snapshot.stall_dynamics;
        if let Some(gf) = dyn_state
            .fetch_ghost_cpi
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            let x = ((gf / effective_span) * bar_w as f64)
                .round()
                .clamp(0.0, bar_w.saturating_sub(1) as f64) as usize;
            if x < bar_w {
                top_cells[x] = BarCell::new('┃', STALL_GHOST_FETCH, top_cells[x].bg, true);
                bot_cells[x] = BarCell::new('┃', STALL_GHOST_FETCH, bot_cells[x].bg, true);
            }
        }
        if let Some(gd) = dyn_state
            .data_ghost_cpi
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            let from_right = ((gd / effective_span) * bar_w as f64)
                .round()
                .clamp(0.0, bar_w.saturating_sub(1) as f64) as usize;
            let x = bar_w.saturating_sub(1 + from_right);
            if x < bar_w {
                top_cells[x] = BarCell::new('┃', STALL_GHOST_DATA, top_cells[x].bg, true);
                bot_cells[x] = BarCell::new('┃', STALL_GHOST_DATA, bot_cells[x].bg, true);
            }
        }

        let wall_style = Style::default().fg(g_color);
        // Main Opposing Bar Row 1 (top half or full compact 1-row bar)
        let mut row1 = vec![
            Span::styled(
                " FETCH → ",
                Style::default()
                    .fg(STALL_L2I_MISS)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("{fetch_cpi:>5.2}c "), Theme::fg_style()),
            Span::styled("│", wall_style),
        ];
        row1.extend(cells_to_spans(&top_cells));
        row1.push(Span::styled("│", wall_style));
        row1.push(Span::styled(
            format!(" {data_cpi:>5.2}c "),
            Theme::fg_style(),
        ));
        row1.push(Span::styled(
            "← DATA",
            Style::default().fg(STALL_DRAM).add_modifier(Modifier::BOLD),
        ));
        text_line(frame, take(&mut area, 1), Line::from(row1));

        // Main Opposing Bar Row 2 (bottom half with stepped L2 hatches)
        if tracks.two_row_bar && area.height > 0 {
            let mut row2 = vec![
                Span::raw(" ".repeat(prefix_w - 1)),
                Span::styled("│", wall_style),
            ];
            row2.extend(cells_to_spans(&bot_cells));
            row2.push(Span::styled("│", wall_style));
            text_line(frame, take(&mut area, 1), Line::from(row2));
        }

        // Fused Control Rail directly below: TLB (iTLB + dTLB) left -> | <- BR right
        if area.height > 0 {
            let mut ctrl_cells = vec![BarCell::new(' ', Theme::FG_MUTED, Theme::BG, false); bar_w];
            let mut w_itlb = to_cells(t_itlb.unwrap_or(0.0));
            let mut w_dtlb = to_cells(t_dtlb.unwrap_or(0.0));
            let mut w_br = to_cells(branch_cpi);
            if w_itlb + w_dtlb + w_br > bar_w {
                let sum = (tlb_cpi + branch_cpi).max(1e-9);
                let w_tlb = ((tlb_cpi / sum) * bar_w as f64).round() as usize;
                w_itlb = w_itlb.min(w_tlb);
                w_dtlb = w_tlb.saturating_sub(w_itlb);
                w_br = bar_w.saturating_sub(w_tlb);
            }
            let itlb_end = w_itlb.min(bar_w);
            let dtlb_end = (w_itlb + w_dtlb).min(bar_w);
            ctrl_cells[..itlb_end].fill(BarCell::new('▀', STALL_ITLB, Theme::BG, false));
            ctrl_cells[itlb_end..dtlb_end].fill(BarCell::new('▀', STALL_DTLB, Theme::BG, false));
            let br_start = bar_w.saturating_sub(w_br);
            ctrl_cells[br_start..bar_w].fill(BarCell::new('▀', STALL_BR, Theme::BG, false));
            let paint_ctrl =
                |cells: &mut [BarCell], start: usize, len: usize, tag: &str, v: f64, col: Color| {
                    if len == 0 {
                        return;
                    }
                    let p = pct_of(v);
                    let full = format!("{tag} {p}%");
                    let short = format!("{p}%");
                    let lbl = if len >= full.len() {
                        full.as_str()
                    } else if len >= short.len() {
                        short.as_str()
                    } else {
                        ""
                    };
                    paint_centered_label(cells, start, len, lbl, Theme::BG, col, true);
                };
            paint_ctrl(
                &mut ctrl_cells,
                0,
                itlb_end,
                "iTLB",
                t_itlb.unwrap_or(0.0),
                STALL_ITLB,
            );
            paint_ctrl(
                &mut ctrl_cells,
                itlb_end,
                dtlb_end - itlb_end,
                "dTLB",
                t_dtlb.unwrap_or(0.0),
                STALL_DTLB,
            );
            paint_ctrl(
                &mut ctrl_cells,
                br_start,
                bar_w - br_start,
                "BR",
                branch_cpi,
                STALL_BR,
            );
            let mut ctrl_line = vec![
                Span::styled(" TLB →   ", Style::default().fg(STALL_DTLB)),
                Span::styled(format!("{tlb_cpi:>5.2}c "), Theme::dim()),
                Span::styled("│", Style::default().fg(STALL_TICK)),
            ];
            ctrl_line.extend(cells_to_spans(&ctrl_cells));
            ctrl_line.push(Span::styled("│", Style::default().fg(STALL_TICK)));
            ctrl_line.push(Span::styled(format!(" {branch_cpi:>5.2}c "), Theme::dim()));
            ctrl_line.push(Span::styled("← BR", Style::default().fg(STALL_BR)));
            text_line(frame, take(&mut area, 1), Line::from(ctrl_line));
        }

        // Clean Cache-Hit Strip beneath the bar (percentages live inside the bar itself):
        // Left: L2i Hit % (Fetch) | Center: L3 Hit % (Shared LLC) | Right: L2d Hit % + L1d Hit % (Data)
        if tracks.summary_strip && area.height > 0 {
            let c = &app.snapshot.core_counters;
            let l2i_hit = cache_hit_pct(
                c,
                CounterId::L1IcMiss,
                c.l1_ic_miss,
                CounterId::L2IcMiss,
                c.l2_ic_miss,
            );
            let l3_hit = observed(
                app.snapshot
                    .l3_hit_pct
                    .filter(|_| app.snapshot.pmu_unavailable_reason.is_none()),
            );
            let l2d_hit = cache_hit_pct(
                c,
                CounterId::L1DcMiss,
                c.l1_dc_miss,
                CounterId::L2DcMiss,
                c.l2_dc_miss,
            );
            let l1d_hit = cache_hit_pct(
                c,
                CounterId::L1DcAccess,
                c.l1_dc_access,
                CounterId::L1DcMiss,
                c.l1_dc_miss,
            );

            let hit_val_style = |v: f64, warn_below: f64| -> Style {
                if v < warn_below {
                    Style::default().fg(Theme::YELLOW)
                } else {
                    Style::default().fg(GEAR_FAST)
                }
            };

            let left_spans: Vec<Span<'static>> = match l2i_hit {
                Some(hit) => vec![
                    Span::styled("L2i Hit ", Theme::dim()),
                    Span::styled(format!("{hit:.0}%"), hit_val_style(hit, 70.0)),
                ],
                None => Vec::new(),
            };
            let build_right = |include_l1d: bool| -> Vec<Span<'static>> {
                let mut s = Vec::new();
                if let Some(hit) = l2d_hit {
                    s.push(Span::styled("L2d Hit ", Theme::dim()));
                    s.push(Span::styled(format!("{hit:.0}%"), hit_val_style(hit, 65.0)));
                }
                if include_l1d {
                    if let Some(hit) = l1d_hit {
                        if !s.is_empty() {
                            s.push(Span::raw("   "));
                        }
                        s.push(Span::styled("L1d Hit ", Theme::dim()));
                        s.push(Span::styled(format!("{hit:.1}%"), hit_val_style(hit, 90.0)));
                    }
                }
                s
            };
            let build_l3_bar = |avail: usize| -> Vec<Span<'static>> {
                let Some(hit) = l3_hit else {
                    return Vec::new();
                };
                let hit = hit.clamp(0.0, 100.0);
                let miss = (100.0 - hit).clamp(0.0, 100.0);
                if avail >= 14 {
                    let l3_w = avail;
                    let hit_w = ((hit / 100.0) * l3_w as f64).round() as usize;
                    let miss_w = l3_w.saturating_sub(hit_w);
                    let miss_color = if miss >= 20.0 {
                        Theme::RED
                    } else {
                        Theme::YELLOW
                    };
                    let hit_lbl = if hit_w >= 14 {
                        format!("L3 Hit {hit:.1}%")
                    } else if hit_w >= 9 {
                        format!("L3 {hit:.1}%")
                    } else if hit_w >= 6 {
                        format!("L3 {hit:.0}%")
                    } else if hit_w >= 4 {
                        format!("{hit:.0}%")
                    } else {
                        String::new()
                    };
                    let miss_lbl = if miss_w >= 11 {
                        format!("Miss {miss:.1}%")
                    } else if miss_w >= 4 {
                        format!("{miss:.0}%")
                    } else {
                        String::new()
                    };
                    vec![
                        bar_segment(hit_w, &hit_lbl, Theme::GREEN, Theme::BG),
                        bar_segment(miss_w, &miss_lbl, miss_color, Theme::BG),
                    ]
                } else {
                    vec![
                        Span::styled("L3 Hit ", Theme::dim()),
                        Span::styled(format!("{hit:.1}%"), hit_val_style(hit, 80.0)),
                    ]
                }
            };

            let lw = spans_width(&left_spans);
            let mut right_spans = build_right(true);
            let side_pad = usize::from(lw > 0) * 2 + usize::from(!right_spans.is_empty()) * 2;
            let mut avail_mid = bar_w.saturating_sub(lw + spans_width(&right_spans) + side_pad);
            if l3_hit.is_some() && avail_mid < 14 {
                right_spans = build_right(false);
                let side_pad2 = usize::from(lw > 0) * 2 + usize::from(!right_spans.is_empty()) * 2;
                avail_mid = bar_w.saturating_sub(lw + spans_width(&right_spans) + side_pad2);
            }
            let mut mid_spans = build_l3_bar(avail_mid);
            if lw + spans_width(&mid_spans) + spans_width(&right_spans) + 2 > bar_w {
                mid_spans.clear();
            }

            let scale_lbl = format!(" 0 → {gear_ceiling:.1}c");
            let scale_pad = prefix_w.saturating_sub(scale_lbl.chars().count());
            let mut strip = vec![
                Span::styled(scale_lbl, Theme::muted()),
                Span::raw(" ".repeat(scale_pad)),
            ];

            let mw = spans_width(&mid_spans);
            let rw = spans_width(&right_spans);
            let mut cursor = 0usize;
            if lw > 0 && lw <= bar_w {
                strip.extend(left_spans);
                cursor = lw;
            }
            if mw > 0 && cursor + mw + rw <= bar_w {
                let ideal_start = bar_w.saturating_sub(mw) / 2;
                let min_start = if cursor > 0 { cursor + 2 } else { 0 };
                let max_start = bar_w.saturating_sub(rw + if rw > 0 { 2 } else { 0 } + mw);
                let target = if min_start <= max_start {
                    ideal_start.clamp(min_start, max_start)
                } else {
                    cursor + usize::from(cursor > 0)
                };
                if target > cursor {
                    strip.push(Span::raw(" ".repeat(target - cursor)));
                    cursor = target;
                }
                strip.extend(mid_spans);
                cursor += mw;
            }
            if rw > 0 && cursor + rw <= bar_w {
                let pad = bar_w.saturating_sub(cursor + rw);
                if pad > 0 {
                    strip.push(Span::raw(" ".repeat(pad)));
                    cursor += pad;
                }
                strip.extend(right_spans);
                cursor += rw;
            }
            if cursor < bar_w {
                strip.push(Span::raw(" ".repeat(bar_w - cursor)));
            }

            strip.push(Span::raw("  "));
            strip.push(Span::styled("TLB ", Style::default().fg(STALL_DTLB)));
            strip.push(Span::styled(
                format!("{}%", pct_of(tlb_cpi)),
                Theme::fg_style(),
            ));
            strip.push(Span::raw("  "));
            strip.push(Span::styled("BR ", Style::default().fg(STALL_BR)));
            strip.push(Span::styled(
                format!("{}%", pct_of(branch_cpi)),
                Theme::fg_style(),
            ));
            text_line(frame, take(&mut area, 1), Line::from(strip));
        }
    }

    // Optional Track: Scale-matched hatched overlapping uArch bounds with embedded short names
    let uarch_total: f64 = uarch_rows.iter().filter_map(|r| r.bound_cpi).sum();
    let active_bounds: Vec<&UarchRow> = uarch_rows
        .iter()
        .filter(|r| r.bound_cpi.is_some_and(|v| v > 0.0005))
        .collect();
    if tracks.lower_divider && (!active_bounds.is_empty() || tracks.decode) && area.height > 1 {
        render_h_rule(frame, take(&mut area, 1));
    }
    if !active_bounds.is_empty() && area.height > 0 {
        let mut spans = vec![Span::styled(" uArch     (est) ", Theme::dim())];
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
            format!(" ~{uarch_total:.2} (overlaps)"),
            Theme::dim(),
        ));
        text_line(frame, take(&mut area, 1), Line::from(spans));
    }

    // Optional Track: Op-Cache vs Legacy Decode bar with embedded labels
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
                    Span::styled(format!(" Decode  {op_pct:>5.1}%  "), Theme::dim()),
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
}

thread_local! {
    // One bounded, reusable text arena per rendering thread. The table borrows
    // strings only for the duration of a synchronous render.
    static TABLE_TEXT: std::cell::RefCell<bumpalo::Bump> = std::cell::RefCell::new(bumpalo::Bump::with_capacity(16 * 1024));
}

fn arena_delta<'a>(
    arena: &'a bumpalo::Bump,
    live: Option<f64>,
    base: Option<f64>,
    higher_is_better: bool,
) -> Span<'a> {
    let (pct, style) = delta_pct_style(live, base, higher_is_better);
    match pct {
        Some(pct) => Span::styled(
            bumpalo::format!(in arena, "{}{pct:.1}%", if pct >= 0.0 { "+" } else { "" })
                .into_bump_str() as &str,
            style,
        ),
        None => Span::styled("--", style),
    }
}

fn bar_text(glyph: &str, count: usize) -> &'static str {
    let text = match glyph {
        "█" => "██████████████████████████████████",
        "▒" => "▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒▒",
        "·" => "··································",
        _ => unreachable!("known table bar glyph"),
    };
    &text[..count * glyph.len()]
}

fn render_tables(
    frame: &mut Frame,
    area: Rect,
    app: &App,
    stall_rows: &[StallRow],
    uarch_rows: &[UarchRow],
) {
    TABLE_TEXT.with_borrow_mut(|arena| {
        arena.reset();
        render_tables_inner(frame, area, app, stall_rows, uarch_rows, arena);
        if arena.allocated_bytes() > 64 * 1024 {
            *arena = bumpalo::Bump::with_capacity(16 * 1024);
        }
    });
}

fn render_tables_inner(
    frame: &mut Frame,
    mut area: Rect,
    app: &App,
    stall_rows: &[StallRow],
    uarch_rows: &[UarchRow],
    arena: &bumpalo::Bump,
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
        let table_rows: Vec<Row<'_>> = stall_rows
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
                    v.map_or("N/A", |x| {
                        if x < 1.0 {
                            bumpalo::format!(in arena, "{x:.3}",).into_bump_str() as &str
                        } else {
                            bumpalo::format!(in arena, "{x:.2}",).into_bump_str() as &str
                        }
                    })
                };
                let live_s = fmt_mpki(row.mpki);
                let avg_s = fmt_mpki(row.avg_mpki.or(row.mpki));
                let cpi_s = row.cpi.map_or("N/A", |v| {
                    if row.group == StallGroup::Fetch {
                        bumpalo::format!(in arena, "~{v:.3}",).into_bump_str() as &str
                    } else {
                        bumpalo::format!(in arena, "{v:.3}",).into_bump_str() as &str
                    }
                });
                let delta = arena_delta(arena, row.mpki, row.base_mpki, false);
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
                        bumpalo::format!(in arena, " ({lat:.0}c)",).into_bump_str() as &str
                    } else {
                        bumpalo::format!(in arena, " ({lat:.1}c)",).into_bump_str() as &str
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
                        Line::from(Span::styled(delta.content, delta_style))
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
                            Span::styled(bar_text("█", filled), bar_style),
                            Span::styled(
                                bar_text("·", bar_len - filled),
                                Theme::muted().bg(row_bg),
                            ),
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
        let table_rows: Vec<Row<'_>> = uarch_rows
            .iter()
            .skip(offset)
            .take(visible)
            .map(|row| {
                let is_selected = Some(row.name) == selected;
                let fmt_val = |v: Option<f64>| {
                    v.map_or("N/A", |x| {
                        if row.unit == "%" {
                            bumpalo::format!(in arena, "{x:.1}%",).into_bump_str() as &str
                        } else if x < 1.0 {
                            bumpalo::format!(in arena, "{x:.3}",).into_bump_str() as &str
                        } else {
                            bumpalo::format!(in arena, "{x:.2}",).into_bump_str() as &str
                        }
                    })
                };
                let live_s = fmt_val(row.live);
                let avg_s = fmt_val(row.avg.or(row.live));
                let bound_s = row.bound_cpi.map_or("--", |v| {
                    bumpalo::format!(in arena, "{}{v:.3}", row.bound_prefix).into_bump_str() as &str
                });
                let delta = arena_delta(arena, row.live, row.base, row.higher_is_better);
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
                        Span::styled(bar_text(glyph, filled), Style::default().fg(row.color)),
                        Span::styled(bar_text("·", bar_len - filled), Theme::muted()),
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
    fn pipeline_summary_preserves_modeled_stalls_and_selects_independent_history() {
        let mut app = app();
        app.enabled_packs = PresetId::KitchenSink.packs().to_vec();
        app.set_cpu_family(None);
        app.snapshot.core_metrics.cpi_stack.dram = tier(6.0, 1.5);
        app.snapshot.core_metrics.pipeline_stalls.frontend_pct = Some(0.0);
        app.snapshot.core_metrics.pipeline_stalls.backend_lower_pct = Some(21.0);
        app.snapshot.core_metrics.pipeline_stalls.backend_upper_pct = Some(35.0);
        record_history(&mut app);

        let text = rows(&render_buf(&app, 140, 38)).join("\n");
        assert!(text.contains("MEASURED STALLS"), "{text}");
        assert!(text.contains("FE empty 0.0%"), "{text}");
        assert!(text.contains("BE lo ≥21.0%"), "{text}");
        assert!(text.contains("BE hi ≤35.0%"), "{text}");
        assert!(text.contains("SPEC ops N/A"), "{text}");
        assert!(text.contains("STALL SOURCE"), "{text}");

        app.snapshot.core_metrics.pipeline_stalls.frontend_pct = None;
        app.snapshot.core_metrics.pipeline_stalls.backend_lower_pct = Some(13.0);
        record_history(&mut app);
        assert_eq!(
            app.history
                .overview("Frontend queue empty")
                .unwrap()
                .to_vec(),
            vec![Some(0.0), None]
        );
        assert_eq!(
            app.history
                .overview("Backend token stalls (lower)")
                .unwrap()
                .to_vec(),
            vec![Some(21.0), Some(13.0)]
        );

        let press = |app: &mut App, code| {
            app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
        };
        press(&mut app, KeyCode::Home);
        for _ in 0..build_stall_rows(&app, None).len() {
            press(&mut app, KeyCode::Down);
        }
        assert_eq!(app.overview_selected, Some("Frontend queue empty"));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.overview_detail, Some("Frontend queue empty"));
        let detail = rows(&render_buf(&app, 100, 24)).join("\n");
        assert!(detail.contains("Live N/A"), "{detail}");
        assert!(detail.contains("Window avg 0.000 %"), "{detail}");
        assert!(
            detail.contains("Frontend queue empty history (%)"),
            "{detail}"
        );
    }

    #[test]
    fn overview_prototype_panels_have_colored_tracks_and_fixed_scale_history() {
        let mut app = app();
        app.enabled_packs = PresetId::KitchenSink.packs().to_vec();
        app.set_cpu_family(None);
        let m = &mut app.snapshot.core_metrics;
        m.pipeline_stalls.frontend_pct = Some(44.0);
        m.pipeline_stalls.backend_lower_pct = Some(29.0);
        m.pipeline_stalls.backend_upper_pct = Some(54.0);
        m.pipeline_stalls.speculation_ops_pct = Some(6.0);
        m.backend_queues6.int_misc_pct = Some(20.0);
        m.backend_queues6.alu_pct = Some(30.0);
        m.backend_queues6.fp_sched_pct = Some(40.0);
        m.backend_queues6.load_queue_pct = Some(50.0);
        m.backend_queues6.store_queue_pct = Some(60.0);
        m.backend_queues6.prf_pct = Some(70.0);
        m.cpi_stack.l2_ic_l3 = tier(12.0, 1.31);
        m.cpi_stack.dram = tier(3.0, 0.6);
        for _ in 0..5 {
            record_history(&mut app);
        }
        let buf = render_buf(&app, 140, 38);
        let text = rows(&buf);
        let row = |needle: &str| {
            text.iter()
                .position(|line| line.contains(needle))
                .unwrap_or_else(|| panic!("missing {needle}: {}", text.join("\n")))
        };
        let measured = row("MEASURED STALLS");
        let pressure = row("MISS PRESSURE");
        let resource = row("BACKEND RESOURCE PRESSURE");
        assert!(row("FE empty / BE partial") < measured);
        assert!(measured < pressure && pressure < row("OpCache") && row("OpCache") < resource);
        let bar_y = (measured + 2) as u16;
        let half = buf.area.width / 2;
        assert!((0..half).any(|x| buf[(x, bar_y)].bg == Theme::YELLOW));
        assert!((half..buf.area.width).any(|x| buf[(x, bar_y)].bg == Theme::RED));
        assert!((half..buf.area.width).any(|x| buf[(x, bar_y)].symbol() == "▒"));
        // The left load gauge is 50% red and the right ALU gauge 30% yellow.
        let gauge_y = (resource + 1) as u16;
        assert!(text[resource + 1].contains("Load queue"));
        assert!(text[resource + 1].contains("ALU tokens"));
        assert!((0..half).any(|x| buf[(x, gauge_y)].bg == Theme::RED));
        assert!((half..buf.area.width).any(|x| buf[(x, gauge_y)].bg == Theme::YELLOW));
        // Even a compressed viewport preserves the selected metric identity.
        app.overview_selected = Some("Store queue stall");
        assert!(rows(&render_buf(&app, 48, 12))
            .join("\n")
            .contains("Store queue stall"));
    }

    #[test]
    fn overview_resource_gauges_are_independent_and_selectable() {
        let mut app = app();
        app.enabled_packs = PresetId::KitchenSink.packs().to_vec();
        app.set_cpu_family(None);
        let queues = &mut app.snapshot.core_metrics.backend_queues6;
        queues.int_misc_pct = Some(0.0);
        queues.alu_pct = Some(15.0);
        queues.fp_sched_pct = Some(25.0);
        queues.load_queue_pct = Some(35.0);
        queues.store_queue_pct = None;
        queues.prf_pct = Some(55.0);
        record_history(&mut app);
        let buffer = render_buf(&app, 120, 35);
        let view = rows(&buffer).join("\n");
        assert!(view.contains("BACKEND RESOURCE PRESSURE"), "{view}");
        for label in [
            "INT misc",
            "ALU tokens",
            "FP sched",
            "Load queue",
            "Store queue",
            "PRF",
        ] {
            assert!(view.contains(label), "{view}");
        }
        assert!(view.contains("ROB N/A"), "{view}");
        app.overview_selected = Some("Physical register stall");
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let detail = rows(&render_buf(&app, 100, 24)).join("\n");
        assert!(detail.contains("Live 55.000 %"), "{detail}");
        assert!(
            detail.contains("Physical register stall history (%)"),
            "{detail}"
        );
        app.overview_detail = None;
        app.enabled_packs = PresetId::Rtss.packs().to_vec();
        app.set_cpu_family(None);
        let disabled = rows(&render_buf(&app, 120, 35)).join("\n");
        assert!(disabled.contains("m: enable Backend 6Q"), "{disabled}");
        assert!(!disabled.contains("Load queue"), "{disabled}");
    }

    #[test]
    fn modeled_stack_order_is_stable_across_impact_changes() {
        let mut app = app();
        app.enabled_packs = PresetId::KitchenSink.packs().to_vec();
        let expected = [
            (StallGroup::Fetch, "L3+"),
            (StallGroup::Fetch, "L2"),
            (StallGroup::Data, "L2"),
            (StallGroup::Data, "L3"),
            (StallGroup::Data, "DRAM"),
            (StallGroup::Translation, "iTLB"),
            (StallGroup::Translation, "dTLB"),
            (StallGroup::Branch, "BR"),
        ];
        for cpi in [0.1, 10.0] {
            app.snapshot.core_metrics.cpi_stack.dram = tier(1.0, cpi);
            let rows = build_stall_rows(&app, None);
            let mut ordered: Vec<_> = rows.iter().filter(|r| stack_order(r).is_some()).collect();
            ordered.sort_by_key(|r| stack_order(r));
            assert_eq!(
                ordered
                    .iter()
                    .map(|r| (r.group, r.short))
                    .collect::<Vec<_>>(),
                expected
            );
            assert!(ordered.iter().all(|r| r.group != StallGroup::Auxiliary));
        }
    }

    #[test]
    fn rendered_opposing_segments_anchor_fetch_left_data_right_and_fuse_ctrl_rail() {
        let mut app = app();
        app.enabled_packs = PresetId::KitchenSink.packs().to_vec();
        let s = &mut app.snapshot.core_metrics.cpi_stack;
        s.actual_cpi = 1.0;
        s.actual_cpi_valid = true;
        s.modeled_complete = true;
        s.branch = tier(1.0, 0.3);
        s.l2_itlb = tier(1.0, 0.2);
        s.l2_dtlb = tier(1.0, 0.2);
        s.l2_ic_l3 = tier(1.0, 0.6);
        s.l2_ic = tier(1.0, 0.3);
        s.l2_dc = tier(1.0, 0.25);
        s.l3_hit = tier(1.0, 0.45);
        s.dram = tier(1.0, 0.50);
        app.snapshot.stall_dynamics.valid = true;
        app.snapshot.stall_dynamics.gear_ceiling_tui = 4.0;
        app.snapshot.stall_dynamics.fetch_ghost_cpi = Some(0.90);
        app.snapshot.stall_dynamics.data_ghost_cpi = Some(1.20);

        let buf = render_buf(&app, 180, 34);
        let text = rows(&buf);
        let top_y = text
            .iter()
            .position(|row| row.starts_with(" FETCH →"))
            .unwrap() as u16;
        let bot_y = top_y + 1;
        let ctrl_y = top_y + 2;

        // Top row of 2-row main bar has deep outer walls only: Gold L3+ left, Orange L3 + Rose DRAM right.
        let mut top_colors = Vec::new();
        for x in 0..buf.area.width {
            let bg = buf[(x, top_y)].bg;
            if [STALL_L2I_MISS, STALL_LLC, STALL_DRAM].contains(&bg)
                && top_colors.last() != Some(&bg)
            {
                top_colors.push(bg);
            }
        }
        assert_eq!(top_colors, vec![STALL_L2I_MISS, STALL_LLC, STALL_DRAM]);

        // Bottom row adds stepped hatched Cyan L2 (Fetch inner) and Peach L2 (Data inner).
        let bot_has_fetch_l2 = (0..buf.area.width)
            .any(|x| buf[(x, bot_y)].fg == STALL_L2I || buf[(x, bot_y)].bg == STALL_L2I);
        let bot_has_data_l2 = (0..buf.area.width)
            .any(|x| buf[(x, bot_y)].fg == STALL_L2D || buf[(x, bot_y)].bg == STALL_L2D);
        assert!(bot_has_fetch_l2 && bot_has_data_l2);

        // 5-second ghost ticks appear in cyan (Fetch) and rose (Data).
        assert!((0..buf.area.width)
            .any(|x| buf[(x, top_y)].symbol() == "┃" && buf[(x, top_y)].fg == STALL_GHOST_FETCH));
        assert!((0..buf.area.width)
            .any(|x| buf[(x, top_y)].symbol() == "┃" && buf[(x, top_y)].fg == STALL_GHOST_DATA));

        // Fused control rail directly below has iTLB + dTLB on left, BR on right (with inline % when wide).
        let mut ctrl_colors = Vec::new();
        for x in 0..buf.area.width {
            let cell = &buf[(x, ctrl_y)];
            let c = if cell.symbol() == "▀" {
                cell.fg
            } else {
                cell.bg
            };
            if [STALL_ITLB, STALL_DTLB, STALL_BR].contains(&c) && ctrl_colors.last() != Some(&c) {
                ctrl_colors.push(c);
            }
        }
        assert_eq!(ctrl_colors, vec![STALL_ITLB, STALL_DTLB, STALL_BR]);

        // Inline percentages appear directly inside the bar segments (L3+, L2, L3, DR, BR),
        // and are NOT duplicated on the cache-hit summary strip directly below.
        let strip_y = (ctrl_y + 1) as usize;
        assert!(
            text[top_y as usize].contains("L3+ 21%"),
            "{}",
            text[top_y as usize]
        );
        assert!(
            text[bot_y as usize].contains("L2 11%"),
            "{}",
            text[bot_y as usize]
        );
        assert!(
            text[top_y as usize].contains("L3 16%"),
            "{}",
            text[top_y as usize]
        );
        assert!(
            text[top_y as usize].contains("DR 18%"),
            "{}",
            text[top_y as usize]
        );
        assert!(
            text[ctrl_y as usize].contains("BR 11%"),
            "{}",
            text[ctrl_y as usize]
        );
        assert!(
            !text[strip_y].contains("L3+ 21%") && !text[strip_y].contains("FETCH "),
            "Summary strip must not repeat inline bar percentages: {}",
            text[strip_y]
        );

        let joined = text.join("\n");
        assert!(joined.contains("Bound: DATA 43%"), "{joined}");
        assert!(joined.contains("[4.0c]"), "{joined}");
        assert!(joined.contains("L1i→L2 fill"), "{joined}");
        assert!(joined.contains("L1d→L2 fill"), "{joined}");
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
        assert!(text.contains("Bound: TLB 56% (partial)"), "{text}");
        let s = &mut app.snapshot.core_metrics.cpi_stack;
        s.branch.cpi = 1.0;
        let text = rows(&render_buf(&app, 120, 30)).join("\n");
        assert!(text.contains("Bound: MIXED (partial)"), "{text}");
        let s = &mut app.snapshot.core_metrics.cpi_stack;
        s.branch.cpi = 0.0;
        s.l2_itlb.cpi = 0.0;
        s.l2_dtlb.cpi = 0.0;
        let text = rows(&render_buf(&app, 120, 30)).join("\n");
        assert!(text.contains("Bound: N/A (partial)"), "{text}");
    }

    #[test]
    fn missing_actual_cpi_reports_exc_na_and_gear_hotkey_cycles_lock() {
        let mut app = app();
        app.snapshot.core_metrics.cpi_stack.dram = tier(6.0, 1.5);
        app.snapshot.core_metrics.cpi_stack.modeled_complete = true;
        app.snapshot.core_metrics.cpi_stack.actual_cpi_valid = false;
        let text = rows(&render_buf(&app, 128, 30)).join("\n");
        assert!(text.contains("Actual N/A (Exc N/A)"), "{text}");
        assert!(text.contains("[2.5c]"), "{text}");

        // Pressing 'g' locks to 1.0c -> 1.5c demand clips cleanly with [1.0c!] badge.
        let mut cmds = Vec::new();
        assert!(handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE),
            &mut cmds,
        ));
        assert_eq!(app.stall_gear_lock, StallGearLock::Lock1c);
        assert_eq!(
            cmds,
            vec![WorkerCommand::SetStallGearLock(StallGearLock::Lock1c)]
        );
        let clipped_text = rows(&render_buf(&app, 128, 30)).join("\n");
        assert!(clipped_text.contains("[1.0c!]"), "{clipped_text}");

        // Compact height (<28) uses 1-row main bar without panicking.
        let compact = rows(&render_buf(&app, 100, 22)).join("\n");
        assert!(compact.contains("FETCH →"), "{compact}");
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
        stack.l2_ic_l3 = tier(0.0, 0.0);
        stack.l2_itlb = tier(0.0, 0.0);
        stack.l2_dc = tier(0.0, 0.0);
        stack.l3_hit = tier(0.0, 0.0);
        stack.l2_dtlb = tier(0.0, 0.0);
        stack.modeled_complete = true;
        stack.hidden_ooo_mlp = 1.0;
        let buf = render_buf(&app, 136, 30);
        let text = rows(&buf);
        let joined = text.join("\n");
        assert!(joined.contains("Stalls ~2.00c"), "{joined}");
        assert!(joined.contains("Actual 1.00c (Exc ~50%)"), "{joined}");
        assert!(joined.contains("BR 25%"), "{joined}");
        assert!(joined.contains("DATA 75%"), "{joined}");
        assert!(joined.contains("STALL SOURCE"), "{joined}");
        assert!(joined.contains(">> DRAM Demand"), "{joined}");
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
            text.contains("Fetch→"),
            "L2I/L3I must be grouped under Fetch rather than Flush: {text}"
        );
        assert!(
            text.contains("L3+"),
            "missing unified L3+ Fetch legend/bar tag: {text}"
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
    fn stall_stack_stays_pure_when_stall_packs_active_and_falls_back_to_l3_without_stalls() {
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
            CounterId::L1IcMiss,
            CounterId::L2IcMiss,
        ]
        .into_iter()
        .collect();
        app.snapshot.core_counters.inst = 1_000_000.0;
        app.snapshot.core_counters.l1_dc_access = 200_000.0;
        app.snapshot.core_counters.l1_dc_miss = 5_000.0;
        app.snapshot.core_counters.l2_dc_miss = 1_000.0;
        app.snapshot.core_counters.l1_ic_miss = 8_000.0;
        app.snapshot.core_counters.l2_ic_miss = 2_000.0;

        let ks_buf = render_buf(&app, 140, 36);
        let ks_rows = rows(&ks_buf);
        let ks_text = ks_rows.join("\n");
        assert!(
            ks_text.contains("FETCH →") && ks_text.contains("← DATA"),
            "Kitchen Sink must render opposing FETCH/DATA stall stack: {ks_text}"
        );
        assert!(
            ks_text.contains("L2i Hit 75%")
                && ks_text.contains("L3 Hit 86.4%")
                && ks_text.contains("L2d Hit 80%")
                && ks_text.contains("L1d Hit 97.5%"),
            "Overview cache-hit strip should show L2i, L3 bar, L2d, and L1d hit rates: {ks_text}"
        );
        // Verify the center L3 Hit renders as a proportional green/yellow Hit/Miss bar, not plain text.
        let strip_y = ks_rows
            .iter()
            .position(|row| row.contains("L2i Hit 75%"))
            .unwrap() as u16;
        assert!(
            (0..ks_buf.area.width).any(|x| ks_buf[(x, strip_y)].bg == Theme::GREEN)
                && (0..ks_buf.area.width).any(|x| ks_buf[(x, strip_y)].bg == Theme::YELLOW),
            "Center L3 Hit on cache-hit strip must render as a green/yellow proportional bar"
        );
        for forbidden in ["L1i Hit", "L1I Hit", "L3 Hit   86.4%"] {
            assert!(
                !ks_text.contains(forbidden),
                "Overview stall stack must not invent L1i hit or duplicate Free-Base L3 bar ({forbidden}): {ks_text}"
            );
        }

        // Without stall tiers, Free-Base fallback renders the L3 Hit bar.
        app.snapshot.core_metrics.cpi_stack.dram = TierStall::default();
        let fallback_text = rows(&render_buf(&app, 140, 36)).join("\n");
        assert!(
            fallback_text.contains("L3 Hit   86.4%") && fallback_text.contains("Miss 13.6%"),
            "Free-Base fallback should render L3 Hit/Miss bar when no stall tiers exist: {fallback_text}"
        );
    }
}
