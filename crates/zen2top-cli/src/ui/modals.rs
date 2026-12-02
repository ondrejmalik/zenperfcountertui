//! Interactive modal overlays stub renderer & key handler (full interactive flows in `#94`).

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph},
    Frame,
};
use zen2top_platform::core::packs::MetricPack;

use super::{
    app::{App, ModalKind, TargetState, WorkerCommand},
    chrome::{centered_rect, Theme},
};

pub fn handle_key(app: &mut App, key: KeyEvent, cmds: &mut Vec<WorkerCommand>) -> bool {
    let Some(modal) = app.open_modal else {
        return false;
    };

    match modal {
        ModalKind::ProcessPicker => match key.code {
            KeyCode::Esc => {
                app.open_modal = None;
                app.filter_text.clear();
                true
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if !app.processes.is_empty() {
                    app.selected_row = (app.selected_row + 1).min(app.processes.len() - 1);
                }
                true
            }
            KeyCode::Up | KeyCode::Char('k') => {
                app.selected_row = app.selected_row.saturating_sub(1);
                true
            }
            KeyCode::Char('d') => {
                app.target = TargetState::SystemWide;
                app.affinity_mask = None;
                app.open_modal = None;
                cmds.push(WorkerCommand::DetachTarget);
                true
            }
            KeyCode::Enter => {
                if let Some(proc_entry) = app.processes.get(app.selected_row).cloned() {
                    app.target = TargetState::Attached {
                        pid: proc_entry.pid,
                        name: proc_entry.name.clone(),
                    };
                    app.open_modal = None;
                    cmds.push(WorkerCommand::AttachPid {
                        pid: proc_entry.pid,
                        name: proc_entry.name,
                    });
                }
                true
            }
            _ => false,
        },
        ModalKind::PackPicker => match key.code {
            KeyCode::Esc | KeyCode::Char('m') => {
                app.open_modal = None;
                true
            }
            KeyCode::Char('n') => {
                cmds.push(app.toggle_no_pmu());
                true
            }
            _ => false,
        },
        ModalKind::Baseline => match key.code {
            KeyCode::Esc | KeyCode::Char('b') => {
                app.open_modal = None;
                true
            }
            KeyCode::Char('i') => {
                cmds.push(app.cycle_interval());
                true
            }
            KeyCode::Char('r') => {
                cmds.push(WorkerCommand::ResetWindow);
                app.open_modal = None;
                true
            }
            KeyCode::Char('n') => {
                cmds.push(app.toggle_no_pmu());
                true
            }
            _ => false,
        },
        ModalKind::Help => match key.code {
            KeyCode::Esc | KeyCode::Char('?') => {
                app.open_modal = None;
                true
            }
            KeyCode::Char('1') => {
                app.help_tab = 1;
                true
            }
            KeyCode::Char('2') => {
                app.help_tab = 2;
                true
            }
            KeyCode::Char('3') => {
                app.help_tab = 3;
                true
            }
            _ => false,
        },
        ModalKind::PmcContention | ModalKind::IfeoConfirm | ModalKind::Affinity => match key.code {
            // Default-No safe dismissal for confirmation modals (AG-08 / AG-10).
            KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
                app.open_modal = None;
                true
            }
            _ => false,
        },
    }
}

pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    let Some(modal) = app.open_modal else {
        return;
    };
    if area.width < 20 || area.height < 6 {
        return;
    }

    let popup = centered_rect(72, 65, area);
    frame.render_widget(Clear, popup);

    let (title, lines) = match modal {
        ModalKind::ProcessPicker => {
            let mut rows = vec![Line::from(Span::styled(
                format!(
                    " Filter: /{}   Enter Attach │ d System-Wide │ Esc Close",
                    app.filter_text
                ),
                Theme::dim(),
            ))];
            if app.processes.is_empty() {
                rows.push(Line::from(Span::styled(
                    " Loading Win32 Toolhelp32 process snapshot...",
                    Theme::dim(),
                )));
            } else {
                for (idx, proc_entry) in app.processes.iter().take(12).enumerate() {
                    let style = if idx == app.selected_row {
                        Theme::selected()
                    } else {
                        Theme::fg_style()
                    };
                    let path_hint = proc_entry.exe_path.as_deref().unwrap_or("");
                    rows.push(Line::from(Span::styled(
                        format!(
                            " {:>6}  {:<28} {}",
                            proc_entry.pid, proc_entry.name, path_hint
                        ),
                        style,
                    )));
                }
            }
            (" Attach Process (Toolhelp32) ", rows)
        }
        ModalKind::PackPicker => {
            let mut rows = vec![Line::from(Span::styled(
                " Zen 2 6-Slot Core PMC Bin-Packing (n Toggle No-PMU │ Esc Close)",
                Theme::dim(),
            ))];
            for pack in MetricPack::ALL {
                let mark = if app.has_pack(pack) { "[x]" } else { "[ ]" };
                rows.push(Line::from(Span::styled(
                    format!(
                        " {} {:<34} {} slot(s)",
                        mark,
                        pack.display_name(),
                        pack.slots()
                    ),
                    Theme::fg_style(),
                )));
            }
            (" Metric Pack Picker ", rows)
        }
        ModalKind::Baseline => (
            " Baseline & Sampler Controls ",
            vec![
                Line::from(Span::styled(
                    format!(
                        " Interval: {}s [i]   Reset Window [r]   Toggle No-PMU [n]",
                        app.interval_sec
                    ),
                    Theme::fg_style(),
                )),
                Line::from(Span::styled(
                    format!(
                        " Active Baseline: {}",
                        app.active_baseline
                            .as_ref()
                            .map_or("none", |b| b.name.as_str())
                    ),
                    Theme::dim(),
                )),
            ],
        ),
        ModalKind::Help => {
            let heading = match app.help_tab {
                2 => "[2] Zen 2 PMC Hex Codes (kept out of main views per AG-06)",
                3 => "[3] Architecture & Layer Rules",
                _ => "[1] Controls, Formulas & Thresholds",
            };
            let mut rows = vec![Line::from(Span::styled(
                format!(" {heading}  (1/2/3 switch │ Esc Close)"),
                Theme::bright(),
            ))];
            if app.help_tab == 2 {
                for pack in MetricPack::ALL {
                    rows.push(Line::from(Span::styled(
                        format!(" {:<28} {}", pack.short_name(), pack.hex_codes().join(", ")),
                        Theme::dim(),
                    )));
                }
            } else {
                rows.push(Line::from(Span::styled(
                    " 1-7/Tab Tabs │ p Process │ m Packs │ b Baseline │ c CCX │ Space Pause │ d Detach │ q Quit",
                    Theme::fg_style(),
                )));
            }
            (" zen2top Help & Reference ", rows)
        }
        ModalKind::PmcContention => {
            let summary = app
                .eviction_prompt
                .as_ref()
                .map_or("PMC hardware occupied.", |p| p.report().summary.as_str());
            (
                " PMC Contention Warning [Default: Cancel] ",
                vec![
                    Line::from(Span::styled(format!(" {summary}"), Theme::red())),
                    Line::from(Span::styled(
                        " Default-No safeguard active: press N or Esc to cancel safely.",
                        Theme::dim(),
                    )),
                ],
            )
        }
        ModalKind::IfeoConfirm => (
            " Confirm IFEO Registry Write [Default: Cancel] ",
            vec![Line::from(Span::styled(
                " HKLM Image File Execution Options confirmation (press N or Esc to cancel).",
                Theme::yellow(),
            ))],
        ),
        ModalKind::Affinity => (
            " Thread Affinity & CCX Pinning ",
            vec![Line::from(Span::styled(
                " Runtime-only SetThreadAffinityMask presets (implemented in #93). Esc Close.",
                Theme::dim(),
            ))],
        ),
    };

    let block = Block::default()
        .title(Span::styled(title, Theme::bright()))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Theme::BORDER))
        .style(Theme::elev());

    frame.render_widget(Paragraph::new(lines).block(block), popup);
}
