//! Tab 7 dual-engine profiler shell; live ETW and IBS capture arrive in v0.4.

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    layout::Rect,
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};

use super::text_arena::{text, with_text_arena};
use bumpalo::Bump;

use super::{
    app::{App, TargetState, WorkerCommand},
    chrome::{render_h_rule, Theme},
};

pub fn handle_key(app: &mut App, key: KeyEvent, _cmds: &mut Vec<WorkerCommand>) -> bool {
    // The shell does not start capture or change collection state in v0.3.
    // Acknowledge the reserved controls already advertised by the shell chrome.
    if matches!(
        key.code,
        KeyCode::Char('e' | 'f' | 'o' | 'v' | 't' | 'r' | 'M' | '/')
    ) {
        app.status_message = Some("Profiler unavailable until v0.4.".into());
        return true;
    }
    false
}

pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    with_text_arena(|arena| render_inner(arena, frame, area, app));
}

fn render_inner(arena: &Bump, frame: &mut Frame, area: Rect, app: &App) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    // Keep availability ahead of target and engine detail so it is visible even
    // when the body has only one row. Both engines have the same planned status.
    let header = if area.width >= 46 {
        " Profiler │ Unavailable in v0.3 (planned v0.4)"
    } else if area.width >= 30 {
        " Profiler │ Unavailable (v0.4)"
    } else if area.width >= 21 {
        " Profiler │ v0.4 only"
    } else {
        "Unavailable"
    };
    let target = match &app.target {
        TargetState::Attached { pid, name } => text!(arena, " PID {pid} │ {name}"),
        TargetState::Waiting { name } => text!(arena, " Waiting: {name}"),
        TargetState::SystemWide => " No target (p to attach)",
    };
    let mut lines = vec![
        Line::styled(header, Theme::bright()),
        Line::styled(target, Theme::fg_style()),
    ];

    // On a very short viewport, show both sources together instead of
    // leaving the second one hidden. No empty data rows or simulated samples.
    if area.height == 3 {
        lines.push(Line::styled(" ETW + IBS burst", Theme::dim()));
    } else {
        let detailed = area.width >= 48 && area.height >= 8;
        if detailed {
            lines.push(Line::default()); // Thin separator, rendered below.
        }
        lines.push(Line::from(vec![
            Span::styled(" ETW On/Off-CPU", Theme::bright()),
            Span::styled(" (e, planned)", Theme::dim()),
        ]));
        if detailed {
            lines.push(Line::styled(
                "   On-CPU: sampled stacks and hotspots",
                Theme::dim(),
            ));
            lines.push(Line::styled(
                "   Off-CPU: blocked time and wakers",
                Theme::dim(),
            ));
        }
        lines.push(Line::from(vec![
            Span::styled(" AMDuProfCLI IBS burst", Theme::bright()),
            Span::styled(" (f, planned)", Theme::dim()),
        ]));
        if detailed {
            lines.push(Line::styled(
                "   5/10s stall/latency burst; coordinated PMU",
                Theme::dim(),
            ));
        }
        if detailed && area.height >= 9 {
            lines.push(Line::styled(
                "   Load latency, cache, branch and TLB stalls",
                Theme::dim(),
            ));
        }
    }
    frame.render_widget(Paragraph::new(lines).style(Theme::bg()), area);
    if area.width >= 48 && area.height >= 8 {
        render_h_rule(frame, Rect::new(area.x, area.y + 2, area.width, 1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::app::{AppInit, Tab};
    use crossterm::event::KeyModifiers;
    use ratatui::{backend::TestBackend, Terminal};
    use zen2top_platform::core::config::Zen2Config;

    fn app(target: TargetState) -> App {
        let mut app = App::new(AppInit {
            config: Zen2Config::default(),
            enabled_packs: Vec::new(),
            no_pmu: true,
            interval_ms: 1000,
            target,
            logical_cpus: Some(12),
            active_baseline: None,
        });
        app.active_tab = Tab::Profiler;
        app
    }

    fn render_text(app: &App, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| render(frame, frame.area(), app))
            .unwrap();
        let buffer = terminal.backend().buffer();
        (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn attached_shell_explains_both_engines_without_inventing_samples() {
        let app = app(TargetState::Attached {
            pid: 4321,
            name: "fixture.exe".into(),
        });
        let text = render_text(&app, 80, 12);
        for expected in [
            "Unavailable in v0.3 (planned v0.4)",
            "PID 4321 │ fixture.exe",
            "ETW On/Off-CPU (e, planned)",
            "On-CPU: sampled stacks and hotspots",
            "Off-CPU: blocked time and wakers",
            "AMDuProfCLI IBS burst (f, planned)",
            "5/10s stall/latency burst",
            "Load latency, cache, branch and TLB stalls",
        ] {
            assert!(text.contains(expected), "{text}");
        }
        for forbidden in ["0.0%", "LIVE", "--", "┌", "┐", "└", "┘", "0x"] {
            assert!(!text.contains(forbidden), "{text}");
        }
    }

    #[test]
    fn detached_and_waiting_targets_are_distinct() {
        let detached = app(TargetState::SystemWide);
        let waiting = app(TargetState::Waiting {
            name: "pending.exe".into(),
        });
        let detached_text = render_text(&detached, 60, 9);
        let waiting_text = render_text(&waiting, 60, 9);
        assert!(detached_text.contains("No target (p to attach)"));
        assert!(waiting_text.contains("Waiting: pending.exe"));
        for text in [detached_text, waiting_text] {
            assert!(text.contains("Unavailable in v0.3"));
            assert!(!text.contains("PID "));
        }
    }

    #[test]
    fn narrow_and_short_viewports_keep_availability_and_engine_labels() {
        let app = app(TargetState::Attached {
            pid: 9876,
            name: "a_very_long_fixture_process_name.exe".into(),
        });
        let narrow = render_text(&app, 24, 4);
        for expected in [
            "v0.4 only",
            "PID 9876",
            "ETW On/Off-CPU",
            "AMDuProfCLI IBS burst",
        ] {
            assert!(narrow.contains(expected), "{narrow}");
        }
        let short = render_text(&app, 24, 3);
        assert!(short.contains("v0.4 only"));
        assert!(short.contains("ETW + IBS burst"));
        assert!(render_text(&app, 12, 1).contains("Unavailable"));
    }

    #[test]
    fn planned_controls_do_not_emit_worker_commands() {
        let mut app = app(TargetState::Attached {
            pid: 42,
            name: "fixture.exe".into(),
        });
        let mut commands = Vec::new();
        for ch in ['e', 'f', 'o', 'v', 't', 'r', 'M', '/'] {
            let key = KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE);
            assert!(handle_key(&mut app, key, &mut commands));
            assert_eq!(
                app.status_message.as_deref(),
                Some("Profiler unavailable until v0.4.")
            );
            assert!(commands.is_empty());
        }
        assert!(!handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE),
            &mut commands
        ));
        assert!(app.target.is_attached());
        assert!(app.open_modal.is_none());
        assert!(!app.paused);
    }
}
