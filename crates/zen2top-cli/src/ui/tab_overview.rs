//! Tab 1 Overview stub renderer (full KPIs, 2-line CPI stack & Braille plots in `#90`).

use crossterm::event::KeyEvent;
use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};
use zen2top_platform::core::metrics::SmtPairState;

use super::{
    app::{App, WorkerCommand},
    chrome::{render_h_rule, Theme},
};

pub fn handle_key(_app: &mut App, _key: KeyEvent, _cmds: &mut Vec<WorkerCommand>) -> bool {
    false
}

pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let ccx_height = if app.ccx_open { 3 } else { 0 };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(ccx_height),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
        ])
        .split(area);

    if app.ccx_open && chunks[0].height > 0 {
        render_ccx_strip_preview(frame, chunks[0], app);
    }

    let snap = &app.snapshot;
    let tp = &snap.core_metrics.throughput;
    let ret = &snap.core_metrics.retiring;
    let cpi = &snap.core_metrics.cpi_stack;
    let ipc_str = if tp.ipc_valid {
        format!("{:.2}", tp.ipc)
    } else {
        "N/A".to_string()
    };
    let ret_str = if ret.valid {
        if ret.exact {
            format!("{:.1}%", ret.pct)
        } else {
            format!("~{:.1}%", ret.pct)
        }
    } else {
        "N/A".to_string()
    };

    let header = Line::from(vec![
        Span::styled(" Overview", Theme::bright()),
        Span::styled(" │ ", Theme::muted()),
        Span::styled("IPC ", Theme::dim()),
        Span::styled(ipc_str, Theme::bright()),
        Span::styled(" │ ", Theme::muted()),
        Span::styled("Ret ", Theme::dim()),
        Span::styled(ret_str, Theme::bright()),
        Span::styled(" │ ", Theme::muted()),
        Span::styled("CPI ", Theme::dim()),
        Span::styled(
            if cpi.actual_cpi_valid {
                format!("{:.2} (mod {:.2})", cpi.actual_cpi, cpi.modeled_cpi)
            } else {
                "N/A".to_string()
            },
            Theme::fg_style(),
        ),
        Span::styled(" │ ", Theme::muted()),
        Span::styled(
            format!(
                "History {} pts  Elapsed {:.1}s",
                app.history.ipc.len(),
                snap.elapsed_sec
            ),
            Theme::dim(),
        ),
    ]);
    frame.render_widget(Paragraph::new(header).style(Theme::bg()), chunks[1]);
    render_h_rule(frame, chunks[2]);

    let mut lines = vec![Line::from(vec![
        Span::styled(" CPU ", Theme::dim()),
        Span::styled(
            format!(
                "usr {:.1}%  sys {:.1}%  C0 {:.1}%",
                snap.win32_etw.cpu_usr_pct,
                snap.win32_etw.cpu_sys_pct,
                snap.avg_c0_pct.unwrap_or(0.0)
            ),
            Theme::fg_style(),
        ),
    ])];
    if let Some(diff) = &snap.baseline_diff {
        lines.push(Line::from(vec![
            Span::styled(" Baseline diff ", Theme::dim()),
            Span::styled(
                if diff.mux_diff_warning {
                    format!("MUX DIFF ({})", diff.baseline_name)
                } else {
                    format!("aligned ({})", diff.baseline_name)
                },
                if diff.mux_diff_warning {
                    Theme::red()
                } else {
                    Theme::green()
                },
            ),
        ]));
    }
    if !app.no_pmu {
        let active_names: Vec<&str> = app
            .enabled_packs
            .iter()
            .filter(|pack| app.has_pack(**pack))
            .map(|pack| pack.short_name())
            .collect();
        lines.push(Line::from(vec![
            Span::styled(" Active packs ", Theme::dim()),
            Span::styled(active_names.join(", "), Theme::dim()),
        ]));
    } else {
        lines.push(Line::from(Span::styled(
            " No-PMU mode: streaming live Win32 OS telemetry (press m to enable Zen 2 PMU packs).",
            Theme::dim(),
        )));
    }
    if app.snapshot.raw_cumulative.has("inst") {
        lines.push(Line::from(vec![
            Span::styled(" Cumulative inst ", Theme::dim()),
            Span::styled(
                format!("{}", app.snapshot.raw_cumulative.inst),
                Theme::dim(),
            ),
        ]));
    }

    frame.render_widget(Paragraph::new(lines).style(Theme::bg()), chunks[3]);
}

fn render_ccx_strip_preview(frame: &mut Frame, area: Rect, app: &App) {
    let inner = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(1)])
        .split(area);

    let mut lines = Vec::new();
    if app.snapshot.ccx_summary.is_empty() {
        let smt_contended = app
            .snapshot
            .smt_pairs
            .iter()
            .filter(|p| p.state == SmtPairState::BothActive)
            .count();
        lines.push(Line::from(vec![
            Span::styled(" CCX / SMT Strip ", Theme::cyan()),
            Span::styled(
                format!(
                    "waiting for per-CCX counters ({} SMT pairs, {} contended)",
                    app.snapshot.smt_pairs.len(),
                    smt_contended
                ),
                Theme::dim(),
            ),
        ]));
    } else {
        for ccx in &app.snapshot.ccx_summary {
            lines.push(Line::from(vec![
                Span::styled(format!(" CCX{} ", ccx.ccx_id), Theme::bright()),
                Span::styled(
                    format!(
                        "IPC {} │ {} GHz │ L3 Hit {} │ Lat {} │ C0 {}",
                        ccx.ipc
                            .map_or_else(|| "N/A".to_string(), |v| format!("{v:.2}")),
                        ccx.eff_ghz
                            .map_or_else(|| "N/A".to_string(), |v| format!("{v:.2}")),
                        ccx.l3_hit_pct
                            .map_or_else(|| "N/A".to_string(), |v| format!("{v:.1}%")),
                        ccx.l3_lat_ns
                            .map_or_else(|| "N/A".to_string(), |v| format!("{v:.0} ns")),
                        ccx.c0_pct
                            .map_or_else(|| "N/A".to_string(), |v| format!("{v:.0}%")),
                    ),
                    Theme::dim(),
                ),
            ]));
        }
    }
    frame.render_widget(Paragraph::new(lines).style(Theme::bg()), inner[0]);
    render_h_rule(frame, inner[1]);
}
