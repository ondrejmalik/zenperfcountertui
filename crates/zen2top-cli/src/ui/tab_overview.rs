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
    metrics::{RingBuffer, StallGearLock, TierStall},
    packs::MetricPack,
};

use super::{
    app::{App, TargetState, WorkerCommand},
    braille::{
        render_braille_fixed_plot, render_braille_plot, render_cycle_pair, split_two_graphs,
        BraillePlot,
    },
    chrome::{
        delta_pct_style, format_delta_span, format_mib, format_rate, render_h_rule, severity_style,
        Theme,
    },
    pipeline_bars::{render_opposing_stall_bar, render_slot_budget_bar, undispatched_cue},
    text_arena::{self, text},
};

pub(super) const SOURCES_VIEW: &str = "__overview_sources";

pub(super) fn metric_names(app: &App) -> Vec<&'static str> {
    let pipeline = pipeline_rows(app);
    let extra = overview_extra_rows(app);
    let stalls = build_stall_rows(app, None);
    let uarch = build_uarch_rows(app, None);
    stalls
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
        .collect()
}

pub fn handle_key(app: &mut App, key: KeyEvent, cmds: &mut Vec<WorkerCommand>) -> bool {
    if key.code == KeyCode::Esc && app.overview_detail.take().is_some() {
        return true;
    }
    if key.code == KeyCode::Char('s') {
        app.overview_detail = if app.overview_detail == Some(SOURCES_VIEW) {
            None
        } else {
            Some(SOURCES_VIEW)
        };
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
    if app.overview_detail.is_some() && app.overview_detail != Some(SOURCES_VIEW) {
        return true;
    }
    let names = metric_names(app);
    if names.is_empty() {
        return false;
    }
    let current = app
        .overview_selected
        .and_then(|name| names.iter().position(|&n| n == name));
    let index = match key.code {
        KeyCode::Up | KeyCode::Char('k') => current.unwrap_or(0).saturating_sub(1),
        KeyCode::Down | KeyCode::Char('j') => (current.map_or(0, |i| i + 1)).min(names.len() - 1),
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
pub(super) const STALL_BR: Color = Color::Rgb(179, 128, 214);
pub(super) const STALL_ITLB: Color = Color::Rgb(79, 209, 197);
pub(super) const STALL_DTLB: Color = Color::Rgb(93, 194, 127);
pub(super) const STALL_L2I: Color = Color::Rgb(95, 180, 201);
pub(super) const STALL_L2I_MISS: Color = Color::Rgb(223, 176, 82);
pub(super) const STALL_L2D: Color = Color::Rgb(93, 194, 127);
pub(super) const STALL_LLC: Color = Color::Rgb(224, 140, 76);
pub(super) const STALL_DRAM: Color = Color::Rgb(224, 100, 100);
pub(super) const STALL_TRACK_BG: Color = Color::Rgb(20, 23, 30);
pub(super) const STALL_GHOST_FETCH: Color = Color::Rgb(165, 243, 252);
pub(super) const STALL_GHOST_DATA: Color = Color::Rgb(254, 205, 211);
const GEAR_FAST: Color = Color::Rgb(110, 231, 183);
const GEAR_MID: Color = Color::Rgb(125, 211, 252);
const GEAR_HEAVY: Color = Color::Rgb(252, 211, 77);
const GEAR_CLIP: Color = Color::Rgb(253, 164, 175);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StallGroup {
    Branch,
    Translation,
    Fetch,
    Data,
    Auxiliary,
}

#[derive(Clone)]
pub(super) struct StallRow {
    pub(super) name: &'static str,
    pub(super) short: &'static str,
    pub(super) group: StallGroup,
    pub(super) color: Color,
    pub(super) mpki: Option<f64>,
    pub(super) avg_mpki: Option<f64>,
    pub(super) base_mpki: Option<f64>,
    pub(super) cpi: Option<f64>,
    pub(super) latency_cyc: Option<f64>,
    pub(super) note: Option<&'static str>,
}

#[derive(Clone)]
pub(super) struct UarchRow {
    pub(super) name: &'static str,
    pub(super) unit: &'static str,
    pub(super) live: Option<f64>,
    pub(super) avg: Option<f64>,
    pub(super) base: Option<f64>,
    pub(super) higher_is_better: bool,
    pub(super) bound_cpi: Option<f64>,
    pub(super) bound_prefix: &'static str,
    pub(super) hatched: bool,
    pub(super) scale_max: f64,
    pub(super) color: Color,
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
            "Lower bound on covered dispatch stalls: documented AE/FF and AF/7F may overlap.",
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
            "Retire / ROB stall",
            "ROB",
            queues.retire_pct,
            queues_enabled,
            "",
            "Cycles dispatch stalled on Matisse retirement tokens (AF/20); not ROB occupancy.",
        ),
        row(
            "Integer / AGU scheduler stall",
            "INT/AGU",
            queues.alu_pct,
            queues_enabled,
            "",
            "Cycles dispatch stalled on INT/AGU; not integer scheduler occupancy.",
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
            "Integer physical register stall",
            "IntPRF",
            queues.prf_pct,
            queues_enabled,
            "",
            "Cycles dispatch stalled on integer physical register resources.",
        ),
    ]
}

pub(super) fn active_baseline_rates(app: &App) -> Option<DerivedBaselineRates> {
    let base = app.active_baseline.as_ref().filter(|b| b.is_measured())?;
    Some(base.counters.derived_rates(&base.enabled_packs))
}

pub(super) fn build_stall_rows(app: &App, base: Option<&DerivedBaselineRates>) -> Vec<StallRow> {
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

pub(super) fn build_uarch_rows(app: &App, base: Option<&DerivedBaselineRates>) -> Vec<UarchRow> {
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
pub(super) struct ExtraRow {
    pub(super) name: &'static str,
    pub(super) unit: &'static str,
    pub(super) live: Option<f64>,
    pub(super) enabled: bool,
    pub(super) prefix: &'static str,
    pub(super) note: &'static str,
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

pub(super) fn overview_extra_rows(app: &App) -> [ExtraRow; 13] {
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
        row(
            "Flushed slots", "%", m.pipeline_stalls.flush_slots_pct,
            app.has_pack(MetricPack::PipelineStalls) && app.has_pack(MetricPack::OpCacheDecode) && app.has_pack(MetricPack::ExactRetiring),
            "", "Dispatched minus retired ops divided by six slots per active cycle.",
        ),
        row(
            "Undispatched slots", "%", m.pipeline_stalls.undispatched_slots_pct,
            app.has_pack(MetricPack::PipelineStalls) && app.has_pack(MetricPack::OpCacheDecode) && app.has_pack(MetricPack::ExactRetiring),
            "", "Unused dispatch capacity in the six-wide slot budget; causes are not exclusive.",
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
        let pct = |row: ExtraRow| {
            row.live
                .map_or("N/A", |v| text!(arena, "{}{v:.1}%", row.prefix))
        };
        let flush_label = app.slot_budget_display().map_or_else(
            || pct(extra[11]),
            |(_, flush, _, held)| text!(arena, "{}{flush:.1}%", if held { "~" } else { "" }),
        );
        let mut spans = vec![
            Span::styled(" IPC ", Theme::dim()),
            Span::styled(
                fmt(extra[1], 2),
                selected_style(app.overview_selected == Some(extra[1].name), Theme::GREEN),
            ),
            Span::styled("  CPI ", Theme::dim()),
            Span::styled(
                fmt(extra[0], 2),
                selected_style(app.overview_selected == Some(extra[0].name), Theme::CYAN),
            ),
            Span::styled("  Ret ", Theme::dim()),
            Span::styled(
                pct(extra[2]),
                selected_style(app.overview_selected == Some(extra[2].name), Theme::GREEN),
            ),
            Span::styled("  Flush ", Theme::dim()),
            Span::styled(
                flush_label,
                selected_style(app.overview_selected == Some(extra[11].name), STALL_BR),
            ),
            Span::styled(
                text!(arena, " (raw disp {})", pipeline_value(arena, pipeline[3])),
                Theme::dim(),
            ),
        ];
        if area.width >= 90 {
            spans.extend([
                Span::styled(
                    text!(arena, "  {} GHz", fmt(extra[3], 2)),
                    Theme::fg_style(),
                ),
                Span::styled(text!(arena, "  Active {}", pct(extra[4])), Theme::dim()),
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
            cell.set_char(' ')
                .set_style(Style::default().fg(Theme::FG_DIM).bg(STALL_TRACK_BG));
        }
    }
}

// Paint labels onto the existing track without changing the geometry or background.
fn track_label(frame: &mut Frame, area: Rect, start: usize, label: &str, neutral_color: Color) {
    if area.is_empty() {
        return;
    }
    let buf = frame.buffer_mut();
    for (i, ch) in label.chars().enumerate() {
        let x = start + i;
        if x >= usize::from(area.width) {
            break;
        }
        let cell = &mut buf[(area.x + x as u16, area.y)];
        let fg =
            if cell.bg == STALL_TRACK_BG || cell.bg == Theme::BG_ROW_HI || cell.bg == Theme::BLUE {
                neutral_color
            } else {
                Theme::BG
            };
        cell.set_char(ch)
            .set_style(Style::default().fg(fg).add_modifier(Modifier::BOLD));
    }
}

fn render_measured(frame: &mut Frame, mut area: Rect, p: &[PipelineRow]) {
    text_arena::with_text_arena(|arena| {
        let top = p[PIPELINE_SUMMARY_LEN..]
            .iter()
            .filter_map(|row| row.live.map(|v| (row.short, v)))
            .max_by(|a, b| a.1.total_cmp(&b.1));
        let top = top.map_or("N/A", |(name, v)| {
            if v == 0.0 {
                "0.0%"
            } else {
                text!(arena, "{name} {v:.1}%")
            }
        });
        let header = take(&mut area, 1);
        text_line(
            frame,
            header,
            Line::from(vec![
                Span::styled(" STALLS observed  ", Theme::bright()),
                Span::styled(
                    text!(arena, "FE {}", pipeline_value(arena, p[0])),
                    Style::default().fg(Color::Rgb(94, 196, 242)),
                ),
                Span::styled(
                    text!(
                        arena,
                        "  BE {} {}",
                        pipeline_value(arena, p[1]),
                        pipeline_value(arena, p[2])
                    ),
                    Style::default().fg(STALL_DRAM),
                ),
                Span::styled(text!(arena, "  Top Q: {top}"), Theme::dim()),
                Span::styled("  • overlap allowed", Theme::dim()),
            ]),
        );
        render_opposing_stall_bar(frame, take(&mut area, 1), p[0].live, p[1].live, p[2].live);
    });
}

fn render_slots(
    frame: &mut Frame,
    mut area: Rect,
    extra: &[ExtraRow],
    p: &[PipelineRow],
    app: &App,
) {
    let (ret, flush, undisp, held) = app.slot_budget_display().map_or_else(
        || {
            (
                extra[2]
                    .live
                    .filter(|_| app.snapshot.core_metrics.retiring.exact),
                None,
                None,
                false,
            )
        },
        |(ret, flush, undisp, held)| (Some(ret), Some(flush), Some(undisp), held),
    );
    let cue = if held {
        "Held slot budget · awaiting coherent sample"
    } else {
        undispatched_cue(ret, undisp, p[0].live, p[1].live)
    };
    text_arena::with_text_arena(|arena| {
        let fmt = |v: Option<f64>| {
            v.map_or("N/A", |v| {
                text!(arena, "{}{v:.1}%", if held { "~" } else { "" })
            })
        };
        let ops = |v: Option<f64>| v.map_or("N/A", |v| text!(arena, "{:.2}", v * 0.06));
        text_line(
            frame,
            take(&mut area, 1),
            Line::from(vec![
                Span::styled(" 6-WIDE SLOTS  ", Theme::bright()),
                Span::styled(text!(arena, "Ret {}", fmt(ret)), Theme::green()),
                Span::styled(
                    text!(arena, "  Flush {}", fmt(flush)),
                    Style::default().fg(STALL_BR),
                ),
                Span::styled(text!(arena, "  Undispatched {}", fmt(undisp)), Theme::dim()),
                Span::styled("  | 55% guide", Theme::dim()),
            ]),
        );
        render_slot_budget_bar(frame, take(&mut area, 1), ret, flush, held);
        text_line(
            frame,
            take(&mut area, 1),
            Line::styled(
                text!(
                    arena,
                    " {cue}  │ Ret {} · Flush {} · Undisp {} ops/cyc",
                    ops(ret),
                    ops(flush),
                    ops(undisp)
                ),
                Theme::dim(),
            ),
        );
    });
}

/// Both ratio labels live on the same full-height track, even for zero or N/A.
fn render_ratio(
    frame: &mut Frame,
    area: Rect,
    labels: (&str, &str),
    value: Option<f64>,
    colors: (Color, Color),
    mpki: Option<(Option<f64>, Option<f64>)>,
) {
    if area.is_empty() {
        return;
    }
    text_arena::with_text_arena(|arena| {
        let width = usize::from(area.width);
        let value = value.filter(|v| (0.0..=100.0).contains(v));
        let split = value.map(|v| (v * width as f64 / 100.0).round() as usize);
        for x in 0..width {
            let (symbol, fg, bg) = match split {
                Some(n) if x < n => (' ', Theme::BG, colors.0),
                Some(_) if colors.1 == Theme::BLUE => ('▒', Theme::BLUE, STALL_TRACK_BG),
                Some(_) => (' ', Theme::FG_BRIGHT, colors.1),
                None => (' ', Theme::FG_DIM, STALL_TRACK_BG),
            };
            frame.buffer_mut()[(area.x + x as u16, area.y)]
                .set_char(symbol)
                .set_style(Style::default().fg(fg).bg(bg));
        }
        let precision = usize::from(labels.0 == "L3 Hit");
        let l = value.map_or("N/A", |v| text!(arena, "{v:.precision$}%"));
        let r = value.map_or("N/A", |v| text!(arena, "{:.precision$}%", 100.0 - v));
        let left = text!(arena, "{} {l}", labels.0);
        let right = text!(arena, "{} {r}", labels.1);
        let (left, right) = if let Some((Some(a), Some(b))) = mpki {
            let l = text!(arena, "{left} ({a:.1}/k)");
            let r = text!(arena, "{right} ({b:.1}/k)");
            if l.len() + r.len() < width {
                (l, r)
            } else {
                (left, right)
            }
        } else {
            (left, right)
        };
        let right_start = width.saturating_sub(right.chars().count());
        if left.chars().count() < right_start {
            track_label(frame, area, 0, left, Theme::FG_BRIGHT);
            track_label(frame, area, right_start, right, Theme::FG_BRIGHT);
        } else {
            track_label(frame, area, 0, left, Theme::FG_BRIGHT);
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
                " BACKEND RESOURCE PRESSURE  % dispatch-stall cycles; overlap"
            } else {
                " BACKEND RESOURCE PRESSURE"
            },
            Theme::bright(),
        ),
    );
    if !p.iter().any(|r| r.enabled) {
        text_line(
            frame,
            take(&mut area, 1),
            Line::styled(" m: enable Backend 6Q", Theme::dim()),
        );
        return;
    }
    let columns = if area.width >= 62 { 2 } else { 1 };
    let visible = usize::from(area.height) * columns;
    // Mirror load/store queues against INT/AGU and FP resources; ROB is a stall proxy.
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
                Some(v) if v >= 45.0 => Theme::RED,
                Some(v) if v >= 20.0 => Theme::ORANGE,
                Some(v) if v >= 12.0 => Theme::YELLOW,
                _ => Color::Rgb(0x48, 0x51, 0x63),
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
                let fg = if cell.bg == color && color != Color::Rgb(0x48, 0x51, 0x63) {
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

    if app.overview_detail == Some(SOURCES_VIEW) {
        text_line(
            frame,
            take(&mut area, 1),
            Line::styled(
                format!(
                    " SOURCES  ↑↓ select  Enter history  Esc Overview{}",
                    app.overview_selected
                        .map_or(String::new(), |n| format!("  |  {n}"))
                ),
                Theme::bright(),
            ),
        );
        render_model_summary(frame, take(&mut area, 1), app, &stall_rows);
        let throughput = &app.snapshot.core_metrics.throughput;
        let inst = if throughput.inst_per_sec_valid {
            format_rate(throughput.inst_per_sec)
        } else {
            "N/A".to_owned()
        };
        let cyc = if throughput.cyc_per_sec_valid {
            format_rate(throughput.cyc_per_sec)
        } else {
            "N/A".to_owned()
        };
        text_line(
            frame,
            take(&mut area, 1),
            Line::styled(format!(" Inst {inst}  Cyc {cyc}"), Theme::dim()),
        );
        let footer = Rect::new(
            area.x,
            area.y + area.height.saturating_sub(1),
            area.width,
            u16::from(area.height > 0),
        );
        area.height = area.height.saturating_sub(1);
        render_tables(frame, area, app, &stall_rows, &uarch_rows);
        render_footer(frame, footer, app);
        return;
    }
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
    let resource_height = if pipeline[PIPELINE_SUMMARY_LEN..].iter().any(|r| r.enabled) {
        if area.width >= 62 {
            4
        } else {
            7
        }
    } else {
        2
    };
    let pair_height = if area.width >= 62 { 1 } else { 2 };
    let keep = selected_height + 1;
    let rule_height = u16::from(total_height >= 21);
    // Reserve the essential panels and at least ten graph rows (including
    // headers) whenever the viewport permits. Optional legacy details must
    // not consume that graph budget; they remain reachable via metric detail.
    let fixed = 1 + 1 + rule_height + 3 + 2 + 3 + 1;
    let extras = pair_height + resource_height;
    const MIN_GRAPH_HEIGHT: u16 = 10;
    let remaining = total_height.saturating_sub(fixed + keep);
    let show_extras = remaining >= MIN_GRAPH_HEIGHT + extras;
    let graph_height = remaining.saturating_sub(if show_extras { extras } else { 0 });
    if graph_height >= 2 {
        render_graphs(
            frame,
            take(&mut area, graph_height),
            app,
            &pipeline,
            base_rates.as_ref(),
        );
    }
    let h = area.height.saturating_sub(keep).min(1);
    render_kpis(frame, take(&mut area, h), app, &extra, &pipeline);
    let h = area.height.saturating_sub(keep).min(1);
    render_model_summary(frame, take(&mut area, h), app, &stall_rows);
    if rule_height > 0 {
        let h = area.height.saturating_sub(keep).min(1);
        render_h_rule(frame, take(&mut area, h));
    }
    let h = area.height.saturating_sub(keep).min(3);
    render_cpi_stack(frame, take(&mut area, h), app, &stall_rows);
    let h = area.height.saturating_sub(keep).min(2);
    render_measured(frame, take(&mut area, h), &pipeline);
    let h = area.height.saturating_sub(keep).min(3);
    render_slots(frame, take(&mut area, h), &extra, &pipeline, app);
    let h = area.height.saturating_sub(keep).min(1);
    render_cache_strip(frame, take(&mut area, h), &extra);
    if show_extras {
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
        let (left, right) = if pair_area.width >= 62 {
            split_two_graphs(frame, pair_area)
        } else {
            (take(&mut pair_area, 1), take(&mut pair_area, 1))
        };
        render_ratio(
            frame,
            left,
            ("OpCache", "Legacy"),
            op,
            (STALL_L2I, Theme::BG_ROW_HI),
            None,
        );
        render_ratio(
            frame,
            right,
            ("DR Dem", "HWPF"),
            extra[9].live,
            (STALL_DRAM, Theme::BLUE),
            dram_mpki,
        );
        let rh = area.height.saturating_sub(keep).min(resource_height);
        render_resources(
            frame,
            take(&mut area, rh),
            app,
            &pipeline[PIPELINE_SUMMARY_LEN..],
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
        if advisor.evidence_gate_passed {
            text_line(
                frame,
                take(&mut area, 1),
                Line::styled(
                    text!(arena, " {}: {}", advisor.verdict_label, advisor.proof),
                    Theme::bright(),
                ),
            );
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
    } else {
        ipc_stats.push(Span::styled("N/A (No-PMU Win32-Only)", Theme::dim()));
    }

    let ipc_max = app
        .history
        .ipc
        .iter()
        .flatten()
        .filter(|v| v.is_finite() && *v >= 0.0)
        .fold(1.5_f64, f64::max);
    let ipc_max = (ipc_max * 2.0).ceil() / 2.0;
    render_braille_fixed_plot(
        frame,
        left,
        BraillePlot {
            title: "IPC",
            stats: ipc_stats,
            history: &app.history.ipc,
            enabled: pmu,
            color: Theme::GREEN,
            min_val: Some(0.0),
            min_span: 0.15,
            baseline: base
                .and_then(|b| b.available.contains("ipc").then_some(b.ipc))
                .filter(|_| pmu),
            axis_decimals: Some(1),
        },
        (0.0, ipc_max),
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
            history(pipeline[2]),
            vec![
                Span::styled(
                    text!(arena, "FE {}", pipeline_value(arena, fe)),
                    Style::default().fg(Color::Rgb(94, 196, 242)),
                ),
                Span::styled("  ", Theme::dim()),
                Span::styled(
                    text!(
                        arena,
                        "BE {} {}",
                        pipeline_value(arena, be),
                        pipeline_value(arena, pipeline[2])
                    ),
                    Style::default().fg(Theme::RED),
                ),
            ],
        );
    });
}

/// Keep the modeled stack tiers in a fixed semantic order across opposing groups.
/// Fetch (outer -> inner): `L3+`, `L2`; Data (inner -> outer): `L2`, `L3`, `DRAM`;
/// Control rail: `iTLB`, `dTLB`, `BR`.
pub(super) fn stack_order(row: &StallRow) -> Option<usize> {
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

pub(super) fn resolve_tui_gear(app: &App, demand: f64) -> (f64, bool) {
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

pub(super) fn gear_color(ceiling: f64, clipped: bool) -> Color {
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

// Tier values share the same absolute CPI span. Percent labels are shares
// of the observed model; absent tiers are never painted as measured zero.
fn render_cpi_stack(frame: &mut Frame, mut area: Rect, app: &App, stall_rows: &[StallRow]) {
    if area.is_empty() {
        return;
    }
    let mut values = [None; 8];
    if !app.no_pmu && app.snapshot.pmu_unavailable_reason.is_none() {
        for row in stall_rows {
            if let Some(i) = stack_order(row) {
                values[i] = row.cpi;
            }
        }
    }
    let sum = |range: std::ops::Range<usize>| values[range].iter().flatten().copied().sum::<f64>();
    let fetch = sum(0..2);
    let data = sum(2..5);
    let tlb = sum(5..7);
    let br = sum(7..8);
    let total = fetch + data + tlb + br;
    let has = |range: std::ops::Range<usize>| values[range].iter().any(Option::is_some);
    let share = |v: f64| if total > 0.0 { v / total * 100.0 } else { 0.0 };
    let demand = (fetch + data).max(tlb + br);
    let (gear, clipped) = resolve_tui_gear(app, demand);
    let effective = gear.max(demand).max(0.01);
    let partial =
        values.iter().any(Option::is_some) && !app.snapshot.core_metrics.cpi_stack.modeled_complete;
    let actual = &app.snapshot.core_metrics.cpi_stack;
    let exc = observed(actual.actual_cpi_valid.then_some(actual.actual_cpi))
        .filter(|_| values.iter().any(Option::is_some))
        .filter(|a| !partial || total - a > 0.005)
        .and_then(|a| checked_ratio((total - a).max(0.0) * 100.0, total))
        .map_or_else(
            || "Exc N/A".to_owned(),
            |v| format!("Exc {}{v:.0}%", if partial { "≥" } else { "~" }),
        );
    let group = |name, value, present| {
        if present {
            format!("{name} {:.0}% ({value:.2}c)", share(value))
        } else {
            format!("{name} N/A")
        }
    };
    let mut left = vec![
        Span::styled(" PRESSURE ", Theme::bright()),
        Span::styled(
            group("FETCH", fetch, has(0..2)),
            Style::default().fg(STALL_L2I_MISS),
        ),
    ];
    if partial {
        left.push(Span::styled(" (partial)", Theme::dim()));
    }
    left.push(Span::styled(format!("  {exc}"), Theme::dim()));
    let right = vec![
        Span::styled(
            group("DATA", data, has(2..5)),
            Style::default().fg(STALL_DRAM),
        ),
        Span::styled(
            format!(
                "  Gear {gear:.1}c{} (g)",
                if clipped {
                    "!"
                } else if app.stall_gear_lock != StallGearLock::Auto {
                    " L"
                } else {
                    ""
                }
            ),
            Style::default().fg(gear_color(gear, clipped)),
        ),
    ];
    let gap = usize::from(area.width).saturating_sub(spans_width(&left) + spans_width(&right));
    left.push(Span::raw(" ".repeat(gap.max(1))));
    left.extend(right);
    text_line(frame, take(&mut area, 1), Line::from(left));
    let bar = take(&mut area, 1);
    let width = usize::from(bar.width);
    let cells = |v: f64| {
        (v / effective * width as f64)
            .round()
            .clamp(0.0, width as f64) as usize
    };
    let paint =
        |target: &mut [BarCell], start: usize, end: usize, idx: usize, color: Color, tag: &str| {
            if start >= end || end > target.len() {
                return;
            }
            let half_height = matches!(idx, 1 | 2);
            let (fg, bg) = if half_height {
                (color, STALL_TRACK_BG)
            } else {
                (Theme::BG, color)
            };
            if half_height {
                // Terminal cells offer 50% rather than 58% height. Use the
                // lower half block and alternate dim hatching for the L2 tiers.
                for (offset, cell) in target[start..end].iter_mut().enumerate() {
                    let shade = if offset % 2 == 0 {
                        color
                    } else {
                        match color {
                            Color::Rgb(r, g, b) => Color::Rgb(r / 2, g / 2, b / 2),
                            _ => color,
                        }
                    };
                    *cell = BarCell::new('▄', shade, bg, false);
                }
            } else {
                target[start..end].fill(BarCell::new(' ', fg, bg, true));
            }
            if let Some(value) = values[idx] {
                let label = format!("{tag} {:.0}%", share(value));
                let small = format!("{:.0}%", share(value));
                let label = if label.len() <= end - start {
                    &label
                } else {
                    &small
                };
                paint_centered_label(target, start, end - start, label, fg, bg, true);
            }
        };
    let mut track = vec![BarCell::new(' ', Theme::FG_DIM, STALL_TRACK_BG, false); width];
    let fetch_end = cells(fetch);
    let f0 = cells(values[0].unwrap_or(0.0)).min(fetch_end);
    let data_start = width.saturating_sub(cells(data)).max(fetch_end);
    let d3 = width
        .saturating_sub(cells(values[4].unwrap_or(0.0)))
        .max(data_start);
    let d2 = width
        .saturating_sub(cells(values[3].unwrap_or(0.0) + values[4].unwrap_or(0.0)))
        .clamp(data_start, d3);
    paint(&mut track, 0, f0, 0, STALL_L2I_MISS, "L3+");
    paint(&mut track, f0, fetch_end, 1, STALL_L2I, "L2");
    paint(&mut track, data_start, d2, 2, STALL_L2D, "L2");
    paint(&mut track, d2, d3, 3, STALL_LLC, "L3");
    paint(&mut track, d3, width, 4, STALL_DRAM, "DR");
    if width > 0 && !app.no_pmu && app.snapshot.pmu_unavailable_reason.is_none() {
        for (ghost, reverse, color) in [
            (
                app.snapshot.stall_dynamics.fetch_ghost_cpi,
                false,
                STALL_GHOST_FETCH,
            ),
            (
                app.snapshot.stall_dynamics.data_ghost_cpi,
                true,
                STALL_GHOST_DATA,
            ),
        ] {
            if let Some(v) = observed(ghost).filter(|v| *v > 0.0) {
                let x = cells(v).min(width - 1);
                let x = if reverse { width - 1 - x } else { x };
                // Place ghost markers at the actual position, retaining the fill.
                track[x] = BarCell::new('┃', color, track[x].bg, true);
            }
        }
    }
    text_line(frame, bar, Line::from(cells_to_spans(&track)));

    let rail = take(&mut area, 1);
    let mut ctrl = vec![BarCell::new(' ', Theme::FG_DIM, STALL_TRACK_BG, false); width];
    let i_end = cells(values[5].unwrap_or(0.0));
    let t_end = cells(tlb).max(i_end);
    let b_start = width.saturating_sub(cells(br)).max(t_end);
    paint(&mut ctrl, 0, i_end, 5, STALL_ITLB, "iTLB");
    paint(&mut ctrl, i_end, t_end, 6, STALL_DTLB, "dTLB");
    paint(&mut ctrl, b_start, width, 7, STALL_BR, "BR");
    text_line(frame, rail, Line::from(cells_to_spans(&ctrl)));
    let tlabel = if has(5..7) {
        format!("TLB {:.0}%", share(tlb))
    } else {
        "TLB N/A".into()
    };
    let blabel = if has(7..8) {
        format!("BR {:.0}%", share(br))
    } else {
        "BR N/A".into()
    };
    if t_end < tlabel.len() && tlabel.len() + blabel.len() < width {
        track_label(frame, rail, 0, &tlabel, STALL_DTLB);
    }
    if width - b_start < blabel.len() && tlabel.len() + blabel.len() < width {
        track_label(frame, rail, width - blabel.len(), &blabel, STALL_BR);
    }
}

// One cache strip, preserving the actual observed L3 hit/miss geometry.
fn render_cache_strip(frame: &mut Frame, strip: Rect, extra: &[ExtraRow]) {
    if strip.is_empty() {
        return;
    }
    let fmt = |name: &str, value: Option<f64>, precision: usize| {
        value.map_or_else(
            || format!("{name} N/A"),
            |v| format!("{name} {v:.precision$}%"),
        )
    };
    let left = format!(" {}  ", fmt("L2i Hit", extra[5].live, 0));
    let right = format!(
        "  {}  {}",
        fmt("L2d Hit", extra[7].live, 0),
        fmt("L1d Hit", extra[8].live, 1)
    );
    let lw = left.chars().count() as u16;
    let rw = right.chars().count() as u16;
    if strip.width > lw + rw + 12 {
        text_line(
            frame,
            Rect::new(strip.x, strip.y, lw, 1),
            Line::styled(left, Theme::dim()),
        );
        let mid = Rect::new(strip.x + lw, strip.y, strip.width - lw - rw, 1);
        render_ratio(
            frame,
            mid,
            ("L3 Hit", "Miss"),
            extra[6].live,
            (STALL_L2I_MISS, STALL_DRAM),
            None,
        );
        text_line(
            frame,
            Rect::new(strip.x + strip.width - rw, strip.y, rw, 1),
            Line::styled(right, Theme::dim()),
        );
    } else {
        text_line(
            frame,
            strip,
            Line::styled(
                format!("{}{}{}", left, fmt("L3 Hit", extra[6].live, 1), right),
                Theme::dim(),
            ),
        );
    }
}

fn render_model_summary(frame: &mut Frame, area: Rect, app: &App, rows: &[StallRow]) {
    let mut groups = [
        ("BR", 0.0, STALL_BR),
        ("TLB", 0.0, STALL_DTLB),
        ("FETCH", 0.0, STALL_L2I_MISS),
        ("DATA", 0.0, STALL_DRAM),
    ];
    let mut any = false;
    for row in rows.iter().filter(|r| stack_order(r).is_some()) {
        if let Some(v) = row.cpi {
            any = true;
            let i = match row.group {
                StallGroup::Branch => 0,
                StallGroup::Translation => 1,
                StallGroup::Fetch => 2,
                StallGroup::Data => 3,
                StallGroup::Auxiliary => continue,
            };
            groups[i].1 += v;
        }
    }
    let stack = &app.snapshot.core_metrics.cpi_stack;
    let modeled = any.then(|| groups.iter().map(|g| g.1).sum::<f64>());
    let actual = observed(
        (!app.no_pmu && app.snapshot.pmu_unavailable_reason.is_none() && stack.actual_cpi_valid)
            .then_some(stack.actual_cpi),
    );
    let complete = any && stack.modeled_complete;
    let hidden = actual
        .zip(modeled)
        .filter(|(a, m)| complete || m - a > 0.005)
        .and_then(|(a, m)| checked_ratio((m - a).max(0.0) * 100.0, m));
    let exc = hidden.map_or("Exc N/A".into(), |v| {
        format!("Exc {}{v:.0}%", if complete { "~" } else { "≥" })
    });
    let bound = dominant_pressure(&groups).map_or(
        if complete {
            "NONE".into()
        } else {
            "N/A".into()
        },
        |(label, p, _)| {
            if label == "MIXED" {
                label.into()
            } else {
                format!("{label} {p:.0}%")
            }
        },
    );
    text_line(
        frame,
        area,
        Line::styled(
            format!(
                " Stalls {}  Actual {} ({exc})  Bound: {bound}{}",
                modeled.map_or("N/A".into(), |v| format!("~{v:.2}c")),
                actual.map_or("N/A".into(), |v| format!("{v:.2}c")),
                if any && !complete { " (partial)" } else { "" }
            ),
            Theme::dim(),
        ),
    );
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
        app.overview_detail = Some(SOURCES_VIEW);
        let sources = rows(&render_buf(&app, 140, 28)).join("\n");
        assert!(sources.contains("Inst 0/s"));
        assert!(sources.contains("Cyc 2.50G/s"));
        app.overview_detail = None;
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
        assert!(text.contains("STALLS observed"), "{text}");
        assert!(text.contains("FE 0.0%"), "{text}");
        assert!(text.contains("BE ≥21.0% ≤35.0%"), "{text}");
        assert!(text.contains("≤35.0%"), "{text}");
        assert!(text.contains("Flush N/A"), "{text}");
        assert!(!text.contains("STALL SOURCE"), "{text}");
        app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE));
        assert!(rows(&render_buf(&app, 140, 38))
            .join("\n")
            .contains("STALL SOURCE"));
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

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
        m.backend_queues6.retire_pct = Some(20.0);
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
        let measured = row("STALLS observed");
        let pressure = row("PRESSURE ");
        let resource = row("BACKEND RESOURCE PRESSURE");
        assert!(row("FE / BE") < pressure);
        assert!(pressure < measured && measured < row("6-WIDE SLOTS"));
        assert!(row("6-WIDE SLOTS") < row("OpCache") && row("OpCache") < resource);
        let bar_y = (measured + 1) as u16;
        let half = buf.area.width / 2;
        assert!((0..half).any(|x| buf[(x, bar_y)].bg == Color::Rgb(94, 196, 242)));
        assert!((half..buf.area.width).any(|x| buf[(x, bar_y)].bg == Theme::RED));
        assert!((half..buf.area.width).any(|x| buf[(x, bar_y)].symbol() == "▒"));
        // The left load gauge is 50% red and the right ALU gauge 30% yellow.
        let gauge_y = (resource + 1) as u16;
        assert!(text[resource + 1].contains("Load queue"));
        assert!(text[resource + 1].contains("INT/AGU"));
        assert!((0..half).any(|x| buf[(x, gauge_y)].bg == Theme::RED));
        assert!((half..buf.area.width).any(|x| buf[(x, gauge_y)].bg == Theme::ORANGE));
        // Even a compressed viewport preserves the selected metric identity.
        app.overview_selected = Some("Store queue stall");
        assert!(rows(&render_buf(&app, 48, 12))
            .join("\n")
            .contains("Store queue stall"));
    }

    #[test]
    fn overview_full_width_stalls_and_compact_panel_order() {
        let mut app = app();
        app.enabled_packs = PresetId::KitchenSink.packs().to_vec();
        app.set_cpu_family(None);
        let m = &mut app.snapshot.core_metrics.pipeline_stalls;
        m.frontend_pct = Some(70.0);
        m.backend_lower_pct = Some(55.0);
        m.backend_upper_pct = Some(65.0);
        m.speculation_ops_pct = Some(10.0);
        for (width, height) in [(100, 27), (100, 30), (140, 43)] {
            let buffer = render_buf(&app, width, height);
            let text = rows(&buffer);
            let row =
                |needle: &str| text.iter().position(|line| line.contains(needle)).unwrap() as u16;
            let measured = row("STALLS observed");
            let pressure = row("PRESSURE ");
            assert_eq!(measured, pressure + 3);
            assert!(measured < row("6-WIDE SLOTS"));
            let headline = row("  CPI ");
            assert!(headline - row("FE / BE") >= 10, "{}", text.join("\n"));
            assert!(row("6-WIDE SLOTS") < row("L2i Hit"));
            if height == 43 {
                assert!(row("L2i Hit") < row("OpCache"));
                assert!(row("OpCache") < row("BACKEND RESOURCE PRESSURE"));
            } else {
                assert!(!text
                    .iter()
                    .any(|line| line.contains("BACKEND RESOURCE PRESSURE")
                        || line.contains("OpCache")));
            }
            assert!(text.join("\n").contains("overlap allowed"));
            assert!(!text.join("\n").contains("STALL SOURCE"));
            assert!(!text.join("\n").contains("MICRO-ARCH"));
            let y = measured + 1;
            assert_eq!(buffer[(0, y)].bg, Color::Rgb(94, 196, 242));
            assert_eq!(buffer[(width - 1, y)].bg, Theme::RED);
            assert!((0..width).any(|x| buffer[(x, y)].bg == Theme::MAGENTA));
            assert!(text.join("\n").contains("Unmeasured"));
        }
    }

    #[test]
    fn narrow_overview_prioritizes_graphs_and_keeps_hidden_resources_reachable() {
        let mut app = app();
        app.enabled_packs = PresetId::KitchenSink.packs().to_vec();
        app.set_cpu_family(None);
        app.snapshot.core_metrics.backend_queues6.store_queue_pct = Some(42.0);
        record_history(&mut app);
        app.overview_selected = Some("Store queue stall");

        for (width, height) in [(100, 27), (58, 31)] {
            let text = rows(&render_buf(&app, width, height));
            let row = |needle: &str| {
                text.iter()
                    .position(|line| line.contains(needle))
                    .unwrap_or_else(|| panic!("missing {needle}: {}", text.join("\n")))
            };
            assert!(row("  CPI ") - row("FE / BE") >= 10);
            assert!(row("PRESSURE ") < row("STALLS observed"));
            assert!(row("STALLS observed") < row("6-WIDE SLOTS"));
            assert!(row("6-WIDE SLOTS") < row("L2i Hit"));
            assert!(row("L2i Hit") < row("Store queue stall"));
            assert!(!text
                .iter()
                .any(|line| line.contains("BACKEND RESOURCE PRESSURE")));
        }
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let detail = rows(&render_buf(&app, 58, 31)).join("\n");
        assert!(detail.contains("Store queue stall history (%)"), "{detail}");
        assert!(detail.contains("Live 42.000 %"), "{detail}");
    }

    #[test]
    fn overview_resource_gauges_are_independent_and_selectable() {
        let mut app = app();
        app.enabled_packs = PresetId::KitchenSink.packs().to_vec();
        app.set_cpu_family(None);
        let queues = &mut app.snapshot.core_metrics.backend_queues6;
        queues.retire_pct = Some(0.0);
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
            "ROB",
            "INT/AGU",
            "FP sched",
            "Load queue",
            "Store queue",
            "IntPRF",
        ] {
            assert!(view.contains(label), "{view}");
        }
        assert!(view.contains("ROB"), "{view}");
        app.overview_selected = Some("Integer physical register stall");
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let detail = rows(&render_buf(&app, 100, 24)).join("\n");
        assert!(detail.contains("Live 55.000 %"), "{detail}");
        assert!(
            detail.contains("Integer physical register stall history (%)"),
            "{detail}"
        );
        app.overview_detail = None;
        app.enabled_packs = PresetId::Balanced.packs().to_vec();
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
            .position(|row| row.contains(" PRESSURE "))
            .unwrap() as u16
            + 1;
        let ctrl_y = top_y + 1;

        // Top row of 2-row main bar has deep outer walls only: Gold L3+ left, Orange L3 + Rose DRAM right.
        let mut top_colors = Vec::new();
        for x in 0..buf.area.width {
            let cell = &buf[(x, top_y)];
            let bg = if [STALL_L2I, STALL_L2D].contains(&cell.fg) {
                cell.fg
            } else {
                cell.bg
            };
            if [STALL_L2I_MISS, STALL_L2I, STALL_L2D, STALL_LLC, STALL_DRAM].contains(&bg)
                && top_colors.last() != Some(&bg)
            {
                top_colors.push(bg);
            }
        }
        assert_eq!(
            top_colors,
            vec![STALL_L2I_MISS, STALL_L2I, STALL_L2D, STALL_LLC, STALL_DRAM]
        );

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
            text[top_y as usize].contains("L2 11%"),
            "{}",
            text[top_y as usize]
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
        assert!(joined.contains("Gear 4.0c"), "{joined}");
        app.overview_detail = Some(SOURCES_VIEW);
        let joined = rows(&render_buf(&app, 180, 34)).join("\n");
        assert!(joined.contains("Bound: DATA 43%"), "{joined}");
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
        app.overview_detail = Some(SOURCES_VIEW);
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
        app.overview_detail = Some(SOURCES_VIEW);
        let text = rows(&render_buf(&app, 128, 30)).join("\n");
        assert!(text.contains("Actual N/A (Exc N/A)"), "{text}");
        app.overview_detail = None;
        let text = rows(&render_buf(&app, 128, 30)).join("\n");
        assert!(text.contains("Gear 2.5c"), "{text}");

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
        assert!(clipped_text.contains("Gear 1.0c!"), "{clipped_text}");

        // Compact height (<28) uses 1-row main bar without panicking.
        let compact = rows(&render_buf(&app, 100, 22)).join("\n");
        assert!(compact.contains("FETCH"), "{compact}");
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
        assert!(joined.contains("BR 25%"), "{joined}");
        assert!(joined.contains("DATA 75%"), "{joined}");
        app.overview_detail = Some(SOURCES_VIEW);
        let joined = rows(&render_buf(&app, 136, 30)).join("\n");
        assert!(joined.contains("Stalls ~2.00c"), "{joined}");
        assert!(joined.contains("Actual 1.00c (Exc ~50%)"), "{joined}");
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

        let compact = rows(&render_buf(&app, 140, 34)).join("\n");
        assert!(compact.contains("FETCH") && compact.contains("L3+"));
        app.overview_detail = Some(SOURCES_VIEW);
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
            ks_text.contains("FETCH") && ks_text.contains("DATA"),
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
            (0..ks_buf.area.width).any(|x| ks_buf[(x, strip_y)].bg == STALL_L2I_MISS)
                && (0..ks_buf.area.width).any(|x| ks_buf[(x, strip_y)].bg == STALL_DRAM),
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
            fallback_text.contains("L3 Hit 86.4%") && fallback_text.contains("Miss 13.6%"),
            "Free-Base fallback should render L3 Hit/Miss bar when no stall tiers exist: {fallback_text}"
        );
    }
}
