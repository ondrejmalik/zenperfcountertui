//! Tab 5 Evidence-Gated Advisor stub renderer (full findings, Proof & Enter quick-jump in `#92`).

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};

use super::{
    app::{App, Tab, WorkerCommand},
    chrome::{render_h_rule, Theme},
};

pub fn handle_key(app: &mut App, key: KeyEvent, _cmds: &mut Vec<WorkerCommand>) -> bool {
    if key.code == KeyCode::Enter {
        if let Some(finding) = app.snapshot.advisor.findings.get(app.selected_row) {
            if let Some(tab) = Tab::ALL
                .iter()
                .copied()
                .find(|t| t.number() == finding.jump_tab)
            {
                app.active_tab = tab;
                app.selected_row = 0;
                return true;
            }
        }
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

    let diag = &app.snapshot.advisor;
    let verdict = if diag.verdict_label.is_empty() {
        "Collecting baseline evidence..."
    } else {
        diag.verdict_label.as_str()
    };
    let header = Line::from(vec![
        Span::styled(" Advisor", Theme::bright()),
        Span::styled(" │ ", Theme::muted()),
        Span::styled(verdict, Theme::bright()),
    ]);
    frame.render_widget(Paragraph::new(header).style(Theme::bg()), chunks[0]);
    render_h_rule(frame, chunks[1]);

    let proof = if diag.proof.is_empty() {
        format!(
            "Evidence gate requires >= {} samples and active load.",
            app.config.advisor.min_samples.max(10)
        )
    } else {
        diag.proof.clone()
    };
    let mut lines = vec![Line::from(vec![
        Span::styled(" Proof: ", Theme::dim()),
        Span::styled(proof, Theme::fg_style()),
    ])];
    for (idx, finding) in diag.findings.iter().take(6).enumerate() {
        let style = if idx == app.selected_row {
            Theme::selected()
        } else if idx == 0 {
            Theme::row_hi()
        } else {
            Theme::fg_style()
        };
        lines.push(Line::from(Span::styled(
            format!(
                " {} {} — {}",
                finding.scope.label(),
                finding.title,
                finding.key_metric
            ),
            style,
        )));
    }
    frame.render_widget(Paragraph::new(lines).style(Theme::bg()), chunks[2]);
}
