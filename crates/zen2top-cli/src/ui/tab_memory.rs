//! Tab 4 Memory & Allocator stub renderer (full Layer 1 VA map + Layer 2 heatmap in `#92`).

use crossterm::event::KeyEvent;
use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};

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
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
        ])
        .split(area);

    let os = &app.snapshot.win32_etw;
    let header = Line::from(vec![
        Span::styled(" Memory & Allocator", Theme::bright()),
        Span::styled(" │ ", Theme::muted()),
        Span::styled(
            format!(
                "Free RAM {:.1}% │ Commit {:.1}% │ Hard Faults {:.1}/s",
                os.free_ram_pct, os.commit_pct, os.hard_page_faults_per_sec
            ),
            Theme::dim(),
        ),
    ]);
    frame.render_widget(Paragraph::new(header).style(Theme::bg()), chunks[0]);
    render_h_rule(frame, chunks[1]);

    let alloc_line = match &app.snapshot.allocator_report {
        Some(report) => format!(
            " Allocator: {} ({})",
            report.kind.generic_label(),
            report.detection_method
        ),
        None => " Allocator: attach a target process (p) for Layer 1/2 inspection.".to_string(),
    };
    let lines = vec![
        Line::from(Span::styled(alloc_line, Theme::fg_style())),
        Line::from(vec![
            Span::styled(" Private RW ", Theme::dim()),
            Span::styled(
                format!(
                    "2 MiB {:.1} MiB │ 4 KiB {:.1} MiB",
                    os.va_map.private_rw_2m_mib, os.va_map.private_rw_4k_mib
                ),
                Theme::dim(),
            ),
        ]),
    ];
    frame.render_widget(Paragraph::new(lines).style(Theme::bg()), chunks[2]);
}
