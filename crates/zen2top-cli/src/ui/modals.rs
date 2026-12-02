//! Interactive modal overlays stub renderer & key handler (full interactive flows in `#94`).

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph},
    Frame,
};
use zen2top_platform::core::packs::{pack_core_pmcs, MetricPack, PresetId};

use super::{
    app::{App, ModalKind, ProcessEntry, TargetState, WorkerCommand},
    chrome::{centered_rect, Theme},
};

fn fuzzy_match(text: &str, query: &str) -> bool {
    let text = text.to_lowercase();
    let mut text = text.chars();
    query.chars().all(|needle| text.any(|ch| ch == needle))
}

fn process_filter(app: &App) -> &str {
    app.filter_text
        .strip_prefix('/')
        .unwrap_or(&app.filter_text)
}

fn filtered_processes(app: &App) -> Vec<&ProcessEntry> {
    let query = process_filter(app).trim().to_lowercase();
    app.processes
        .iter()
        .filter(|entry| {
            query.is_empty()
                || fuzzy_match(&entry.name, &query)
                || fuzzy_match(&entry.pid.to_string(), &query)
                || entry
                    .exe_path
                    .as_deref()
                    .is_some_and(|path| fuzzy_match(path, &query))
        })
        .collect()
}

fn process_selection(app: &App, count: usize) -> usize {
    app.selected_row.min(count.saturating_sub(1))
}

fn process_name_key(entry: &ProcessEntry) -> (String, u32) {
    (entry.name.to_lowercase(), entry.pid)
}

fn process_sorted_by_pid(app: &App) -> bool {
    app.processes.is_sorted_by_key(|entry| entry.pid)
        && !app.processes.is_sorted_by_key(process_name_key)
}

fn handle_process_picker(app: &mut App, key: KeyEvent, cmds: &mut Vec<WorkerCommand>) -> bool {
    // The leading slash indicates active text entry; the retained query is
    // still applied after leaving text entry. App opens the picker with row 0.
    let editing = app.filter_text.starts_with('/');
    match key.code {
        KeyCode::Esc => {
            detach_process_picker(app, cmds);
        }
        KeyCode::Char('/') => {
            if editing {
                app.filter_text.remove(0);
            } else {
                app.filter_text.insert(0, '/');
            }
        }
        KeyCode::Backspace if editing => {
            if app.filter_text.len() > 1 {
                app.filter_text.pop();
                app.selected_row = 0;
            }
        }
        KeyCode::Down | KeyCode::Up | KeyCode::Home | KeyCode::End => {
            let count = filtered_processes(app).len();
            let selected = process_selection(app, count);
            app.selected_row = match key.code {
                KeyCode::Down => selected.saturating_add(1).min(count.saturating_sub(1)),
                KeyCode::Up => selected.saturating_sub(1),
                KeyCode::Home => 0,
                KeyCode::End => count.saturating_sub(1),
                _ => unreachable!(),
            };
        }
        KeyCode::Enter => {
            let rows = filtered_processes(app);
            if let Some(entry) = rows.get(process_selection(app, rows.len())) {
                let cmd = WorkerCommand::AttachPid {
                    pid: entry.pid,
                    name: entry.name.clone(),
                };
                app.open_modal = None;
                app.filter_text.clear();
                app.selected_row = 0;
                // Only TargetChanged from the background worker confirms attachment.
                cmds.push(cmd);
            }
        }
        KeyCode::Char(ch)
            if editing
                && !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                && !ch.is_control() =>
        {
            app.filter_text.push(ch);
            app.selected_row = 0;
        }
        KeyCode::Char('j') if !editing => {
            let count = filtered_processes(app).len();
            app.selected_row = process_selection(app, count)
                .saturating_add(1)
                .min(count.saturating_sub(1));
        }
        KeyCode::Char('k') if !editing => {
            app.selected_row =
                process_selection(app, filtered_processes(app).len()).saturating_sub(1);
        }
        KeyCode::Char('s') if !editing => {
            let rows = filtered_processes(app);
            let pid = rows
                .get(process_selection(app, rows.len()))
                .map(|entry| entry.pid);
            if process_sorted_by_pid(app) {
                app.processes.sort_by_key(process_name_key);
            } else {
                app.processes.sort_by_key(|entry| entry.pid);
            }
            app.selected_row = filtered_processes(app)
                .iter()
                .position(|entry| Some(entry.pid) == pid)
                .unwrap_or(0);
        }
        KeyCode::Char('d') if !editing => detach_process_picker(app, cmds),
        _ => return false,
    }
    true
}

fn detach_process_picker(app: &mut App, cmds: &mut Vec<WorkerCommand>) {
    app.target = TargetState::SystemWide;
    app.affinity_mask = None;
    app.status_message = Some("Detached -> SYSTEM-WIDE".to_string());
    app.open_modal = None;
    app.filter_text.clear();
    app.selected_row = 0;
    cmds.push(WorkerCommand::DetachTarget);
}

fn render_process_picker(app: &App, popup: Rect) -> Vec<Line<'static>> {
    let entries = filtered_processes(app);
    let selected = process_selection(app, entries.len());
    let editing = app.filter_text.starts_with('/');
    let sort = if process_sorted_by_pid(app) {
        "PID"
    } else {
        "Name"
    };
    let mut rows = vec![Line::from(Span::styled(
        format!(
            " {}{}  Sort: {sort}  {}/{}",
            if editing { "/" } else { "Filter: " },
            process_filter(app),
            entries.get(selected).map_or(0, |_| selected + 1),
            entries.len()
        ),
        Theme::bright(),
    ))];
    let inner_height = usize::from(popup.height.saturating_sub(2));
    if inner_height >= 3 {
        rows.push(Line::from(Span::styled(
            if editing {
                " / Finish filter │ ↑↓ Select │ Enter Attach │ Esc Detach"
            } else {
                " / Filter │ s Sort │ ↑↓ Select │ Enter Attach │ d/Esc Detach"
            },
            Theme::dim(),
        )));
    }
    let capacity = inner_height.saturating_sub(rows.len());
    if entries.is_empty() {
        rows.push(Line::from(Span::styled(
            if app.processes.is_empty() {
                " No process snapshot entries available."
            } else {
                " No matching processes."
            },
            Theme::dim(),
        )));
    } else {
        // Keep the same clamped selection visible at any popup height.
        let start = selected.saturating_sub(capacity.saturating_sub(1));
        for (idx, entry) in entries.iter().enumerate().skip(start).take(capacity) {
            let marker = if idx == selected { ">" } else { " " };
            let style = if idx == selected {
                Theme::selected()
            } else {
                Theme::fg_style()
            };
            rows.push(Line::from(Span::styled(
                format!(
                    "{marker} {:>6}  {:<28} {}",
                    entry.pid,
                    entry.name,
                    entry.exe_path.as_deref().unwrap_or("")
                ),
                style,
            )));
        }
    }
    rows
}

pub fn handle_key(app: &mut App, key: KeyEvent, cmds: &mut Vec<WorkerCommand>) -> bool {
    let Some(modal) = app.open_modal else {
        return false;
    };

    match modal {
        ModalKind::ProcessPicker => handle_process_picker(app, key, cmds),
        ModalKind::PackPicker => handle_pack_key(app, key, cmds),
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

const PACK_PICKER_ROWS: usize = MetricPack::ALL.len() + PresetId::ALL.len();

fn apply_pack_selection(app: &mut App, packs: &[MetricPack], cmds: &mut Vec<WorkerCommand>) {
    match pack_core_pmcs(packs) {
        Ok(plan) => {
            app.enabled_packs = plan.selected_packs.clone();
            app.pack_plan = (!app.no_pmu).then_some(plan);
            app.status_message = Some(if app.no_pmu {
                "Pack selection saved; enable PMU with n.".into()
            } else {
                "Pack selection requested.".into()
            });
            cmds.push(WorkerCommand::ApplyPacks {
                packs: app.enabled_packs.clone(),
                no_pmu: app.no_pmu,
            });
        }
        Err(_) => {
            app.status_message =
                Some("Keep at least one Core PMC pack, or choose No-PMU [n].".into());
        }
    }
}

fn handle_pack_key(app: &mut App, key: KeyEvent, cmds: &mut Vec<WorkerCommand>) -> bool {
    match key.code {
        KeyCode::Esc | KeyCode::Char('m') => app.open_modal = None,
        KeyCode::Down | KeyCode::Char('j') => {
            app.selected_row = app.selected_row.saturating_add(1).min(PACK_PICKER_ROWS - 1);
        }
        KeyCode::Up | KeyCode::Char('k') => {
            app.selected_row = app.selected_row.min(PACK_PICKER_ROWS - 1).saturating_sub(1);
        }
        KeyCode::Home => app.selected_row = 0,
        KeyCode::End => app.selected_row = PACK_PICKER_ROWS - 1,
        KeyCode::Char('n') => {
            if app.no_pmu && pack_core_pmcs(&app.enabled_packs).is_err() {
                app.status_message =
                    Some("Select at least one Core PMC pack before enabling PMU.".into());
            } else {
                cmds.push(app.toggle_no_pmu());
            }
        }
        KeyCode::Enter | KeyCode::Char(' ') => {
            if let Some(&pack) = MetricPack::ALL.get(app.selected_row) {
                let mut selected = app.enabled_packs.clone();
                if selected.contains(&pack) {
                    selected.retain(|p| *p != pack);
                } else {
                    selected.push(pack);
                }
                apply_pack_selection(app, &selected, cmds);
            } else if let Some(&preset) =
                PresetId::ALL.get(app.selected_row.saturating_sub(MetricPack::ALL.len()))
            {
                apply_pack_selection(app, preset.packs(), cmds);
            }
        }
        _ => return false,
    }
    true
}

fn pack_picker_lines(app: &App, height: u16) -> Vec<Line<'static>> {
    let plan = pack_core_pmcs(&app.enabled_packs).ok();
    let summary = match &plan {
        Some(plan) => format!(
            " {} | {} Core PMC slots | bins: {} | {:.0}% duty{}",
            if app.no_pmu { "No-PMU (saved)" } else { "PMU" },
            plan.core_slots,
            plan.bins
                .iter()
                .map(|bin| format!("{}/{}", bin.used, bin.capacity))
                .collect::<Vec<_>>()
                .join(" "),
            plan.duty_cycle_pct,
            if plan.auto_padded_retiring {
                " | + auto retiring"
            } else {
                ""
            }
        ),
        None => " No Core PMC selection; select a pack before enabling PMU.".into(),
    };
    let mut rows = vec![
        Line::from(Span::styled(
            " ↑↓ Select | Space/Enter Apply | n No-PMU | Esc Close",
            Theme::dim(),
        )),
        Line::from(Span::styled(summary, Theme::fg_style())),
        Line::from(Span::styled(
            app.status_message
                .clone()
                .unwrap_or_else(|| " [x] selected | [+] auto padded | Presets below packs".into()),
            Theme::dim(),
        )),
    ];
    let capacity = usize::from(height.saturating_sub(2)).saturating_sub(rows.len());
    let selected = app.selected_row.min(PACK_PICKER_ROWS - 1);
    let start = selected.saturating_add(1).saturating_sub(capacity);
    for idx in start..PACK_PICKER_ROWS.min(start.saturating_add(capacity)) {
        let label = if let Some(&pack) = MetricPack::ALL.get(idx) {
            let mark = if app.enabled_packs.contains(&pack) {
                "[x]"
            } else if plan.as_ref().is_some_and(|p| p.has(pack)) {
                "[+]"
            } else {
                "[ ]"
            };
            format!(
                " {mark} {:<34} {} slot(s)",
                pack.display_name(),
                pack.slots()
            )
        } else {
            let preset = PresetId::ALL[idx - MetricPack::ALL.len()];
            let preset_plan = preset.plan();
            let mark = if plan
                .as_ref()
                .is_some_and(|p| p.selected_packs == preset_plan.selected_packs)
            {
                "[x]"
            } else {
                "[ ]"
            };
            format!(
                " {mark} Preset: {:<26} {} slots / {} bins",
                preset.display_name(),
                preset_plan.core_slots,
                preset_plan.mux_groups
            )
        };
        rows.push(Line::from(Span::styled(
            label,
            if idx == selected {
                Theme::selected()
            } else {
                Theme::fg_style()
            },
        )));
    }
    rows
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
        ModalKind::ProcessPicker => (
            " Attach Process (Toolhelp32) ",
            render_process_picker(app, popup),
        ),
        ModalKind::PackPicker => (" Metric Pack Picker ", pack_picker_lines(app, popup.height)),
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

#[cfg(test)]
mod pack_picker_tests {
    use super::*;
    use crate::ui::app::AppInit;
    use crossterm::event::KeyModifiers;
    use ratatui::{backend::TestBackend, Terminal};
    use zen2top_platform::core::config::Zen2Config;

    fn app(packs: Vec<MetricPack>) -> App {
        let mut app = App::new(AppInit {
            config: Zen2Config::default(),
            enabled_packs: packs,
            no_pmu: false,
            interval_sec: 1,
            target: TargetState::SystemWide,
            logical_cpus: Some(12),
            active_baseline: None,
        });
        app.open_modal = Some(ModalKind::PackPicker);
        app
    }

    fn key(app: &mut App, code: KeyCode) -> Vec<WorkerCommand> {
        app.handle_key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn screen(app: &App) -> String {
        let mut terminal = Terminal::new(TestBackend::new(120, 24)).unwrap();
        terminal
            .draw(|frame| render(frame, frame.area(), app))
            .unwrap();
        let buf = terminal.backend().buffer();
        (0..24)
            .map(|y| (0..120).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn refuses_last_pack_and_supports_explicit_no_pmu() {
        let mut app = app(vec![MetricPack::DcDemand]);
        assert!(key(&mut app, KeyCode::Enter).is_empty());
        assert_eq!(app.enabled_packs, vec![MetricPack::DcDemand]);
        assert!(screen(&app).contains("Keep at least one Core PMC"));
        assert_eq!(
            key(&mut app, KeyCode::Char('n')),
            vec![WorkerCommand::ApplyPacks {
                packs: vec![MetricPack::DcDemand],
                no_pmu: true
            }]
        );
        assert!(app.no_pmu);
        assert!(screen(&app).contains("No-PMU (saved)"));
        assert_eq!(
            key(&mut app, KeyCode::Char('n')),
            vec![WorkerCommand::ApplyPacks {
                packs: vec![MetricPack::DcDemand],
                no_pmu: false
            }]
        );
        assert!(!app.no_pmu);
    }

    #[test]
    fn selects_preset_and_keeps_coupled_bins_within_six_slots() {
        let mut app = app(vec![MetricPack::DcDemand]);
        app.selected_row = MetricPack::ALL.len() + 1;
        assert!(screen(&app).contains("Kitchen Sink"));
        assert_eq!(
            key(&mut app, KeyCode::Enter),
            vec![WorkerCommand::ApplyPacks {
                packs: MetricPack::ALL.to_vec(),
                no_pmu: false
            }]
        );
        let plan = app.pack_plan.as_ref().unwrap();
        assert_eq!(plan.core_slots, 24);
        assert_eq!(plan.mux_groups, 4);
        assert!(plan.bins.iter().all(|bin| bin.used <= 6));
        assert!(screen(&app).contains("6/6 6/6 6/6 6/6"));
        key(&mut app, KeyCode::End);
        assert!(screen(&app).contains("Micro-Arch"));
        key(&mut app, KeyCode::Home);
        assert!(screen(&app).contains("D-Cache L3/DRAM Demand"));
    }
}

#[cfg(test)]
mod process_picker_tests {
    use super::*;
    use crate::ui::app::{AppInit, WorkerEvent};
    use ratatui::{backend::TestBackend, Terminal};
    use zen2top_platform::core::{config::Zen2Config, packs::PresetId};

    fn picker(entries: Vec<ProcessEntry>) -> App {
        let mut app = App::new(AppInit {
            config: Zen2Config::default(),
            enabled_packs: PresetId::Full.packs().to_vec(),
            no_pmu: false,
            interval_sec: 1,
            target: TargetState::SystemWide,
            logical_cpus: Some(12),
            active_baseline: None,
        });
        assert_eq!(
            app.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE)),
            vec![WorkerCommand::RefreshProcesses]
        );
        app.apply_worker_event(WorkerEvent::Processes(entries));
        app
    }

    fn entry(pid: u32, name: &str, path: Option<&str>) -> ProcessEntry {
        ProcessEntry {
            pid,
            name: name.into(),
            exe_path: path.map(str::to_owned),
        }
    }

    fn press(app: &mut App, code: KeyCode) -> Vec<WorkerCommand> {
        app.handle_key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn screen(app: &App, width: u16, height: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| render(frame, frame.area(), app))
            .unwrap();
        let buffer = terminal.backend().buffer();
        (0..height)
            .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
            .collect()
    }

    #[test]
    fn fuzzy_filter_and_attach_use_the_same_sorted_visible_rows() {
        let mut app = picker(vec![
            entry(400, "chrome.exe", None),
            entry(88, "game.exe", Some(r"C:\\Games\\game.exe")),
            entry(17, "game.exe", Some(r"D:\\Games\\game.exe")),
            entry(1, "service.exe", None),
        ]);
        press(&mut app, KeyCode::Char('/'));
        for ch in "GmE".chars() {
            press(&mut app, KeyCode::Char(ch));
        }
        press(&mut app, KeyCode::Char('/'));
        press(&mut app, KeyCode::Char('s'));
        let lines = screen(&app, 120, 24);
        assert!(!lines.iter().any(|line| line.contains("chrome.exe")));
        assert!(!lines.iter().any(|line| line.contains("service.exe")));
        let row_17 = lines
            .iter()
            .position(|line| line.contains("17  game.exe"))
            .unwrap();
        let row_88 = lines
            .iter()
            .position(|line| line.contains("88  game.exe"))
            .unwrap();
        assert!(row_17 < row_88);
        assert!(
            lines[row_88].contains('>'),
            "sorting preserves PID selection"
        );
        press(&mut app, KeyCode::Up);
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            vec![WorkerCommand::AttachPid {
                pid: 17,
                name: "game.exe".into(),
            }]
        );
        assert_eq!(
            app.target,
            TargetState::SystemWide,
            "await worker confirmation"
        );
        assert!(app.open_modal.is_none());
    }

    #[test]
    fn selected_row_scrolls_with_actual_popup_height() {
        let mut app = picker(
            (1..=24)
                .map(|pid| entry(pid, &format!("proc-{pid:02}.exe"), None))
                .collect(),
        );
        press(&mut app, KeyCode::End);
        let lines = screen(&app, 76, 12);
        assert!(lines
            .iter()
            .any(|line| line.contains(">     24  proc-24.exe")));
        assert!(!lines.iter().any(|line| line.contains("proc-01.exe")));
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            vec![WorkerCommand::AttachPid {
                pid: 24,
                name: "proc-24.exe".into(),
            }]
        );
    }

    #[test]
    fn empty_filter_never_attaches_and_backspace_edits_literal_hotkeys() {
        let mut app = picker(vec![entry(9, "disk.exe", None)]);
        press(&mut app, KeyCode::Char('/'));
        for ch in "diskz".chars() {
            assert!(press(&mut app, KeyCode::Char(ch)).is_empty());
        }
        assert!(screen(&app, 90, 20)
            .iter()
            .any(|line| line.contains("No matching processes")));
        assert!(press(&mut app, KeyCode::Enter).is_empty());
        assert_eq!(app.open_modal, Some(ModalKind::ProcessPicker));
        press(&mut app, KeyCode::Backspace);
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            vec![WorkerCommand::AttachPid {
                pid: 9,
                name: "disk.exe".into()
            }]
        );
    }

    #[test]
    fn both_detach_keys_clear_filter_target_and_affinity() {
        for code in [KeyCode::Char('d'), KeyCode::Esc] {
            let mut app = picker(vec![entry(2, "game.exe", None)]);
            app.target = TargetState::Attached {
                pid: 2,
                name: "game.exe".into(),
            };
            app.affinity_mask = Some(3);
            press(&mut app, KeyCode::Char('/'));
            press(&mut app, KeyCode::Char('g'));
            press(&mut app, KeyCode::Char('/'));
            assert_eq!(press(&mut app, code), vec![WorkerCommand::DetachTarget]);
            assert_eq!(app.target, TargetState::SystemWide);
            assert!(app.affinity_mask.is_none());
            assert!(app.filter_text.is_empty());
            assert!(app.open_modal.is_none());
        }
    }
}
