//! Tab 2 Cache & Memory stub renderer (full pack-driven hierarchy in `#91`).

use crossterm::event::KeyEvent;
use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};
use zen2top_platform::core::packs::MetricPack;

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

    let snap = &app.snapshot;
    let l3_summary = match (snap.l3_hit_pct, snap.l3_lat_cyc, snap.l3_lat_ns) {
        (Some(hit), Some(cyc), Some(ns)) => {
            format!("L3 Hit {hit:.1}% │ Miss Lat {cyc:.0} cyc ({ns:.1} ns)")
        }
        _ => "L3 uncore counters awaiting sample".to_string(),
    };
    let header = Line::from(vec![
        Span::styled(" Cache & Memory", Theme::bright()),
        Span::styled(" │ ", Theme::muted()),
        Span::styled(l3_summary, Theme::dim()),
    ]);
    frame.render_widget(Paragraph::new(header).style(Theme::bg()), chunks[0]);
    render_h_rule(frame, chunks[1]);

    // Never render walls of `--` rows for disabled packs (AG-06): list only active cache packs.
    let cache_packs = [
        MetricPack::L1L2Dc,
        MetricPack::L1L2Ic,
        MetricPack::DcDemand,
        MetricPack::DcHwpf,
        MetricPack::L2Hwpf,
    ];
    let mut lines = Vec::new();
    for pack in cache_packs {
        if app.has_pack(pack) {
            lines.push(Line::from(vec![
                Span::styled(format!(" {:<28}", pack.display_name()), Theme::bright()),
                Span::styled("active", Theme::green()),
            ]));
        }
    }
    if lines.is_empty() {
        lines.push(Line::from(Span::styled(
            " No cache PMU packs active. Press m to enable cache packs.",
            Theme::dim(),
        )));
    }
    if snap.core_counters.inst > 0.0 {
        lines.push(Line::from(vec![
            Span::styled(" Sampled instructions ", Theme::dim()),
            Span::styled(format!("{:.0}", snap.core_counters.inst), Theme::dim()),
        ]));
    }
    frame.render_widget(Paragraph::new(lines).style(Theme::bg()), chunks[2]);
}
