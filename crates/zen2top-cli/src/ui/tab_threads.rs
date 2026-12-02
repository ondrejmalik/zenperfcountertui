//! Tab 6 Threads, Frames & Affinity Sandbox stub renderer (full thread table in `#93`).

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};

use super::{
    app::{App, ModalKind, WorkerCommand},
    chrome::{render_h_rule, Theme},
};

pub fn handle_key(app: &mut App, key: KeyEvent, _cmds: &mut Vec<WorkerCommand>) -> bool {
    if app.target.is_attached() && matches!(key.code, KeyCode::Char('a')) {
        app.open_modal = Some(ModalKind::Affinity);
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

    let os = &app.snapshot.win32_etw;
    let header = Line::from(vec![
        Span::styled(" Threads & Frames", Theme::bright()),
        Span::styled(" │ ", Theme::muted()),
        Span::styled(
            format!(
                "CtxSw {:.0}/s │ Sync Wait {:.1}% │ Top Wait {}",
                os.ctx_sw_per_sec,
                os.sync_wait_pct,
                if os.top_wait_reason.is_empty() {
                    "none"
                } else {
                    os.top_wait_reason.as_str()
                }
            ),
            Theme::dim(),
        ),
    ]);
    frame.render_widget(Paragraph::new(header).style(Theme::bg()), chunks[0]);
    render_h_rule(frame, chunks[1]);

    let body = if app.target.is_attached() {
        " Press a to open the Thread Affinity Sandbox or d to return to SYSTEM-WIDE."
    } else {
        " Attach a target process (p) to inspect per-thread CPU, SMT siblings, and affinity presets."
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(body, Theme::dim()))).style(Theme::bg()),
        chunks[2],
    );
}
