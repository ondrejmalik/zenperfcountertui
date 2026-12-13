//! Tab 2: three-stage uPipe diagram and compact resource gauges.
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
    braille::{render_braille_plot, BraillePlot},
    chrome::{render_h_rule, Theme},
};

const PIPE: Color = Color::Rgb(38, 48, 61);
const HELD_SPEC: Color = Color::Rgb(117, 91, 137);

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
            "Retire / ROB stall",
            "ROB",
            q.retire_pct,
            Theme::BLUE,
            queues,
            "Dispatch stall cycles on retirement tokens (AF/20); not ROB occupancy.",
        ),
        row(
            "Integer / AGU scheduler stall",
            "INT/AGU",
            q.alu_pct,
            Theme::BLUE,
            queues,
            "Dispatch stall cycles on INT/AGU; not scheduler occupancy.",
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
            "Integer physical register stall",
            "IntPRF",
            q.prf_pct,
            Theme::MAGENTA,
            queues,
            "Dispatch stall cycles on integer physical register resources.",
        ),
    ]
}

pub(super) fn format_pct(value: Option<f64>) -> String {
    value.map_or_else(|| "N/A".into(), |v| format!("{v:.1}%"))
}

fn display_pct(value: Option<f64>, held: bool) -> String {
    let value = format_pct(value);
    if held {
        format!("~{value}")
    } else {
        value
    }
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

// The three stages meet without a background gutter: a band must remain
// continuous from its entry to the point where it exits the pipe.
fn stage_area(area: Rect, stage: u16) -> Rect {
    columns(area, 3, stage)
}

// Half cells preserve a continuous filled polygon even on a short terminal.
// Equal colors use a solid background rather than a grid of block glyphs.
fn paint_half(frame: &mut Frame, x: u16, y: u16, upper: Color, lower: Color) {
    let cell = &mut frame.buffer_mut()[(x, y)];
    if upper == lower {
        cell.set_symbol(" ").set_fg(upper).set_bg(upper);
    } else {
        cell.set_symbol("▀").set_fg(upper).set_bg(lower);
    }
}

fn taper(height: u16, x: u16, width: u16) -> u16 {
    (u32::from(height) * u32::from(width.saturating_sub(x + 1)))
        .div_ceil(u32::from(width.saturating_sub(1).max(1))) as u16
}

// A group reports the maximum observed resource rate, not an additive
// category or a union. A missing sibling makes the maximum a lower estimate.
fn resource_max(values: &[Option<f64>]) -> (Option<f64>, bool) {
    (
        values.iter().flatten().copied().reduce(f64::max),
        values.iter().any(Option::is_none),
    )
}

fn resource_label(name: &str, value: (Option<f64>, bool)) -> String {
    match value {
        (Some(v), true) => format!("{name} ≥{v:.1}%"),
        (v, _) => format!("{name} {}", format_pct(v)),
    }
}

fn band_color(value: Option<f64>, color: Color) -> Color {
    if value.is_some_and(|v| v > 0.0) {
        color
    } else {
        PIPE
    }
}

fn band_label(frame: &mut Frame, area: Rect, row: u16, label: String, color: Color) {
    let width = (label.chars().count() as u16 + 2).min(area.width);
    centered(
        frame,
        Rect::new(area.x, area.y + row, width, 1),
        label,
        Style::default()
            .fg(if color == PIPE { Theme::FG } else { Theme::BG })
            .bg(color)
            .add_modifier(Modifier::BOLD),
    );
}

fn diagram(frame: &mut Frame, area: Rect, app: &App, rows: &[Reading; 10], spec_held: bool) {
    if area.height < 7 || area.width < 36 {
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
    let graphics_height = body.height.saturating_sub(1);
    let graphics = take(&mut body, graphics_height);
    if graphics.height < 5 {
        return;
    }
    let ret = app.snapshot.core_metrics.retiring;
    let ret_value =
        if available(app) && ret.valid && ret.exact && app.has_pack(MetricPack::ExactRetiring) {
            pct(Some(ret.pct))
        } else {
            None
        };
    let fe = rows[0].value;
    let spec = rows[3].value;
    let mem = resource_max(&[rows[7].value, rows[8].value]);
    // ROB and integer PRF are core-side resource pressure, not execution
    // throughput. Include them in the core-side maximum, never add them.
    let core = resource_max(&[rows[4].value, rows[5].value, rows[6].value, rows[9].value]);
    // Reserve a complete terminal row per band so every value fits INSIDE
    // the schematic at normal terminal heights, including zero and N/A.
    let h = graphics.height;
    let ret_rows = bounded_height(ret_value, h - 4).max(1).min(h - 4);
    let fe_rows = bounded_height(fe, h - ret_rows - 3)
        .max(1)
        .min(h - ret_rows - 3);
    let spec_rows = bounded_height(spec, h - ret_rows - fe_rows - 2)
        .max(1)
        .min(h - ret_rows - fe_rows - 2);
    let resource_rows = h - ret_rows - fe_rows - spec_rows;
    let mem_rows = resource_rows.div_ceil(2);
    let core_rows = resource_rows - mem_rows;
    let body_top = fe_rows * 2;
    let ret_top = body_top + mem_rows * 2;
    let ret_end = ret_top + ret_rows * 2;
    let body_end = ret_end + core_rows * 2;
    let height = h * 2;
    let fe_color = band_color(fe, Theme::YELLOW);
    let mem_color = band_color(mem.0, Theme::RED);
    let core_color = band_color(core.0, Theme::BLUE);
    let spec_color = band_color(spec, rows[3].color);
    let ret_color = band_color(ret_value, Theme::GREEN);
    let fe_label = format!("FE {}", format_pct(fe));
    let mem_label = resource_label("Mem Q", mem);
    let core_label = resource_label("Core Q", core);
    let spec_label = format!("SPEC {}", display_pct(spec, spec_held));
    let ret_label = format!("Retiring {}", format_pct(ret_value));
    // Keep an entire cell behind the FE label before the taper begins.
    let front = stage_area(graphics, 0);
    let fe_plateau = (fe_label.chars().count() as u16 + 2).min(front.width);
    let spec_h = ((spec_rows.saturating_sub(1)).max(1) * 2).min(height - body_end);
    for stage in 0..3 {
        let c = stage_area(graphics, stage);
        for x in 0..c.width {
            let fe_t = if x < fe_plateau {
                body_top
            } else {
                taper(body_top, x - fe_plateau, c.width - fe_plateau)
            };
            let mem_t = taper(mem_rows * 2, x, c.width);
            let core_t = taper(core_rows * 2, x, c.width);
            let elbow_width = (c.width / 7).max(1);
            let elbow_start = c.width.saturating_sub(elbow_width);
            let elbow = if x >= elbow_start {
                ((u32::from(height - body_end - spec_h) * u32::from(x - elbow_start + 1))
                    / u32::from(elbow_width)) as u16
            } else {
                0
            };
            let color_at = |y: u16| {
                if y >= ret_top && y < ret_end {
                    return ret_color;
                }
                match stage {
                    0 if y >= body_end && y < body_end + spec_h + elbow => spec_color,
                    0 if y >= body_top.saturating_sub(fe_t) && y < body_top => fe_color,
                    0 if y >= body_top && y < ret_top => mem_color,
                    0 if y >= ret_end && y < body_end => core_color,
                    1 if y < ret_top && y >= ret_top.saturating_sub(mem_t) => mem_color,
                    1 if y >= ret_end && y < ret_end + core_t => core_color,
                    _ => Theme::BG,
                }
            };
            for y in 0..graphics.height {
                paint_half(
                    frame,
                    c.x + x,
                    c.y + y,
                    color_at(y * 2),
                    color_at(y * 2 + 1),
                );
            }
        }
    }

    // Labels replace only complete cells of their own band, never paint over
    // an adjacent wedge or a half-cell boundary.
    band_label(frame, front, (fe_rows - 1) / 2, fe_label, fe_color);
    band_label(
        frame,
        front,
        fe_rows + (mem_rows - 1) / 2,
        mem_label,
        mem_color,
    );
    band_label(
        frame,
        front,
        ret_end / 2 + (core_rows - 1) / 2,
        core_label,
        core_color,
    );
    band_label(frame, front, body_end / 2, spec_label, spec_color);
    band_label(
        frame,
        stage_area(graphics, 2),
        ret_top / 2 + (ret_rows - 1) / 2,
        ret_label,
        ret_color,
    );
    let labels = take(&mut body, 1);
    let t = app.snapshot.core_metrics.throughput;
    let ipc = (available(app) && t.ipc_valid).then_some(t.ipc);
    let cpi = (available(app) && t.actual_cpi_valid).then_some(t.actual_cpi);
    centered(
        frame,
        columns(labels, 3, 0),
        "Q = max observed resources".into(),
        Theme::dim(),
    );
    centered(
        frame,
        columns(labels, 3, 1),
        format!(
            "BE {} / {}",
            format_pct(rows[1].value),
            format_pct(rows[2].value)
        ),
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
    let width = area.width.saturating_sub(21).min(12);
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
        Line::styled(format!(" {} | Esc: back", row.name), Theme::bright()),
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
                format!("{label:<14}"),
                Style::default().fg(color).add_modifier(Modifier::BOLD),
            ),
            Span::styled(desc, Theme::dim()),
        ]),
    );
}

fn tables(frame: &mut Frame, area: Rect, app: &App) {
    let (mut left, mut right) = if area.width >= 88 {
        let half = area.width / 2;
        // Restrict the dividing rule to the actual table rows.
        let h = area.height.min(5);
        for y in area.y..area.y + h {
            frame.buffer_mut()[(area.x + half, y)]
                .set_symbol("│")
                .set_style(Theme::rule());
        }
        (
            Rect::new(area.x, area.y, half.saturating_sub(1), h),
            Rect::new(area.x + half + 2, area.y, area.width - half - 2, h),
        )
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
        ("Retiring", Theme::GREEN, "Exact 6-wide (C1 / 6*cyc)"),
        ("Front-End", Theme::YELLOW, "A9 empty micro-op queue cycles"),
        ("Bad Spec", Theme::MAGENTA, "Dispatched vs retired ops"),
        ("Mem vs Core", Theme::RED, "LQ/SQ vs INT/AGU/FP; ROB stall"),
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
    let mut rows = readings(app);
    if let Some(row) = rows
        .iter()
        .find(|r| r.enabled && Some(r.name) == app.overview_detail)
    {
        detail(frame, area, app, *row);
        return;
    }
    // Display-only hold; the detail history and raw PMU metrics stay unchanged.
    let (spec_value, spec_held) = if rows[3].enabled && available(app) {
        app.speculation_display()
            .map_or((None, false), |(v, held)| (pct(Some(v)), held))
    } else {
        (None, false)
    };
    rows[3].value = spec_value;
    if spec_held {
        rows[3].color = HELD_SPEC;
    }
    line(
        frame,
        take(&mut area, 1),
        Line::styled("ZEN 2 MICROARCHITECTURE PIPE (uPipe)", Theme::bright()),
    );
    line(
        frame,
        take(&mut area, 1),
        Line::styled(
            "Independent cycle/op rates, schematic geometry. BE bounds cover observed AE/AF only.",
            Theme::dim(),
        ),
    );
    let count = rows.iter().filter(|r| r.enabled).count();
    let columns_count = if area.width >= 90 {
        3
    } else if area.width >= 66 {
        2
    } else {
        1
    };
    let queue_count = rows[4..].iter().filter(|r| r.enabled).count();
    let gauge_rows = (queue_count as u16).div_ceil(columns_count);
    // Place the two PMU tables immediately below the funnel, then the
    // compact 6Q grid. FE/SPEC/BE values are already printed on the funnel;
    // their selection appears in the 6Q header rather than another grid.
    let table_height = if area.width >= 88 { 5 } else { 10 };
    let reserved_tables = if area.height >= gauge_rows.max(1) + table_height + 9 {
        table_height
    } else {
        0
    };
    let diagram_height = area
        .height
        .saturating_sub(gauge_rows.max(1) + 3 + reserved_tables)
        .min(19);
    if diagram_height >= 7 {
        diagram(
            frame,
            take(&mut area, diagram_height),
            app,
            &rows,
            spec_held,
        );
    }
    render_h_rule(frame, take(&mut area, 1));
    if reserved_tables > 0 {
        tables(frame, take(&mut area, reserved_tables), app);
        render_h_rule(frame, take(&mut area, 1));
    }
    let selected = app.pipeline_selected.min(count.saturating_sub(1));
    let selected_pipeline = rows
        .iter()
        .filter(|r| r.enabled)
        .nth(selected)
        .filter(|r| rows[..4].iter().any(|p| p.name == r.name));
    let selection = selected_pipeline.map(|r| {
        format!(
            "› {} {}",
            r.short,
            display_pct(r.value, spec_held && r.name == rows[3].name)
        )
    });
    line(
        frame,
        take(&mut area, 1),
        Line::styled(
            if let Some(selection) = selection {
                if area.width < 70 {
                    format!("{selection} │ ↑↓/Enter")
                } else {
                    format!("{selection}  │  ↑↓ Select · Enter History")
                }
            } else if area.width >= 64 {
                "6Q  │  ↑↓ Select · Enter History".into()
            } else {
                "6Q │ ↑↓ Select · Enter History".into()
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
    } else if queue_count > 0 {
        let queue_start = count - queue_count;
        let selected_queue = selected.saturating_sub(queue_start);
        let visible = usize::from(area.height.min(gauge_rows)) * usize::from(columns_count);
        let offset = ((selected_queue + 1).saturating_sub(visible))
            .div_ceil(usize::from(columns_count))
            * usize::from(columns_count);
        let grid = take(&mut area, gauge_rows);
        for (i, row) in rows[4..]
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
                queue_start + i == selected,
            );
        }
    }
    if count > 0 && queue_count == 0 {
        line(
            frame,
            take(&mut area, 1),
            Line::styled("Backend 6Q disabled; select its pack via m.", Theme::dim()),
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
            "ROB",
            "INT/AGU",
            "FP sched",
            "Load queue",
            "Store queue",
            "IntPRF",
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
        assert!(text.contains("Retiring 14.0%"), "{text}");
    }

    #[test]
    fn pipeline_polygons_are_continuous_at_both_terminal_sizes() {
        let app = fixture();
        let rows = readings(&app);
        for (width, height) in [(100, 12), (140, 19)] {
            let mut t = Terminal::new(TestBackend::new(width, height)).unwrap();
            t.draw(|f| diagram(f, f.area(), &app, &rows, false))
                .unwrap();
            let b = t.backend().buffer();
            let body = Rect::new(0, 1, width, height - 2);
            let stage1 = stage_area(body, 0);
            let stage2 = stage_area(body, 1);
            let stage3 = stage_area(body, 2);
            let half_color = |x, half: u16| {
                let cell = &b[(x, body.y + half / 2)];
                if half % 2 == 0 && cell.symbol() == "▀" {
                    cell.fg
                } else {
                    cell.bg
                }
            };
            assert_eq!(half_color(stage1.x, 0), Theme::YELLOW);
            // The upstream and downstream bands meet with the same color
            // on both sides of the dispatch boundary (no gray delivery body).
            for half in 0..body.height * 2 {
                let upstream = half_color(stage1.right() - 1, half);
                let downstream = half_color(stage2.x, half);
                match upstream {
                    Theme::GREEN | Theme::RED | Theme::BLUE => assert_eq!(
                        downstream, upstream,
                        "disconnected band at half cell {half}"
                    ),
                    _ => assert_eq!(downstream, Theme::BG),
                }
            }
            let halves = |x, color| {
                (body.y..body.bottom())
                    .map(|y| {
                        let cell = &b[(x, y)];
                        if cell.symbol() == "▀" {
                            usize::from(cell.fg == color) + usize::from(cell.bg == color)
                        } else {
                            2 * usize::from(cell.bg == color)
                        }
                    })
                    .sum::<usize>()
            };
            for (stage, color) in [
                (stage1, Theme::YELLOW),
                (stage2, Theme::RED),
                (stage2, Theme::BLUE),
            ] {
                assert!(halves(stage.x, color) > 0);
                assert!(halves(stage.x, color) > halves(stage.right() - 2, color));
                assert_eq!(halves(stage.right() - 1, color), 0);
                let mut last = halves(stage.x, color);
                for x in stage.x..stage.right() {
                    let now = halves(x, color);
                    assert!(now <= last, "taper grew at {x}");
                    last = now;
                }
            }
            for stage in [stage1, stage2, stage3] {
                assert!((stage.x..stage.right()).all(|x| halves(x, Theme::GREEN) > 0));
            }
            assert!((stage1.x..stage1.right()).all(|x| halves(x, Theme::MAGENTA) > 0));
            assert!(halves(stage1.right() - 1, Theme::MAGENTA) >= halves(stage1.x, Theme::MAGENTA));
            for (label, color) in [
                ("FE 44.0%", Theme::YELLOW),
                ("Mem Q 56.0%", Theme::RED),
                ("Core Q 32.0%", Theme::BLUE),
                ("SPEC 31.0%", Theme::MAGENTA),
                ("Retiring 14.0%", Theme::GREEN),
            ] {
                let found = (body.y..body.bottom()).any(|y| {
                    let line: String = (0..width).map(|x| b[(x, y)].symbol()).collect();
                    line.find(label).is_some_and(|start| {
                        (start..start + label.len()).all(|x| b[(x as u16, y)].bg == color)
                    })
                });
                assert!(found, "missing embedded label {label} at {width}x{height}");
            }
            assert!((body.y..body.bottom()).all(|y| (0..width).all(|x| b[(x, y)].symbol() != "░")));
        }
    }

    #[test]
    fn partial_resource_max_keeps_observed_pressure_and_includes_rob() {
        let mut app = fixture();
        let q = &mut app.snapshot.core_metrics.backend_queues6;
        q.retire_pct = Some(78.0);
        q.alu_pct = None;
        q.store_queue_pct = None;
        let mut t = Terminal::new(TestBackend::new(100, 12)).unwrap();
        t.draw(|f| diagram(f, f.area(), &app, &readings(&app), false))
            .unwrap();
        let b = t.backend().buffer();
        let text = (0..12)
            .map(|y| (0..100).map(|x| b[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("Mem Q ≥56.0%"), "{text}");
        assert!(text.contains("Core Q ≥78.0%"), "{text}");
        assert!((1..10).any(|y| b[(0, y)].bg == Theme::RED));
        assert!((1..10).any(|y| b[(0, y)].bg == Theme::BLUE));
        assert_eq!(resource_max(&[None, None]), (None, true));
        assert_eq!(band_color(Some(0.0), Theme::RED), PIPE);
    }

    #[test]
    fn pipeline_unavailable_does_not_create_colored_values() {
        let mut app = fixture();
        app.no_pmu = true;
        let rows = readings(&app);
        let mut t = Terminal::new(TestBackend::new(100, 12)).unwrap();
        t.draw(|f| diagram(f, f.area(), &app, &rows, false))
            .unwrap();
        let b = t.backend().buffer();
        for y in 1..10 {
            for x in 0..100 {
                let cell = &b[(x, y)];
                for color in [
                    Theme::YELLOW,
                    Theme::RED,
                    Theme::BLUE,
                    Theme::GREEN,
                    Theme::MAGENTA,
                ] {
                    assert_ne!(cell.bg, color);
                    if cell.symbol() == "▀" {
                        assert_ne!(cell.fg, color);
                    }
                }
            }
        }
        assert!((1..10).any(|y| b[(5, y)].bg == PIPE));
    }

    #[test]
    fn pipeline_normal_terminal_has_both_tables_and_selection() {
        let mut app = fixture();
        let mut t = Terminal::new(TestBackend::new(100, 27)).unwrap();
        let mut cmds = Vec::new();
        assert!(handle_key(
            &mut app,
            KeyEvent::from(KeyCode::End),
            &mut cmds
        ));
        t.draw(|f| render(f, f.area(), &app)).unwrap();
        let b = t.backend().buffer();
        let text = (0..27)
            .map(|y| (0..100).map(|x| b[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        for label in [
            "VTUNE TMA VS ZEN 2 PMU REALITY",
            "ZEN 2 6-PMC COUNTER PACKING",
            "› IntPRF",
        ] {
            assert!(text.contains(label), "{label}: {text}");
        }
        assert!(
            text.find("RETIRING (6-WIDE)").unwrap()
                < text.find("VTUNE TMA VS ZEN 2 PMU REALITY").unwrap()
        );
        assert!(text.find("ZEN 2 6-PMC COUNTER PACKING").unwrap() < text.find("ROB").unwrap());
        assert!(!text.contains("BE lo"), "{text}");
        assert!(handle_key(
            &mut app,
            KeyEvent::from(KeyCode::Enter),
            &mut cmds
        ));
        assert_eq!(app.overview_detail, Some("Integer physical register stall"));
        assert!(handle_key(
            &mut app,
            KeyEvent::from(KeyCode::Esc),
            &mut cmds
        ));
        assert!(app.overview_detail.is_none());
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
        assert!(text.contains("› IntPRF"), "{text}");
    }
}
