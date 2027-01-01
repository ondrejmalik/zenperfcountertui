//! Tab 3: Cache & Memory — 3-column hardware flowchart (`L1 -> L2 -> L3 -> DRAM`)
//! with Demand vs. HWPF split bars, conditional HWPF/baseline collapsing, optional `+CPI`
//! stall overlay (`v`), and Split-2 Braille graphs (`DRAM MPKI │ L3 Miss Latency ns`).

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
    Frame,
};
use zen2top_platform::core::{
    baseline::{BaselineSnapshot, DerivedBaselineRates},
    csv_parser::{checked_ratio, checked_raw_count, CounterId},
    packs::MetricPack,
};

use super::text_arena::{rate, repeat, text, with_text_arena};
use bumpalo::Bump;

use super::{
    app::{App, LiveSnapshot, WorkerCommand},
    braille::{render_braille_plot, split_two_graphs, BraillePlot},
    chrome::{format_delta_span, render_h_rule, severity_style, Theme},
};

// Palette aligned with Tab 1 Overview's Opposing Bookends stall stack & Cache target design.
pub(super) const CARD_BG: Color = Color::Rgb(0x0d, 0x10, 0x15);
pub(super) const CARD_BORDER: Color = Color::Rgb(0x30, 0x38, 0x46);
pub(super) const DRAM_BG: Color = Color::Rgb(0x16, 0x0f, 0x13);
pub(super) const DRAM_BORDER: Color = Color::Rgb(0x8c, 0x34, 0x44);
pub(super) const DRAM_DIVIDER: Color = Color::Rgb(0x4c, 0x1e, 0x28);
pub(super) const HWPF_BG: Color = Color::Rgb(0x0c, 0x13, 0x1b);
pub(super) const HWPF_BORDER: Color = Color::Rgb(0x28, 0x5c, 0x7c);

pub(super) const TRACK_BG: Color = Color::Rgb(0x0b, 0x0d, 0x11);
pub(super) const TRACK_FG: Color = Color::Rgb(0x2a, 0x30, 0x3c);
pub(super) const HWPF_HATCH_BG: Color = Color::Rgb(0x12, 0x2a, 0x38);

pub(super) const FETCH_AMBER: Color = Color::Rgb(240, 196, 108);
pub(super) const FETCH_CYAN: Color = Color::Rgb(94, 196, 242);
pub(super) const DATA_PEACH: Color = Color::Rgb(245, 178, 108);
pub(super) const DATA_ORANGE: Color = Color::Rgb(224, 140, 46);
pub(super) const DATA_ROSE: Color = Color::Rgb(240, 100, 114);
pub(super) const HWPF_SKY: Color = Color::Rgb(78, 194, 248);
pub(super) const HIT_EMERALD: Color = Color::Rgb(93, 194, 127);

pub(super) const BADGE_CRIT_FG: Color = Color::Rgb(0xfe, 0xe2, 0xe2);
pub(super) const BADGE_CRIT_BG: Color = Color::Rgb(0x78, 0x20, 0x2e);
pub(super) const BADGE_DEM_FG: Color = Color::Rgb(0xfd, 0xa4, 0xaf);
pub(super) const BADGE_DEM_BG: Color = Color::Rgb(0x3a, 0x16, 0x1e);
pub(super) const BADGE_PF_FG: Color = Color::Rgb(0x7d, 0xd3, 0xfc);
pub(super) const BADGE_PF_BG: Color = Color::Rgb(0x12, 0x2a, 0x38);

pub fn handle_key(app: &mut App, key: KeyEvent, _cmds: &mut Vec<WorkerCommand>) -> bool {
    if key.code == KeyCode::Char('v') {
        app.cache_show_cpi = !app.cache_show_cpi;
        app.set_status(if app.cache_show_cpi {
            "Cache flowchart: +CPI stall overlay ON"
        } else {
            "Cache flowchart: +CPI stall overlay OFF"
        });
        return true;
    }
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

fn measured_baseline(app: &App) -> Option<&BaselineSnapshot> {
    app.active_baseline.as_ref().filter(|b| b.is_measured())
}

pub(super) fn active_baseline_rates(app: &App) -> Option<DerivedBaselineRates> {
    let base = measured_baseline(app)?;
    Some(base.counters.derived_rates(&base.enabled_packs))
}

fn baseline_raw_mpki(
    base: &BaselineSnapshot,
    required_pack: Option<MetricPack>,
    key: &str,
    count: u64,
) -> Option<f64> {
    if let Some(pack) = required_pack {
        if !base.enabled_packs.contains(&pack) {
            return None;
        }
    }
    if !base.counters.has("inst") || !base.counters.has(key) || base.counters.inst == 0 {
        return None;
    }
    checked_ratio(count as f64 * 1000.0, base.counters.inst as f64)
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

fn sum_opt(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x + y),
        (Some(x), None) => Some(x),
        (None, Some(y)) => Some(y),
        (None, None) => None,
    }
}

fn fmt_mpki(arena: &Bump, v: Option<f64>) -> &str {
    observed(v).map_or("N/A", |x| text!(arena, "{x:.2}"))
}

fn fmt_pct(arena: &Bump, v: Option<f64>) -> &str {
    observed(v).map_or("N/A", |x| text!(arena, "{x:.1}%"))
}

fn fmt_rate_opt(arena: &Bump, v: Option<f64>) -> &str {
    observed(v).map_or("N/A", |v| rate(arena, v))
}

/// Inline green/red MPKI delta `(+0.00 / -0.00)` shown only when a measured baseline is active.
fn mpki_delta_spans(
    arena: &Bump,
    live: Option<f64>,
    base: Option<f64>,
    bg: Color,
) -> Vec<Span<'_>> {
    let (Some(live), Some(base)) = (observed(live), observed(base)) else {
        return Vec::new();
    };
    let diff = live - base;
    if !diff.is_finite() {
        return Vec::new();
    }
    let (text, style) = if diff.abs() < 0.005 {
        ("0.00", Theme::dim().bg(bg))
    } else if diff > 0.0 {
        (text!(arena, "+{diff:.2}"), Theme::red().bg(bg))
    } else {
        (text!(arena, "{diff:.2}"), Theme::green().bg(bg))
    };
    vec![
        Span::styled(" (", Theme::dim().bg(bg)),
        Span::styled(text, style),
        Span::styled(")", Theme::dim().bg(bg)),
    ]
}

fn spans_width(spans: &[Span<'_>]) -> usize {
    spans.iter().map(|s| s.content.chars().count()).sum()
}

fn compose_lr_line<'a>(
    arena: &'a Bump,
    width: usize,
    mut left: Vec<Span<'a>>,
    right: Vec<Span<'a>>,
    bg: Color,
) -> Line<'a> {
    let lw = spans_width(&left);
    let rw = spans_width(&right);
    let bg_style = Style::default().bg(bg);
    if width > lw + rw {
        left.push(Span::styled(repeat(arena, ' ', width - lw - rw), bg_style));
    } else if !left.is_empty() && !right.is_empty() && lw + rw < width.saturating_add(1) {
        left.push(Span::styled(" ", bg_style));
    }
    left.extend(right);
    Line::from(left).style(bg_style)
}

fn divider_line(arena: &Bump, width: usize, fg: Color, bg: Color) -> Line<'_> {
    Line::from(Span::styled(
        repeat(arena, '─', width),
        Style::default().fg(fg).bg(bg),
    ))
}

fn single_bar_spans(
    arena: &Bump,
    pct: Option<f64>,
    width: usize,
    fill_ch: char,
    fill_style: Style,
) -> Vec<Span<'_>> {
    if width == 0 {
        return Vec::new();
    }
    let track = Style::default().fg(TRACK_FG).bg(TRACK_BG);
    let Some(pct) = observed(pct) else {
        return vec![Span::styled(repeat(arena, '░', width), track)];
    };
    let clamped = pct.clamp(0.0, 100.0);
    let mut filled = ((clamped / 100.0) * width as f64).round() as usize;
    if clamped > 0.0 && filled == 0 {
        filled = 1;
    }
    filled = filled.min(width);
    let rest = width - filled;
    let mut out = Vec::with_capacity(2);
    if filled > 0 {
        out.push(Span::styled(repeat(arena, fill_ch, filled), fill_style));
    }
    if rest > 0 {
        out.push(Span::styled(repeat(arena, '░', rest), track));
    }
    out
}

fn split_bar_spans(
    arena: &Bump,
    width: usize,
    (first_val, first_ch, first_style): (Option<f64>, char, Style),
    (second_val, second_ch, second_style): (Option<f64>, char, Style),
) -> Vec<Span<'_>> {
    if width == 0 {
        return Vec::new();
    }
    let track = Style::default().fg(TRACK_FG).bg(TRACK_BG);
    let a = observed(first_val).unwrap_or(0.0);
    let b = observed(second_val).unwrap_or(0.0);
    let total = a + b;
    if total <= 0.0 {
        return vec![Span::styled(repeat(arena, '░', width), track)];
    }
    let mut first_w = ((a / total) * width as f64).round() as usize;
    if a > 0.0 && b > 0.0 && width >= 2 {
        first_w = first_w.clamp(1, width - 1);
    } else {
        first_w = first_w.min(width);
    }
    let second_w = width - first_w;
    let mut out = Vec::with_capacity(2);
    if first_w > 0 {
        out.push(Span::styled(repeat(arena, first_ch, first_w), first_style));
    }
    if second_w > 0 {
        out.push(Span::styled(
            repeat(arena, second_ch, second_w),
            second_style,
        ));
    }
    out
}

fn padded_bar_line(width: usize, bar: Vec<Span<'_>>, bg: Color) -> Line<'_> {
    let mut spans = Vec::with_capacity(bar.len() + 2);
    let pad = Style::default().bg(bg);
    if width >= 3 {
        spans.push(Span::styled(" ", pad));
        spans.extend(bar);
        spans.push(Span::styled(" ", pad));
    } else {
        spans.extend(bar);
    }
    Line::from(spans).style(pad)
}

pub(super) struct CacheFlowData {
    pub(super) has_l1l2_ic: bool,
    pub(super) has_l1l2_dc: bool,
    pub(super) has_dc_dem: bool,
    pub(super) has_dc_hwpf: bool,
    pub(super) has_l2_hwpf: bool,
    pub(super) show_cpi: bool,
    pub(super) has_base: bool,

    // FETCH (I-Cache)
    pub(super) l1i_mpki: Option<f64>,
    pub(super) l1i_rate: Option<f64>,
    pub(super) l2i_hit_pct: Option<f64>,
    pub(super) l2i_hit_mpki: Option<f64>,
    pub(super) l2i_miss_pct: Option<f64>,
    pub(super) l2i_to_l3: Option<f64>,
    pub(super) base_l1i: Option<f64>,
    pub(super) cpi_l2i_hit: Option<f64>,
    pub(super) cpi_l2i_miss: Option<f64>,
    pub(super) cpi_fetch: Option<f64>,

    // DATA (D-Cache)
    pub(super) l1d_hit_pct: Option<f64>,
    pub(super) l1d_mpki: Option<f64>,
    pub(super) l1d_rate: Option<f64>,
    pub(super) l2d_hit_pct: Option<f64>,
    pub(super) l2d_hit_mpki: Option<f64>,
    pub(super) l2d_miss_pct: Option<f64>,
    pub(super) l2d_to_l3: Option<f64>,
    pub(super) base_l1d: Option<f64>,
    pub(super) cpi_l2d_hit: Option<f64>,
    pub(super) cpi_data: Option<f64>,

    // L2 HWPF Streamer
    pub(super) l2pf_l3_mpki: Option<f64>,
    pub(super) l2pf_l3_rate: Option<f64>,
    pub(super) l2pf_dram_mpki: Option<f64>,
    pub(super) l2pf_dram_rate: Option<f64>,
    pub(super) l2pf_tot_mpki: Option<f64>,
    pub(super) l2pf_tot_rate: Option<f64>,
    pub(super) l2pf_l3_hit_pct: Option<f64>,
    pub(super) l2pf_dram_pct: Option<f64>,
    pub(super) base_l2pf_dram: Option<f64>,

    // L3 Unified CCX (0-Mux Free)
    pub(super) l3_acc_rate: Option<f64>,
    pub(super) l3_hit_pct: Option<f64>,
    pub(super) l3_miss_pct: Option<f64>,
    pub(super) ccx_miss_mpki: Option<f64>,
    pub(super) ccx_miss_rate: Option<f64>,
    pub(super) base_ccx_miss: Option<f64>,
    pub(super) lat_cyc: Option<f64>,
    pub(super) lat_ns: Option<f64>,

    // D-Cache -> L3 / DRAM
    pub(super) dc_l3_dem: Option<f64>,
    pub(super) dc_l3_pf: Option<f64>,
    pub(super) dc_l3_tot: Option<f64>,
    pub(super) dc_l3_rate: Option<f64>,
    pub(super) dc_l3_share_pct: Option<f64>,
    pub(super) base_dc_l3: Option<f64>,
    pub(super) cpi_dc_l3_dem: Option<f64>,

    pub(super) dc_dram_dem: Option<f64>,
    pub(super) dc_dram_pf: Option<f64>,
    pub(super) dc_dram_tot: Option<f64>,
    pub(super) dc_dram_rate: Option<f64>,
    pub(super) dc_dram_dem_pct: Option<f64>,
    pub(super) base_dc_dram: Option<f64>,
    pub(super) cpi_dc_dram_dem: Option<f64>,
}

impl CacheFlowData {
    pub(super) fn from_app(app: &App, base_rates: Option<&DerivedBaselineRates>) -> Self {
        let snap = &app.snapshot;
        let c = &snap.core_counters;
        let stack = &snap.core_metrics.cpi_stack;
        let base_snap = measured_baseline(app);

        let has_l1l2_ic = app.has_pack(MetricPack::L1L2Ic);
        let has_l1l2_dc = app.has_pack(MetricPack::L1L2Dc);
        let has_dc_dem = app.has_pack(MetricPack::DcDemand);
        let has_dc_hwpf = app.has_pack(MetricPack::DcHwpf);
        let has_l2_hwpf = app.has_pack(MetricPack::L2Hwpf);

        // FETCH (I-Cache)
        let l1i_mpki = has_l1l2_ic
            .then(|| counter_mpki(snap, CounterId::L1IcMiss, c.l1_ic_miss))
            .flatten();
        let l2i_to_l3 = has_l1l2_ic
            .then(|| counter_mpki(snap, CounterId::L2IcMiss, c.l2_ic_miss))
            .flatten();
        let l2i_hit_pct = has_l1l2_ic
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
        let l2i_miss_pct = l2i_hit_pct.map(|h| (100.0 - h).clamp(0.0, 100.0));
        let l2i_hit_mpki = l1i_mpki.zip(l2i_to_l3).map(|(a, b)| (a - b).max(0.0));
        let cpi_l2i_hit = (has_l1l2_ic && stack.l2_ic.valid).then_some(stack.l2_ic.cpi);
        let cpi_l2i_miss = (has_l1l2_ic && stack.l2_ic_l3.valid).then_some(stack.l2_ic_l3.cpi);
        let cpi_fetch = sum_opt(cpi_l2i_hit, cpi_l2i_miss);

        // DATA (D-Cache)
        let l1d_hit_pct = has_l1l2_dc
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
        let l1d_mpki = has_l1l2_dc
            .then(|| counter_mpki(snap, CounterId::L1DcMiss, c.l1_dc_miss))
            .flatten();
        let l2d_to_l3 = has_l1l2_dc
            .then(|| counter_mpki(snap, CounterId::L2DcMiss, c.l2_dc_miss))
            .flatten();
        let l2d_hit_pct = has_l1l2_dc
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
        let l2d_miss_pct = l2d_hit_pct.map(|h| (100.0 - h).clamp(0.0, 100.0));
        let l2d_hit_mpki = l1d_mpki.zip(l2d_to_l3).map(|(a, b)| (a - b).max(0.0));

        // D-Cache -> L3 / DRAM
        let dc_l3_dem = has_dc_dem
            .then(|| counter_mpki(snap, CounterId::DcDemL3, c.dc_dem_l3))
            .flatten();
        let dc_dram_dem = has_dc_dem
            .then(|| counter_mpki(snap, CounterId::DcDemDram, c.dc_dem_dram))
            .flatten();
        let dc_l3_pf = has_dc_hwpf
            .then(|| counter_mpki(snap, CounterId::DcHwpfL3, c.dc_hwpf_l3))
            .flatten();
        let dc_dram_pf = has_dc_hwpf
            .then(|| counter_mpki(snap, CounterId::DcHwpfDram, c.dc_hwpf_dram))
            .flatten();
        let dc_l3_tot = sum_opt(dc_l3_dem, dc_l3_pf);
        let dc_dram_tot = sum_opt(dc_dram_dem, dc_dram_pf);
        let dc_l3_share_pct = match (dc_l3_dem, dc_dram_dem) {
            (Some(l3), Some(dr)) if l3 + dr > 0.0 => Some((l3 / (l3 + dr)) * 100.0),
            _ => None,
        };
        let dc_dram_dem_pct = match (dc_dram_dem, dc_dram_pf) {
            (Some(d), Some(h)) if d + h > 0.0 => Some((d / (d + h)) * 100.0),
            (Some(_), None) => Some(100.0),
            (None, Some(_)) => Some(0.0),
            _ => None,
        };

        let cpi_l2d_hit = (has_l1l2_dc && stack.l2_dc.valid).then_some(stack.l2_dc.cpi);
        let cpi_dc_l3_dem = (has_dc_dem && stack.l3_hit.valid).then_some(stack.l3_hit.cpi);
        let cpi_dc_dram_dem = (has_dc_dem && stack.dram.valid).then_some(stack.dram.cpi);
        let cpi_data = sum_opt(sum_opt(cpi_l2d_hit, cpi_dc_l3_dem), cpi_dc_dram_dem);

        // L2 HWPF Streamer
        let l2pf_l3_mpki = has_l2_hwpf
            .then(|| counter_mpki(snap, CounterId::L2PfL3, c.l2_pf_l3))
            .flatten();
        let l2pf_dram_mpki = has_l2_hwpf
            .then(|| counter_mpki(snap, CounterId::L2PfDram, c.l2_pf_dram))
            .flatten();
        let l2pf_tot_mpki = sum_opt(l2pf_l3_mpki, l2pf_dram_mpki);
        let (l2pf_l3_hit_pct, l2pf_dram_pct) = match (l2pf_l3_mpki, l2pf_dram_mpki) {
            (Some(a), Some(b)) if a + b > 0.0 => {
                (Some((a / (a + b)) * 100.0), Some((b / (a + b)) * 100.0))
            }
            _ => (None, None),
        };

        // Unified CCX L3 (Always-On Free Base)
        let l3_acc_rate = observed(snap.l3_access).and_then(|a| {
            if snap.l3_interval_sec > 0.0 {
                checked_ratio(a, snap.l3_interval_sec)
            } else {
                None
            }
        });
        let l3_hit_pct = observed(snap.l3_hit_pct.filter(|v| *v <= 100.0));
        let l3_miss_pct = l3_hit_pct.map(|h| (100.0 - h).clamp(0.0, 100.0));
        let ccx_miss_mpki = observed(snap.l3_miss)
            .filter(|_| c.has_counter(CounterId::Inst) && c.inst > 0.0)
            .and_then(|m| checked_ratio(m * 1000.0, c.inst));
        let ccx_miss_rate = observed(snap.l3_miss).and_then(|m| {
            if snap.l3_interval_sec > 0.0 {
                checked_ratio(m, snap.l3_interval_sec)
            } else {
                mpki_to_rate(snap, ccx_miss_mpki)
            }
        });

        // Baseline comparisons matched strictly to active pack constituents
        let base_l1i = base_rates.and_then(|b| b.l1_ic_miss_mpki);
        let base_l1d = base_snap.and_then(|b| {
            baseline_raw_mpki(
                b,
                Some(MetricPack::L1L2Dc),
                "l1_dc_miss",
                b.counters.l1_dc_miss,
            )
        });
        let base_dc_l3 = match (has_dc_dem, has_dc_hwpf) {
            (true, true) => base_snap.and_then(|b| {
                let dem = base_rates?.l3_hit_mpki?;
                let pf = baseline_raw_mpki(
                    b,
                    Some(MetricPack::DcHwpf),
                    "dc_hwpf_l3",
                    b.counters.dc_hwpf_l3,
                )?;
                Some(dem + pf)
            }),
            (true, false) => base_rates.and_then(|b| b.l3_hit_mpki),
            (false, true) => base_snap.and_then(|b| {
                baseline_raw_mpki(
                    b,
                    Some(MetricPack::DcHwpf),
                    "dc_hwpf_l3",
                    b.counters.dc_hwpf_l3,
                )
            }),
            (false, false) => None,
        };
        let base_dc_dram = match (has_dc_dem, has_dc_hwpf) {
            (true, true) => base_rates.and_then(|b| Some(b.dem_dram_mpki? + b.hwpf_dram_mpki?)),
            (true, false) => base_rates.and_then(|b| b.dem_dram_mpki),
            (false, true) => base_rates.and_then(|b| b.hwpf_dram_mpki),
            (false, false) => None,
        };
        let base_ccx_miss =
            base_snap.and_then(|b| baseline_raw_mpki(b, None, "l3_miss", b.counters.l3_miss));
        let base_l2pf_dram = base_rates.and_then(|b| b.l2_pf_dram_mpki);

        Self {
            has_l1l2_ic,
            has_l1l2_dc,
            has_dc_dem,
            has_dc_hwpf,
            has_l2_hwpf,
            show_cpi: app.cache_show_cpi,
            has_base: base_snap.is_some(),

            l1i_mpki,
            l1i_rate: mpki_to_rate(snap, l1i_mpki),
            l2i_hit_pct,
            l2i_hit_mpki,
            l2i_miss_pct,
            l2i_to_l3,
            base_l1i,
            cpi_l2i_hit,
            cpi_l2i_miss,
            cpi_fetch,

            l1d_hit_pct,
            l1d_mpki,
            l1d_rate: mpki_to_rate(snap, l1d_mpki),
            l2d_hit_pct,
            l2d_hit_mpki,
            l2d_miss_pct,
            l2d_to_l3,
            base_l1d,
            cpi_l2d_hit,
            cpi_data,

            l2pf_l3_mpki,
            l2pf_l3_rate: mpki_to_rate(snap, l2pf_l3_mpki),
            l2pf_dram_mpki,
            l2pf_dram_rate: mpki_to_rate(snap, l2pf_dram_mpki),
            l2pf_tot_mpki,
            l2pf_tot_rate: mpki_to_rate(snap, l2pf_tot_mpki),
            l2pf_l3_hit_pct,
            l2pf_dram_pct,
            base_l2pf_dram,

            l3_acc_rate,
            l3_hit_pct,
            l3_miss_pct,
            ccx_miss_mpki,
            ccx_miss_rate,
            base_ccx_miss,
            lat_cyc: observed(snap.l3_lat_cyc),
            lat_ns: observed(snap.l3_lat_ns),

            dc_l3_dem,
            dc_l3_pf,
            dc_l3_tot,
            dc_l3_rate: mpki_to_rate(snap, dc_l3_tot),
            dc_l3_share_pct,
            base_dc_l3,
            cpi_dc_l3_dem,

            dc_dram_dem,
            dc_dram_pf,
            dc_dram_tot,
            dc_dram_rate: mpki_to_rate(snap, dc_dram_tot),
            dc_dram_dem_pct,
            base_dc_dram,
            cpi_dc_dram_dem,
        }
    }

    pub(super) fn has_dc_fills(&self) -> bool {
        self.has_dc_dem || self.has_dc_hwpf
    }

    fn col1_desired_height(&self) -> u16 {
        let mut h = 0u16;
        if self.has_l1l2_ic {
            h += 5;
        }
        if self.has_l1l2_dc {
            h += 5;
        }
        if self.has_l2_hwpf {
            h += 3;
        }
        if h == 0 {
            3
        } else {
            h
        }
    }

    fn col23_desired_height(&self, align_with_col1: bool) -> u16 {
        // Borders (2) + Band 1 Unified CCX (3)
        let mut inner = 3u16;
        if self.has_dc_fills() {
            // Divider (1) + Band 2 DC fills (3 core rows + 1 optional/alignment row)
            let extra = u16::from(
                self.show_cpi
                    || self.has_base
                    || (align_with_col1 && self.has_l1l2_ic && self.has_l1l2_dc),
            );
            inner += 1 + 3 + extra;
        }
        if self.has_l2_hwpf {
            // Divider (1) + Band 3 L2 HWPF (2 rows)
            inner += 1 + 2;
        }
        inner + 2
    }
}

fn render_header_strip(arena: &Bump, frame: &mut Frame, area: Rect, d: &CacheFlowData) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let w = usize::from(area.width);
    let left_full = vec![
        Span::styled(" L1 ──▶ L2 (Core Private)", Theme::bright()),
        Span::styled(" ──▶ ", Theme::muted()),
        Span::styled(
            "L3 (Unified CCX · 16M)",
            Style::default()
                .fg(FETCH_AMBER)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" ──▶ ", Theme::muted()),
        Span::styled(
            "DRAM (Off-Chip)",
            Style::default().fg(DATA_ROSE).add_modifier(Modifier::BOLD),
        ),
    ];
    let left_short = vec![
        Span::styled(" L1 ─▶ L2 (Core)", Theme::bright()),
        Span::styled(" ─▶ ", Theme::muted()),
        Span::styled(
            "L3 (CCX)",
            Style::default()
                .fg(FETCH_AMBER)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" ─▶ ", Theme::muted()),
        Span::styled(
            "DRAM",
            Style::default().fg(DATA_ROSE).add_modifier(Modifier::BOLD),
        ),
    ];

    let mut right_full = vec![
        Span::styled("█", Style::default().fg(DATA_ROSE)),
        Span::styled(" Demand ", Theme::bright()),
        Span::styled("(stalled)  ", Theme::dim()),
        Span::styled("▒", Style::default().fg(HWPF_SKY).bg(HWPF_HATCH_BG)),
        Span::styled(
            " HWPF ",
            Style::default().fg(HWPF_SKY).add_modifier(Modifier::BOLD),
        ),
        Span::styled("(prefetched) ", Theme::dim()),
    ];
    let mut right_short = vec![
        Span::styled("█", Style::default().fg(DATA_ROSE)),
        Span::styled(" Dem  ", Theme::bright()),
        Span::styled("▒", Style::default().fg(HWPF_SKY).bg(HWPF_HATCH_BG)),
        Span::styled(
            " HWPF ",
            Style::default().fg(HWPF_SKY).add_modifier(Modifier::BOLD),
        ),
    ];
    if d.show_cpi {
        let pill = Span::styled(
            "[+CPI] ",
            Style::default()
                .fg(FETCH_AMBER)
                .add_modifier(Modifier::BOLD),
        );
        right_full.insert(0, pill.clone());
        right_short.insert(0, pill);
    }

    let (left, right) = if spans_width(&left_full) + spans_width(&right_full) + 2 <= w {
        (left_full, right_full)
    } else if spans_width(&left_full) + spans_width(&right_short) + 2 <= w {
        (left_full, right_short)
    } else if spans_width(&left_short) + spans_width(&right_short) < w {
        (left_short, right_short)
    } else {
        (left_short, Vec::new())
    };

    let line = compose_lr_line(arena, w, left, right, Theme::BG);
    frame.render_widget(Paragraph::new(line).style(Theme::bg()), area);
}

fn render_col1(arena: &Bump, frame: &mut Frame, area: Rect, d: &CacheFlowData) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let mut constraints: Vec<Constraint> = Vec::new();
    let mut cards: Vec<u8> = Vec::new(); // 1=FETCH, 2=DATA, 3=L2PF
    if d.has_l1l2_ic {
        constraints.push(Constraint::Length(5));
        cards.push(1);
    }
    if d.has_l1l2_dc {
        constraints.push(Constraint::Length(5));
        cards.push(2);
    }
    if d.has_l2_hwpf {
        constraints.push(Constraint::Length(3));
        cards.push(3);
    }

    if cards.is_empty() {
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(CARD_BORDER).bg(CARD_BG))
            .style(Style::default().bg(CARD_BG))
            .title(Span::styled(" L1 → L2 · Core Private ", Theme::dim()));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if inner.height > 0 {
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    " L1/L2 packs inactive (press 'm')",
                    Theme::dim().bg(CARD_BG),
                )))
                .style(Style::default().bg(CARD_BG)),
                inner,
            );
        }
        return;
    }

    let chunks = Layout::vertical(constraints).split(area);
    for (idx, kind) in cards.into_iter().enumerate() {
        match kind {
            1 => render_fetch_card(arena, frame, chunks[idx], d),
            2 => render_data_card(arena, frame, chunks[idx], d),
            3 => render_l2pf_card(arena, frame, chunks[idx], d),
            _ => {}
        }
    }
}

fn render_fetch_card(arena: &Bump, frame: &mut Frame, area: Rect, d: &CacheFlowData) {
    if area.height < 2 || area.width < 4 {
        return;
    }
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(CARD_BORDER).bg(CARD_BG))
        .style(Style::default().bg(CARD_BG))
        .title(Span::styled(
            " FETCH · I-Cache ",
            Style::default()
                .fg(FETCH_AMBER)
                .bg(CARD_BG)
                .add_modifier(Modifier::BOLD),
        ));
    if d.show_cpi {
        if let Some(cpi) = observed(d.cpi_fetch) {
            block = block.title_top(
                Line::from(Span::styled(
                    text!(arena, " {cpi:.2}c "),
                    Style::default()
                        .fg(FETCH_AMBER)
                        .bg(CARD_BG)
                        .add_modifier(Modifier::BOLD),
                ))
                .right_aligned(),
            );
        }
    }
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 || inner.width == 0 {
        return;
    }
    let w = usize::from(inner.width);

    // Row 1: L1i Miss ──▶ {mpki} MPKI (+delta)     {rate}
    let delta = if d.has_base {
        mpki_delta_spans(arena, d.l1i_mpki, d.base_l1i, CARD_BG)
    } else {
        Vec::new()
    };
    let rate_right = vec![Span::styled(
        text!(arena, "{} ", fmt_rate_opt(arena, d.l1i_rate)),
        Theme::dim().bg(CARD_BG),
    )];
    let mut row1_left = vec![
        Span::styled(" L1i Miss ", Theme::dim().bg(CARD_BG)),
        Span::styled("──▶ ", Theme::muted().bg(CARD_BG)),
        Span::styled(fmt_mpki(arena, d.l1i_mpki), Theme::bright().bg(CARD_BG)),
    ];
    let want_unit =
        spans_width(&row1_left) + 5 + spans_width(&delta) + spans_width(&rate_right) < w;
    if want_unit {
        row1_left.push(Span::styled(" MPKI", Theme::dim().bg(CARD_BG)));
    }
    row1_left.extend(delta);
    let line1 = compose_lr_line(arena, w, row1_left, rate_right, CARD_BG);

    // Compute aligned inline bar width for rows 2 & 3
    let cpi_hit_str = if d.show_cpi {
        observed(d.cpi_l2i_hit).map(|c| text!(arena, " ({c:.2}c)"))
    } else {
        None
    };
    let cpi_miss_str = if d.show_cpi {
        observed(d.cpi_l2i_miss).map(|c| text!(arena, " ({c:.2}c)"))
    } else {
        None
    };
    let extra_cpi_w = cpi_hit_str
        .map_or(0, str::len)
        .max(cpi_miss_str.map_or(0, str::len));
    // Fixed prefix " ├─ L2i Hit  100.0% " (~20) + " 123.45" (7) + " in L2 " (7) = 34
    let bar_w = w.saturating_sub(34 + extra_cpi_w).clamp(4, 14);

    // Row 2: ├─ L2i Hit  {pct}% [bar] {hit_mpki}  in L2
    let mut row2_left = vec![
        Span::styled(" ├─ ", Theme::muted().bg(CARD_BG)),
        Span::styled(
            "L2i Hit ",
            Style::default()
                .fg(FETCH_CYAN)
                .bg(CARD_BG)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            text!(arena, "{:>5} ", fmt_pct(arena, d.l2i_hit_pct)),
            Style::default()
                .fg(HIT_EMERALD)
                .bg(CARD_BG)
                .add_modifier(Modifier::BOLD),
        ),
    ];
    row2_left.extend(single_bar_spans(
        arena,
        d.l2i_hit_pct,
        bar_w,
        '█',
        Style::default().fg(FETCH_CYAN).bg(TRACK_BG),
    ));
    row2_left.push(Span::styled(
        text!(arena, " {:>5}", fmt_mpki(arena, d.l2i_hit_mpki)),
        Theme::fg_style().bg(CARD_BG),
    ));
    if let Some(cpi_s) = cpi_hit_str {
        if spans_width(&row2_left) + cpi_s.len() + 7 <= w {
            row2_left.push(Span::styled(
                cpi_s,
                Style::default().fg(FETCH_CYAN).bg(CARD_BG),
            ));
        }
    }
    let line2 = compose_lr_line(
        arena,
        w,
        row2_left,
        vec![Span::styled("in L2 ", Theme::muted().bg(CARD_BG))],
        CARD_BG,
    );

    // Row 3: └─ L2i→L3+  {miss_pct}% ────── {to_l3}  ──▶
    let mut row3_left = vec![
        Span::styled(" └─ ", Theme::muted().bg(CARD_BG)),
        Span::styled(
            "L2i→L3+ ",
            Style::default()
                .fg(FETCH_AMBER)
                .bg(CARD_BG)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            text!(arena, "{:>5} ", fmt_pct(arena, d.l2i_miss_pct)),
            Style::default().fg(FETCH_AMBER).bg(CARD_BG),
        ),
        Span::styled(repeat(arena, '─', bar_w), Theme::muted().bg(CARD_BG)),
        Span::styled(
            text!(arena, " {:>5}", fmt_mpki(arena, d.l2i_to_l3)),
            Style::default()
                .fg(FETCH_AMBER)
                .bg(CARD_BG)
                .add_modifier(Modifier::BOLD),
        ),
    ];
    if let Some(cpi_s) = cpi_miss_str {
        if spans_width(&row3_left) + cpi_s.len() + 5 <= w {
            row3_left.push(Span::styled(
                cpi_s,
                Style::default().fg(FETCH_AMBER).bg(CARD_BG),
            ));
        }
    }
    let line3 = compose_lr_line(
        arena,
        w,
        row3_left,
        vec![Span::styled(
            "──▶ ",
            Style::default()
                .fg(FETCH_AMBER)
                .bg(CARD_BG)
                .add_modifier(Modifier::BOLD),
        )],
        CARD_BG,
    );

    frame.render_widget(
        Paragraph::new(vec![line1, line2, line3]).style(Style::default().bg(CARD_BG)),
        inner,
    );
}

fn render_data_card(arena: &Bump, frame: &mut Frame, area: Rect, d: &CacheFlowData) {
    if area.height < 2 || area.width < 4 {
        return;
    }
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(CARD_BORDER).bg(CARD_BG))
        .style(Style::default().bg(CARD_BG))
        .title(Span::styled(
            " DATA · D-Cache ",
            Style::default()
                .fg(DATA_ROSE)
                .bg(CARD_BG)
                .add_modifier(Modifier::BOLD),
        ));
    if d.show_cpi {
        if let Some(cpi) = observed(d.cpi_data) {
            block = block.title_top(
                Line::from(Span::styled(
                    text!(arena, " {cpi:.2}c "),
                    Style::default()
                        .fg(DATA_ROSE)
                        .bg(CARD_BG)
                        .add_modifier(Modifier::BOLD),
                ))
                .right_aligned(),
            );
        }
    }
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 || inner.width == 0 {
        return;
    }
    let w = usize::from(inner.width);

    // Row 1: L1d Hit {pct}% ─▶ {l1d_mpki} MPKI (+delta)   {rate}
    let delta = if d.has_base {
        mpki_delta_spans(arena, d.l1d_mpki, d.base_l1d, CARD_BG)
    } else {
        Vec::new()
    };
    let rate_right = vec![Span::styled(
        text!(arena, "{} ", fmt_rate_opt(arena, d.l1d_rate)),
        Theme::dim().bg(CARD_BG),
    )];
    let mut row1_left = vec![
        Span::styled(" L1d Hit ", Theme::dim().bg(CARD_BG)),
        Span::styled(
            fmt_pct(arena, d.l1d_hit_pct),
            Style::default()
                .fg(HIT_EMERALD)
                .bg(CARD_BG)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" ─▶ ", Theme::muted().bg(CARD_BG)),
        Span::styled(fmt_mpki(arena, d.l1d_mpki), Theme::bright().bg(CARD_BG)),
    ];
    let want_unit =
        spans_width(&row1_left) + 5 + spans_width(&delta) + spans_width(&rate_right) < w;
    if want_unit {
        row1_left.push(Span::styled(" MPKI", Theme::dim().bg(CARD_BG)));
    }
    row1_left.extend(delta);
    let line1 = compose_lr_line(arena, w, row1_left, rate_right, CARD_BG);

    let cpi_hit_str = if d.show_cpi {
        observed(d.cpi_l2d_hit).map(|c| text!(arena, " ({c:.2}c)"))
    } else {
        None
    };
    let extra_cpi_w = cpi_hit_str.map_or(0, str::len);
    let bar_w = w.saturating_sub(34 + extra_cpi_w).clamp(4, 14);

    // Row 2: ├─ L2d Hit  {pct}% [bar] {hit_mpki}  in L2
    let mut row2_left = vec![
        Span::styled(" ├─ ", Theme::muted().bg(CARD_BG)),
        Span::styled(
            "L2d Hit ",
            Style::default()
                .fg(DATA_PEACH)
                .bg(CARD_BG)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            text!(arena, "{:>5} ", fmt_pct(arena, d.l2d_hit_pct)),
            Style::default()
                .fg(HIT_EMERALD)
                .bg(CARD_BG)
                .add_modifier(Modifier::BOLD),
        ),
    ];
    row2_left.extend(single_bar_spans(
        arena,
        d.l2d_hit_pct,
        bar_w,
        '█',
        Style::default().fg(DATA_PEACH).bg(TRACK_BG),
    ));
    row2_left.push(Span::styled(
        text!(arena, " {:>5}", fmt_mpki(arena, d.l2d_hit_mpki)),
        Theme::fg_style().bg(CARD_BG),
    ));
    if let Some(cpi_s) = cpi_hit_str {
        if spans_width(&row2_left) + cpi_s.len() + 7 <= w {
            row2_left.push(Span::styled(
                cpi_s,
                Style::default().fg(DATA_PEACH).bg(CARD_BG),
            ));
        }
    }
    let line2 = compose_lr_line(
        arena,
        w,
        row2_left,
        vec![Span::styled("in L2 ", Theme::muted().bg(CARD_BG))],
        CARD_BG,
    );

    // Row 3: └─ L2d→L3   {miss_pct}% ────── {to_l3}  ──▶
    let row3_left = vec![
        Span::styled(" └─ ", Theme::muted().bg(CARD_BG)),
        Span::styled(
            "L2d→L3  ",
            Style::default()
                .fg(DATA_ORANGE)
                .bg(CARD_BG)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            text!(arena, "{:>5} ", fmt_pct(arena, d.l2d_miss_pct)),
            Style::default().fg(DATA_PEACH).bg(CARD_BG),
        ),
        Span::styled(repeat(arena, '─', bar_w), Theme::muted().bg(CARD_BG)),
        Span::styled(
            text!(arena, " {:>5}", fmt_mpki(arena, d.l2d_to_l3)),
            Style::default()
                .fg(DATA_ORANGE)
                .bg(CARD_BG)
                .add_modifier(Modifier::BOLD),
        ),
    ];
    let line3 = compose_lr_line(
        arena,
        w,
        row3_left,
        vec![Span::styled(
            "──▶ ",
            Style::default()
                .fg(DATA_ORANGE)
                .bg(CARD_BG)
                .add_modifier(Modifier::BOLD),
        )],
        CARD_BG,
    );

    frame.render_widget(
        Paragraph::new(vec![line1, line2, line3]).style(Style::default().bg(CARD_BG)),
        inner,
    );
}

fn render_l2pf_card(arena: &Bump, frame: &mut Frame, area: Rect, d: &CacheFlowData) {
    if area.height < 2 || area.width < 4 {
        return;
    }
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(HWPF_BORDER).bg(HWPF_BG))
        .style(Style::default().bg(HWPF_BG))
        .title(Span::styled(
            " L2 HWPF Streamer ",
            Style::default()
                .fg(HWPF_SKY)
                .bg(HWPF_BG)
                .add_modifier(Modifier::BOLD),
        ))
        .title_top(
            Line::from(Span::styled(" Prefetch-only ", Theme::dim().bg(HWPF_BG))).right_aligned(),
        );
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 || inner.width == 0 {
        return;
    }
    let w = usize::from(inner.width);

    let rate_str = text!(arena, "({})", fmt_rate_opt(arena, d.l2pf_tot_rate));
    let right_full = vec![
        Span::styled("L3 Hit ", Theme::dim().bg(HWPF_BG)),
        Span::styled(
            fmt_pct(arena, d.l2pf_l3_hit_pct),
            Style::default()
                .fg(HIT_EMERALD)
                .bg(HWPF_BG)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            " ──▶ ",
            Style::default()
                .fg(HWPF_SKY)
                .bg(HWPF_BG)
                .add_modifier(Modifier::BOLD),
        ),
    ];
    let right_compact = vec![
        Span::styled("L3 ", Theme::dim().bg(HWPF_BG)),
        Span::styled(
            fmt_pct(arena, d.l2pf_l3_hit_pct),
            Style::default()
                .fg(HIT_EMERALD)
                .bg(HWPF_BG)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            " ─▶ ",
            Style::default()
                .fg(HWPF_SKY)
                .bg(HWPF_BG)
                .add_modifier(Modifier::BOLD),
        ),
    ];

    let mut left = vec![
        Span::styled(" Issued ", Theme::dim().bg(HWPF_BG)),
        Span::styled(
            fmt_mpki(arena, d.l2pf_tot_mpki),
            Style::default()
                .fg(HWPF_SKY)
                .bg(HWPF_BG)
                .add_modifier(Modifier::BOLD),
        ),
    ];
    let right = if spans_width(&left) + 1 + rate_str.len() + 1 + spans_width(&right_full) <= w {
        right_full
    } else {
        right_compact
    };
    if spans_width(&left) + 5 + 1 + rate_str.len() + 1 + spans_width(&right) <= w {
        left.push(Span::styled(" MPKI", Theme::dim().bg(HWPF_BG)));
    }
    left.push(Span::styled(
        text!(arena, " {rate_str}"),
        Theme::dim().bg(HWPF_BG),
    ));

    let line = compose_lr_line(arena, w, left, right, HWPF_BG);
    frame.render_widget(
        Paragraph::new(line).style(Style::default().bg(HWPF_BG)),
        inner,
    );
}

fn render_col2_l3(arena: &Bump, frame: &mut Frame, area: Rect, d: &CacheFlowData) {
    if area.height < 2 || area.width < 4 {
        return;
    }
    let title_left = if area.width >= 38 {
        " L3 · Unified CCX (16M) "
    } else {
        " L3 · Unified CCX "
    };
    let title_right = if area.width >= 34 {
        " 0-Mux Free "
    } else {
        " 0-Mux "
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(CARD_BORDER).bg(CARD_BG))
        .style(Style::default().bg(CARD_BG))
        .title(Span::styled(
            title_left,
            Style::default()
                .fg(FETCH_AMBER)
                .bg(CARD_BG)
                .add_modifier(Modifier::BOLD),
        ))
        .title_top(Line::from(Span::styled(title_right, Theme::dim().bg(CARD_BG))).right_aligned());
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 || inner.width == 0 {
        return;
    }
    let w = usize::from(inner.width);
    let bar_w = w.saturating_sub(2);
    let mut lines: Vec<Line<'_>> = Vec::with_capacity(usize::from(inner.height));

    // Band 1: Unified CCX L3 Overview (0-Mux Free)
    lines.push(compose_lr_line(
        arena,
        w,
        vec![
            Span::styled(" Access ", Theme::dim().bg(CARD_BG)),
            Span::styled(
                fmt_rate_opt(arena, d.l3_acc_rate),
                Theme::bright().bg(CARD_BG),
            ),
        ],
        vec![
            Span::styled("Hit ", Theme::dim().bg(CARD_BG)),
            Span::styled(
                text!(arena, "{} ", fmt_pct(arena, d.l3_hit_pct)),
                Style::default()
                    .fg(HIT_EMERALD)
                    .bg(CARD_BG)
                    .add_modifier(Modifier::BOLD),
            ),
        ],
        CARD_BG,
    ));
    let l3_bar = split_bar_spans(
        arena,
        bar_w,
        (
            d.l3_hit_pct,
            '█',
            Style::default().fg(FETCH_AMBER).bg(TRACK_BG),
        ),
        (
            d.l3_miss_pct,
            '█',
            Style::default().fg(DATA_ROSE).bg(TRACK_BG),
        ),
    );
    lines.push(padded_bar_line(w, l3_bar, CARD_BG));
    let miss_lbl = vec![Span::styled(
        text!(arena, "{} miss ──▶ ", fmt_pct(arena, d.l3_miss_pct)),
        Style::default()
            .fg(DATA_ROSE)
            .bg(CARD_BG)
            .add_modifier(Modifier::BOLD),
    )];
    let unified_lbl = if w >= 22 + spans_width(&miss_lbl) {
        " I + D + HWPF unified"
    } else if w >= 18 + spans_width(&miss_lbl) {
        " I+D+HWPF unified"
    } else {
        " I+D+HWPF"
    };
    lines.push(compose_lr_line(
        arena,
        w,
        vec![Span::styled(unified_lbl, Theme::dim().bg(CARD_BG))],
        miss_lbl,
        CARD_BG,
    ));

    // Band 2: D-Cache -> L3 Hit (Demand vs HWPF)
    if d.has_dc_fills() {
        lines.push(divider_line(arena, w, CARD_BORDER, CARD_BG));
        lines.push(compose_lr_line(
            arena,
            w,
            vec![Span::styled(
                " DC → L3 Hit",
                Style::default()
                    .fg(DATA_ORANGE)
                    .bg(CARD_BG)
                    .add_modifier(Modifier::BOLD),
            )],
            vec![
                Span::styled(fmt_mpki(arena, d.dc_l3_tot), Theme::bright().bg(CARD_BG)),
                Span::styled(
                    text!(arena, " {} ", fmt_rate_opt(arena, d.dc_l3_rate)),
                    Theme::dim().bg(CARD_BG),
                ),
            ],
            CARD_BG,
        ));
        let dc_l3_bar = split_bar_spans(
            arena,
            bar_w,
            (
                d.dc_l3_dem,
                '█',
                Style::default().fg(DATA_ORANGE).bg(TRACK_BG),
            ),
            (
                d.dc_l3_pf.filter(|_| d.has_dc_hwpf),
                '▒',
                Style::default().fg(HWPF_SKY).bg(HWPF_HATCH_BG),
            ),
        );
        lines.push(padded_bar_line(w, dc_l3_bar, CARD_BG));

        let share_right = if d.has_dc_dem {
            vec![Span::styled(
                text!(
                    arena,
                    "{} ",
                    d.dc_l3_share_pct
                        .map_or("N/A", |p| text!(arena, "{p:.1}% DC"))
                ),
                Style::default()
                    .fg(HIT_EMERALD)
                    .bg(CARD_BG)
                    .add_modifier(Modifier::BOLD),
            )]
        } else {
            vec![Span::styled(
                "HWPF only ",
                Style::default().fg(HWPF_SKY).bg(CARD_BG),
            )]
        };

        let left_full = match (d.has_dc_dem, d.has_dc_hwpf) {
            (true, true) => vec![
                Span::styled(
                    text!(arena, " {}", fmt_mpki(arena, d.dc_l3_dem)),
                    Style::default()
                        .fg(DATA_PEACH)
                        .bg(CARD_BG)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(" Dem", Theme::dim().bg(CARD_BG)),
                Span::styled(" + ", Theme::muted().bg(CARD_BG)),
                Span::styled(
                    fmt_mpki(arena, d.dc_l3_pf),
                    Style::default()
                        .fg(HWPF_SKY)
                        .bg(CARD_BG)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(" PF", Theme::dim().bg(CARD_BG)),
            ],
            (true, false) => vec![
                Span::styled(
                    text!(arena, " {}", fmt_mpki(arena, d.dc_l3_dem)),
                    Style::default()
                        .fg(DATA_PEACH)
                        .bg(CARD_BG)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(" Dem", Theme::dim().bg(CARD_BG)),
            ],
            (false, true) => vec![
                Span::styled(
                    text!(arena, " {}", fmt_mpki(arena, d.dc_l3_pf)),
                    Style::default()
                        .fg(HWPF_SKY)
                        .bg(CARD_BG)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(" PF", Theme::dim().bg(CARD_BG)),
            ],
            (false, false) => Vec::new(),
        };
        let left_compact = if d.has_dc_dem && d.has_dc_hwpf {
            vec![
                Span::styled(
                    text!(arena, " {}", fmt_mpki(arena, d.dc_l3_dem)),
                    Style::default()
                        .fg(DATA_PEACH)
                        .bg(CARD_BG)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled("d+", Theme::muted().bg(CARD_BG)),
                Span::styled(
                    fmt_mpki(arena, d.dc_l3_pf),
                    Style::default()
                        .fg(HWPF_SKY)
                        .bg(CARD_BG)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled("pf", Theme::dim().bg(CARD_BG)),
            ]
        } else {
            left_full.clone()
        };
        let left = if spans_width(&left_full) + spans_width(&share_right) < w {
            left_full
        } else {
            left_compact
        };
        lines.push(compose_lr_line(arena, w, left, share_right, CARD_BG));

        // Optional 4th row for +CPI stall / baseline delta / alignment spacer
        let band3_need = if d.has_l2_hwpf { 3 } else { 0 };
        if lines.len() + 1 + band3_need <= usize::from(inner.height) {
            let cpi_left = if d.show_cpi {
                observed(d.cpi_dc_l3_dem)
                    .map(|c| {
                        vec![Span::styled(
                            text!(arena, " Dem stall: {c:.2}c"),
                            Style::default().fg(DATA_ORANGE).bg(CARD_BG),
                        )]
                    })
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            let mut base_right = if d.has_base {
                mpki_delta_spans(arena, d.dc_l3_tot, d.base_dc_l3, CARD_BG)
            } else {
                Vec::new()
            };
            if !base_right.is_empty() {
                base_right.push(Span::styled(" ", Style::default().bg(CARD_BG)));
            }
            lines.push(compose_lr_line(arena, w, cpi_left, base_right, CARD_BG));
        }
    }

    // Band 3: L2 HWPF -> L3 Hit (only when L2Hwpf pack active)
    if d.has_l2_hwpf {
        lines.push(divider_line(arena, w, CARD_BORDER, CARD_BG));
        lines.push(compose_lr_line(
            arena,
            w,
            vec![Span::styled(
                " L2 HWPF → L3",
                Style::default()
                    .fg(HWPF_SKY)
                    .bg(CARD_BG)
                    .add_modifier(Modifier::BOLD),
            )],
            vec![
                Span::styled(
                    fmt_mpki(arena, d.l2pf_l3_mpki),
                    Style::default()
                        .fg(HWPF_SKY)
                        .bg(CARD_BG)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    text!(arena, " {} ", fmt_rate_opt(arena, d.l2pf_l3_rate)),
                    Theme::dim().bg(CARD_BG),
                ),
            ],
            CARD_BG,
        ));
        let hit_lbl = text!(arena, " {} hit ", fmt_pct(arena, d.l2pf_l3_hit_pct));
        let pf_bar_w = w.saturating_sub(hit_lbl.chars().count() + 2).max(3);
        let mut row = vec![Span::styled(" ", Style::default().bg(CARD_BG))];
        row.extend(single_bar_spans(
            arena,
            d.l2pf_l3_hit_pct,
            pf_bar_w,
            '▒',
            Style::default().fg(HWPF_SKY).bg(HWPF_HATCH_BG),
        ));
        let right = vec![Span::styled(
            hit_lbl,
            Style::default()
                .fg(HIT_EMERALD)
                .bg(CARD_BG)
                .add_modifier(Modifier::BOLD),
        )];
        lines.push(compose_lr_line(arena, w, row, right, CARD_BG));
    }

    frame.render_widget(
        Paragraph::new(lines).style(Style::default().bg(CARD_BG)),
        inner,
    );
}

fn render_col3_dram(arena: &Bump, frame: &mut Frame, area: Rect, d: &CacheFlowData) {
    if area.height < 2 || area.width < 4 {
        return;
    }
    let lat_pill = match (d.lat_ns, d.lat_cyc) {
        (Some(ns), _) => text!(arena, " {ns:.1}ns "),
        (None, Some(cyc)) => text!(arena, " {cyc:.0}c "),
        (None, None) => " N/A ",
    };
    let title_left = if usize::from(area.width) >= 18 + lat_pill.len() {
        " DRAM · Off-Chip "
    } else {
        " DRAM "
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(DRAM_BORDER).bg(DRAM_BG))
        .style(Style::default().bg(DRAM_BG))
        .title(Span::styled(
            title_left,
            Style::default()
                .fg(DATA_ROSE)
                .bg(DRAM_BG)
                .add_modifier(Modifier::BOLD),
        ))
        .title_top(
            Line::from(Span::styled(
                lat_pill,
                Style::default()
                    .fg(FETCH_AMBER)
                    .bg(DRAM_BG)
                    .add_modifier(Modifier::BOLD),
            ))
            .right_aligned(),
        );
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 || inner.width == 0 {
        return;
    }
    let w = usize::from(inner.width);
    let bar_w = w.saturating_sub(2);
    let mut lines: Vec<Line<'_>> = Vec::with_capacity(usize::from(inner.height));

    // Band 1: Unified CCX L3 Miss + Latency
    let ccx_mpki_str = fmt_mpki(arena, d.ccx_miss_mpki);
    let ccx_right = if w >= 10 + ccx_mpki_str.len() + 6 {
        vec![
            Span::styled(
                ccx_mpki_str,
                Style::default()
                    .fg(DATA_ROSE)
                    .bg(DRAM_BG)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" MPKI ", Theme::dim().bg(DRAM_BG)),
        ]
    } else {
        vec![Span::styled(
            text!(arena, "{ccx_mpki_str} "),
            Style::default()
                .fg(DATA_ROSE)
                .bg(DRAM_BG)
                .add_modifier(Modifier::BOLD),
        )]
    };
    lines.push(compose_lr_line(
        arena,
        w,
        vec![Span::styled(
            " CCX Miss",
            Style::default()
                .fg(DATA_ROSE)
                .bg(DRAM_BG)
                .add_modifier(Modifier::BOLD),
        )],
        ccx_right,
        DRAM_BG,
    ));
    let cyc_str = d.lat_cyc.map_or("N/A", |c| text!(arena, "{c:.0} cyc"));
    lines.push(compose_lr_line(
        arena,
        w,
        vec![Span::styled(
            text!(arena, " {}", fmt_rate_opt(arena, d.ccx_miss_rate)),
            Theme::dim().bg(DRAM_BG),
        )],
        vec![Span::styled(
            text!(arena, "{cyc_str} "),
            Style::default()
                .fg(FETCH_AMBER)
                .bg(DRAM_BG)
                .add_modifier(Modifier::BOLD),
        )],
        DRAM_BG,
    ));
    let mut ccx_base_right = if d.has_base {
        mpki_delta_spans(arena, d.ccx_miss_mpki, d.base_ccx_miss, DRAM_BG)
    } else {
        Vec::new()
    };
    if !ccx_base_right.is_empty() {
        ccx_base_right.push(Span::styled(" ", Style::default().bg(DRAM_BG)));
    }
    lines.push(compose_lr_line(
        arena,
        w,
        Vec::new(),
        ccx_base_right,
        DRAM_BG,
    ));

    // Band 2: D-Cache -> DRAM (Demand Stall vs HWPF)
    if d.has_dc_fills() {
        lines.push(divider_line(arena, w, DRAM_DIVIDER, DRAM_BG));
        let dram_right = vec![
            Span::styled(fmt_mpki(arena, d.dc_dram_tot), Theme::bright().bg(DRAM_BG)),
            Span::styled(
                text!(arena, " {} ", fmt_rate_opt(arena, d.dc_dram_rate)),
                Theme::dim().bg(DRAM_BG),
            ),
        ];
        let dram_lbl = if 10 + 1 + spans_width(&dram_right) <= w {
            " DC → DRAM"
        } else if 8 + 1 + spans_width(&dram_right) <= w {
            " DC→DRAM"
        } else {
            " DC→DR"
        };
        lines.push(compose_lr_line(
            arena,
            w,
            vec![Span::styled(
                dram_lbl,
                Style::default()
                    .fg(DATA_ROSE)
                    .bg(DRAM_BG)
                    .add_modifier(Modifier::BOLD),
            )],
            dram_right,
            DRAM_BG,
        ));
        let dc_dram_bar = split_bar_spans(
            arena,
            bar_w,
            (
                d.dc_dram_dem,
                '█',
                Style::default().fg(DATA_ROSE).bg(TRACK_BG),
            ),
            (
                d.dc_dram_pf.filter(|_| d.has_dc_hwpf),
                '▒',
                Style::default().fg(HWPF_SKY).bg(HWPF_HATCH_BG),
            ),
        );
        lines.push(padded_bar_line(w, dc_dram_bar, DRAM_BG));

        let badge_span = match (d.has_dc_dem, d.has_dc_hwpf) {
            (true, true) => {
                let dem_pct = d.dc_dram_dem_pct;
                let text = dem_pct.map_or(" N/A ", |p| text!(arena, " {p:.0}% Dem "));
                let rounded = dem_pct.map_or(0.0, f64::round);
                let dem_mpki = d.dc_dram_dem.unwrap_or(0.0);
                let style = if rounded >= 70.0 && dem_mpki >= 1.0 {
                    Style::default()
                        .fg(BADGE_CRIT_FG)
                        .bg(BADGE_CRIT_BG)
                        .add_modifier(Modifier::BOLD)
                } else if rounded <= 20.0 && dem_pct.is_some() {
                    Style::default()
                        .fg(BADGE_PF_FG)
                        .bg(BADGE_PF_BG)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                        .fg(BADGE_DEM_FG)
                        .bg(BADGE_DEM_BG)
                        .add_modifier(Modifier::BOLD)
                };
                Span::styled(text, style)
            }
            (true, false) => Span::styled(
                " Demand only ",
                Style::default()
                    .fg(BADGE_DEM_FG)
                    .bg(BADGE_DEM_BG)
                    .add_modifier(Modifier::BOLD),
            ),
            (false, true) => Span::styled(
                " HWPF only ",
                Style::default()
                    .fg(BADGE_PF_FG)
                    .bg(BADGE_PF_BG)
                    .add_modifier(Modifier::BOLD),
            ),
            (false, false) => Span::styled("", Style::default().bg(DRAM_BG)),
        };
        let badge_right = vec![badge_span, Span::styled(" ", Style::default().bg(DRAM_BG))];

        let left_full = match (d.has_dc_dem, d.has_dc_hwpf) {
            (true, true) => vec![
                Span::styled(
                    text!(arena, " {}", fmt_mpki(arena, d.dc_dram_dem)),
                    Style::default()
                        .fg(DATA_ROSE)
                        .bg(DRAM_BG)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled("d", Style::default().fg(BADGE_DEM_FG).bg(DRAM_BG)),
                Span::styled("+", Theme::muted().bg(DRAM_BG)),
                Span::styled(
                    fmt_mpki(arena, d.dc_dram_pf),
                    Style::default()
                        .fg(HWPF_SKY)
                        .bg(DRAM_BG)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled("pf", Theme::dim().bg(DRAM_BG)),
            ],
            (true, false) => vec![
                Span::styled(
                    text!(arena, " {}", fmt_mpki(arena, d.dc_dram_dem)),
                    Style::default()
                        .fg(DATA_ROSE)
                        .bg(DRAM_BG)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled("d", Style::default().fg(BADGE_DEM_FG).bg(DRAM_BG)),
            ],
            (false, true) => vec![
                Span::styled(
                    text!(arena, " {}", fmt_mpki(arena, d.dc_dram_pf)),
                    Style::default()
                        .fg(HWPF_SKY)
                        .bg(DRAM_BG)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled("pf", Theme::dim().bg(DRAM_BG)),
            ],
            (false, false) => Vec::new(),
        };
        lines.push(compose_lr_line(arena, w, left_full, badge_right, DRAM_BG));

        let band3_need = if d.has_l2_hwpf { 3 } else { 0 };
        if lines.len() + 1 + band3_need <= usize::from(inner.height) {
            let cpi_left = if d.show_cpi {
                observed(d.cpi_dc_dram_dem)
                    .map(|c| {
                        let txt = if w >= 22 {
                            text!(arena, " Dem stall: {c:.2}c")
                        } else {
                            text!(arena, " Dem: {c:.2}c")
                        };
                        vec![Span::styled(
                            txt,
                            Style::default().fg(DATA_ROSE).bg(DRAM_BG),
                        )]
                    })
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            let mut base_right = if d.has_base {
                mpki_delta_spans(arena, d.dc_dram_tot, d.base_dc_dram, DRAM_BG)
            } else {
                Vec::new()
            };
            if !base_right.is_empty() {
                base_right.push(Span::styled(" ", Style::default().bg(DRAM_BG)));
            }
            lines.push(compose_lr_line(arena, w, cpi_left, base_right, DRAM_BG));
        }
    }

    // Band 3: L2 HWPF -> DRAM (only when L2Hwpf pack active)
    if d.has_l2_hwpf {
        lines.push(divider_line(arena, w, DRAM_DIVIDER, DRAM_BG));
        let l2pf_dr_right = vec![
            Span::styled(
                fmt_mpki(arena, d.l2pf_dram_mpki),
                Style::default()
                    .fg(HWPF_SKY)
                    .bg(DRAM_BG)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                text!(arena, " {} ", fmt_rate_opt(arena, d.l2pf_dram_rate)),
                Theme::dim().bg(DRAM_BG),
            ),
        ];
        let l2pf_dr_lbl = if 10 + 1 + spans_width(&l2pf_dr_right) <= w {
            " L2PF → DR"
        } else {
            " L2PF→DR"
        };
        lines.push(compose_lr_line(
            arena,
            w,
            vec![Span::styled(
                l2pf_dr_lbl,
                Style::default()
                    .fg(HWPF_SKY)
                    .bg(DRAM_BG)
                    .add_modifier(Modifier::BOLD),
            )],
            l2pf_dr_right,
            DRAM_BG,
        ));
        let dram_pct_str = text!(arena, "{} DRAM ", fmt_pct(arena, d.l2pf_dram_pct));
        let pf_lbl = if w >= 13 + dram_pct_str.len() {
            " Prefetch BW"
        } else {
            " PF BW"
        };
        let mut right = vec![Span::styled(
            dram_pct_str,
            Style::default()
                .fg(HWPF_SKY)
                .bg(DRAM_BG)
                .add_modifier(Modifier::BOLD),
        )];
        if d.has_base {
            let delta = mpki_delta_spans(arena, d.l2pf_dram_mpki, d.base_l2pf_dram, DRAM_BG);
            if !delta.is_empty() && pf_lbl.len() + spans_width(&right) + spans_width(&delta) < w {
                let mut combined = delta;
                combined.push(Span::styled(" ", Style::default().bg(DRAM_BG)));
                combined.extend(right);
                right = combined;
            }
        }
        lines.push(compose_lr_line(
            arena,
            w,
            vec![Span::styled(pf_lbl, Theme::dim().bg(DRAM_BG))],
            right,
            DRAM_BG,
        ));
    }

    frame.render_widget(
        Paragraph::new(lines).style(Style::default().bg(DRAM_BG)),
        inner,
    );
}

pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    with_text_arena(|arena| render_inner(arena, frame, area, app));
}

fn render_inner(arena: &Bump, frame: &mut Frame, mut area: Rect, app: &App) {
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
    let base = active_baseline_rates(app);
    let cum = snap.cumulative_rates.as_ref();
    let flow = CacheFlowData::from_app(app, base.as_ref());

    // 1. Top stage flow header & Demand/HWPF legend (1 row)
    render_header_strip(arena, frame, take(&mut area, 1), &flow);

    // 2. Main 3-column hardware flowchart (horizontal >= 100 cols, stacked vertically < 100 cols)
    if area.width >= 100 {
        let desired_flow_h = flow
            .col1_desired_height()
            .max(flow.col23_desired_height(true));
        let reserve_charts = if area.height >= 16 { 5u16 } else { 0u16 };
        let flow_h = desired_flow_h.min(area.height.saturating_sub(reserve_charts));
        if flow_h >= 3 {
            let flow_area = take(&mut area, flow_h);
            let cols = Layout::horizontal([
                Constraint::Percentage(44),
                Constraint::Percentage(32),
                Constraint::Percentage(24),
            ])
            .spacing(1)
            .split(flow_area);
            render_col1(arena, frame, cols[0], &flow);
            render_col2_l3(arena, frame, cols[1], &flow);
            render_col3_dram(arena, frame, cols[2], &flow);
        }
    } else {
        let h1 = flow.col1_desired_height();
        let h23 = flow.col23_desired_height(false);
        let desired_total = h1.saturating_add(h23).saturating_add(h23);
        let reserve_charts = if area.height >= desired_total.saturating_add(4) {
            4u16
        } else {
            0u16
        };
        let stack_h = desired_total.min(area.height.saturating_sub(reserve_charts));
        if stack_h >= 3 {
            let flow_area = take(&mut area, stack_h);
            let rows = Layout::vertical([
                Constraint::Length(h1),
                Constraint::Length(h23),
                Constraint::Length(h23),
            ])
            .split(flow_area);
            render_col1(arena, frame, rows[0], &flow);
            render_col2_l3(arena, frame, rows[1], &flow);
            render_col3_dram(arena, frame, rows[2], &flow);
        }
    }

    if area.height < 3 {
        return;
    }
    render_h_rule(frame, take(&mut area, 1));

    // 3. Bottom Split-2 Braille Graphs: DRAM MPKI │ L3 Miss Latency (ns) — UNCHANGED
    let (left, right) = split_two_graphs(frame, area);

    let has_dc_dem = flow.has_dc_dem;
    let dram_val = observed(
        (has_dc_dem && snap.core_metrics.cpi_stack.dram.valid)
            .then_some(snap.core_metrics.cpi_stack.dram.mpki),
    );
    let avg_dram = cum.and_then(|r| r.dem_dram_mpki).or(dram_val);
    let base_dram = base.as_ref().and_then(|b| b.dem_dram_mpki);
    let dram_stats = if has_dc_dem {
        let mut s = vec![Span::styled(
            dram_val.map_or("N/A", |v| text!(arena, "{v:.2}")),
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
            s.push(Span::styled(text!(arena, "avg {avg:.2}"), Theme::dim()));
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
        lat_ns.map_or("N/A", |v| text!(arena, "{v:.1} ns")),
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
        lat_stats.push(Span::styled(text!(arena, "avg {avg:.1} ns"), Theme::dim()));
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
    use crossterm::event::KeyModifiers;
    use ratatui::{backend::TestBackend, Terminal};
    use zen2top_platform::core::{
        baseline::RawCumulativeCounters, config::Zen2Config, csv_parser::CoreCounters,
        metrics::compute_core_metrics,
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
            l1_ic_miss: 100_000.0,
            l2_ic_miss: 20_000.0,
            l1_dc_miss: 80_000.0,
            l2_dc_miss: 30_000.0,
            dc_dem_l3: 50_000.0,
            dc_dem_dram: 10_000.0,
            dc_hwpf_l3: 40_000.0,
            dc_hwpf_dram: 10_000.0,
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

    fn render_text_sized(app: &App, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| {
                let area = frame.area();
                render(frame, area, app);
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn render_text(app: &App) -> String {
        render_text_sized(app, 120, 26)
    }

    #[test]
    fn active_cache_packs_render_flowchart_hwpf_and_braille_graphs() {
        let app = app_with_packs(&[
            MetricPack::L1L2Ic,
            MetricPack::L1L2Dc,
            MetricPack::DcDemand,
            MetricPack::DcHwpf,
            MetricPack::L2Hwpf,
        ]);
        let rendered = render_text(&app);
        for expected in [
            "L1 ──▶ L2 (Core Private)",
            "FETCH · I-Cache",
            "L1i Miss",
            "L2i Hit",
            "80.0%",
            "L2i→L3+",
            "DATA · D-Cache",
            "L1d Hit 96.0%",
            "L2d Hit",
            "62.5%",
            "L2d→L3",
            "L2 HWPF Streamer",
            "Prefetch-only",
            "L3 · Unified CCX (16M)",
            "0-Mux Free",
            "Hit 88.5%",
            "DC → L3 Hit",
            "L2 HWPF → L3",
            "DRAM · Off-Chip",
            "55.0ns",
            "CCX Miss",
            "220 cyc",
            "DC → DRAM",
            "50% Dem",
            "L2PF → DR",
            "DRAM MPKI",
            "L3 Miss Latency (ns)",
        ] {
            assert!(
                rendered.contains(expected),
                "missing {expected}:\n{rendered}"
            );
        }
        assert!(rendered.contains('█'));
        assert!(rendered.contains('▒'));
        assert!(!rendered.contains("0x"));
        assert!(rendered
            .chars()
            .any(|c| ('\u{2801}'..='\u{28ff}').contains(&c)));
    }

    #[test]
    fn three_mux_without_hwpf_collapses_hwpf_bands_cleanly() {
        let app = app_with_packs(&[MetricPack::L1L2Ic, MetricPack::L1L2Dc, MetricPack::DcDemand]);
        let rendered = render_text(&app);
        assert!(rendered.contains("FETCH · I-Cache"));
        assert!(rendered.contains("DATA · D-Cache"));
        assert!(rendered.contains("DC → L3 Hit"));
        assert!(rendered.contains("DC → DRAM"));
        assert!(rendered.contains("Demand only"));
        assert!(!rendered.contains("L2 HWPF Streamer"));
        assert!(!rendered.contains("L2 HWPF → L3"));
        assert!(!rendered.contains("L2PF → DR"));
        assert!(!rendered.contains("+ 20.00 PF"));
    }

    #[test]
    fn disabled_packs_are_omitted_and_no_pmu_hides_stale_data() {
        let mut app = app_with_packs(&[MetricPack::Branches]);
        let rendered = render_text(&app);
        assert!(rendered.contains("CCX Miss"));
        assert!(rendered.contains("Hit 88.5%"));
        assert!(!rendered.contains("FETCH · I-Cache"));
        assert!(!rendered.contains("DATA · D-Cache"));
        assert!(!rendered.contains("DC → DRAM"));
        assert!(!rendered.contains("L2 HWPF Streamer"));

        app.toggle_no_pmu();
        let rendered = render_text(&app);
        assert!(rendered.contains("No-PMU mode"));
        assert!(!rendered.contains("88.5%"));
    }

    #[test]
    fn baseline_deltas_and_cpi_overlay_toggle_render_conditionally() {
        let packs = [
            MetricPack::L1L2Ic,
            MetricPack::L1L2Dc,
            MetricPack::DcDemand,
            MetricPack::DcHwpf,
            MetricPack::L2Hwpf,
        ];
        let mut app = app_with_packs(&packs);

        // Baseline hidden by default
        let default_view = render_text(&app);
        assert!(!default_view.contains("Dem stall:"));
        assert!(!default_view.contains("[+CPI]"));

        // Toggle +CPI overlay via 'v'
        let mut cmds = Vec::new();
        assert!(handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE),
            &mut cmds,
        ));
        assert!(app.cache_show_cpi);
        let cpi_view = render_text(&app);
        assert!(cpi_view.contains("[+CPI]"));
        assert!(cpi_view.contains("Dem stall:"));

        // Attach a measured baseline and verify inline MPKI deltas appear
        let present: zen2top_platform::core::csv_parser::CounterSet = [
            "inst",
            "aperf",
            "mperf",
            "l1_ic_miss",
            "l2_ic_miss",
            "l1_dc_access",
            "l1_dc_miss",
            "l2_dc_miss",
            "dc_dem_l3",
            "dc_dem_dram",
            "dc_hwpf_l3",
            "dc_hwpf_dram",
            "l2_pf_l3",
            "l2_pf_dram",
            "l3_access",
            "l3_miss",
        ]
        .into_iter()
        .map(|name| CounterId::from_name(name).unwrap())
        .collect();
        app.active_baseline = Some(BaselineSnapshot {
            name: "snap #1".into(),
            enabled_packs: packs.to_vec(),
            sample_count: 5,
            elapsed_sec: 5.0,
            counters: RawCumulativeCounters {
                present,
                cpu_ids: [0, 1].into_iter().collect(),
                inst: 2_000_000,
                aperf: 2_000_000,
                mperf: 2_000_000,
                l1_ic_miss: 90_000, // 45.00 vs 50.00 -> +5.00
                l2_ic_miss: 20_000,
                l1_dc_access: 2_000_000,
                l1_dc_miss: 100_000, // 50.00 vs 40.00 -> -10.00
                l2_dc_miss: 30_000,
                dc_dem_l3: 40_000,
                dc_dem_dram: 12_000,
                dc_hwpf_l3: 40_000,
                dc_hwpf_dram: 10_000,
                l2_pf_l3: 60_000,
                l2_pf_dram: 6_000,
                l3_access: 40_000_000,
                l3_miss: 4_000_000,
                ..RawCumulativeCounters::default()
            },
            ..BaselineSnapshot::default()
        });
        let base_view = render_text(&app);
        assert!(
            base_view.contains("(+5.00)"),
            "expected L1i delta:\n{base_view}"
        );
        assert!(
            base_view.contains("(-10.00)"),
            "expected L1d delta:\n{base_view}"
        );
    }

    #[test]
    fn narrow_terminal_stacks_columns_vertically_without_panicking() {
        let app = app_with_packs(&[
            MetricPack::L1L2Ic,
            MetricPack::L1L2Dc,
            MetricPack::DcDemand,
            MetricPack::DcHwpf,
            MetricPack::L2Hwpf,
        ]);
        let rendered = render_text_sized(&app, 80, 42);
        assert!(rendered.contains("FETCH · I-Cache"));
        assert!(rendered.contains("DATA · D-Cache"));
        assert!(rendered.contains("L3 · Unified CCX"));
        assert!(rendered.contains("DRAM · Off-Chip"));
        assert!(rendered.contains("DRAM MPKI"));

        // Also ensure 100-col compact horizontal & tiny viewports never clip or panic
        let w100 = render_text_sized(&app, 100, 26);
        assert!(
            w100.contains("10.0k/s"),
            "clipped rate at 100 cols:\n{w100}"
        );
        assert!(
            w100.contains("93.8% hit "),
            "missing right margin at 100 cols:\n{w100}"
        );
        let _ = render_text_sized(&app, 40, 10);
    }
}
