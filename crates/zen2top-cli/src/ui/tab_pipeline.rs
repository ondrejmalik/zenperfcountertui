//! Tab 8: the redesigned prototype's three-stage uPipe and resource gauges.
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    layout::{Alignment, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};
use zen2top_platform::core::{
    metrics::RingBuffer,
    packs::{pack_core_pmcs_for_family, MetricPack, PresetId, AMD_FAMILY_ZEN2},
};

use super::{
    app::{App, WorkerCommand},
    braille::{render_braille_plot, split_two_graphs, BraillePlot},
    chrome::{render_h_rule, Theme},
};

const PIPE: Color = Color::Rgb(38, 48, 61);
const HATCH: Color = Color::Rgb(59, 67, 84);

#[derive(Clone, Copy)]
pub(super) struct Reading {
    pub name: &'static str,
    pub short: &'static str,
    pub value: Option<f64>,
    pub color: Color,
    pub enabled: bool,
    pub note: &'static str,
}

pub(super) fn available(app: &App) -> bool {
    !app.no_pmu && app.snapshot.pmu_unavailable_reason.is_none()
}

fn pct(value: Option<f64>) -> Option<f64> {
    value.filter(|v| v.is_finite() && (0.0..=100.0).contains(v))
}

pub(super) fn readings(app: &App) -> [Reading; 10] {
    let m = &app.snapshot.core_metrics;
    let p = &m.pipeline_stalls;
    let q = &m.backend_queues6;
    let stalls = !app.no_pmu && app.has_pack(MetricPack::PipelineStalls);
    let spec = stalls
        && app.has_pack(MetricPack::ExactRetiring)
        && app.has_pack(MetricPack::OpCacheDecode);
    let queues = !app.no_pmu && app.has_pack(MetricPack::BackendQueues6);
    let row = |name, short, value, color, enabled, note| Reading {
        name,
        short,
        value: if enabled && available(app) {
            pct(value)
        } else {
            None
        },
        color,
        enabled,
        note,
    };
    [
        row(
            "Frontend queue empty",
            "FE empty",
            p.frontend_pct,
            Theme::YELLOW,
            stalls,
            "A9: whole cycles with an empty micro-op queue, not lost slots.",
        ),
        row(
            "Backend token stalls (lower)",
            "BE lo",
            p.backend_lower_pct,
            Theme::RED,
            stalls,
            "Lower bound of the observed AE/AF union only.",
        ),
        row(
            "Backend token stalls (upper)",
            "BE hi",
            p.backend_upper_pct,
            Theme::RED,
            stalls,
            "Upper bound of the observed AE/AF union only; not complete backend stalls.",
        ),
        row(
            "Speculation ops proxy",
            "SPEC ops",
            p.speculation_ops_pct,
            Theme::MAGENTA,
            spec,
            "Dispatched minus retired operations / dispatched operations; not cycles.",
        ),
        row(
            "Integer misc token stall",
            "INT misc",
            q.int_misc_pct,
            Theme::BLUE,
            queues,
            "Dispatch stall cycles on integer miscellaneous tokens.",
        ),
        row(
            "ALU token stall",
            "ALU tokens",
            q.alu_pct,
            Theme::BLUE,
            queues,
            "Dispatch stall cycles on ALU tokens; not scheduler occupancy.",
        ),
        row(
            "FP scheduler stall",
            "FP sched",
            q.fp_sched_pct,
            Theme::BLUE,
            queues,
            "Dispatch stall cycles on FP scheduler resources.",
        ),
        row(
            "Load queue stall",
            "Load queue",
            q.load_queue_pct,
            Theme::RED,
            queues,
            "Dispatch stall cycles on load queue resources.",
        ),
        row(
            "Store queue stall",
            "Store queue",
            q.store_queue_pct,
            Theme::ORANGE,
            queues,
            "Dispatch stall cycles on store queue resources.",
        ),
        row(
            "Physical register stall",
            "PRF",
            q.prf_pct,
            Theme::MAGENTA,
            queues,
            "Dispatch stall cycles on physical register resources.",
        ),
    ]
}

pub(super) fn format_pct(value: Option<f64>) -> String {
    value.map_or_else(|| "N/A".into(), |v| format!("{v:.1}%"))
}

pub(super) fn format_num(value: Option<f64>) -> String {
    value
        .filter(|v| v.is_finite() && *v >= 0.0)
        .map_or_else(|| "N/A".into(), |v| format!("{v:.2}"))
}

pub(super) fn take(area: &mut Rect, height: u16) -> Rect {
    let h = height.min(area.height);
    let result = Rect::new(area.x, area.y, area.width, h);
    area.y += h;
    area.height -= h;
    result
}

pub(super) fn line(frame: &mut Frame, area: Rect, content: impl Into<Line<'static>>) {
    if area.width > 0 && area.height > 0 {
        frame.render_widget(Paragraph::new(content.into()).style(Theme::bg()), area);
    }
}

fn centered(frame: &mut Frame, area: Rect, value: String, style: Style) {
    if area.width > 0 && area.height > 0 {
        frame.render_widget(
            Paragraph::new(value)
                .alignment(Alignment::Center)
                .style(style),
            area,
        );
    }
}

fn columns(area: Rect, count: u16, index: u16) -> Rect {
    let left = area.width * index / count;
    let right = area.width * (index + 1) / count;
    Rect::new(area.x + left, area.y, right - left, area.height)
}

fn bounded_height(p: Option<f64>, max: u16) -> u16 {
    p.map_or(0, |v| (v * f64::from(max) / 100.0).round() as u16)
}

// The geometry echoes the SVG, but each taper has its own observed input.
// No subtraction from retiring, no residual slot percentage, no inferred union.
fn diagram(frame: &mut Frame, area: Rect, app: &App, rows: &[Reading; 10]) {
    if area.height < 4 || area.width < 18 {
        return;
    }
    let mut body = area;
    let headers = take(&mut body, 1);
    let headings = if area.width >= 90 {
        [
            "1. FRONTEND DELIVERY",
            "2. DISPATCH GATE / BACKEND",
            "3. RETIRING (6-WIDE)",
        ]
    } else {
        ["1. FRONTEND", "2. BACKEND", "3. RETIRING"]
    };
    for (i, label) in headings.into_iter().enumerate() {
        centered(
            frame,
            columns(headers, 3, i as u16),
            label.into(),
            Theme::dim(),
        );
    }
    let height = body.height.saturating_sub(2);
    let graphics = take(&mut body, height);
    let ret = app.snapshot.core_metrics.retiring;
    let ret_value =
        if available(app) && ret.valid && ret.exact && app.has_pack(MetricPack::ExactRetiring) {
            pct(Some(ret.pct))
        } else {
            None
        };
    let fe = rows[0].value;
    let spec = rows[3].value;
    // max only describes the strongest covered queue; missing counterparts
    // are not silently treated as zero.
    let max_pair = |a: Option<f64>, b: Option<f64>| a.zip(b).map(|(a, b)| a.max(b));
    let mem = max_pair(rows[7].value, rows[8].value);
    let exec = max_pair(rows[5].value, rows[6].value);
    let center = height / 2;
    // A positive reading gets a visible schematic wedge even at terminal
    // resolution. Exact values are printed below; missing and zero stay blank.
    let schematic = |value: Option<f64>, max: u16| {
        if value.is_some_and(|v| v > 0.0) {
            bounded_height(value, max).max(2).min(max)
        } else {
            0
        }
    };
    let fe_max = schematic(fe, center);
    let spec_max = schematic(spec, height - center);
    let ret_h = schematic(ret_value, height);
    let ret_top = (height - ret_h) / 2;
    let ret_end = ret_top + ret_h;
    for stage in 0..3 {
        let c = columns(graphics, 3, stage);
        let width = c.width.saturating_sub(1);
        for x in 0..width {
            // Each colored wedge narrows toward its respective gate.
            let taper = |start: u16| {
                (u32::from(start) * u32::from(width.saturating_sub(x + 1)))
                    .div_ceil(u32::from(width.saturating_sub(1).max(1))) as u16
            };
            let fe_h = taper(fe_max);
            let spec_h = taper(spec_max);
            let mem_h = taper(schematic(mem, ret_top));
            let exec_h = taper(schematic(exec, height - ret_end));
            let hatch_top = taper(ret_top);
            let hatch_bottom = taper(height - ret_end);
            for y in 0..height {
                let retiring = ret_h > 0 && y >= ret_top && y < ret_end;
                let (symbol, color) = match stage {
                    0 if retiring => ("█", Theme::GREEN),
                    0 if y >= fe_max.saturating_sub(fe_h) && y < fe_max => ("█", Theme::YELLOW),
                    0 if y >= height - spec_max && y < height - spec_max + spec_h => {
                        ("█", Theme::MAGENTA)
                    }
                    0 if y >= fe_max && y < height - spec_max => ("█", PIPE),
                    1 if y < ret_top && y >= ret_top.saturating_sub(mem_h) => ("█", Theme::RED),
                    1 if y >= ret_end && y < ret_end.saturating_add(exec_h) => ("█", Theme::BLUE),
                    1 if retiring => ("█", Theme::GREEN),
                    1 if y >= ret_top.saturating_sub(hatch_top)
                        && y < ret_end.saturating_add(hatch_bottom) =>
                    {
                        ("░", HATCH)
                    }
                    1 => (" ", PIPE),
                    2 if retiring => ("█", Theme::GREEN),
                    2 if ret_value.is_none() && y == center => ("░", HATCH),
                    _ => (" ", PIPE),
                };
                frame.buffer_mut()[(c.x + x, c.y + y)]
                    .set_symbol(symbol)
                    .set_fg(color)
                    .set_bg(Theme::BG);
            }
        }
    }
    let labels = take(&mut body, 1);
    centered(
        frame,
        columns(labels, 3, 0),
        format!("FE {}  SPEC {}", format_pct(fe), format_pct(spec)),
        Theme::fg_style(),
    );
    centered(
        frame,
        columns(labels, 3, 1),
        format!("Mem Q {}  Exec Q {}", format_pct(mem), format_pct(exec)),
        Theme::fg_style(),
    );
    centered(
        frame,
        columns(labels, 3, 2),
        format!("Retiring {}", format_pct(ret_value)),
        Theme::green(),
    );
    let labels = take(&mut body, 1);
    let t = app.snapshot.core_metrics.throughput;
    let ipc = (available(app) && t.ipc_valid).then_some(t.ipc);
    let cpi = (available(app) && t.actual_cpi_valid).then_some(t.actual_cpi);
    centered(
        frame,
        columns(labels, 3, 0),
        "cycle / op proxies".into(),
        Theme::dim(),
    );
    centered(
        frame,
        columns(labels, 3, 1),
        format!("ROB N/A  PRF {}", format_pct(rows[9].value)),
        Theme::dim(),
    );
    centered(
        frame,
        columns(labels, 3, 2),
        format!("IPC {}  CPI {}", format_num(ipc), format_num(cpi)),
        Theme::dim(),
    );
}

fn gauge(frame: &mut Frame, area: Rect, row: Reading, selected: bool) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let style = if selected {
        Theme::selected().add_modifier(Modifier::BOLD)
    } else {
        Theme::bg()
    };
    let label = format!(
        "{} {:<10} {:>6}",
        if selected { "›" } else { " " },
        row.short,
        format_pct(row.value)
    );
    let width = area.width.saturating_sub(21);
    let filled = bounded_height(row.value, width);
    let bar = if row.value.is_some() {
        "█".repeat(usize::from(filled))
    } else {
        String::new()
    };
    let remainder = if row.value.is_some() { "░" } else { "·" }.repeat(usize::from(width - filled));
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(label, style),
            Span::styled(bar, Style::default().fg(row.color)),
            Span::styled(remainder, Theme::muted()),
        ]))
        .style(style),
        area,
    );
}

fn detail(frame: &mut Frame, mut area: Rect, app: &App, row: Reading) {
    line(
        frame,
        take(&mut area, 1),
        Line::styled(format!(" {} — Esc: back", row.name), Theme::bright()),
    );
    line(
        frame,
        take(&mut area, 1),
        Line::styled(row.note, Theme::dim()),
    );
    let empty = RingBuffer::new(1);
    let history = app.history.overview(row.name).unwrap_or(&empty);
    render_braille_plot(
        frame,
        area,
        BraillePlot {
            title: row.name,
            stats: vec![Span::styled(
                format!(
                    "Live {} │ Window avg {}",
                    format_pct(row.value),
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
    let mut enabled = rows.iter().filter(|r| r.enabled);
    let count = enabled.clone().count();
    if count == 0 {
        return true;
    }
    app.pipeline_selected = match key.code {
        KeyCode::Up | KeyCode::Char('k') => app.pipeline_selected.saturating_sub(1),
        KeyCode::Down | KeyCode::Char('j') => (app.pipeline_selected + 1).min(count - 1),
        KeyCode::Home => 0,
        KeyCode::End => count - 1,
        _ => app.pipeline_selected.min(count - 1),
    };
    if key.code == KeyCode::Enter {
        app.overview_detail = enabled.nth(app.pipeline_selected).map(|r| r.name);
    }
    true
}

fn table_row(frame: &mut Frame, area: Rect, label: &'static str, color: Color, desc: String) {
    line(
        frame,
        area,
        Line::from(vec![
            Span::styled(
                format!("{label:<16}"),
                Style::default().fg(color).add_modifier(Modifier::BOLD),
            ),
            Span::styled(desc, Theme::dim()),
        ]),
    );
}

fn tables(frame: &mut Frame, area: Rect, app: &App) {
    let (mut left, mut right) = if area.width >= 100 {
        split_two_graphs(frame, area)
    } else {
        let mut a = area;
        let l = take(&mut a, 5);
        (l, a)
    };
    line(
        frame,
        take(&mut left, 1),
        Line::styled("VTUNE TMA VS ZEN 2 PMU REALITY", Theme::bright()),
    );
    for (label, color, desc) in [
        (
            "Retiring",
            Theme::GREEN,
            "Exact 6-wide utilization (C1 / 6*cyc)",
        ),
        ("Front-End", Theme::YELLOW, "A9 empty micro-op queue cycles"),
        (
            "Bad Spec",
            Theme::MAGENTA,
            "Ops proxy: dispatched vs retired",
        ),
        (
            "Mem vs Core",
            Theme::RED,
            "LQ/SQ vs ALU/FP; ROB unavailable",
        ),
    ] {
        table_row(frame, take(&mut left, 1), label, color, desc.into());
    }
    line(
        frame,
        take(&mut right, 1),
        Line::styled("ZEN 2 6-PMC COUNTER PACKING", Theme::bright()),
    );
    // Cache family-specific plans; the heading describes Zen 2 when no
    // family has been discovered yet. Refresh on discovery or family change.
    type PresetSummary = (u8, u8, u8, f64);
    type CachedPlans = (u32, [PresetSummary; 3]);
    thread_local! {
        static PLANS: std::cell::Cell<Option<CachedPlans>> = const { std::cell::Cell::new(None) };
    }
    let family = app.cpu_family.unwrap_or(AMD_FAMILY_ZEN2);
    let plans = PLANS.with(|cache| {
        if let Some((_, plans)) = cache
            .get()
            .filter(|(cached_family, _)| *cached_family == family)
        {
            return plans;
        }
        let plans = [PresetId::Rtss, PresetId::Backend6q, PresetId::KitchenSink].map(|preset| {
            let p = pack_core_pmcs_for_family(preset.packs(), Some(family))
                .expect("canonical preset contains a nonempty selection");
            (
                p.core_slots,
                p.capacity_slots,
                p.mux_groups,
                p.duty_cycle_pct,
            )
        });
        cache.set(Some((family, plans)));
        plans
    });
    for (i, (label, color)) in [
        ("RTSS Overlay", Theme::CYAN),
        ("Backend 6Q", Theme::RED),
        ("Kitchen Sink", Theme::YELLOW),
    ]
    .into_iter()
    .enumerate()
    {
        let (slots, cap, groups, duty) = plans[i];
        table_row(
            frame,
            take(&mut right, 1),
            label,
            color,
            format!("{slots}/{cap} slots · {groups} groups · {duty:.0}% duty"),
        );
    }
    if let Some(p) = &app.pack_plan {
        table_row(
            frame,
            take(&mut right, 1),
            "Active plan",
            Theme::FG,
            format!(
                "{}/{} slots · {} groups · {:.0}% duty",
                p.core_slots, p.capacity_slots, p.mux_groups, p.duty_cycle_pct
            ),
        );
    }
}

pub fn render(frame: &mut Frame, mut area: Rect, app: &App) {
    let rows = readings(app);
    if let Some(row) = rows
        .iter()
        .find(|r| r.enabled && Some(r.name) == app.overview_detail)
    {
        detail(frame, area, app, *row);
        return;
    }
    line(
        frame,
        take(&mut area, 1),
        Line::styled("ZEN 2 MICROARCHITECTURE PIPE (uPipe)", Theme::bright()),
    );
    line(frame, take(&mut area, 1), Line::styled("Independent rates; schematic taper sizes, not additive TMA slots. BE bounds cover observed AE/AF only.", Theme::dim()));
    let count = rows.iter().filter(|r| r.enabled).count();
    let columns_count = if area.width >= 105 {
        3
    } else if area.width >= 66 {
        2
    } else {
        1
    };
    let gauge_rows = (count as u16).div_ceil(columns_count);
    // Keep room for selectable readings before spending height on the pipe.
    let diagram_height = area.height.saturating_sub(gauge_rows + 4).min(15);
    if diagram_height >= 5 {
        diagram(frame, take(&mut area, diagram_height), app, &rows);
    }
    render_h_rule(frame, take(&mut area, 1));
    line(
        frame,
        take(&mut area, 1),
        Line::styled(
            if area.width >= 64 {
                "PIPELINE & BACKEND 6Q  │  ↑↓ Select · Enter History · ROB N/A"
            } else {
                "6Q · ROB N/A │ ↑↓ Select · Enter History"
            },
            Theme::bright(),
        ),
    );
    if count == 0 {
        line(
            frame,
            take(&mut area, 1),
            Line::styled("Enable Pipeline / Backend 6Q via m.", Theme::dim()),
        );
    } else {
        let selected = app.pipeline_selected.min(count - 1);
        let visible = usize::from(area.height.min(gauge_rows)) * usize::from(columns_count);
        let offset = ((selected + 1).saturating_sub(visible)).div_ceil(usize::from(columns_count))
            * usize::from(columns_count);
        let grid = take(&mut area, gauge_rows);
        for (i, row) in rows
            .iter()
            .filter(|r| r.enabled)
            .enumerate()
            .skip(offset)
            .take(visible)
        {
            let slot = (i - offset) as u16;
            let y = slot / columns_count;
            let r = Rect::new(grid.x, grid.y + y, grid.width, 1);
            gauge(
                frame,
                columns(r, columns_count, slot % columns_count),
                *row,
                i == selected,
            );
        }
    }
    if !app.has_pack(MetricPack::BackendQueues6) {
        line(
            frame,
            take(&mut area, 1),
            Line::styled("Backend 6Q disabled; select its pack via m.", Theme::dim()),
        );
    }
    render_h_rule(frame, take(&mut area, 1));
    tables(frame, area, app);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::app::{AppInit, TargetState};
    use ratatui::{backend::TestBackend, Terminal};
    use zen2top_platform::core::{
        config::Zen2Config,
        metrics::{BackendQueues6, PipelineStalls, Retiring},
    };

    pub(super) fn fixture() -> App {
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
            ..Default::default()
        };
        m.backend_queues6 = BackendQueues6 {
            int_misc_pct: Some(19.0),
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
        m.throughput.ipc = 0.7;
        m.throughput.ipc_valid = true;
        m.throughput.actual_cpi = 1.42;
        m.throughput.actual_cpi_valid = true;
        app
    }

    #[test]
    fn pipeline_wide_snapshot_has_taper_and_resource_rows() {
        let app = fixture();
        let mut t = Terminal::new(TestBackend::new(140, 43)).unwrap();
        t.draw(|f| render(f, f.area(), &app)).unwrap();
        let b = t.backend().buffer();
        let lines: Vec<String> = (0..43)
            .map(|y| (0..140).map(|x| b[(x, y)].symbol()).collect())
            .collect();
        let text = lines.join("\n");
        for label in [
            "FRONTEND DELIVERY",
            "DISPATCH GATE / BACKEND",
            "RETIRING (6-WIDE)",
            "ROB N/A",
            "INT misc",
            "ALU tokens",
            "FP sched",
            "Load queue",
            "Store queue",
            "PRF",
            "VTUNE TMA VS ZEN 2 PMU REALITY",
            "ZEN 2 6-PMC COUNTER PACKING",
        ] {
            assert!(text.contains(label), "missing {label}:\n{text}");
        }
        assert!(
            lines
                .iter()
                .any(|line| line.contains("Kitchen Sink") && line.contains("35/36 slots")),
            "{text}"
        );
        // At the left edge the amber wedge occupies more rows than at the gate.
        let amber = |x| {
            (3..15)
                .filter(|&y| b[(x, y)].fg == Theme::YELLOW && b[(x, y)].symbol() == "█")
                .count()
        };
        assert!(amber(0) > amber(40), "{text}");
        assert!((0..43).any(|y| b[(120, y)].fg == Theme::GREEN && b[(120, y)].symbol() == "█"));
    }

    #[test]
    fn pipeline_small_snapshot_keeps_selected_resource_visible() {
        let mut app = fixture();
        app.pipeline_selected = 9;
        let mut t = Terminal::new(TestBackend::new(55, 16)).unwrap();
        t.draw(|f| render(f, f.area(), &app)).unwrap();
        let b = t.backend().buffer();
        let text = (0..16)
            .map(|y| (0..55).map(|x| b[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("› PRF"), "{text}");
        assert!(text.contains("ROB N/A"), "{text}");
    }
}
