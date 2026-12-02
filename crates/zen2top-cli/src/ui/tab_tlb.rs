//! Tab 3 TLB & Large Pages stub renderer (full IFEO manager in `#91`).

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};
use zen2top_platform::core::packs::MetricPack;

use super::{
    app::{App, ModalKind, WorkerCommand},
    chrome::{render_h_rule, Theme},
};

pub fn handle_key(app: &mut App, key: KeyEvent, _cmds: &mut Vec<WorkerCommand>) -> bool {
    if app.target.is_attached() && matches!(key.code, KeyCode::Char('U')) {
        app.open_modal = Some(ModalKind::IfeoConfirm);
        return true;
    }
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

    let header = Line::from(vec![
        Span::styled(" TLB & Large Pages", Theme::bright()),
        Span::styled(" │ ", Theme::muted()),
        Span::styled(
            if app.has_pack(MetricPack::ItlbFull) || app.has_pack(MetricPack::DtlbFull) {
                "TLB packs active"
            } else {
                "Press m to enable iTLB / dTLB packs"
            },
            Theme::dim(),
        ),
    ]);
    frame.render_widget(Paragraph::new(header).style(Theme::bg()), chunks[0]);
    render_h_rule(frame, chunks[1]);

    let va = &app.snapshot.win32_etw.va_map;
    let lines = vec![
        Line::from(vec![
            Span::styled(" Image Backing ", Theme::dim()),
            Span::styled(
                format!(
                    "2 MiB {:.1} MiB │ 4 KiB {:.1} MiB",
                    va.image_2m_mib, va.image_4k_mib
                ),
                Theme::fg_style(),
            ),
        ]),
        Line::from(Span::styled(
            " Attach a target process (p) to inspect loaded PE modules and IFEO LargePageDLLs.",
            Theme::dim(),
        )),
    ];
    frame.render_widget(Paragraph::new(lines).style(Theme::bg()), chunks[2]);
}
