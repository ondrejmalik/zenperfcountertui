//! Tab 7 Profiler shell stub renderer (expanded shell in `#93`, live ETW/IBS in `v0.4`).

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

    let header = Line::from(vec![
        Span::styled(" Profiler", Theme::bright()),
        Span::styled(" │ ", Theme::muted()),
        Span::styled(
            if app.target.is_attached() {
                "ETW On/Off-CPU + AMDuProfCLI IBS Burst (v0.4)"
            } else {
                "Attach a target process (p) to profile"
            },
            Theme::dim(),
        ),
    ]);
    frame.render_widget(Paragraph::new(header).style(Theme::bg()), chunks[0]);
    render_h_rule(frame, chunks[1]);

    let lines = vec![Line::from(Span::styled(
        " Dual-engine profiler shell ready for v0.4 ETW stack sampling and coordinated IBS bursts.",
        Theme::dim(),
    ))];
    frame.render_widget(Paragraph::new(lines).style(Theme::bg()), chunks[2]);
}
