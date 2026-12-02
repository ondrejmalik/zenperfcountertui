//! Borderless top (2-line) and bottom (1-line) chrome matching `prototype/styles/zen2top.css`
//! and enforcing `docs/ARCHITECTURE_RULES.md` §5.1 (`AG-06`).

use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};
use zen2top_platform::core::packs::{resolve_preset, PackPlan};

use super::app::{App, StatusBanner, Tab, TargetState};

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
    ("1-7", "Tabs"),
    ("p", "Process"),
    ("m", "Packs"),
    ("b", "Baseline"),
    ("c", "CCX"),
    ("?", "Help"),
    ("q", "Quit"),
];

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
        Tab::Threads if attached => "↑/↓ Select Thread │ s Sort │ a Affinity │ R Revert Edits",
        Tab::Profiler if attached => {
            "o On/Off-CPU │ f HW Burst │ v Flat/Tree │ t Scope │ r Clear │ / Filter"
        }
        Tab::Memory | Tab::Threads | Tab::Profiler => "/ Filter │ s Sort │ Enter Attach",
        Tab::Overview | Tab::Cache => "M Fast Preset │ Space Pause │ d Detach",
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

fn render_top_line_2(frame: &mut Frame, area: Rect, app: &App) {
    let mut left: Vec<Span<'static>> = vec![Span::styled(" ", Theme::elev())];
    let hi_count = app.advisor_high_count();

    for (idx, tab) in Tab::ALL.iter().enumerate() {
        if idx > 0 {
            left.push(Span::styled("  ", Theme::elev()));
        }
        let is_active = *tab == app.active_tab;
        let text = if is_active {
            format!("[{}] {}", tab.number(), tab.label())
        } else {
            format!("{} {}", tab.number(), tab.label())
        };
        let style = if is_active {
            Theme::bright().bg(Theme::BG_ELEV)
        } else {
            Theme::dim().bg(Theme::BG_ELEV)
        };
        left.push(Span::styled(text, style));

        if *tab == Tab::Advisor && hi_count > 0 {
            left.push(Span::styled(
                format!("({hi_count})"),
                Theme::red().bg(Theme::BG_ELEV).add_modifier(Modifier::BOLD),
            ));
        }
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

    let right = vec![Span::styled(
        format!(
            "{thread_count} │ {}  {}s  #{} ",
            app.cpu_label, app.interval_sec, app.snapshot.sample_count
        ),
        Theme::dim().bg(Theme::BG_ELEV),
    )];

    render_left_right_bar(frame, area, left, right, Theme::elev());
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
    for (idx, (key, label)) in PRIMARY_BOTTOM_ITEMS.iter().enumerate() {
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
    let line = "─".repeat(usize::from(area.width));
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(line, Theme::rule()))),
        area,
    );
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
