//! Tab 2: additive operation-slot budget and independent dispatch-stall evidence.
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};
use zen2top_platform::core::{
    metrics::{RingBuffer, ZEN2_RETIRE_WIDTH},
    packs::MetricPack,
};

use super::{
    app::{App, WorkerCommand},
    braille::{render_braille_percent_plot, BraillePlot},
    chrome::Theme,
    pipeline_bars::{render_cycle_range_bar, render_slot_budget_bar, undispatched_cue, FE},
};

const BE_UPPER_HISTORY: &str = "Backend token stalls (upper)";
pub(super) const BE_ID: usize = 1;
const SLOT_HEIGHT: u16 = 4;
const CYCLE_HEADER_HEIGHT: u16 = 2;
const BE_BAND: Color = Color::Rgb(0x52, 0x18, 0x1c);

#[derive(Clone, Copy)]
pub(super) struct Reading {
    pub(super) id: usize,
    pub(super) name: &'static str,
    pub(super) short: &'static str,
    pub(super) value: Option<f64>,
    pub(super) upper: Option<f64>,
    pub(super) color: Color,
    pub(super) enabled: bool,
    pub(super) note: &'static str,
}

fn available(app: &App) -> bool {
    !app.no_pmu && app.snapshot.pmu_unavailable_reason.is_none()
}

fn pct(value: Option<f64>) -> Option<f64> {
    value.filter(|v| v.is_finite() && (0.0..=100.0).contains(v))
}

pub(super) fn readings(app: &App) -> [Reading; 8] {
    let m = &app.snapshot.core_metrics;
    let p = &m.pipeline_stalls;
    let q = &m.backend_queues6;
    let stalls = !app.no_pmu && app.has_pack(MetricPack::PipelineStalls);
    let queues = !app.no_pmu && app.has_pack(MetricPack::BackendQueues6);
    let row = |id, name, short, value, upper, color, enabled, note| Reading {
        id,
        name,
        short,
        value: if enabled && available(app) {
            pct(value)
        } else {
            None
        },
        upper: if enabled && available(app) {
            pct(upper)
        } else {
            None
        },
        color,
        enabled,
        note,
    };
    let mut rows = [
        row(
            0,
            "Frontend queue empty",
            "FE queue empty",
            p.frontend_pct,
            None,
            FE,
            stalls,
            "A9: cycles with empty micro-op queue; not frontend slots lost.",
        ),
        row(
            BE_ID,
            "Backend token stalls (lower)",
            "BE token stalls",
            p.backend_lower_pct,
            p.backend_upper_pct,
            Theme::RED,
            stalls,
            "AE/AF observed union bounds: solid = lower, hatched = possible overlap uncertainty.",
        ),
        row(
            2,
            "Retire / ROB stall",
            "ROB / retire",
            q.retire_pct,
            None,
            Theme::RED,
            queues,
            "Dispatch stall cycles on retirement tokens; not ROB occupancy.",
        ),
        row(
            3,
            "Integer / AGU scheduler stall",
            "INT/AGU",
            q.alu_pct,
            None,
            Theme::RED,
            queues,
            "Dispatch stall cycles on INT/AGU resources; not scheduler occupancy.",
        ),
        row(
            4,
            "FP scheduler stall",
            "FP scheduler",
            q.fp_sched_pct,
            None,
            Theme::RED,
            queues,
            "Dispatch stall cycles on FP scheduler resources; not scheduler occupancy.",
        ),
        row(
            5,
            "Load queue stall",
            "Load queue",
            q.load_queue_pct,
            None,
            Theme::RED,
            queues,
            "Dispatch stall cycles on load queue resources; not queue occupancy.",
        ),
        row(
            6,
            "Store queue stall",
            "Store queue",
            q.store_queue_pct,
            None,
            Theme::RED,
            queues,
            "Dispatch stall cycles on store queue resources; not queue occupancy.",
        ),
        row(
            7,
            "Integer physical register stall",
            "IntPRF",
            q.prf_pct,
            None,
            Theme::RED,
            queues,
            "Dispatch stall cycles on integer physical register resources; not register occupancy.",
        ),
    ];
    // FE and BE remain fixed. Sort queues by measured rate with missing values
    // last and a deterministic tie-breaker. Selection uses id, never rank.
    rows[2..].sort_unstable_by(|a, b| {
        match (a.value, b.value) {
            (Some(a), Some(b)) => b.total_cmp(&a),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        }
        .then_with(|| a.id.cmp(&b.id))
    });
    rows
}

fn format_pct(value: Option<f64>) -> String {
    value.map_or_else(|| "N/A".into(), |v| format!("{v:.1}%"))
}

pub(super) fn format_reading(row: Reading) -> String {
    if row.id == BE_ID {
        match (row.value, row.upper) {
            (Some(lo), Some(hi)) if hi >= lo => format!("{lo:.1}–{hi:.1}%"),
            (Some(lo), _) => format!("≥{lo:.1}%"),
            (_, Some(hi)) => format!("≤{hi:.1}%"),
            _ => "N/A".into(),
        }
    } else {
        format_pct(row.value)
    }
}

fn take(area: &mut Rect, height: u16) -> Rect {
    let h = height.min(area.height);
    let result = Rect::new(area.x, area.y, area.width, h);
    area.y += h;
    area.height -= h;
    result
}

fn line(frame: &mut Frame, area: Rect, content: impl Into<Line<'static>>) {
    if !area.is_empty() {
        frame.render_widget(Paragraph::new(content.into()).style(Theme::bg()), area);
    }
}

fn slot_budget(frame: &mut Frame, mut area: Rect, app: &App) {
    let m = &app.snapshot.core_metrics;
    let p = &m.pipeline_stalls;
    let (ret, flush, undisp, held) = app.slot_budget_display().map_or_else(
        || {
            let ret = if available(app)
                && m.retiring.valid
                && m.retiring.exact
                && app.has_pack(MetricPack::ExactRetiring)
            {
                pct(Some(m.retiring.pct))
            } else {
                None
            };
            (ret, None, None, app.snapshot.pmu_held && ret.is_some())
        },
        |(ret, flush, undisp, held)| (Some(ret), Some(flush), Some(undisp), held),
    );
    let prefix = if held { "~" } else { "" };
    let fmt = |v: Option<f64>| v.map_or_else(|| "N/A".into(), |v| format!("{prefix}{v:.1}%"));
    let dispatch = undisp.map_or_else(
        || "N/A".into(),
        |u| format!("{prefix}{:.2}", ZEN2_RETIRE_WIDTH * (1.0 - u / 100.0)),
    );
    let spec = app.speculation_display().map_or_else(
        || "N/A".into(),
        |(s, held)| {
            format!(
                "{}{}",
                if held { "~" } else { "" },
                format_pct(pct(Some(s)))
            )
        },
    );
    let throughput = m.throughput;
    let rate = |value: f64, valid: bool| {
        if available(app) && valid && value.is_finite() && value >= 0.0 {
            format!("{value:.2}")
        } else {
            "N/A".into()
        }
    };
    let ipc = rate(throughput.ipc, throughput.ipc_valid);
    let cpi = rate(throughput.actual_cpi, throughput.actual_cpi_valid);
    line(
        frame,
        take(&mut area, 1),
        Line::from(vec![
            Span::styled("TRACK 1 · SLOT BUDGET ÷6×cycles  ", Theme::bright()),
            Span::styled(
                format!(
                    "Dispatch {dispatch} ops/cyc │ Raw SPEC {spec} of ops │ IPC {ipc} CPI {cpi}"
                ),
                Theme::dim(),
            ),
        ]),
    );
    render_slot_budget_bar(frame, take(&mut area, 1), ret, flush, held);
    line(
        frame,
        take(&mut area, 1),
        Line::from(vec![
            Span::styled(
                format!("Retiring {}  ", fmt(ret)),
                Style::default().fg(Theme::GREEN),
            ),
            Span::styled(
                format!("Flush est. {}  ", fmt(flush)),
                Style::default().fg(Theme::MAGENTA),
            ),
            Span::styled(
                format!("Undispatched {}  │  55% practical guide", fmt(undisp)),
                Theme::dim(),
            ),
        ]),
    );
    let fe = if available(app) && app.has_pack(MetricPack::PipelineStalls) {
        pct(p.frontend_pct)
    } else {
        None
    };
    let be = if available(app) && app.has_pack(MetricPack::PipelineStalls) {
        pct(p.backend_lower_pct)
    } else {
        None
    };
    line(
        frame,
        take(&mut area, 1),
        Line::styled(
            if held {
                "Held slot budget · awaiting coherent sample"
            } else {
                undispatched_cue(ret, undisp, fe, be)
            },
            Theme::dim(),
        ),
    );
}

#[derive(Clone, Copy)]
struct Layout {
    visible: usize,
    offset: usize,
    selected: Option<usize>,
}

fn layout(rows: &[Reading; 8], selected: usize, height: u16) -> Layout {
    let enabled = || rows.iter().filter(|r| r.enabled);
    let count = enabled().count();
    let selected_rank = enabled().position(|r| r.id == selected).unwrap_or(0);
    // Preserve a graph even when the terminal shrinks. At a 24-line body
    // this leaves ten lines for its heading, eight plot rows and explanation.
    let visible = count.min(usize::from(
        height.saturating_sub(SLOT_HEIGHT + CYCLE_HEADER_HEIGHT + 4),
    ));
    let offset = (selected_rank + 1)
        .saturating_sub(visible)
        .min(count.saturating_sub(visible));
    Layout {
        visible,
        offset,
        selected: enabled().nth(selected_rank).map(|r| r.id),
    }
}

fn cycle_columns(area: Rect) -> (Rect, Rect, Rect) {
    let label_w = if area.width >= 70 { 20 } else { 16 }.min(area.width);
    let value_w = 14.min(area.width.saturating_sub(label_w));
    (
        Rect::new(area.x, area.y, label_w, area.height),
        Rect::new(
            area.x + label_w,
            area.y,
            area.width - label_w - value_w,
            area.height,
        ),
        Rect::new(area.right() - value_w, area.y, value_w, area.height),
    )
}

fn ruler(frame: &mut Frame, area: Rect) {
    let (label, bar, _) = cycle_columns(area);
    line(
        frame,
        label,
        Line::styled("↑↓ select · Enter", Theme::dim()),
    );
    if bar.width < 5 || bar.is_empty() {
        return;
    }
    let buf = frame.buffer_mut();
    for x in 0..bar.width {
        buf[(bar.x + x, bar.y)]
            .set_symbol("─")
            .set_style(Theme::dim());
    }
    for tick in [0u16, 25, 50, 75, 100] {
        let label = tick.to_string();
        let start = (u32::from(bar.width - 1) * u32::from(tick) / 100) as u16;
        let start = start
            .saturating_sub(label.len() as u16 / 2)
            .min(bar.width.saturating_sub(label.len() as u16));
        if label.len() <= usize::from(bar.width) {
            for (i, ch) in label.chars().enumerate() {
                buf[(bar.x + start + i as u16, bar.y)]
                    .set_char(ch)
                    .set_style(Theme::dim());
            }
        }
    }
}

fn cycle_row(frame: &mut Frame, area: Rect, row: Reading, selected: bool) {
    let (label, bar, value) = cycle_columns(area);
    let style = if selected {
        Theme::selected().add_modifier(Modifier::BOLD)
    } else {
        Theme::bg()
    };
    line(
        frame,
        label,
        Line::styled(
            format!("{} {}", if selected { "›" } else { " " }, row.short),
            style,
        ),
    );
    let upper = row.upper.filter(|hi| row.value.is_none_or(|lo| *hi >= lo));
    render_cycle_range_bar(frame, bar, row.value, upper, row.color);
    let text = format_reading(row);
    line(
        frame,
        value,
        Line::styled(
            format!("{text:>width$}", width = usize::from(value.width)),
            style,
        ),
    );
}

pub(super) fn mux_warning(rows: &[Reading; 8]) -> bool {
    rows[1].enabled
        && rows[2..].iter().any(|q| {
            q.enabled
                && q.value
                    .zip(rows[1].upper)
                    .is_some_and(|(q, hi)| q > hi + 1.0)
        })
}

fn cycles(frame: &mut Frame, mut area: Rect, rows: &[Reading; 8], plan: Layout) {
    let warning = mux_warning(rows);
    line(
        frame,
        take(&mut area, 1),
        Line::from(vec![
            Span::styled("TRACK 2 · STALL CYCLES ÷cycles  ", Theme::bright()),
            Span::styled(
                if warning {
                    "⚠ 6Q exceeds BE hi: mux/scope mismatch"
                } else {
                    "Independent rates · BE range · overlap possible"
                },
                if warning {
                    Style::default().fg(Theme::YELLOW)
                } else {
                    Theme::dim()
                },
            ),
        ]),
    );
    ruler(frame, take(&mut area, 1));
    for row in rows
        .iter()
        .filter(|r| r.enabled)
        .skip(plan.offset)
        .take(plan.visible)
    {
        cycle_row(
            frame,
            take(&mut area, 1),
            *row,
            plan.selected == Some(row.id),
        );
    }
}

// BE history uses the same sample index on both bounded ring buffers. Align
// recent samples at the right edge, never bridge a missing observation or
// turn a lone upper bound into a measured lower bound.
fn backend_history(frame: &mut Frame, mut area: Rect, app: &App, row: Reading) {
    let empty = RingBuffer::new(1);
    let lo = app.history.overview(row.name).unwrap_or(&empty);
    let hi = app.history.overview(BE_UPPER_HISTORY).unwrap_or(&empty);
    line(
        frame,
        take(&mut area, 1),
        Line::styled(
            format!(
                "BE token stalls history (%)  │  Live {}  │  Mean {} – {}",
                format_reading(row),
                format_pct(lo.mean()),
                format_pct(hi.mean())
            ),
            Theme::bright(),
        ),
    );
    if area.height == 0 || area.width < 8 {
        return;
    }
    let axis = 7u16;
    let width = usize::from(area.width - axis);
    let n = lo.len().max(hi.len());
    let skip = n.saturating_sub(width);
    let x_offset = width.saturating_sub(n);
    let lows = std::iter::repeat_n(None, n - lo.len())
        .chain(lo.iter())
        .skip(skip);
    let highs = std::iter::repeat_n(None, n - hi.len())
        .chain(hi.iter())
        .skip(skip);
    let samples: Vec<_> = lows
        .zip(highs)
        .map(|(l, h)| {
            let l = pct(l);
            let h = pct(h).filter(|h| l.is_none_or(|l| *h >= l));
            (l, h)
        })
        .collect();
    let has_data = samples.iter().any(|(l, h)| l.is_some() || h.is_some());
    let project = |v: f64| ((1.0 - v / 100.0) * f64::from(area.height - 1)).round() as u16;
    let mean = samples
        .iter()
        .filter_map(|(l, _)| *l)
        .fold((0.0, 0usize), |(sum, n), v| (sum + v, n + 1));
    let mean_y = (mean.1 > 0).then(|| project(mean.0 / mean.1 as f64));
    let buf = frame.buffer_mut();
    for y in 0..area.height {
        let tick = if y == 0 {
            Some(100)
        } else if y == area.height - 1 {
            Some(0)
        } else if y == area.height / 2 {
            Some(50)
        } else {
            None
        };
        if let Some(value) = tick {
            let label = format!("{value:>6}");
            for (i, c) in label.chars().enumerate() {
                buf[(area.x + i as u16, area.y + y)]
                    .set_char(c)
                    .set_style(Theme::dim());
            }
        }
        for x in 0..width {
            let cell = &mut buf[(area.x + axis + x as u16, area.y + y)];
            let (l, h) = x
                .checked_sub(x_offset)
                .and_then(|i| samples.get(i))
                .copied()
                .unwrap_or((None, None));
            let (l, h) = (l.map(project), h.map(project));
            if l == Some(y) {
                cell.set_symbol("●").set_fg(row.color).set_bg(Theme::BG);
            } else if h == Some(y) || l.zip(h).is_some_and(|(l, h)| y >= h && y < l) {
                cell.set_symbol("▒").set_fg(row.color).set_bg(BE_BAND);
            } else if mean_y == Some(y) {
                cell.set_symbol("─").set_style(Theme::dim());
            } else {
                cell.set_symbol(" ").set_style(Theme::bg());
            }
        }
    }
    if !has_data {
        line(
            frame,
            Rect::new(area.x + axis, area.y, area.width - axis, 1),
            Line::styled("No measured history yet", Theme::dim()),
        );
    }
}

fn history(frame: &mut Frame, mut area: Rect, app: &App, row: Reading, fullscreen: bool) {
    if area.is_empty() {
        return;
    }
    let explanation = fullscreen || area.height >= 10;
    if fullscreen {
        line(
            frame,
            take(&mut area, 1),
            Line::styled(format!("{}  │  Esc: back", row.name), Theme::bright()),
        );
    }
    let height = area.height.saturating_sub(u16::from(explanation));
    let plot = take(&mut area, height);
    if row.id == BE_ID {
        backend_history(frame, plot, app, row);
    } else {
        let empty = RingBuffer::new(1);
        let history = app.history.overview(row.name).unwrap_or(&empty);
        render_braille_percent_plot(
            frame,
            plot,
            BraillePlot {
                title: row.name,
                stats: vec![Span::styled(
                    format!(
                        "Live {}  │  Mean {}",
                        format_reading(row),
                        format_pct(history.mean())
                    ),
                    Style::default().fg(row.color),
                )],
                history,
                enabled: true,
                color: row.color,
                min_val: Some(0.0),
                min_span: 2.0,
                baseline: None,
                axis_decimals: None,
            },
        );
        if history.iter().flatten().next().is_none() && plot.height > 1 {
            line(
                frame,
                Rect::new(
                    plot.x + 7.min(plot.width),
                    plot.y + 1,
                    plot.width.saturating_sub(7),
                    1,
                ),
                Line::styled("No measured history yet", Theme::dim()),
            );
        }
    }
    if explanation {
        line(
            frame,
            take(&mut area, 1),
            Line::styled(row.note, Theme::dim()),
        );
    }
}

pub(super) fn select_at(app: &mut App, area: Rect, y: u16) -> bool {
    if app.overview_detail.is_some() {
        return false;
    }
    let rows = readings(app);
    let plan = layout(&rows, app.pipeline_selected, area.height);
    let start = area.y.saturating_add(SLOT_HEIGHT + CYCLE_HEADER_HEIGHT);
    let Some(i) = y
        .checked_sub(start)
        .map(usize::from)
        .filter(|i| *i < plan.visible)
    else {
        return false;
    };
    if let Some(row) = rows.iter().filter(|r| r.enabled).nth(plan.offset + i) {
        app.pipeline_selected = row.id;
        true
    } else {
        false
    }
}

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
    if app.overview_detail.is_some() {
        return true;
    }
    let rows = readings(app);
    let enabled = || rows.iter().filter(|r| r.enabled);
    let count = enabled().count();
    if count == 0 {
        return true;
    }
    let rank = enabled()
        .position(|r| r.id == app.pipeline_selected)
        .unwrap_or(0);
    let rank = match key.code {
        KeyCode::Up | KeyCode::Char('k') => rank.saturating_sub(1),
        KeyCode::Down | KeyCode::Char('j') => (rank + 1).min(count - 1),
        KeyCode::Home => 0,
        KeyCode::End => count - 1,
        _ => rank,
    };
    if let Some(row) = enabled().nth(rank) {
        app.pipeline_selected = row.id;
        if key.code == KeyCode::Enter {
            app.overview_detail = Some(row.name);
        }
    }
    true
}

pub fn render(frame: &mut Frame, mut area: Rect, app: &App) {
    let rows = readings(app);
    if let Some(row) = rows
        .iter()
        .find(|r| r.enabled && Some(r.name) == app.overview_detail)
    {
        history(frame, area, app, *row, true);
        return;
    }
    let plan = layout(&rows, app.pipeline_selected, area.height);
    slot_budget(frame, take(&mut area, SLOT_HEIGHT), app);
    cycles(
        frame,
        take(&mut area, CYCLE_HEADER_HEIGHT + plan.visible as u16),
        &rows,
        plan,
    );
    if let Some(row) = rows.iter().find(|r| Some(r.id) == plan.selected) {
        history(frame, area, app, *row, false);
    } else {
        line(
            frame,
            take(&mut area, 1),
            Line::styled("Enable Pipeline Stalls / Backend 6Q via m.", Theme::dim()),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::app::{AppInit, TargetState};
    use ratatui::{backend::TestBackend, Terminal};
    use zen2top_platform::core::{
        config::Zen2Config,
        metrics::{BackendQueues6, PipelineStalls, Retiring},
        packs::PresetId,
    };

    fn fixture() -> App {
        let mut app = App::new(AppInit {
            config: Zen2Config::default(),
            enabled_packs: PresetId::KitchenSink.packs().to_vec(),
            no_pmu: false,
            interval_ms: 1000,
            target: TargetState::SystemWide,
            logical_cpus: Some(12),
            active_baseline: None,
        });
        let m = &mut app.snapshot.core_metrics;
        m.pipeline_stalls = PipelineStalls {
            frontend_pct: Some(44.0),
            backend_lower_pct: Some(29.0),
            backend_upper_pct: Some(46.0),
            speculation_ops_pct: Some(31.0),
            flush_slots_pct: Some(6.0),
            undispatched_slots_pct: Some(80.0),
            ..Default::default()
        };
        m.backend_queues6 = BackendQueues6 {
            retire_pct: Some(19.0),
            alu_pct: Some(32.0),
            fp_sched_pct: Some(10.0),
            load_queue_pct: Some(56.0),
            store_queue_pct: Some(35.0),
            prf_pct: Some(24.0),
            ..Default::default()
        };
        m.retiring = Retiring {
            pct: 14.0,
            exact: true,
            valid: true,
        };
        for i in 0..20 {
            app.history.push_overview(&[
                ("Frontend queue empty", Some(40.0 + f64::from(i % 5))),
                ("Backend token stalls (lower)", Some(29.0)),
                (BE_UPPER_HISTORY, Some(46.0)),
            ]);
        }
        app
    }

    fn snapshot(app: &App, width: u16, height: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(width, height)).unwrap();
        t.draw(|f| render(f, f.area(), app)).unwrap();
        let b = t.backend().buffer();
        (0..height)
            .map(|y| (0..width).map(|x| b[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn both_tracks_sorted_queues_and_history_fit_terminal_sizes() {
        let app = fixture();
        assert_eq!(app.pipeline_selected, BE_ID);
        for (w, h) in [(100, 24), (100, 27), (140, 43)] {
            let text = snapshot(&app, w, h);
            for label in [
                "TRACK 1",
                "Retiring 14.0%",
                "Flush est. 6.0%",
                "Undispatched 80.0%",
                "55% practical guide",
                "TRACK 2",
                "FE queue empty",
                "BE token stalls",
                "29.0–46.0%",
                "ROB / retire",
                "INT/AGU",
                "FP scheduler",
                "Load queue",
                "Store queue",
                "IntPRF",
                "mux/scope mismatch",
                "Mean",
            ] {
                assert!(text.contains(label), "missing {label} at {w}x{h}:\n{text}");
            }
            assert!(text.find("Load queue").unwrap() < text.find("Store queue").unwrap());
            assert!(text.find("Store queue").unwrap() < text.find("INT/AGU").unwrap());
            assert!(text.find("IntPRF").unwrap() < text.find("ROB / retire").unwrap());
            assert!(text.find("ROB / retire").unwrap() < text.find("FP scheduler").unwrap());
            assert!(text.contains("BE token stalls history (%)"));
            assert!(text.lines().skip(15).any(|l| l.contains('▒')));
        }
    }

    #[test]
    fn tab2_all_histories_have_fixed_ticks_including_empty_and_fullscreen() {
        let mut app = fixture();
        for id in 0..8 {
            app.pipeline_selected = id;
            for fullscreen in [false, true] {
                app.overview_detail = if fullscreen {
                    readings(&app).iter().find(|r| r.id == id).map(|r| r.name)
                } else {
                    None
                };
                let text = snapshot(&app, 100, 27);
                let ticks: Vec<_> = text
                    .lines()
                    .filter_map(|line| {
                        let axis: String = line.chars().take(6).collect();
                        match axis.trim() {
                            "100" => Some(100),
                            "50" => Some(50),
                            "0" => Some(0),
                            _ => None,
                        }
                    })
                    .collect();
                assert_eq!(ticks, [100, 50, 0], "{id} {fullscreen}: {text}");
            }
        }
    }

    #[test]
    fn ranking_change_preserves_selected_metric_and_click_uses_display_order() {
        let mut app = fixture();
        let area = Rect::new(0, 2, 100, 24);
        assert!(select_at(
            &mut app,
            area,
            area.y + SLOT_HEIGHT + CYCLE_HEADER_HEIGHT + 2
        ));
        assert_eq!(app.pipeline_selected, 5);
        app.snapshot.core_metrics.backend_queues6.load_queue_pct = Some(1.0);
        let text = snapshot(&app, 100, 24);
        assert!(text.contains("› Load queue"), "{text}");
        let mut cmds = Vec::new();
        assert!(handle_key(
            &mut app,
            KeyEvent::from(KeyCode::Enter),
            &mut cmds
        ));
        assert_eq!(app.overview_detail, Some("Load queue stall"));
        assert!(handle_key(
            &mut app,
            KeyEvent::from(KeyCode::Esc),
            &mut cmds
        ));
        assert!(app.overview_detail.is_none());
    }

    #[test]
    fn backend_range_history_has_uncertainty_and_missing_budget_stays_unmeasured() {
        let mut app = fixture();
        app.pipeline_selected = BE_ID;
        let text = snapshot(&app, 100, 24);
        assert!(text.contains("BE token stalls history (%)"), "{text}");
        assert!(text.contains("Mean 29.0% – 46.0%"), "{text}");
        assert!(text.lines().skip(15).any(|l| l.contains('▒')), "{text}");
        app.snapshot.core_metrics.pipeline_stalls.flush_slots_pct = None;
        let text = snapshot(&app, 100, 24);
        assert!(text.contains("Flush est. N/A"), "{text}");
        assert!(text.contains("Undispatched N/A"), "{text}");
        assert!(text.contains("Slot budget unmeasured"), "{text}");
    }

    #[test]
    fn held_slot_budget_is_marked_and_does_not_infer_current_pressure() {
        let mut app = fixture();
        app.snapshot.pmu_held = true;
        let text = snapshot(&app, 100, 24);
        for label in [
            "Dispatch ~1.20",
            "Retiring ~14.0%",
            "Flush est. ~6.0%",
            "Undispatched ~80.0%",
            "Held slot budget · awaiting coherent sample",
        ] {
            assert!(text.contains(label), "missing {label}: {text}");
        }
        assert!(!text.contains("Frontend starvation dominates"), "{text}");
        assert!(!text.contains("Mixed FE + BE pressure"), "{text}");
    }

    #[test]
    fn small_terminal_keeps_selected_metric_and_history_visible() {
        let mut app = fixture();
        app.pipeline_selected = 4;
        let text = snapshot(&app, 55, 16);
        assert!(text.contains("› FP scheduler"), "{text}");
        assert!(text.contains("FP scheduler stall"), "{text}");
    }
}
