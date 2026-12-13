//! Borderless top (2-line) and bottom (1-line) chrome matching `prototype/styles/zen2top.css`
//! and enforcing `docs/ARCHITECTURE_RULES.md` §5.1 (`AG-06`).

use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};
use zen2top_platform::core::{
    metrics::{SmtPairState, SMT_IDLE_C0_PCT},
    packs::{resolve_preset, MetricPack, PackPlan},
};

use super::app::{App, CoreScopeFilter, StatusBanner, Tab, TargetState};

/// Exact RGB color palette mirrored from `prototype/styles/zen2top.css`.
pub struct Theme;

impl Theme {
    pub const BG: Color = Color::Rgb(0x11, 0x13, 0x17);
    pub const BG_ELEV: Color = Color::Rgb(0x17, 0x1a, 0x21);
    pub const BG_ROW_HI: Color = Color::Rgb(0x1d, 0x22, 0x2c);
    pub const BG_SELECT: Color = Color::Rgb(0x23, 0x2a, 0x36);
    pub const BORDER: Color = Color::Rgb(0x2c, 0x32, 0x3f);
    pub const FG: Color = Color::Rgb(0xd6, 0xdb, 0xe3);
    pub const FG_BRIGHT: Color = Color::Rgb(0xee, 0xf1, 0xf6);
    pub const FG_DIM: Color = Color::Rgb(0x6f, 0x77, 0x85);
    pub const FG_MUTED: Color = Color::Rgb(0x4b, 0x52, 0x60);

    pub const GREEN: Color = Color::Rgb(0x5d, 0xc2, 0x7f);
    pub const YELLOW: Color = Color::Rgb(0xdf, 0xb0, 0x52);
    pub const RED: Color = Color::Rgb(0xe0, 0x64, 0x64);
    pub const CYAN: Color = Color::Rgb(0x5f, 0xb4, 0xc9);
    pub const BLUE: Color = Color::Rgb(0x6b, 0x96, 0xd6);
    pub const MAGENTA: Color = Color::Rgb(0xb3, 0x80, 0xd6);
    pub const ORANGE: Color = Color::Rgb(0xd9, 0x8d, 0x59);

    pub fn bg() -> Style {
        Style::default().bg(Self::BG).fg(Self::FG)
    }

    pub fn fg_style() -> Style {
        Style::default().fg(Self::FG)
    }

    pub fn elev() -> Style {
        Style::default().bg(Self::BG_ELEV).fg(Self::FG)
    }

    pub fn bright() -> Style {
        Style::default()
            .fg(Self::FG_BRIGHT)
            .add_modifier(Modifier::BOLD)
    }

    pub fn dim() -> Style {
        Style::default().fg(Self::FG_DIM)
    }

    pub fn muted() -> Style {
        Style::default().fg(Self::FG_MUTED)
    }

    pub fn rule() -> Style {
        Style::default().fg(Self::BORDER).bg(Self::BG)
    }

    pub fn row_hi() -> Style {
        Style::default().bg(Self::BG_ROW_HI).fg(Self::FG_BRIGHT)
    }

    pub fn selected() -> Style {
        Style::default().bg(Self::BG_SELECT).fg(Self::FG_BRIGHT)
    }

    pub fn green() -> Style {
        Style::default().fg(Self::GREEN)
    }

    pub fn yellow() -> Style {
        Style::default().fg(Self::YELLOW)
    }

    pub fn red() -> Style {
        Style::default().fg(Self::RED)
    }

    pub fn cyan() -> Style {
        Style::default().fg(Self::CYAN)
    }

    pub fn mux_style(mux_groups: u8, no_pmu: bool) -> Style {
        if no_pmu || mux_groups == 0 {
            Self::dim()
        } else {
            match mux_groups {
                1 => Style::default().fg(Self::GREEN),
                2 => Style::default().fg(Self::CYAN),
                3 => Style::default().fg(Self::YELLOW),
                _ => Style::default().fg(Self::ORANGE),
            }
        }
    }
}

/// Strictly <= 7 primary bottom bar items (`docs/ARCHITECTURE_RULES.md` §5.1 / `AG-06`).
pub const PRIMARY_BOTTOM_ITEMS: [(&str, &str); 7] = [
    ("1-8", "Tabs"),
    ("p", "Process"),
    ("m", "Packs"),
    ("b", "Baseline"),
    ("c", "CCX"),
    ("?", "Help"),
    ("q", "Quit"),
];

/// Keep the prototype's primary actions visible on the two dashboard tabs.
pub(super) fn primary_bottom_items(tab: Tab) -> &'static [(&'static str, &'static str)] {
    match tab {
        Tab::Overview => &[
            ("1-8", "Tabs"),
            ("m", "Preset"),
            ("g", "Gear"),
            ("s", "Sources"),
            ("Space", "Pause"),
            ("?", "PMCs"),
            ("q", "Quit"),
        ],
        Tab::UPipe => &[
            ("1-8", "Tabs"),
            ("m", "Preset"),
            ("Space", "Pause"),
            ("?", "PMCs"),
            ("p", "Process"),
            ("q", "Quit"),
        ],
        _ => &PRIMARY_BOTTOM_ITEMS,
    }
}

/// Short mux label matching `prototype/js/packs.js` (`formatMuxShort`).
pub fn format_mux_short(mux_groups: u8) -> String {
    match mux_groups {
        0 => "No-PMU".to_string(),
        1 => "0-Mux".to_string(),
        n => format!("{n}-Mux"),
    }
}

/// Top-bar pack plan summary matching `prototype/js/packs.js` (`formatPlanTopBarLabel`).
pub fn format_plan_top_bar_label(plan: Option<&PackPlan>, no_pmu: bool) -> String {
    let Some(plan) = plan.filter(|p| !no_pmu && p.mux_groups > 0) else {
        return "No-PMU (Win32)".to_string();
    };
    let name = plan
        .preset_slug
        .as_deref()
        .and_then(resolve_preset)
        .map_or("Custom", |preset| preset.display_name());
    if plan.mux_groups == 1 {
        format!("{name} 0-Mux")
    } else {
        let duty = (100.0 / f64::from(plan.mux_groups)).round() as u32;
        format!("{name} {}-Mux ({duty}%)", plan.mux_groups)
    }
}

/// Context-sensitive bottom-right hint matching `prototype/js/render-overview.js`.
pub fn bottom_hint(app: &App) -> &'static str {
    let attached = app.target.is_attached();
    match app.active_tab {
        Tab::Tlb => "↑/↓ Select │ Space/Enter Toggle DLL │ U Master IFEO │ s Sort",
        Tab::Memory if attached => "v Toggle VA/JIT Map │ Space Pause │ d Detach",
        Tab::Advisor => "↑/↓ Select │ Enter Jump │ f HW Burst",
        Tab::Threads if attached => "↑/↓ Select │ Enter Lock Core │ s Sort │ a Affinity │ R Revert",
        Tab::Profiler if attached => {
            "o On/Off-CPU │ f HW Burst │ v Flat/Tree │ t Scope │ r Clear │ / Filter"
        }
        Tab::Memory | Tab::Threads | Tab::Profiler => "/ Filter │ s Sort │ Enter Attach",
        Tab::Overview => "↑↓ Select │ Enter Detail",
        Tab::UPipe if app.overview_detail.is_some() => "Esc Back",
        Tab::UPipe => "↑↓ Select │ Enter Detail │ Esc Back",
        Tab::Cache => "v +CPI │ M Fast Preset │ Space Pause │ d Detach",
    }
}

/// Renders the 2-line top chrome bar matching `.top-line-1` and `.top-line-2` in the prototype.
pub fn render_top_chrome(frame: &mut Frame, area: Rect, app: &App) {
    if area.height == 0 || area.width == 0 {
        return;
    }

    let line1_area = Rect::new(area.x, area.y, area.width, 1);
    render_top_line_1(frame, line1_area, app);

    if area.height >= 2 {
        let line2_area = Rect::new(area.x, area.y + 1, area.width, 1);
        render_top_line_2(frame, line2_area, app);
    }
}

fn render_top_line_1(frame: &mut Frame, area: Rect, app: &App) {
    let sep = Span::styled(" │ ", Theme::muted().bg(Theme::BG_ELEV));

    let mut left: Vec<Span<'static>> = vec![
        Span::styled(" zen2top", Theme::bright().bg(Theme::BG_ELEV)),
        sep.clone(),
    ];

    match &app.target {
        TargetState::Waiting { name } => {
            left.push(Span::styled(
                format!("WAITING: {name}"),
                Theme::yellow().bg(Theme::BG_ELEV),
            ));
        }
        TargetState::Attached { pid, name } => {
            left.push(Span::styled(
                name.clone(),
                Theme::bright().bg(Theme::BG_ELEV),
            ));
            left.push(Span::styled(
                format!(" ({pid})"),
                Theme::dim().bg(Theme::BG_ELEV),
            ));
        }
        TargetState::SystemWide => {
            left.push(Span::styled(
                "SYSTEM-WIDE",
                Theme::cyan()
                    .bg(Theme::BG_ELEV)
                    .add_modifier(Modifier::BOLD),
            ));
        }
    }
    if let Some(badge) = app.core_scope.short_badge() {
        left.push(Span::styled(
            format!(" [{badge}]"),
            Style::default()
                .fg(Theme::CYAN)
                .bg(Theme::BG_SELECT)
                .add_modifier(Modifier::BOLD),
        ));
    }

    left.push(sep.clone());
    let mux_groups = app.pack_plan.as_ref().map_or(0, |p| p.mux_groups);
    let plan_label = format_plan_top_bar_label(app.pack_plan.as_ref(), app.no_pmu);
    left.push(Span::styled(
        plan_label,
        Theme::mux_style(mux_groups, app.no_pmu).bg(Theme::BG_ELEV),
    ));

    left.push(sep.clone());
    let ghz_span = match app.snapshot.eff_ghz.filter(|_| !app.no_pmu) {
        Some(ghz) => Span::styled(
            format!("{ghz:.2} GHz"),
            Style::default().fg(Theme::FG_BRIGHT).bg(Theme::BG_ELEV),
        ),
        None => Span::styled("GHz N/A", Theme::dim().bg(Theme::BG_ELEV)),
    };
    left.push(ghz_span);

    left.push(sep);
    left.push(Span::styled("Base: ", Theme::elev()));
    if let Some(base) = &app.active_baseline {
        left.push(Span::styled(
            base.name.clone(),
            Style::default().fg(Theme::FG_BRIGHT).bg(Theme::BG_ELEV),
        ));
        if !app.no_pmu && mux_groups != base.mux_groups {
            left.push(Span::styled(
                format!(
                    " [MUX DIFF ({} vs {})]",
                    format_mux_short(mux_groups),
                    format_mux_short(base.mux_groups)
                ),
                Theme::red().bg(Theme::BG_ELEV).add_modifier(Modifier::BOLD),
            ));
        }
    } else {
        left.push(Span::styled("none", Theme::dim().bg(Theme::BG_ELEV)));
    }

    let right_span = if app.contention.is_some() {
        Span::styled(
            "PMC LOCKED ",
            Theme::red().bg(Theme::BG_ELEV).add_modifier(Modifier::BOLD),
        )
    } else if let Some((_, rem)) = &app.burst_remaining {
        Span::styled(
            format!("BURST {rem}s "),
            Theme::cyan()
                .bg(Theme::BG_ELEV)
                .add_modifier(Modifier::BOLD),
        )
    } else if let Some(rem) = app.timed_capture_remaining_sec {
        Span::styled(
            format!("CAPTURE {rem}s "),
            Theme::cyan()
                .bg(Theme::BG_ELEV)
                .add_modifier(Modifier::BOLD),
        )
    } else if app.paused {
        Span::styled(
            "PAUSED ",
            Theme::yellow()
                .bg(Theme::BG_ELEV)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        Span::styled(
            "LIVE ",
            Theme::green()
                .bg(Theme::BG_ELEV)
                .add_modifier(Modifier::BOLD),
        )
    };

    render_left_right_bar(frame, area, left, vec![right_span], Theme::elev());
}

fn tab_label(tab: Tab, active: Tab, compact: u8) -> &'static str {
    if compact == 0 || (compact <= 2 && tab == active) {
        tab.label()
    } else if compact == 1 {
        match tab {
            Tab::Overview => "Ov",
            Tab::UPipe => "uPipe",
            Tab::Cache => "Ca",
            Tab::Tlb => "TLB",
            Tab::Memory => "Mem",
            Tab::Advisor => "Adv",
            Tab::Threads => "Thr",
            Tab::Profiler => "Prof",
        }
    } else {
        ""
    }
}

fn tab_text(tab: Tab, active: Tab, compact: u8) -> String {
    let label = tab_label(tab, active, compact);
    if tab == active {
        if label.is_empty() {
            format!("[{}]", tab.number())
        } else {
            format!("[{}] {label}", tab.number())
        }
    } else if label.is_empty() {
        tab.number().to_string()
    } else {
        format!("{} {label}", tab.number())
    }
}

fn tab_badge_width(tab: Tab, hi_count: usize, compact: u8) -> usize {
    if tab == Tab::Advisor && hi_count > 0 && compact <= 1 {
        hi_count.ilog10() as usize + 3
    } else {
        0
    }
}

fn tab_item_width(tab: Tab, active: Tab, hi_count: usize, compact: u8) -> usize {
    let label = tab_label(tab, active, compact);
    let id_width = if tab == active { 3 } else { 1 };
    id_width
        + if label.is_empty() { 0 } else { 1 + label.len() }
        + tab_badge_width(tab, hi_count, compact)
}

fn tab_layout(app: &App, width: u16) -> (u8, usize) {
    let hi_count = app.advisor_high_count();
    // Reserve room for the largest supported smoothing label ("sm 20x")
    // and the gap so switching smoothing never hides the indicator.
    const SMOOTHING_RESERVE: usize = 7;
    for compact in 0..=3 {
        let total_width = 1
            + 2 * (Tab::ALL.len() - 1)
            + Tab::ALL
                .into_iter()
                .map(|tab| tab_item_width(tab, app.active_tab, hi_count, compact))
                .sum::<usize>();
        if compact == 3 || total_width + SMOOTHING_RESERVE <= usize::from(width) {
            return (compact, total_width);
        }
    }
    unreachable!()
}

pub(super) fn tab_at_column(app: &App, width: u16, column: usize) -> Option<Tab> {
    let (compact, _) = tab_layout(app, width);
    let hi_count = app.advisor_high_count();
    let mut cursor = 1;
    for tab in Tab::ALL {
        let end = cursor + tab_item_width(tab, app.active_tab, hi_count, compact);
        if (cursor..end).contains(&column) {
            return Some(tab);
        }
        cursor = end + 2;
    }
    None
}

fn render_top_line_2(frame: &mut Frame, area: Rect, app: &App) {
    let mut left: Vec<Span<'static>> = vec![Span::styled(" ", Theme::elev())];
    let (compact, left_width) = tab_layout(app, area.width);
    let hi_count = app.advisor_high_count();

    for (idx, tab) in Tab::ALL.into_iter().enumerate() {
        if idx > 0 {
            left.push(Span::styled("  ", Theme::elev()));
        }
        let is_active = tab == app.active_tab;
        let style = if is_active {
            Theme::bright().bg(Theme::BG_ELEV)
        } else {
            Theme::dim().bg(Theme::BG_ELEV)
        };
        left.push(Span::styled(tab_text(tab, app.active_tab, compact), style));

        if tab_badge_width(tab, hi_count, compact) > 0 {
            left.push(Span::styled(
                format!("({hi_count})"),
                Theme::red().bg(Theme::BG_ELEV).add_modifier(Modifier::BOLD),
            ));
        }
    }

    let right = top_line_2_status(app, usize::from(area.width).saturating_sub(left_width));
    render_left_right_bar(frame, area, left, right, Theme::elev());
}

fn top_line_2_status(app: &App, available: usize) -> Vec<Span<'static>> {
    let smooth_digits = app.smooth_samples.checked_ilog10().unwrap_or(0) as usize + 1;
    let smooth_width = 4 + smooth_digits;
    if available <= smooth_width {
        return Vec::new();
    }
    let thread_count = match (
        app.target.is_attached(),
        app.affinity_mask,
        app.logical_cpus,
    ) {
        (true, Some(mask), _) if mask != 0 => format!("Affinity {}T", mask.count_ones()),
        (true, _, Some(n)) => format!("Affinity {n}T"),
        (false, _, Some(n)) => format!("All {n}T"),
        (true, _, None) => "Affinity".to_string(),
        (false, _, None) => "All CPUs".to_string(),
    };

    let smooth_style = if app.smooth_samples > 1 {
        Theme::cyan().bg(Theme::BG_ELEV)
    } else {
        Theme::dim().bg(Theme::BG_ELEV)
    };
    let interval = super::app::interval_label(app.interval_ms);
    let interval_width = 4 + interval.len() + 1;
    let thread_width = thread_count.len() + 3;
    let cpu_width = app.cpu_label.chars().count() + 2;
    let sample_digits = app.snapshot.sample_count.checked_ilog10().unwrap_or(0) as usize + 1;
    let detail_width = 1 + smooth_width + 4 + sample_digits;
    let dim_style = Theme::dim().bg(Theme::BG_ELEV);
    let (leading, with_sample_count) =
        if thread_width + cpu_width + interval_width + detail_width < available {
            (
                format!("{thread_count} │ {}  req {interval}  ", app.cpu_label),
                true,
            )
        } else if thread_width + interval_width + detail_width < available {
            (format!("{thread_count} │ req {interval}  "), true)
        } else if thread_width + interval_width + 1 + smooth_width < available {
            (format!("{thread_count} │ req {interval}  "), false)
        } else if interval_width + detail_width < available {
            (format!("req {interval}  "), true)
        } else if interval_width + 1 + smooth_width < available {
            (format!("req {interval}  "), false)
        } else {
            (String::new(), false)
        };
    let mut spans = Vec::with_capacity(3);
    if !leading.is_empty() {
        spans.push(Span::styled(leading, dim_style));
    }
    spans.push(Span::styled(
        format!("sm {}x", app.smooth_samples),
        smooth_style,
    ));
    if with_sample_count {
        spans.push(Span::styled(
            format!("  #{} ", app.snapshot.sample_count),
            dim_style,
        ));
    }
    spans
}

fn spans_width(spans: &[Span<'_>]) -> usize {
    spans.iter().map(|span| span.content.chars().count()).sum()
}

pub(super) fn interval_at_column(app: &App, width: u16, column: usize) -> bool {
    let width = usize::from(width);
    let (_, left_width) = tab_layout(app, width as u16);
    let status = top_line_2_status(app, width.saturating_sub(left_width));
    let mut start = width.saturating_sub(spans_width(&status));
    for span in status {
        if let Some(req) = span.content.find("req ") {
            let req_start = start + span.content[..req].chars().count();
            return (req_start..start + span.content.chars().count()).contains(&column);
        }
        start += span.content.chars().count();
    }
    false
}

/// Renders the optional 1-line non-blocking status banner inside the main pane.
pub fn render_status_banner(frame: &mut Frame, area: Rect, banner: &StatusBanner) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let (left_text, right_text, style) = match banner {
        StatusBanner::PmcLocked { summary } => (
            format!(" [LOCKED] Hardware PMCs occupied: {summary}"),
            "Unlock PMCs (u) ".to_string(),
            Style::default()
                .fg(Theme::RED)
                .bg(Color::Rgb(0x28, 0x16, 0x19)),
        ),
        StatusBanner::BurstActive {
            label,
            remaining_sec,
        } => (
            format!(
                " Hardware Burst [{label}]: {remaining_sec}s left (AMDuProfPcm paused for AMDuProfCLI)"
            ),
            "Cancel (Esc) ".to_string(),
            Style::default()
                .fg(Theme::CYAN)
                .bg(Color::Rgb(0x13, 0x22, 0x28)),
        ),
        StatusBanner::WaitingTarget { name } => (
            format!(" Waiting for {name} to start... Streaming live system-wide Zen 2 counters."),
            "Cancel (Esc) ".to_string(),
            Style::default()
                .fg(Theme::YELLOW)
                .bg(Color::Rgb(0x26, 0x20, 0x14)),
        ),
    };

    render_left_right_bar(
        frame,
        area,
        vec![Span::styled(left_text, style)],
        vec![Span::styled(
            right_text,
            style.add_modifier(Modifier::UNDERLINED),
        )],
        style,
    );
}

/// Renders the 1-line bottom chrome bar (`<= 7` primary items + context hint).
pub fn render_bottom_chrome(frame: &mut Frame, area: Rect, app: &App) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let mut left: Vec<Span<'static>> = vec![Span::styled(" ", Theme::elev())];
    for (idx, (key, label)) in primary_bottom_items(app.active_tab).iter().enumerate() {
        if idx > 0 {
            left.push(Span::styled("  ", Theme::elev()));
        }
        left.push(Span::styled(*key, Theme::bright().bg(Theme::BG_ELEV)));
        left.push(Span::styled(
            format!(" {label}"),
            Theme::dim().bg(Theme::BG_ELEV),
        ));
    }

    let right = vec![Span::styled(
        format!("{} ", bottom_hint(app)),
        Theme::muted().bg(Theme::BG_ELEV),
    )];

    render_left_right_bar(frame, area, left, right, Theme::elev());
}

/// Renders a single-line thin horizontal separator (`─`) matching `.h-rule` in the prototype.
pub fn render_h_rule(frame: &mut Frame, area: Rect) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let buf = frame.buffer_mut();
    for x in area.left()..area.right() {
        if let Some(cell) = buf.cell_mut((x, area.y)) {
            cell.set_char('─').set_style(Theme::rule());
        }
    }
}

/// Renders a single-column thin vertical separator (`│`) matching `.v-rule` in the prototype.
pub fn render_v_rule(frame: &mut Frame, area: Rect) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let buf = frame.buffer_mut();
    buf.set_style(area, Theme::bg());
    for y in area.top()..area.bottom() {
        if let Some(cell) = buf.cell_mut((area.x, y)) {
            cell.set_char('│').set_style(Theme::rule());
        }
    }
}

/// Severity-colored style matching `prototype/js/utils.js` (`severityClass`).
pub fn severity_style(val: f64, warn: f64, crit: f64, higher_is_better: bool) -> Style {
    if !val.is_finite() {
        return Theme::dim();
    }
    if higher_is_better {
        if val <= crit {
            Theme::red()
        } else if val <= warn {
            Theme::yellow()
        } else {
            Theme::green()
        }
    } else if val >= crit {
        Theme::red()
    } else if val >= warn {
        Theme::yellow()
    } else {
        Theme::fg_style()
    }
}

/// Plain right-aligned `% vs BASE` delta span matching `fmtDeltaPct` in the prototype.
pub fn format_delta_span(
    live: Option<f64>,
    base: Option<f64>,
    higher_is_better: bool,
) -> Span<'static> {
    let (pct, style) = delta_pct_style(live, base, higher_is_better);
    match pct {
        Some(pct) => Span::styled(
            format!("{}{pct:.1}%", if pct >= 0.0 { "+" } else { "" }),
            style,
        ),
        None => Span::styled("--", style),
    }
}

pub(super) fn delta_pct_style(
    live: Option<f64>,
    base: Option<f64>,
    higher_is_better: bool,
) -> (Option<f64>, Style) {
    let (Some(live), Some(base)) = (
        live.filter(|v| v.is_finite()),
        base.filter(|v| v.is_finite() && *v > 1e-9),
    ) else {
        return (None, Theme::muted());
    };
    let pct = ((live - base) / base) * 100.0;
    if !pct.is_finite() {
        return (None, Theme::muted());
    }
    let style = if pct.abs() < 1.0 {
        Theme::dim()
    } else if (pct > 0.0) == higher_is_better {
        Theme::green()
    } else {
        Theme::red()
    };
    (Some(pct), style)
}

/// Compact human-readable event rate matching `fmtRate` in the prototype.
pub fn format_rate(v: f64) -> String {
    if !v.is_finite() || v < 0.0 {
        return "N/A".into();
    }
    if v >= 1e9 {
        format!("{:.2}G/s", v / 1e9)
    } else if v >= 1e6 {
        format!("{:.1}M/s", v / 1e6)
    } else if v >= 1e3 {
        format!("{:.1}k/s", v / 1e3)
    } else {
        format!("{v:.0}/s")
    }
}

/// Compact MiB / GiB formatter matching `fmtMiB` in the prototype.
pub fn format_mib(mib: f64) -> String {
    if !mib.is_finite() || mib < 0.0 {
        return "N/A".into();
    }
    if mib >= 1024.0 {
        format!("{:.2} GiB", mib / 1024.0)
    } else {
        format!("{mib:.1} MiB")
    }
}

/// Renders a subtle 1-line toast in the bottom-right above the bottom chrome bar.
pub fn render_toast(frame: &mut Frame, area: Rect, message: &str) {
    if area.width < 12 || area.height == 0 {
        return;
    }
    let max_len = usize::from(area.width).saturating_sub(4);
    let text = format!(" {} ", truncate_chars(message, max_len));
    let width = (text.chars().count() as u16).min(area.width);
    let x = area.x + area.width.saturating_sub(width + 1);
    let rect = Rect::new(x, area.y, width, 1);
    let style = Style::default().fg(Theme::FG_BRIGHT).bg(Theme::BG_SELECT);
    frame.render_widget(Paragraph::new(Line::from(Span::styled(text, style))), rect);
}

/// Height of the global CCX0/CCX1 + SMT sibling strip when toggled ON (`c`).
/// Uses a wide 2-row horizontal layout (one row per CCX) matching the prototype.
pub fn ccx_strip_height(app: &App) -> u16 {
    if app.no_pmu {
        return 2;
    }
    let ccx_rows = app.snapshot.ccx_summary.len().max(2);
    (ccx_rows + 1).clamp(3, 5) as u16
}

/// Clickable hit-box inside the global CCX / SMT strip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CcxHitRegion {
    x0: u16,
    x1: u16,
    y: u16,
    scope: CoreScopeFilter,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CcxGridDensity {
    Full,
    Medium,
    Compact,
}

struct CcxStripLayout {
    split: bool,
    left_rect: Rect,
    rule_rect: Rect,
    right_rect: Rect,
    left_lines: Vec<Line<'static>>,
    right_lines: Vec<Line<'static>>,
    hits: Vec<CcxHitRegion>,
}

fn build_ccx_strip_layout(area: Rect, app: &App) -> CcxStripLayout {
    let split = area.width >= 96;
    let left_w = if split {
        47u16.min(area.width / 2)
    } else {
        area.width
    };
    let left_rect = Rect::new(area.x, area.y, left_w, area.height);
    let rule_rect = if split {
        Rect::new(area.x + left_w, area.y, 1, area.height)
    } else {
        Rect::default()
    };
    let right_rect = if split {
        Rect::new(
            area.x + left_w + 1,
            area.y,
            area.width.saturating_sub(left_w + 1),
            area.height,
        )
    } else {
        area
    };

    let fmt_opt = |v: Option<f64>, prec: usize, suffix: &str| {
        v.filter(|x| x.is_finite() && *x >= 0.0)
            .map_or_else(|| "N/A".to_string(), |x| format!("{x:.prec$}{suffix}"))
    };
    let has_dram = app.has_pack(MetricPack::DcDemand);
    let mut hits = Vec::new();

    // Build left CCX table lines (1 header + 1 row per CCX).
    let mut left_lines = vec![Line::styled(
        format!(
            " {:<4} {:>4} {:>5} {:>5} {:>6} {:>6} {:>5} {:>4}",
            "CCX", "CPUs", "IPC", "GHz", "L3Hit", "L3Lat", "DRAM", "C0%"
        ),
        Theme::dim(),
    )];
    let show_left = split || area.height > 3;
    if app.snapshot.ccx_summary.is_empty() {
        left_lines.push(Line::styled(" CCX counters N/A", Theme::dim()));
    } else {
        for (idx, ccx) in app.snapshot.ccx_summary.iter().enumerate() {
            let selected = app.core_scope == CoreScopeFilter::Ccx(ccx.ccx_id);
            let row_bg = if selected {
                Theme::BG_SELECT
            } else {
                Theme::BG
            };
            let ipc_style = ccx
                .ipc
                .map_or_else(Theme::dim, |v| severity_style(v, 0.80, 0.55, true))
                .bg(row_bg);
            let lat_style = ccx
                .l3_lat_cyc
                .map_or_else(Theme::dim, |v| severity_style(v, 220.0, 270.0, false))
                .bg(row_bg);
            let dram_str = if has_dram {
                fmt_opt(ccx.dram_mpki, 2, "")
            } else {
                "--".to_string()
            };
            let prefix = if selected {
                format!("▸CCX{:<1} ", ccx.ccx_id)
            } else {
                format!(" CCX{:<1} ", ccx.ccx_id)
            };
            let ccx_lbl_style = if selected {
                Theme::cyan().bg(row_bg).add_modifier(Modifier::BOLD)
            } else {
                Theme::bright().bg(row_bg)
            };
            left_lines.push(Line::from(vec![
                Span::styled(prefix, ccx_lbl_style),
                Span::styled(format!("{:>3}T ", ccx.cpu_count), Theme::dim().bg(row_bg)),
                Span::styled(format!("{:>5} ", fmt_opt(ccx.ipc, 2, "")), ipc_style),
                Span::styled(
                    format!("{:>5} ", fmt_opt(ccx.eff_ghz, 2, "")),
                    Theme::fg_style().bg(row_bg),
                ),
                Span::styled(
                    format!("{:>6} ", fmt_opt(ccx.l3_hit_pct, 1, "%")),
                    Theme::fg_style().bg(row_bg),
                ),
                Span::styled(
                    format!("{:>6} ", fmt_opt(ccx.l3_lat_ns, 0, "ns")),
                    lat_style,
                ),
                Span::styled(
                    format!("{:>5} ", dram_str),
                    if has_dram {
                        Theme::fg_style().bg(row_bg)
                    } else {
                        Theme::muted().bg(row_bg)
                    },
                ),
                Span::styled(
                    format!("{:>4}", fmt_opt(ccx.c0_pct, 0, "%")),
                    Theme::dim().bg(row_bg),
                ),
            ]));
            if show_left {
                let row_y = left_rect.y.saturating_add(1 + idx as u16);
                if row_y < area.y.saturating_add(area.height) {
                    hits.push(CcxHitRegion {
                        x0: left_rect.x,
                        x1: left_rect.x.saturating_add(left_rect.width),
                        y: row_y,
                        scope: CoreScopeFilter::Ccx(ccx.ccx_id),
                    });
                }
            }
        }
    }

    // Build right wide 2-row horizontal core grid (CCX0 on row 1, CCX1 on row 2),
    // showing explicit logical CPU IDs (`C00`..`C11`) matching Tab 7 Threads 1:1.
    let right_y0 = if split || area.height <= 3 {
        right_rect.y
    } else {
        area.y.saturating_add(left_lines.len() as u16)
    };
    let right_x0 = right_rect.x;
    let right_w = usize::from(right_rect.width);
    let ccx_count = app.snapshot.ccx_summary.len().max(1);
    let cores_per_ccx = app.snapshot.smt_pairs.len().div_ceil(ccx_count).max(1);

    // Choose Full / Medium / Compact cell width so all cores + C## IDs fit cleanly.
    let full_need = 6 + cores_per_ccx * 32 + cores_per_ccx.saturating_sub(1);
    let med_need = 6 + cores_per_ccx * 30 + cores_per_ccx.saturating_sub(1);
    let density = if right_w >= full_need {
        CcxGridDensity::Full
    } else if right_w >= med_need {
        CcxGridDensity::Medium
    } else {
        CcxGridDensity::Compact
    };
    let sib_w: usize = match density {
        CcxGridDensity::Full => 9,
        CcxGridDensity::Medium => 8,
        CcxGridDensity::Compact => 4,
    };
    let col_gap = match density {
        CcxGridDensity::Full => {
            if right_w >= 6 + cores_per_ccx * 32 + cores_per_ccx.saturating_sub(1) * 2 {
                2
            } else {
                1
            }
        }
        CcxGridDensity::Medium => 1,
        CcxGridDensity::Compact => {
            if right_w >= 6 + cores_per_ccx * 20 + cores_per_ccx.saturating_sub(1) * 2 {
                2
            } else {
                1
            }
        }
    };

    // Header row with active scope pill + clickable [ALL] reset button.
    let mut hdr_spans = vec![Span::styled(" CCX / SMT Strip", Theme::bright())];
    let mut hdr_x = 16usize;
    if let Some(badge) = app.core_scope.short_badge() {
        let lock_txt = format!(" LOCK:{badge} ");
        let all_txt = " [ALL] ";
        hdr_spans.push(Span::raw("  "));
        hdr_x += 2;
        hdr_spans.push(Span::styled(
            lock_txt.clone(),
            Theme::cyan()
                .bg(Theme::BG_SELECT)
                .add_modifier(Modifier::BOLD),
        ));
        hdr_x += lock_txt.chars().count();
        hdr_spans.push(Span::raw(" "));
        hdr_x += 1;
        let all_x0 = right_x0.saturating_add(hdr_x as u16);
        let all_w = all_txt.chars().count();
        hdr_spans.push(Span::styled(all_txt, Theme::bright().bg(Theme::BG_ROW_HI)));
        if right_y0 < area.y.saturating_add(area.height) {
            hits.push(CcxHitRegion {
                x0: all_x0,
                x1: all_x0.saturating_add(all_w as u16),
                y: right_y0,
                scope: CoreScopeFilter::All,
            });
        }
        hdr_x += all_w;
        if hdr_x + 12 <= right_w {
            hdr_spans.push(Span::styled("  0 clear", Theme::dim()));
        }
    } else {
        let hint = if right_w >= 66 {
            "  click CCX/P#/C## │ [/] Core {/} CPU"
        } else {
            "  click P#/C## │ [/] {/}"
        };
        hdr_spans.push(Span::styled(hint, Theme::dim()));
    }
    let mut right_lines = vec![Line::from(hdr_spans)];

    if app.snapshot.smt_pairs.is_empty() {
        right_lines.push(Line::styled(" SMT sibling counters N/A", Theme::dim()));
    } else {
        let fmt_sib =
            |ipc: Option<f64>, c0: Option<f64>, right_align: bool, bg: Color| -> Span<'static> {
                let (raw, style) = if c0.is_some_and(|v| v.is_finite() && v < SMT_IDLE_C0_PCT) {
                    let s = if density == CcxGridDensity::Compact {
                        "-"
                    } else {
                        "idle"
                    };
                    (s.to_string(), Theme::muted().bg(bg))
                } else {
                    let ipc_s = fmt_opt(
                        ipc,
                        if density == CcxGridDensity::Full {
                            2
                        } else {
                            1
                        },
                        "",
                    );
                    let st = ipc
                        .filter(|v| *v >= 1.25)
                        .map_or_else(|| Theme::fg_style().bg(bg), |_| Theme::green().bg(bg));
                    if density == CcxGridDensity::Compact {
                        (ipc_s, st)
                    } else {
                        let c0_s = c0
                            .filter(|x| x.is_finite() && *x >= 0.0)
                            .map_or_else(|| "?".to_string(), |x| format!("{x:.0}%"));
                        (format!("{ipc_s}({c0_s})"), st)
                    }
                };
                let aligned = if right_align {
                    format!("{raw:>sib_w$}")
                } else {
                    format!("{raw:<sib_w$}")
                };
                Span::styled(aligned, style)
            };

        for ccx_idx in 0..ccx_count {
            let start = ccx_idx * cores_per_ccx;
            if start >= app.snapshot.smt_pairs.len() {
                break;
            }
            let end = (start + cores_per_ccx).min(app.snapshot.smt_pairs.len());
            let ccx_id = app
                .snapshot
                .ccx_summary
                .get(ccx_idx)
                .map_or(ccx_idx, |c| c.ccx_id);
            let row_y = right_y0.saturating_add(1 + ccx_idx as u16);
            let ccx_selected = app.core_scope == CoreScopeFilter::Ccx(ccx_id);
            let ccx_tag = format!(" CCX{ccx_id} ");
            let ccx_tag_len = ccx_tag.chars().count();
            let mut spans = vec![Span::styled(
                ccx_tag,
                if ccx_selected {
                    Theme::cyan()
                        .bg(Theme::BG_SELECT)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Theme::dim()
                },
            )];
            let mut cx = ccx_tag_len;
            if row_y < area.y.saturating_add(area.height) {
                hits.push(CcxHitRegion {
                    x0: right_x0,
                    x1: right_x0.saturating_add(ccx_tag_len as u16),
                    y: row_y,
                    scope: CoreScopeFilter::Ccx(ccx_id),
                });
            }

            for (col_idx, pair) in app.snapshot.smt_pairs[start..end].iter().enumerate() {
                if col_idx > 0 {
                    spans.push(Span::raw(" ".repeat(col_gap)));
                    cx += col_gap;
                }
                let p_scope = CoreScopeFilter::PhysicalCore {
                    core_index: pair.core_index,
                    cpu_a: pair.cpu_a,
                    cpu_b: pair.cpu_b,
                };
                let p_sel = app.core_scope == p_scope;
                let a_sel = app.core_scope == CoreScopeFilter::LogicalCpu(pair.cpu_a);
                let b_sel = app.core_scope == CoreScopeFilter::LogicalCpu(pair.cpu_b);

                let p_bg = if p_sel { Theme::BG_SELECT } else { Theme::BG };
                let a_bg = if p_sel || a_sel {
                    Theme::BG_SELECT
                } else {
                    Theme::BG
                };
                let b_bg = if p_sel || b_sel {
                    Theme::BG_SELECT
                } else {
                    Theme::BG
                };

                // Physical core label ("P0 ")
                let p_txt = format!("P{:<2}", pair.core_index);
                let p_len = p_txt.chars().count();
                let p_x0 = right_x0.saturating_add(cx as u16);
                spans.push(Span::styled(
                    p_txt,
                    if p_sel {
                        Theme::cyan().bg(p_bg).add_modifier(Modifier::BOLD)
                    } else {
                        Theme::bright().bg(p_bg)
                    },
                ));
                if row_y < area.y.saturating_add(area.height) {
                    hits.push(CcxHitRegion {
                        x0: p_x0,
                        x1: p_x0.saturating_add(p_len as u16),
                        y: row_y,
                        scope: p_scope,
                    });
                }
                cx += p_len;

                // Left logical CPU sibling ("C00 " + stats)
                let a_x0 = right_x0.saturating_add(cx as u16);
                let ca_txt = format!("C{:02} ", pair.cpu_a);
                let ca_len = ca_txt.chars().count();
                spans.push(Span::styled(
                    ca_txt,
                    if a_sel {
                        Theme::cyan().bg(a_bg).add_modifier(Modifier::BOLD)
                    } else {
                        Theme::dim().bg(a_bg)
                    },
                ));
                spans.push(fmt_sib(pair.ipc_a, pair.c0_a, true, a_bg));
                let a_len = ca_len + sib_w;
                if row_y < area.y.saturating_add(area.height) {
                    hits.push(CcxHitRegion {
                        x0: a_x0,
                        x1: a_x0.saturating_add(a_len as u16),
                        y: row_y,
                        scope: CoreScopeFilter::LogicalCpu(pair.cpu_a),
                    });
                }
                cx += a_len;

                // SMT separator (clicking separator also toggles the enclosing physical core)
                let sep_x0 = right_x0.saturating_add(cx as u16);
                let (sep_txt, sep_style) = match (density == CcxGridDensity::Compact, pair.state) {
                    (true, SmtPairState::BothActive) => {
                        ("⇄", Theme::yellow().bg(p_bg).add_modifier(Modifier::BOLD))
                    }
                    (true, _) => ("│", Theme::muted().bg(p_bg)),
                    (false, SmtPairState::BothActive) => {
                        (" ⇄ ", Theme::yellow().bg(p_bg).add_modifier(Modifier::BOLD))
                    }
                    (false, _) => (" │ ", Theme::muted().bg(p_bg)),
                };
                let sep_len = sep_txt.chars().count();
                spans.push(Span::styled(sep_txt, sep_style));
                if row_y < area.y.saturating_add(area.height) {
                    hits.push(CcxHitRegion {
                        x0: sep_x0,
                        x1: sep_x0.saturating_add(sep_len as u16),
                        y: row_y,
                        scope: p_scope,
                    });
                }
                cx += sep_len;

                // Right logical CPU sibling (stats + " C01")
                let b_x0 = right_x0.saturating_add(cx as u16);
                let cb_txt = format!(" C{:02}", pair.cpu_b);
                let cb_len = cb_txt.chars().count();
                spans.push(fmt_sib(pair.ipc_b, pair.c0_b, false, b_bg));
                spans.push(Span::styled(
                    cb_txt,
                    if b_sel {
                        Theme::cyan().bg(b_bg).add_modifier(Modifier::BOLD)
                    } else {
                        Theme::dim().bg(b_bg)
                    },
                ));
                let b_len = sib_w + cb_len;
                if row_y < area.y.saturating_add(area.height) {
                    hits.push(CcxHitRegion {
                        x0: b_x0,
                        x1: b_x0.saturating_add(b_len as u16),
                        y: row_y,
                        scope: CoreScopeFilter::LogicalCpu(pair.cpu_b),
                    });
                }
                cx += b_len;
            }
            right_lines.push(Line::from(spans));
        }
    }

    CcxStripLayout {
        split,
        left_rect,
        rule_rect,
        right_rect,
        left_lines,
        right_lines,
        hits,
    }
}

/// Hit-tests a mouse click inside the rendered CCX / SMT strip and returns the clicked scope.
pub fn hit_test_ccx_strip(col: u16, row: u16, area: Rect, app: &App) -> Option<CoreScopeFilter> {
    if app.no_pmu || area.width == 0 || area.height == 0 {
        return None;
    }
    let layout = build_ccx_strip_layout(area, app);
    layout
        .hits
        .into_iter()
        .find(|hit| hit.y == row && col >= hit.x0 && col < hit.x1)
        .map(|hit| hit.scope)
}

/// Renders the global CCX0 vs CCX1 + physical-core SMT sibling strip above any active tab.
/// Uses a wide 2-row horizontal core grid (CCX0 cores on row 1, CCX1 cores on row 2)
/// with vertically aligned `│` / `⇄` columns and clickable `CCX` / `P#` / `C##` selectors.
pub fn render_ccx_strip(frame: &mut Frame, area: Rect, app: &App) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    if app.no_pmu {
        let lines = vec![
            Line::styled(" CCX / SMT Strip", Theme::bright()),
            Line::styled(" PMU disabled: CCX and SMT metrics N/A", Theme::dim()),
        ];
        frame.render_widget(Paragraph::new(lines).style(Theme::bg()), area);
        return;
    }

    let layout = build_ccx_strip_layout(area, app);
    if layout.split {
        frame.render_widget(
            Paragraph::new(layout.left_lines).style(Theme::bg()),
            layout.left_rect,
        );
        render_v_rule(frame, layout.rule_rect);
        frame.render_widget(
            Paragraph::new(layout.right_lines).style(Theme::bg()),
            layout.right_rect,
        );
    } else if area.height <= 3 {
        frame.render_widget(Paragraph::new(layout.right_lines).style(Theme::bg()), area);
    } else {
        let mut combined = layout.left_lines;
        combined.extend(layout.right_lines);
        frame.render_widget(Paragraph::new(combined).style(Theme::bg()), area);
    }
}

/// Computes a centered rectangle for modal overlays.
pub fn centered_rect(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100u16.saturating_sub(percent_y)) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100u16.saturating_sub(percent_y)) / 2),
        ])
        .split(area);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100u16.saturating_sub(percent_x)) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100u16.saturating_sub(percent_x)) / 2),
        ])
        .split(vertical[1])[1]
}

fn render_left_right_bar(
    frame: &mut Frame,
    area: Rect,
    left: Vec<Span<'static>>,
    right: Vec<Span<'static>>,
    fill_style: Style,
) {
    let total_width = usize::from(area.width);
    let left_width: usize = left.iter().map(|s| s.content.chars().count()).sum();
    let right_width: usize = right.iter().map(|s| s.content.chars().count()).sum();

    let mut spans = left;
    if left_width + right_width < total_width {
        let gap = total_width - left_width - right_width;
        spans.push(Span::styled(" ".repeat(gap), fill_style));
        spans.extend(right);
    } else if left_width < total_width {
        let pad = total_width - left_width;
        spans.push(Span::styled(" ".repeat(pad), fill_style));
    }

    frame.render_widget(Paragraph::new(Line::from(spans)).style(fill_style), area);
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        text.to_string()
    } else if max_chars <= 1 {
        text.chars().take(max_chars).collect()
    } else {
        let mut out: String = text.chars().take(max_chars - 1).collect();
        out.push('…');
        out
    }
}
