//! Interactive modal overlays and key handling.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph, Wrap},
    Frame,
};
use zen2top_platform::{
    core::packs::{
        pack_core_pmcs, pack_core_pmcs_for_family, MetricPack, PresetId, AMD_FAMILY_ZEN2,
        FREE_BASE_L3_EVENTS,
    },
    pmu::{
        contention::{EvictionDecision, PmcOccupantKind},
        recommended_sampling_interval_ms, sampling_interval_available,
    },
};

use super::{
    app::{App, ModalKind, ProcessEntry, ProcessSort, TargetState, WorkerCommand},
    chrome::{centered_rect, format_plan_top_bar_label, Theme},
};

fn fuzzy_match(text: &str, query: &str) -> bool {
    let text = text.to_lowercase();
    let mut text = text.chars();
    query.chars().all(|needle| text.any(|ch| ch == needle))
}

pub(super) fn filtered_processes(app: &App) -> Vec<&ProcessEntry> {
    let query = app.filter_text.trim().to_lowercase();
    let mut rows: Vec<_> = app
        .processes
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
        .collect();
    rows.sort_by_cached_key(|entry| {
        let metric = match app.process_sort {
            ProcessSort::Cpu => entry.cpu_basis_points.map(u64::from),
            ProcessSort::WorkingSet => entry.working_set_bytes,
            ProcessSort::Name => None,
        };
        (
            std::cmp::Reverse(metric),
            entry.name.to_lowercase(),
            entry.pid,
        )
    });
    rows
}

pub(super) fn process_selection(app: &App, rows: &[&ProcessEntry]) -> Option<usize> {
    let identity = app.process_selected?;
    rows.iter().position(|row| row.identity() == identity)
}

pub fn update_processes(app: &mut App, rows: Vec<ProcessEntry>) {
    let initial = !app.processes_ready;
    app.processes = rows;
    app.processes_ready = true;
    let new_selection = {
        let visible = filtered_processes(app);
        if initial {
            visible.first().map(|row| row.identity())
        } else {
            process_selection(app, &visible).map(|idx| visible[idx].identity())
        }
    };
    if !initial && app.process_selected.is_some() && new_selection.is_none() {
        app.status_message = Some("Selected process disappeared; choose another row.".into());
    }
    app.process_selected = new_selection;
}

fn select_first_process(app: &mut App) {
    app.process_selected = filtered_processes(app).first().map(|row| row.identity());
}

fn handle_process_picker(app: &mut App, key: KeyEvent, cmds: &mut Vec<WorkerCommand>) -> bool {
    let editing = app.process_filter_active;
    match key.code {
        KeyCode::Esc => {
            if editing {
                app.process_filter_active = false;
            } else {
                close_process_picker(app);
            }
        }
        KeyCode::Char('/') => app.process_filter_active = !editing,
        KeyCode::Backspace if editing => {
            if app.filter_text.pop().is_some() {
                select_first_process(app);
            }
        }
        KeyCode::Down | KeyCode::Up | KeyCode::Home | KeyCode::End => {
            let rows = filtered_processes(app);
            let selected = process_selection(app, &rows);
            let idx = match key.code {
                KeyCode::Down => selected
                    .map_or(0, |i| i.saturating_add(1))
                    .min(rows.len().saturating_sub(1)),
                KeyCode::Up => selected.unwrap_or(0).saturating_sub(1),
                KeyCode::Home => 0,
                KeyCode::End => rows.len().saturating_sub(1),
                _ => unreachable!(),
            };
            app.process_selected = rows.get(idx).map(|row| row.identity());
        }
        KeyCode::Enter => {
            let rows = filtered_processes(app);
            if let Some(entry) = process_selection(app, &rows).and_then(|i| rows.get(i)) {
                if let Some(creation_time_100ns) = entry.creation_time_100ns {
                    let cmd = WorkerCommand::AttachPid {
                        pid: entry.pid,
                        name: entry.name.clone(),
                        creation_time_100ns,
                    };
                    app.open_modal = None;
                    app.filter_text.clear();
                    app.process_filter_active = false;
                    app.process_selected = None;
                    cmds.push(cmd);
                } else {
                    app.status_message = Some(
                        "Cannot attach: process identity is unavailable or access denied.".into(),
                    );
                }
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
            select_first_process(app);
        }
        KeyCode::Char('j') if !editing => {
            return handle_process_picker(app, KeyEvent::new(KeyCode::Down, key.modifiers), cmds)
        }
        KeyCode::Char('k') if !editing => {
            return handle_process_picker(app, KeyEvent::new(KeyCode::Up, key.modifiers), cmds)
        }
        KeyCode::Char('s') if !editing => {
            app.process_sort = match app.process_sort {
                ProcessSort::Cpu => ProcessSort::WorkingSet,
                ProcessSort::WorkingSet => ProcessSort::Name,
                ProcessSort::Name => ProcessSort::Cpu,
            };
            select_first_process(app);
        }
        KeyCode::Char('d') if !editing => detach_process_picker(app, cmds),
        _ => return false,
    }
    true
}

fn close_process_picker(app: &mut App) {
    app.open_modal = None;
    app.filter_text.clear();
    app.process_filter_active = false;
    app.process_selected = None;
}

fn detach_process_picker(app: &mut App, cmds: &mut Vec<WorkerCommand>) {
    app.target = TargetState::SystemWide;
    app.affinity_mask = None;
    app.status_message = Some("Detached -> SYSTEM-WIDE".to_string());
    close_process_picker(app);
    cmds.push(WorkerCommand::DetachTarget);
}

fn render_process_picker(app: &App, popup: Rect) -> Vec<Line<'static>> {
    let entries = filtered_processes(app);
    let selected = process_selection(app, &entries);
    let editing = app.process_filter_active;
    let sort = match app.process_sort {
        ProcessSort::Cpu => "CPU%",
        ProcessSort::WorkingSet => "Working set",
        ProcessSort::Name => "Name",
    };
    let mut rows = vec![Line::from(Span::styled(
        format!(
            " {}{}  Sort: {sort}  {}/{}",
            if editing { "/" } else { "Filter: " },
            app.filter_text,
            selected.map_or(0, |i| i + 1),
            entries.len()
        ),
        Theme::bright(),
    ))];
    let inner_height = usize::from(popup.height.saturating_sub(2));
    if inner_height >= 5 {
        rows.push(Line::from(Span::styled(
            if editing {
                " / or Esc Finish filter │ ↑↓ Select │ Enter Attach"
            } else {
                " / Filter │ s Sort │ ↑↓ Select │ Enter Attach │ d Detach │ Esc Close"
            },
            Theme::dim(),
        )));
        rows.push(Line::from(Span::styled(
            "    PID    CPU%      WS MiB  Process / path",
            Theme::dim(),
        )));
        if let Some(status) = &app.status_message {
            rows.push(Line::from(Span::styled(status.clone(), Theme::dim())));
        }
    }
    let capacity = inner_height.saturating_sub(rows.len());
    if entries.is_empty() {
        rows.push(Line::from(Span::styled(
            if !app.processes_ready {
                " Loading native process snapshot..."
            } else if app.processes.is_empty() {
                " No process snapshot entries available."
            } else {
                " No matching processes."
            },
            Theme::dim(),
        )));
    } else {
        let start = selected
            .unwrap_or(0)
            .saturating_sub(capacity.saturating_sub(1));
        for (idx, entry) in entries.iter().enumerate().skip(start).take(capacity) {
            let marker = if Some(idx) == selected { ">" } else { " " };
            let style = if Some(idx) == selected {
                Theme::selected()
            } else {
                Theme::fg_style()
            };
            let cpu = entry
                .cpu_basis_points
                .map_or_else(|| "N/A".into(), |v| format!("{:.1}", f64::from(v) / 100.0));
            let ws = entry
                .working_set_bytes
                .map_or_else(|| "N/A".into(), |v| format!("{:.1}", v as f64 / 1048576.0));
            let path = entry.exe_path.as_deref().unwrap_or("");
            rows.push(Line::from(Span::styled(
                format!(
                    "{marker} {:>6} {:>7} {:>11}  {} {}",
                    entry.pid, cpu, ws, entry.name, path
                ),
                style,
            )));
        }
    }
    rows
}

pub fn process_picker_fits(area: Rect, app: &App) -> bool {
    let popup = centered_rect(72, 65, area);
    if popup.width < 42 || popup.height < 6 {
        return false;
    }
    render_process_picker(app, popup).iter().any(|line| {
        line.spans
            .first()
            .is_some_and(|span| span.content.starts_with('>'))
    })
}

pub fn handle_key(app: &mut App, key: KeyEvent, cmds: &mut Vec<WorkerCommand>) -> bool {
    let Some(modal) = app.open_modal else {
        return false;
    };

    match modal {
        ModalKind::ProcessPicker => handle_process_picker(app, key, cmds),
        ModalKind::PackPicker => handle_pack_key(app, key, cmds),
        ModalKind::Baseline => handle_baseline_key(app, key, cmds),
        ModalKind::IntervalPicker => handle_interval_key(app, key, cmds),
        ModalKind::Help => match key.code {
            KeyCode::Esc | KeyCode::Char('?') => {
                app.open_modal = None;
                true
            }
            KeyCode::Char('1') => {
                app.help_tab = 1;
                app.help_scroll = 0;
                true
            }
            KeyCode::Char('2') => {
                app.help_tab = 2;
                app.help_scroll = 0;
                true
            }
            KeyCode::Char('3') => {
                app.help_tab = 3;
                app.help_scroll = 0;
                true
            }
            KeyCode::Char('4') => {
                app.help_tab = 4;
                app.help_scroll = 0;
                true
            }
            KeyCode::Tab | KeyCode::Right => {
                app.help_tab = if app.help_tab >= 4 {
                    1
                } else {
                    app.help_tab + 1
                };
                app.help_scroll = 0;
                true
            }
            KeyCode::BackTab | KeyCode::Left => {
                app.help_tab = if app.help_tab <= 1 {
                    4
                } else {
                    app.help_tab - 1
                };
                app.help_scroll = 0;
                true
            }
            KeyCode::Down | KeyCode::Char('j') => {
                app.help_scroll = app
                    .help_scroll
                    .saturating_add(1)
                    .min(help_lines(app).len().saturating_sub(3));
                true
            }
            KeyCode::Up | KeyCode::Char('k') => {
                app.help_scroll = app.help_scroll.saturating_sub(1);
                true
            }
            KeyCode::Home => {
                app.help_scroll = 0;
                true
            }
            KeyCode::End => {
                app.help_scroll = help_lines(app).len().saturating_sub(3);
                true
            }
            _ => false,
        },
        ModalKind::PmcContention => handle_eviction_key(app, key.code, cmds),
        ModalKind::IfeoConfirm | ModalKind::Affinity => match key.code {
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

fn apply_pack_selection(
    app: &mut App,
    packs: &[MetricPack],
    preset_selected: bool,
    cmds: &mut Vec<WorkerCommand>,
) {
    match pack_core_pmcs_for_family(packs, app.cpu_family) {
        Ok(plan) => {
            let label = format_plan_top_bar_label(Some(&plan), app.no_pmu);
            app.enabled_packs = plan.selected_packs.clone();
            if preset_selected
                || (!app.no_pmu && !sampling_interval_available(app.interval_ms, plan.mux_groups))
            {
                app.interval_ms = recommended_sampling_interval_ms(plan.mux_groups);
            }
            app.pack_plan = (!app.no_pmu).then_some(plan);
            app.status_message = Some(if app.no_pmu {
                "Pack selection saved; enable PMU with n.".into()
            } else {
                format!(
                    "Applied: {label} - {}",
                    super::app::interval_label(app.interval_ms)
                )
            });
            cmds.push(WorkerCommand::ApplyPacks {
                packs: app.enabled_packs.clone(),
                no_pmu: app.no_pmu,
                interval_ms: app.interval_ms,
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
        KeyCode::Char(ch @ '1'..='9') => {
            let idx = (ch as usize) - ('1' as usize);
            if let Some(&preset) = PresetId::ALL.get(idx) {
                apply_pack_selection(app, preset.packs(), true, cmds);
            } else {
                return false;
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
                apply_pack_selection(app, &selected, false, cmds);
            } else if let Some(&preset) =
                PresetId::ALL.get(app.selected_row.saturating_sub(MetricPack::ALL.len()))
            {
                apply_pack_selection(app, preset.packs(), true, cmds);
            }
        }
        _ => return false,
    }
    true
}

fn pack_picker_lines(app: &App, height: u16) -> Vec<Line<'static>> {
    let plan = pack_core_pmcs_for_family(&app.enabled_packs, app.cpu_family).ok();
    let summary_line = match &plan {
        Some(plan) => {
            let mux_style = Theme::mux_style(plan.mux_groups, app.no_pmu);
            let mut spans = vec![
                Span::styled(
                    format!(
                        " {} │ {} Core PMC slots │ bins: {} │ {:.0}% duty",
                        if app.no_pmu { "No-PMU (saved)" } else { "PMU" },
                        plan.core_slots,
                        plan.bins
                            .iter()
                            .map(|bin| format!("{}/{}", bin.used, bin.capacity))
                            .collect::<Vec<_>>()
                            .join(" "),
                        plan.duty_cycle_pct,
                    ),
                    mux_style,
                ),
                Span::styled("  ", Theme::bg()),
            ];
            // Visual 6-slot budget block meter per bin matching prototype/js/render-pack-picker.js.
            for (idx, bin) in plan.bins.iter().enumerate() {
                if idx > 0 {
                    spans.push(Span::styled(" ", Theme::bg()));
                }
                let auto_pad_slots = if plan.auto_padded_retiring
                    && bin.packs.contains(&MetricPack::ExactRetiring)
                    && !app.enabled_packs.contains(&MetricPack::ExactRetiring)
                {
                    MetricPack::ExactRetiring.slots().min(bin.used)
                } else {
                    0
                };
                let user_slots = usize::from(bin.used.saturating_sub(auto_pad_slots));
                let auto_pad_slots = usize::from(auto_pad_slots);
                let free_slots = usize::from(bin.capacity.saturating_sub(bin.used));
                spans.push(Span::styled("[", Theme::dim()));
                if user_slots > 0 {
                    spans.push(Span::styled("█".repeat(user_slots), mux_style));
                }
                if auto_pad_slots > 0 {
                    spans.push(Span::styled("▓".repeat(auto_pad_slots), Theme::cyan()));
                }
                if free_slots > 0 {
                    spans.push(Span::styled("░".repeat(free_slots), Theme::muted()));
                }
                spans.push(Span::styled("]", Theme::dim()));
            }
            if plan.auto_padded_retiring {
                spans.push(Span::styled(" | + auto retiring", Theme::cyan()));
            }
            Line::from(spans)
        }
        None => Line::styled(
            " No Core PMC selection; select a pack before enabling PMU.",
            Theme::yellow(),
        ),
    };
    let mut rows = vec![
        Line::from(Span::styled(
            " ↑↓ Select │ Space/Enter Toggle │ 1-8 Presets │ n No-PMU │ Esc Close",
            Theme::dim(),
        )),
        summary_line,
        Line::from(vec![
            Span::styled(" Free (0-Mux): ", Theme::green()),
            Span::styled(
                "IPC, CPI, GHz, C0%, Unified L3 Hit%, Live L3 Latency",
                Theme::dim(),
            ),
        ]),
        Line::from(Span::styled(
            app.status_message
                .clone()
                .unwrap_or_else(|| " [x] selected │ [+] auto-padded │ Presets below packs".into()),
            Theme::dim(),
        )),
    ];
    let capacity = usize::from(height.saturating_sub(2)).saturating_sub(rows.len());
    let selected = app.selected_row.min(PACK_PICKER_ROWS - 1);
    let start = selected.saturating_add(1).saturating_sub(capacity);
    for idx in start..PACK_PICKER_ROWS.min(start.saturating_add(capacity)) {
        let is_sel = idx == selected;
        if let Some(&pack) = MetricPack::ALL.get(idx) {
            let (mark, mark_style) = if app.enabled_packs.contains(&pack) {
                ("[x]", Theme::green())
            } else if plan.as_ref().is_some_and(|p| p.has(pack)) {
                ("[+]", Theme::cyan())
            } else {
                ("[ ]", Theme::muted())
            };
            let bin_tag = plan
                .as_ref()
                .and_then(|p| {
                    p.bins
                        .iter()
                        .position(|b| b.packs.contains(&pack))
                        .map(|g| format!("G{}", g + 1))
                })
                .unwrap_or_else(|| "--".into());
            if is_sel {
                rows.push(Line::from(Span::styled(
                    format!(
                        " {mark} {:<34} {} slot(s)  {:<3}",
                        pack.display_name_for_family(app.cpu_family),
                        pack.slots_for_family(app.cpu_family),
                        bin_tag
                    ),
                    Theme::selected(),
                )));
            } else {
                rows.push(Line::from(vec![
                    Span::styled(format!(" {mark} "), mark_style),
                    Span::styled(
                        format!("{:<34} ", pack.display_name_for_family(app.cpu_family)),
                        if mark == "[ ]" {
                            Theme::dim()
                        } else {
                            Theme::fg_style()
                        },
                    ),
                    Span::styled(
                        format!("{} slot(s)  ", pack.slots_for_family(app.cpu_family)),
                        Theme::dim(),
                    ),
                    Span::styled(
                        format!("{bin_tag:<3}"),
                        if bin_tag == "--" {
                            Theme::muted()
                        } else {
                            Theme::cyan()
                        },
                    ),
                ]));
            }
        } else {
            let preset_idx = idx - MetricPack::ALL.len();
            let preset = PresetId::ALL[preset_idx];
            let preset_plan = pack_core_pmcs_for_family(preset.packs(), app.cpu_family)
                .expect("canonical preset contains a nonempty selection");
            let active = plan
                .as_ref()
                .is_some_and(|p| p.selected_packs == preset_plan.selected_packs);
            let mark = if active { "[x]" } else { "[ ]" };
            let text = format!(
                " {mark} [{}] Preset: {:<22} {} slots / {} bins ({:.0}%) | {}ms default",
                preset_idx + 1,
                preset.display_name(),
                preset_plan.core_slots,
                preset_plan.mux_groups,
                preset_plan.duty_cycle_pct,
                recommended_sampling_interval_ms(preset_plan.mux_groups)
            );
            rows.push(Line::from(Span::styled(
                text,
                if is_sel {
                    Theme::selected()
                } else if active {
                    Theme::mux_style(preset_plan.mux_groups, false)
                } else {
                    Theme::fg_style()
                },
            )));
        }
    }
    rows
}

fn handle_interval_key(app: &mut App, key: KeyEvent, cmds: &mut Vec<WorkerCommand>) -> bool {
    let last = app.interval_choices().len().saturating_sub(1);
    match key.code {
        KeyCode::Up => app.interval_selection = app.interval_selection.saturating_sub(1),
        KeyCode::Down => app.interval_selection = (app.interval_selection + 1).min(last),
        KeyCode::Home => app.interval_selection = 0,
        KeyCode::End => app.interval_selection = last,
        KeyCode::Enter => cmds.push(app.confirm_interval_picker()),
        KeyCode::Esc => app.close_interval_picker(),
        _ => return false,
    }
    true
}

pub(super) fn interval_visible_range(app: &App, height: u16) -> (usize, usize, usize) {
    let inner = usize::from(height.saturating_sub(2));
    let headers = if inner >= 4 { 2 } else { 0 };
    let capacity = inner
        .saturating_sub(headers)
        .min(app.interval_choices().len());
    let start = app
        .interval_selection
        .saturating_sub(capacity.saturating_sub(1))
        .min(app.interval_choices().len().saturating_sub(capacity));
    (headers, start, capacity)
}

fn interval_picker_lines(app: &App, height: u16) -> Vec<Line<'static>> {
    let (headers, start, capacity) = interval_visible_range(app, height);
    let mut rows = Vec::new();
    if headers > 0 {
        rows.push(Line::from(" ↑↓ Home/End | Enter Apply | Esc Cancel"));
        rows.push(Line::from(Span::styled(
            format!(
                " Available rates ({}-{} of {}); default {}.",
                start + 1,
                start + capacity,
                app.interval_choices().len(),
                super::app::interval_label(app.recommended_interval_ms())
            ),
            Theme::dim(),
        )));
    }
    for (index, &ms) in app
        .interval_choices()
        .iter()
        .enumerate()
        .skip(start)
        .take(capacity)
    {
        let current = if ms == app.interval_ms { "[x]" } else { "[ ]" };
        let selected = index == app.interval_selection;
        rows.push(Line::from(Span::styled(
            format!(
                " {} {current} {}{}",
                if selected { ">" } else { " " },
                super::app::interval_label(ms),
                if ms == app.recommended_interval_ms() {
                    " (recommended)"
                } else {
                    ""
                }
            ),
            if selected {
                Theme::selected()
            } else {
                Theme::fg_style()
            },
        )));
    }
    rows
}

fn handle_baseline_key(app: &mut App, key: KeyEvent, cmds: &mut Vec<WorkerCommand>) -> bool {
    if let Some(path) = &mut app.baseline_path_input {
        match key.code {
            KeyCode::Esc => app.baseline_path_input = None,
            KeyCode::Backspace => {
                path.pop();
            }
            KeyCode::Enter => {
                if !path.trim().is_empty() {
                    cmds.push(WorkerCommand::LoadBaseline(path.trim().into()));
                    app.baseline_path_input = None;
                }
            }
            KeyCode::Char(ch) if !ch.is_control() && path.len() < 4096 => path.push(ch),
            _ => {}
        }
        return true;
    }
    if app.baseline_note_editing {
        match key.code {
            KeyCode::Esc | KeyCode::Enter => app.baseline_note_editing = false,
            KeyCode::Backspace => {
                app.baseline_note.pop();
            }
            KeyCode::Char(ch) if !ch.is_control() && app.baseline_note.len() < 1024 => {
                app.baseline_note.push(ch);
            }
            _ => {}
        }
        return true;
    }
    match key.code {
        KeyCode::Esc | KeyCode::Char('b') => app.open_modal = None,
        KeyCode::Char('S' | 's') => cmds.push(WorkerCommand::PinBaseline {
            note: app.baseline_note.clone(),
        }),
        KeyCode::Char('T' | 't') => cmds.push(WorkerCommand::StartTimedBaseline {
            seconds: 15,
            note: app.baseline_note.clone(),
        }),
        KeyCode::Char('3') => cmds.push(WorkerCommand::StartTimedBaseline {
            seconds: 30,
            note: app.baseline_note.clone(),
        }),
        KeyCode::Char('e') => app.baseline_note_editing = true,
        KeyCode::Char('x') => cmds.push(WorkerCommand::CancelTimedBaseline),
        KeyCode::Char('l' | 'L') => app.baseline_path_input = Some(String::new()),
        KeyCode::Char('B') => cmds.push(WorkerCommand::ClearBaseline),
        KeyCode::Char('i') => app.open_interval_picker(),
        KeyCode::Char('r') => {
            cmds.push(WorkerCommand::ResetWindow);
            app.open_modal = None;
        }
        KeyCode::Char('n') => cmds.push(app.toggle_no_pmu()),
        KeyCode::Char('c' | 'C') => {
            app.set_status("Calibrating host latencies (~1s)...");
            cmds.push(WorkerCommand::RunCalibration);
        }
        KeyCode::Char(' ') => {
            app.paused = !app.paused;
            cmds.push(WorkerCommand::SetPaused(app.paused));
        }
        _ => return false,
    }
    true
}

fn baseline_lines(app: &App) -> Vec<Line<'static>> {
    let lat = &app.config.latencies;
    let cal_line = if app.config.calibrated {
        Line::from(vec![
            Span::styled(" Host latencies: ", Theme::dim()),
            Span::styled("CALIBRATED", Theme::green()),
            Span::styled(
                format!(
                    " (L2 {:.1} / L3 {:.1} / DRAM {:.0} / Br {:.1} cyc)",
                    lat.l2_hit, lat.l3_hit, lat.dram_fallback, lat.branch_mispredict
                ),
                Theme::fg_style(),
            ),
        ])
    } else {
        Line::from(vec![
            Span::styled(" Host latencies: ", Theme::dim()),
            Span::styled("uncalibrated defaults", Theme::yellow()),
            Span::styled(" — press [C] to calibrate (~1s)", Theme::dim()),
        ])
    };
    let mut rows = vec![
        Line::from(format!(
            " [i] Select requested {} | [r] Reset | [n] No-PMU | [C] Calibrate | Space {}",
            super::app::interval_label(app.interval_ms),
            if app.paused { "Resume" } else { "Pause" }
        )),
        Line::from(Span::styled(
            " 1-8 Hz requested; screen refresh ~20 Hz; hardware may reject fast rates.",
            Theme::dim(),
        )),
        Line::from(format!(
            " PMU interval: {}",
            if app.no_pmu {
                "disabled (Win32 only)".into()
            } else if let Some(reason) = &app.snapshot.pmu_unavailable_reason {
                reason.clone()
            } else if app.snapshot.l3_interval_sec > 0.0 {
                super::app::interval_label((app.snapshot.l3_interval_sec * 1000.0).round() as u64)
            } else {
                "awaiting valid measurement".into()
            }
        )),
        Line::from(Span::styled(
            " [S] Pin & save | [T] 15s | [3] 30s | [x] Cancel capture",
            Theme::dim(),
        )),
        Line::from(" [L] Load JSON | [B] Clear | [e] Note | Esc Close"),
        cal_line,
        Line::from(format!(
            " Live PMU: {:.1}s / {} samples | {}",
            app.snapshot.pmu_elapsed_sec,
            app.snapshot.pmu_sample_count,
            if app.snapshot.baseline_pin_ready && !app.no_pmu {
                "ready to pin"
            } else {
                "pin unavailable until measured"
            }
        )),
    ];
    if let Some(remaining) = app.timed_capture_remaining_sec {
        rows.push(Line::from(format!(
            " Capture: {remaining}s of PMU measurement remaining"
        )));
    }
    if let Some(path) = &app.baseline_path_input {
        rows.insert(
            0,
            Line::from(" Load baseline JSON: Enter load / Esc cancel"),
        );
        rows.insert(1, Line::from(format!(" > {path}")));
    }
    if app.baseline_note_editing {
        rows.insert(0, Line::from(" Edit capture note: Enter / Esc finish"));
        rows.insert(1, Line::from(format!(" > {}", app.baseline_note)));
    } else if !app.baseline_note.is_empty() {
        rows.push(Line::from(format!(
            " Next capture note: {}",
            app.baseline_note
        )));
    }
    let Some(base) = &app.active_baseline else {
        rows.push(Line::from(" Active baseline: none"));
        if let Some(notice) = &app.status_message {
            rows.push(Line::from(format!(" Status: {notice}")));
        }
        return rows;
    };
    rows.push(Line::from(format!(" Active baseline: {}", base.name)));
    rows.push(Line::from(format!(
        " {:.1}s | {} samples | {}",
        base.elapsed_sec,
        base.sample_count,
        if base.is_measured() {
            "measured"
        } else {
            "no valid PMU measurement"
        }
    )));
    let baseline_plan = [app.cpu_family, None, Some(AMD_FAMILY_ZEN2)]
        .into_iter()
        .find_map(|fam| {
            pack_core_pmcs_for_family(&base.enabled_packs, fam)
                .ok()
                .filter(|plan| {
                    !base.enabled_packs.is_empty()
                        && (base.mux_groups == 0 || base.mux_groups == plan.mux_groups)
                        && (base.core_pmc_slots == 0 || base.core_pmc_slots == plan.core_slots)
                })
        });
    match (
        baseline_plan.as_ref(),
        app.pack_plan.as_ref().filter(|_| !app.no_pmu),
    ) {
        (Some(old), Some(current)) => {
            rows.push(Line::from(format!(
                " Baseline: {} slots / {} groups | Current: {} slots / {} groups",
                old.core_slots, old.mux_groups, current.core_slots, current.mux_groups
            )));
            if old.mux_groups != current.mux_groups {
                rows.push(Line::from(Span::styled(
                    " MUX DIFF: baseline and current multiplexing differ.",
                    Theme::yellow(),
                )));
            }
        }
        _ => rows.push(Line::from(Span::styled(
            " Mux comparison unavailable: baseline or live PMU plan missing.",
            Theme::dim(),
        ))),
    }
    if let Some(diff) = app
        .snapshot
        .baseline_diff
        .as_ref()
        .filter(|d| d.baseline_name == base.name)
    {
        rows.push(Line::from(format!(
            " {} comparable metrics | {} skipped",
            diff.deltas.len(),
            diff.skipped_metrics.len()
        )));
    } else {
        rows.push(Line::from(Span::styled(
            " Live measured comparison unavailable.",
            Theme::dim(),
        )));
    }
    if !base.note.is_empty() {
        rows.push(Line::from(format!(" Baseline note: {}", base.note)));
    }
    if let Some(notice) = &app.status_message {
        rows.push(Line::from(format!(" Status: {notice}")));
    }
    rows
}

pub fn handle_mouse(
    app: &mut App,
    col: u16,
    row: u16,
    double_click: bool,
    area: Rect,
    cmds: &mut Vec<WorkerCommand>,
) -> bool {
    let Some(modal) = app.open_modal else {
        return false;
    };
    let popup = if matches!(
        modal,
        ModalKind::Help
            | ModalKind::PmcContention
            | ModalKind::Baseline
            | ModalKind::PackPicker
            | ModalKind::IntervalPicker
    ) {
        centered_rect(90, 90, area)
    } else {
        centered_rect(72, 65, area)
    };
    let inside = col >= popup.x
        && col < popup.x.saturating_add(popup.width)
        && row >= popup.y
        && row < popup.y.saturating_add(popup.height);
    if !inside {
        if matches!(
            modal,
            ModalKind::ProcessPicker
                | ModalKind::PackPicker
                | ModalKind::Baseline
                | ModalKind::Help
        ) {
            if modal == ModalKind::ProcessPicker {
                close_process_picker(app);
            } else {
                app.open_modal = None;
            }
            return true;
        }
        if modal == ModalKind::IntervalPicker {
            app.close_interval_picker();
            return true;
        }
        return false;
    }

    let inner_y = row.saturating_sub(popup.y.saturating_add(1));
    let inner_x = col.saturating_sub(popup.x.saturating_add(1));

    match modal {
        ModalKind::ProcessPicker => {
            let entries = filtered_processes(app);
            let inner_height = usize::from(popup.height.saturating_sub(2));
            let header_lines = if inner_height >= 5 {
                3 + usize::from(app.status_message.is_some())
            } else {
                1
            };
            if usize::from(inner_y) == 0 {
                // Click on Sort header toggles sort order and jumps to highest entry.
                app.process_sort = match app.process_sort {
                    ProcessSort::Cpu => ProcessSort::WorkingSet,
                    ProcessSort::WorkingSet => ProcessSort::Name,
                    ProcessSort::Name => ProcessSort::Cpu,
                };
                select_first_process(app);
                return true;
            }
            if usize::from(inner_y) >= header_lines && !entries.is_empty() {
                let capacity = inner_height.saturating_sub(header_lines);
                let selected = process_selection(app, &entries);
                let start = selected
                    .unwrap_or(0)
                    .saturating_sub(capacity.saturating_sub(1));
                let target_idx = start + (usize::from(inner_y) - header_lines);
                if let Some(entry) = entries.get(target_idx) {
                    app.process_selected = Some(entry.identity());
                    if double_click {
                        let _ = handle_process_picker(
                            app,
                            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                            cmds,
                        );
                    }
                    return true;
                }
            }
            false
        }
        ModalKind::PackPicker => {
            let header_lines = 4usize;
            if usize::from(inner_y) >= header_lines {
                let capacity =
                    usize::from(popup.height.saturating_sub(2)).saturating_sub(header_lines);
                let selected = app.selected_row.min(PACK_PICKER_ROWS - 1);
                let start = selected.saturating_add(1).saturating_sub(capacity);
                let target_idx = start + (usize::from(inner_y) - header_lines);
                if target_idx < PACK_PICKER_ROWS {
                    app.selected_row = target_idx;
                    let _ = handle_pack_key(
                        app,
                        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                        cmds,
                    );
                    return true;
                }
            }
            false
        }
        ModalKind::IntervalPicker => {
            let (headers, start, capacity) = interval_visible_range(app, popup.height);
            if row > popup.y
                && row < popup.bottom().saturating_sub(1)
                && col > popup.x
                && col < popup.right().saturating_sub(1)
            {
                if let Some(offset) = usize::from(inner_y)
                    .checked_sub(headers)
                    .filter(|&offset| offset < capacity)
                {
                    app.interval_selection = start + offset;
                    return true;
                }
            }
            false
        }
        ModalKind::Help => {
            if inner_y <= 1 {
                let quarter = popup.width.saturating_sub(2) / 4;
                if let Some(q) = inner_x.checked_div(quarter) {
                    app.help_tab = (q.min(3) + 1) as u8;
                    app.help_scroll = 0;
                    return true;
                }
            }
            false
        }
        _ => false,
    }
}

pub(super) fn dialog_content(
    app: &App,
    modal: ModalKind,
    popup: Rect,
) -> (&'static str, Vec<Line<'static>>) {
    match modal {
        ModalKind::ProcessPicker => (
            " Attach Process (Toolhelp32) ",
            render_process_picker(app, popup),
        ),
        ModalKind::PackPicker => (" Metric Pack Picker ", pack_picker_lines(app, popup.height)),
        ModalKind::Baseline => (" Baseline & Sampler Controls ", baseline_lines(app)),
        ModalKind::IntervalPicker => (
            " Sampling Interval ",
            interval_picker_lines(app, popup.height),
        ),
        ModalKind::Help => (" zen2top Help & Reference ", help_view(app)),
        ModalKind::PmcContention => (
            " PMC Contention Warning [Default: Cancel] ",
            eviction_page(app, popup).0,
        ),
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
    }
}

pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    let Some(modal) = app.open_modal else {
        return;
    };
    if area.width < 20 || area.height < 6 {
        return;
    }

    let popup = if matches!(
        modal,
        ModalKind::Help
            | ModalKind::PmcContention
            | ModalKind::Baseline
            | ModalKind::PackPicker
            | ModalKind::IntervalPicker
    ) {
        centered_rect(90, 90, area)
    } else {
        centered_rect(72, 65, area)
    };
    frame.render_widget(Clear, popup);

    let (title, lines) = dialog_content(app, modal, popup);

    let block = Block::default()
        .title(Span::styled(title, Theme::bright()))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Theme::BORDER))
        .style(Theme::elev());

    let paragraph = Paragraph::new(lines).block(block);
    if matches!(modal, ModalKind::Help | ModalKind::Baseline) {
        frame.render_widget(paragraph.wrap(Wrap { trim: false }), popup);
    } else {
        frame.render_widget(paragraph, popup);
    }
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
            interval_ms: 1000,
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
                no_pmu: true,
                interval_ms: 1000,
            }]
        );
        assert!(app.no_pmu);
        assert!(screen(&app).contains("No-PMU (saved)"));
        assert_eq!(
            key(&mut app, KeyCode::Char('n')),
            vec![WorkerCommand::ApplyPacks {
                packs: vec![MetricPack::DcDemand],
                no_pmu: false,
                interval_ms: 1000,
            }]
        );
        assert!(!app.no_pmu);
    }

    #[test]
    fn selects_preset_and_keeps_coupled_bins_within_six_slots() {
        let mut app = app(vec![MetricPack::DcDemand]);
        app.set_cpu_family(Some(0x17));
        app.selected_row = MetricPack::ALL.len() + 1;
        assert!(screen(&app).contains("Kitchen Sink"));
        assert_eq!(
            key(&mut app, KeyCode::Enter),
            vec![WorkerCommand::ApplyPacks {
                packs: PresetId::KitchenSink.packs().to_vec(),
                no_pmu: false,
                interval_ms: recommended_sampling_interval_ms(6),
            }]
        );
        let plan = app.pack_plan.as_ref().unwrap();
        assert_eq!(plan.core_slots, 35);
        assert_eq!(plan.mux_groups, 6);
        assert!(plan.bins.iter().all(|bin| bin.used <= 6));
        assert!(screen(&app).contains("35 Core PMC slots"));
        // RTSS keeps its existing stall stack and includes the new pipeline metrics.
        app.selected_row = MetricPack::ALL.len();
        assert!(screen(&app).contains("RTSS Overlay"));
        assert_eq!(
            key(&mut app, KeyCode::Enter),
            vec![WorkerCommand::ApplyPacks {
                packs: PresetId::Rtss.packs().to_vec(),
                no_pmu: false,
                interval_ms: recommended_sampling_interval_ms(6),
            }]
        );
        let plan_rtss = app.pack_plan.as_ref().unwrap();
        assert_eq!(plan_rtss.core_slots, 32);
        assert_eq!(plan_rtss.mux_groups, 6);
        key(&mut app, KeyCode::End);
        assert!(screen(&app).contains("Backend 6Q"));
        assert_eq!(
            key(&mut app, KeyCode::Char('7')),
            vec![WorkerCommand::ApplyPacks {
                packs: PresetId::Pipeline.packs().to_vec(),
                no_pmu: false,
                interval_ms: recommended_sampling_interval_ms(1),
            }]
        );
        assert_eq!(
            key(&mut app, KeyCode::Char('8')),
            vec![WorkerCommand::ApplyPacks {
                packs: PresetId::Backend6q.packs().to_vec(),
                no_pmu: false,
                interval_ms: recommended_sampling_interval_ms(1),
            }]
        );
        key(&mut app, KeyCode::Home);
        assert!(screen(&app).contains("D-Cache L3/DRAM Demand"));
    }

    #[test]
    fn pack_changes_preserve_explicit_no_pmu_and_show_auto_padding() {
        let mut app = app(vec![
            MetricPack::ItlbFull,
            MetricPack::DcDemand,
            MetricPack::Branches,
        ]);
        app.set_cpu_family(Some(0x17));
        assert!(app.pack_plan.as_ref().unwrap().auto_padded_retiring);
        assert!(screen(&app).contains("+ auto retiring"));
        key(&mut app, KeyCode::Char('n'));
        app.selected_row = MetricPack::ALL.len() + 1;
        assert_eq!(
            key(&mut app, KeyCode::Enter),
            vec![WorkerCommand::ApplyPacks {
                packs: PresetId::KitchenSink.packs().to_vec(),
                no_pmu: true,
                interval_ms: recommended_sampling_interval_ms(6),
            }]
        );
        assert!(app.no_pmu && app.pack_plan.is_none());
        assert!(screen(&app).contains("No-PMU (saved)"));
        key(&mut app, KeyCode::Char('n'));
        assert_eq!(app.pack_plan.as_ref().unwrap().mux_groups, 6);
    }

    #[test]
    fn baseline_reports_real_mux_plan_and_routes_actions() {
        use zen2top_platform::core::baseline::BaselineSnapshot;
        let mut app = app(PresetId::KitchenSink.packs().to_vec());
        app.open_modal = Some(ModalKind::Baseline);
        assert!(screen(&app).contains("Active baseline: none"));
        app.active_baseline = Some(BaselineSnapshot {
            name: "reference".into(),
            enabled_packs: PresetId::TlbOnly.packs().to_vec(),
            core_pmc_slots: 6,
            mux_groups: 1,
            ..BaselineSnapshot::default()
        });
        let diff = screen(&app);
        assert!(diff.contains("MUX DIFF"));
        assert!(diff.contains("no valid PMU measurement"));
        assert!(diff.contains("pin unavailable until measured"));
        assert_eq!(
            key(&mut app, KeyCode::Char('S')),
            vec![WorkerCommand::PinBaseline {
                note: String::new()
            }]
        );
        assert_eq!(
            key(&mut app, KeyCode::Char('T')),
            vec![WorkerCommand::StartTimedBaseline {
                seconds: 15,
                note: String::new()
            }]
        );
        assert_eq!(
            key(&mut app, KeyCode::Char('3')),
            vec![WorkerCommand::StartTimedBaseline {
                seconds: 30,
                note: String::new()
            }]
        );
        assert_eq!(
            key(&mut app, KeyCode::Char('x')),
            vec![WorkerCommand::CancelTimedBaseline]
        );
        assert!(key(&mut app, KeyCode::Char('L')).is_empty());
        for ch in "base.json".chars() {
            assert!(key(&mut app, KeyCode::Char(ch)).is_empty());
        }
        assert!(screen(&app).contains("base.json"));
        assert_eq!(
            key(&mut app, KeyCode::Enter),
            vec![WorkerCommand::LoadBaseline("base.json".into())]
        );
        assert_eq!(
            key(&mut app, KeyCode::Char('B')),
            vec![WorkerCommand::ClearBaseline]
        );
        app.active_baseline.as_mut().unwrap().enabled_packs =
            PresetId::KitchenSink.packs().to_vec();
        let ks_plan = app.pack_plan.as_ref().unwrap();
        app.active_baseline.as_mut().unwrap().core_pmc_slots = ks_plan.core_slots;
        app.active_baseline.as_mut().unwrap().mux_groups = ks_plan.mux_groups;
        assert!(!screen(&app).contains("MUX DIFF"));
        assert_eq!(key(&mut app, KeyCode::Char('n')).len(), 1);
        assert!(screen(&app).contains("Mux comparison unavailable"));
    }

    #[test]
    fn baseline_renders_measured_window_note_and_capture_progress() {
        use crate::ui::app::WorkerEvent;
        use zen2top_platform::core::baseline::{BaselineSnapshot, RawCumulativeCounters};
        let mut app = app(PresetId::Balanced.packs().to_vec());
        app.open_modal = Some(ModalKind::Baseline);
        let plan = app.pack_plan.as_ref().unwrap();
        let base = BaselineSnapshot {
            name: "fixture.json".into(),
            elapsed_sec: 15.0,
            sample_count: 3,
            enabled_packs: plan.effective_packs.clone(),
            core_pmc_slots: plan.core_slots,
            mux_groups: plan.mux_groups,
            note: "before".into(),
            counters: RawCumulativeCounters {
                inst: 1200,
                aperf: 2000,
                present: [
                    zen2top_platform::core::csv_parser::CounterId::Inst,
                    zen2top_platform::core::csv_parser::CounterId::Aperf,
                ]
                .into_iter()
                .collect(),
                cpu_ids: [0].into_iter().collect(),
                ..RawCumulativeCounters::default()
            },
            ..BaselineSnapshot::default()
        };
        assert!(base.is_measured());
        app.apply_worker_event(WorkerEvent::BaselineChanged(Some(Box::new(base))));
        app.snapshot.baseline_pin_ready = true;
        app.snapshot.pmu_sample_count = 8;
        app.snapshot.pmu_elapsed_sec = 20.0;
        app.apply_worker_event(WorkerEvent::BaselineCaptureProgress(Some(10)));
        app.status_message = Some("Capturing measured intervals.".into());
        let rendered = screen(&app);
        assert!(rendered.contains("Active baseline: fixture.json"));
        assert!(rendered.contains("15.0s | 3 samples | measured"));
        assert!(rendered.contains("20.0s / 8 samples | ready to pin"));
        assert!(rendered.contains("Capture: 10s of PMU measurement remaining"));
        assert!(rendered.contains("Baseline note: before"));
        assert!(rendered.contains("Capturing measured intervals."));
        assert!(key(&mut app, KeyCode::Char('e')).is_empty());
        for ch in "after".chars() {
            assert!(key(&mut app, KeyCode::Char(ch)).is_empty());
        }
        assert!(screen(&app).contains("Edit capture note"));
        assert!(key(&mut app, KeyCode::Enter).is_empty());
        assert_eq!(
            key(&mut app, KeyCode::Char('S')),
            vec![WorkerCommand::PinBaseline {
                note: "after".into()
            }]
        );
        assert_eq!(
            key(&mut app, KeyCode::Char(' ')),
            vec![WorkerCommand::SetPaused(true)]
        );
        assert!(screen(&app).contains("Space Resume"));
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
            enabled_packs: PresetId::Rtss.packs().to_vec(),
            no_pmu: false,
            interval_ms: 1000,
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
            creation_time_100ns: Some(u64::from(pid) + 1000),
            cpu_basis_points: Some(pid),
            working_set_bytes: Some(u64::from(1000 - pid) * 1048576),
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
            .position(|line| line.contains("17") && line.contains("game.exe"))
            .unwrap();
        let row_88 = lines
            .iter()
            .position(|line| line.contains("88") && line.contains("game.exe"))
            .unwrap();
        assert!(row_17 < row_88);
        assert!(
            lines[row_17].contains('>'),
            "sorting jumps selection to highest row by new sort criteria"
        );
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            vec![WorkerCommand::AttachPid {
                pid: 17,
                name: "game.exe".into(),
                creation_time_100ns: 1017,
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
            .any(|line| line.contains(">      1") && line.contains("proc-01.exe")));
        assert!(!lines.iter().any(|line| line.contains("proc-24.exe")));
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            vec![WorkerCommand::AttachPid {
                pid: 1,
                name: "proc-01.exe".into(),
                creation_time_100ns: 1001,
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
                name: "disk.exe".into(),
                creation_time_100ns: 1009
            }]
        );
    }

    #[test]
    fn refresh_preserves_selected_instance_and_refuses_recycled_pid() {
        let mut app = picker(vec![
            entry(15, "first.exe", None),
            entry(20, "second.exe", None),
        ]);
        assert_eq!(app.process_selected, Some((20, Some(1020))));
        press(&mut app, KeyCode::Char('s'));
        assert_eq!(app.process_sort, ProcessSort::WorkingSet);
        // PID 15 has the higher working set in `entry()`, so sorting jumps to PID 15.
        assert_eq!(app.process_selected, Some((15, Some(1015))));
        press(&mut app, KeyCode::Char('s'));
        assert_eq!(app.process_sort, ProcessSort::Name);
        // Sorting by Name jumps selection to the top item alphabetically ("first.exe").
        assert_eq!(app.process_selected, Some((15, Some(1015))));
        // Move down to "second.exe" (PID 20) to verify PID reuse detection on refresh.
        press(&mut app, KeyCode::Down);
        assert_eq!(app.process_selected, Some((20, Some(1020))));
        let mut reused = entry(20, "second.exe", None);
        reused.creation_time_100ns = Some(99999);
        app.apply_worker_event(WorkerEvent::Processes(vec![
            reused,
            entry(15, "first.exe", None),
        ]));
        assert_eq!(app.process_selected, None);
        assert!(press(&mut app, KeyCode::Enter).is_empty());
        press(&mut app, KeyCode::End);
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            vec![WorkerCommand::AttachPid {
                pid: 20,
                name: "second.exe".into(),
                creation_time_100ns: 99999,
            }]
        );
    }

    #[test]
    fn detach_key_detaches_while_esc_closes_without_detaching() {
        // 'd' explicitly detaches to SYSTEM-WIDE.
        let mut app = picker(vec![entry(2, "game.exe", None)]);
        app.target = TargetState::Attached {
            pid: 2,
            name: "game.exe".into(),
        };
        app.affinity_mask = Some(3);
        press(&mut app, KeyCode::Char('/'));
        press(&mut app, KeyCode::Char('g'));
        press(&mut app, KeyCode::Char('/'));
        assert_eq!(
            press(&mut app, KeyCode::Char('d')),
            vec![WorkerCommand::DetachTarget]
        );
        assert_eq!(app.target, TargetState::SystemWide);
        assert!(app.affinity_mask.is_none());
        assert!(app.filter_text.is_empty());
        assert!(app.open_modal.is_none());

        // Esc closes the picker without detaching the active target.
        let mut app = picker(vec![entry(2, "game.exe", None)]);
        app.target = TargetState::Attached {
            pid: 2,
            name: "game.exe".into(),
        };
        app.affinity_mask = Some(3);
        press(&mut app, KeyCode::Char('/'));
        press(&mut app, KeyCode::Char('g'));
        assert!(press(&mut app, KeyCode::Esc).is_empty());
        assert!(!app.process_filter_active);
        assert_eq!(app.open_modal, Some(ModalKind::ProcessPicker));
        assert!(press(&mut app, KeyCode::Esc).is_empty());
        assert_eq!(
            app.target,
            TargetState::Attached {
                pid: 2,
                name: "game.exe".into(),
            }
        );
        assert_eq!(app.affinity_mask, Some(3));
        assert!(app.filter_text.is_empty());
        assert!(app.open_modal.is_none());
    }
}

fn help_view(app: &App) -> Vec<Line<'static>> {
    let mut lines = help_lines(app);
    let offset = app.help_scroll.min(lines.len().saturating_sub(3));
    lines.drain(2..2 + offset);
    lines
}

fn help_lines(app: &App) -> Vec<Line<'static>> {
    let tab = app.help_tab;
    let heading = match tab {
        2 => " [2] Zen 2 PMC Hex Codes",
        3 => " [3] Glossary & measurement rules",
        4 => " [4] Active configuration & thresholds",
        _ => " [1] Keybindings",
    };
    let mut rows = vec![
        Line::from(Span::styled(heading, Theme::bright())),
        Line::from(Span::styled(
            " 1 Keys / 2 Hex / 3 Glossary / 4 Config | Tab Next | ↑↓ Scroll | Esc",
            Theme::dim(),
        )),
    ];
    let entries: &[&str] = match tab {
        2 => &[" Fixed MSRs: aperf, mperf, irperf (0 core slots) | CCX L3: separate domain"],
        3 => &[
            " IPC = retired instructions / active cycles (aperf).",
            " CPI = active cycles / retired instructions.",
            " C0% = percentage of time a core is active.",
            " MPKI = misses per 1,000 retired instructions.",
            " Ret% = retiring macro-ops relative to 6-wide capacity;",
            " '~' indicates an estimate, exact needs Retiring pack.",
            " Flush slots = (dispatch − retired ops) / (6 × cycles).",
            " Undispatched = 100% − Ret − Flush; exact op packs required.",
            " SPEC = excess dispatched ops / dispatched ops, not cycles.",
            " A9 FE and AE/AF BE are overlapping cycle rates, not a slot partition.",
            " Purple stall rail collision is graphical, not measured joint stalls.",
            " BE range: max(AE, AF) to min(100%, AE + AF); mux can skew.",
            " 6Q bars are independent resource stall rates, not occupancy.",
            " ~55% slot marker is a workload guide, not a hardware limit.",
            " CCX = core complex; SMT = simultaneous multithreading.",
            " TLB = translation lookaside buffer; HWPF = hardware prefetch.",
            " STLF = store-to-load forwarding; PMC = performance monitoring counter.",
            " Mux = rotating atomic packs across six core PMC slots.",
            " 0-Mux = one group; multiple groups reduce coverage.",
            " MUX DIFF = baseline and live mux counts differ.",
            " Exclusive CPI = exclusive MPKI / 1000 × latency cycles;",
            " modeled CPI tiers are not normalized to 100%.",
            " OoO/MLP = out-of-order work and concurrent memory requests hide stalls.",
            " Amdahl estimated gain: (actual CPI / improved CPI − 1) × 100%.",
            " Gain ranges account for visible overlap; improved CPI floor = 0.25.",
        ],
        4 => &[
            " Latencies below are assumptions in cycles, not measured counters.",
            " Practical C++/game workloads often retire ~45–60% (2.5–3.5 IPC).",
            " Dependency chains and two load / one store ports limit throughput.",
        ],
        _ => &[
            " 1-8 / Tab / Shift+Tab  Switch tabs",
            "   Overview, uPipe & 6Q, Cache, TLB, Memory, Advisor, Threads, Profiler",
            " p  Process picker: / filter, s sort, Enter attach",
            " d / Esc in process picker  Detach to system-wide",
            " m  Metric pack / preset picker: Space/Enter apply; n No-PMU",
            " M  Cycle presets (outside Profiler)",
            " b  Baseline and sampler controls",
            " i  Sampling interval picker (125-1000ms): ↑↓ Home/End, Enter apply, Esc cancel",
            " w  Cycle live sample smoothing (1/2/5/10/15/20 samples, counter-weighted)",
            " c  Toggle CCX/SMT strip (click CCX/P#/C##; [/] Core; {/} or ←/→ CPU; C CCX; 0 All)",
            " Space  Pause/resume where not used by current tab",
            " ↑/↓  Navigate rows",
            " Overview/uPipe: ↑/↓ or click select; Enter detail; Esc; 2/v uPipe; s Sources; g scale.",
            " u  Open PMC contention warning when locked",
            " TLB: Space/Enter or U propose IFEO change; Y confirms; r refresh.",
            " Threads: Enter/l lock PMU filter to thread's CPU; a affinity; R revert.",
            " Profiler: e ETW; o On/Off; v Flat/Tree; t Scope; f IBS; M Mode; l 5/10s; s Focus; r Clear; / Filter.",
            " ?  Help     Esc  Close modal     q / Ctrl+C  Quit",
        ],
    };
    rows.extend(entries.iter().map(|entry| Line::from(*entry)));
    if tab == 2 {
        for event in FREE_BASE_L3_EVENTS {
            rows.push(Line::from(format!(" {event}")));
        }
        for pack in MetricPack::ALL {
            // Give larger packs explicit continuation rows. Scroll operates
            // on logical lines, so a wrapped tail must also be reachable.
            for (index, codes) in pack.hex_codes().chunks(3).enumerate() {
                let prefix = if index == 0 {
                    format!(" {:<13} {} slot(s)  ", pack.short_name(), pack.slots())
                } else {
                    " ".repeat(26)
                };
                rows.push(Line::from(format!("{prefix}{}", codes.join(", "))));
            }
        }
    }
    if tab == 4 {
        let l = &app.config.latencies;
        let a = &app.config.advisor;
        rows.extend([
            Line::from(format!(
                " Config: {} | base {:.0} MHz | calibrated: {}",
                app.config.cpu_model, app.config.base_mhz, app.config.calibrated
            )),
            Line::from(format!(
                " L1 hit: {:.1}c | L2 hit: {:.1}c | L3 hit: {:.1}c | Cross-CCX: {:.1}c",
                l.l1_hit, l.l2_hit, l.l3_hit, l.cross_ccx
            )),
            Line::from(format!(
                " Branch mispredict: {:.1}c | iTLB walk: {:.1}c | dTLB walk: {:.1}c",
                l.branch_mispredict, l.l2_itlb_walk, l.l2_dtlb_walk
            )),
            Line::from(format!(
                " DRAM fallback: {:.1}c | lock floor: {:.1}c | STLF: {:.1}c | line split: {:.1}c",
                l.dram_fallback, l.lock_floor, l.stlf_penalty, l.line_split_penalty
            )),
            Line::from(format!(
                " Estimated retiring: {} macro-ops per instruction",
                app.config.retiring.uops_per_inst
            )),
            Line::from(format!(
                " Advisor gate: {} samples + {:.1}s | C0 >= {}% | Inst/s >= {:.0}",
                a.min_samples.max(10),
                a.min_samples.max(10) as f64 * 0.5,
                a.min_avg_c0_pct,
                a.min_inst_per_sec
            )),
            Line::from(" SMT: both siblings >= 15% C0; idle below 2% C0."),
            Line::from(" Advisor suppresses SMT contention above 85% physical-core load."),
        ]);
    }
    rows
}

fn handle_eviction_key(app: &mut App, key: KeyCode, cmds: &mut Vec<WorkerCommand>) -> bool {
    match key {
        KeyCode::Esc | KeyCode::Char('n' | 'N') => {
            app.reset_eviction_review();
            app.open_modal = None;
        }
        KeyCode::Char('r' | 'R') => {
            if app.no_pmu {
                if pack_core_pmcs(&app.enabled_packs).is_err() {
                    app.status_message = Some("Select a Core PMC pack before retrying.".into());
                    return true;
                }
                cmds.push(app.toggle_no_pmu());
            } else {
                cmds.push(WorkerCommand::RetryPmc {
                    generation: app.pmc_generation,
                });
            }
            app.eviction_pending = true;
            app.eviction_available = false;
            app.reset_eviction_review();
            app.open_modal = None;
        }
        KeyCode::Char('w' | 'W') => {
            if !app.no_pmu {
                cmds.push(app.toggle_no_pmu());
                app.eviction_pending = true;
            }
            app.eviction_available = false;
            app.reset_eviction_review();
            app.open_modal = None;
        }
        KeyCode::Down | KeyCode::PageDown => {
            if let Some(area) = app.eviction_viewport {
                let (_, count, _) = eviction_page(app, centered_rect(90, 90, area));
                let next = app.eviction_page.saturating_add(1);
                if next < count && next <= app.eviction_seen_pages {
                    app.eviction_page = next;
                    app.eviction_confirm_visible = false;
                }
            }
        }
        KeyCode::Up | KeyCode::PageUp => {
            app.eviction_page = app.eviction_page.saturating_sub(1);
            app.eviction_confirm_visible = false;
        }
        KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::BackTab => {
            if app.eviction_available && !app.no_pmu {
                if let Some(prompt) = &mut app.eviction_prompt {
                    prompt.toggle_choice();
                }
            }
            app.eviction_confirm_visible = false;
        }
        KeyCode::Char('y' | 'Y') => {
            if app.eviction_available && !app.no_pmu {
                if let Some(prompt) = &mut app.eviction_prompt {
                    prompt.set_confirm(true);
                }
            }
            app.eviction_confirm_visible = false;
        }
        KeyCode::Enter => {
            if let Some(prompt) = &app.eviction_prompt {
                if prompt.selected_confirm() && !app.eviction_confirm_visible {
                    return true;
                }
                app.status_message = match prompt.resolve_interactive() {
                    EvictionDecision::Declined => None,
                    EvictionDecision::RefusedCriticalProcess => {
                        Some("Eviction refused: critical OS process.".to_string())
                    }
                    EvictionDecision::RefusedUnsafeOccupant => {
                        Some("Eviction refused: no safely identified occupant.".to_string())
                    }
                    EvictionDecision::ConfirmedEvict
                        if app.eviction_available && !app.no_pmu && !app.eviction_pending =>
                    {
                        cmds.push(WorkerCommand::ConfirmPmcEviction {
                            generation: app.pmc_generation,
                            prompt: prompt.clone(),
                        });
                        app.eviction_pending = true;
                        app.eviction_available = false;
                        Some("PMC eviction requested; waiting for acquisition evidence.".into())
                    }
                    _ => Some("Eviction unavailable: no valid confirmation.".to_string()),
                };
            }
            app.reset_eviction_review();
            app.open_modal = None;
        }
        _ => return false,
    }
    true
}

/// Clear selection and review credit when the report or terminal geometry changes.
pub fn prepare_eviction_view(area: Rect, app: &mut App) {
    if app.open_modal == Some(ModalKind::PmcContention) && app.eviction_viewport != Some(area) {
        app.reset_eviction_review();
        app.eviction_viewport = Some(area);
    }
}

/// Credit only pages actually drawn successfully, in order, and a visible Yes choice.
pub fn note_eviction_rendered(area: Rect, app: &mut App) {
    if app.open_modal != Some(ModalKind::PmcContention) || app.eviction_viewport != Some(area) {
        return;
    }
    let (_, count, valid) = eviction_page(app, centered_rect(90, 90, area));
    if valid && app.eviction_page == app.eviction_seen_pages {
        app.eviction_seen_pages += 1;
    }
    app.eviction_confirm_visible = valid
        && app.eviction_seen_pages >= count
        && app.eviction_available
        && !app.no_pmu
        && !app.eviction_pending
        && app
            .eviction_prompt
            .as_ref()
            .is_some_and(|p| p.selected_confirm());
}

/// Exact occupant text must not contain terminal control characters or invisible
/// Unicode. ASCII escapes also make the wrapping/pagination width deterministic.
fn identity_text(value: &str) -> String {
    value.chars().flat_map(char::escape_default).collect()
}

fn eviction_details(app: &App) -> Vec<String> {
    let Some(prompt) = &app.eviction_prompt else {
        return vec![" No contention report. Esc to close.".into()];
    };
    let report = prompt.report();
    let mut rows = vec![
        " Impact: stopping collectors interrupts their recording.".into(),
        " Terminating a process can lose its unsaved work.".into(),
        " Methods: TerminateProcess, ControlTraceW(STOP), AMDuProfPcm -r.".into(),
        " Only eligible occupants can be evicted; protected/ambiguous holders are refused.".into(),
        " Identity text uses escapes for non-ASCII/control characters and backslashes.".into(),
        format!(" {}", identity_text(&report.summary)),
    ];
    let mut proposed = prompt.clone();
    proposed.set_confirm(true);
    if proposed.resolve_interactive() == EvictionDecision::RefusedCriticalProcess {
        rows.push(" Critical OS process present; the entire eviction is refused.".into());
    }
    let eligible = if proposed.resolve_interactive() == EvictionDecision::ConfirmedEvict {
        prompt.evictable_occupants()
    } else {
        Vec::new()
    };
    for occupant in &report.occupants {
        let label = match occupant.kind {
            PmcOccupantKind::CompetingProcess => format!(
                " Process {} (PID {})",
                identity_text(&occupant.name),
                occupant
                    .pid
                    .map_or_else(|| "unknown".to_string(), |pid| pid.to_string())
            ),
            PmcOccupantKind::EtwPmcSession => format!(
                " ETW session {}",
                occupant
                    .session_name
                    .as_deref()
                    .map_or_else(|| "(missing identity)".into(), identity_text)
            ),
            PmcOccupantKind::HardwarePmcReset => {
                format!(" Hardware PMC reset: {}", identity_text(&occupant.name))
            }
            PmcOccupantKind::UnknownProtectedHolder => {
                format!(
                    " Unknown/protected holder: {}",
                    identity_text(&occupant.name)
                )
            }
        };
        let is_eligible = eligible.contains(&occupant);
        rows.push(format!(
            "{label} [{}]",
            if is_eligible { "eligible" } else { "refused" }
        ));
        if occupant.kind != PmcOccupantKind::CompetingProcess {
            if let Some(pid) = occupant.pid {
                rows.push(format!("   PID: {pid}"));
            }
            if occupant.kind == PmcOccupantKind::EtwPmcSession {
                rows.push(format!("   Name: {}", identity_text(&occupant.name)));
            }
        }
        if let Some(path) = &occupant.path {
            rows.push(format!("   Path: {}", identity_text(path)));
        } else if occupant.kind == PmcOccupantKind::CompetingProcess {
            rows.push("   Path: unavailable".into());
        }
        if occupant.kind != PmcOccupantKind::EtwPmcSession {
            if let Some(session) = &occupant.session_name {
                rows.push(format!("   Session: {}", identity_text(session)));
            }
        }
        if let Some(reason) = &occupant.refusal_reason {
            rows.push(format!("   {}", identity_text(reason)));
        }
        if is_eligible {
            rows.push(match occupant.kind {
                PmcOccupantKind::CompetingProcess => {
                    "   Method: terminate exact process (TerminateProcess).".into()
                }
                PmcOccupantKind::EtwPmcSession => {
                    "   Method: stop exact ETW session (ControlTraceW).".into()
                }
                PmcOccupantKind::HardwarePmcReset => {
                    "   Method: force-reclaim Core+L3 PMCs (AMDuProfPcm -r).".into()
                }
                PmcOccupantKind::UnknownProtectedHolder => "   Method: none.".into(),
            });
        } else {
            rows.push("   Method: none (refused).".into());
        }
    }
    if report.occupants.is_empty() {
        rows.push(" No identified occupants; eviction refused.".into());
    }
    rows.push(format!(" {}", identity_text(&report.remediation)));
    rows
}

fn eviction_page(app: &App, popup: Rect) -> (Vec<Line<'static>>, usize, bool) {
    let width = usize::from(popup.width.saturating_sub(2));
    let height = usize::from(popup.height.saturating_sub(2));
    if width < 46 || height < 7 {
        return (
            vec![
                Line::from(" PMC locked; enlarge terminal."),
                Line::from(" R Retry | W No-PMU | Esc"),
            ],
            0,
            false,
        );
    }
    let Some(prompt) = &app.eviction_prompt else {
        return (
            vec![Line::from(" No contention report. Esc to close.")],
            0,
            false,
        );
    };
    let mut details = Vec::new();
    for line in eviction_details(app) {
        // All detail lines are ASCII; do not truncate even very long identities.
        for chunk in line.as_bytes().chunks(width) {
            details.push(Line::from(String::from_utf8_lossy(chunk).into_owned()));
        }
    }
    let capacity = height - 5;
    let count = details.len().div_ceil(capacity).max(1);
    let page = app.eviction_page.min(count - 1);
    let seen = app
        .eviction_seen_pages
        .max(if page == app.eviction_seen_pages {
            page + 1
        } else {
            0
        });
    let mut rows = vec![Line::from(Span::styled(
        " Hardware PMCs are locked.",
        Theme::red(),
    ))];
    let selected = prompt.selected_confirm();
    rows.push(Line::from(vec![
        Span::styled(
            if selected {
                "  No / Cancel  "
            } else {
                " [No / Cancel] "
            },
            if selected {
                Theme::fg_style()
            } else {
                Theme::selected()
            },
        ),
        Span::styled(
            if selected {
                " [Yes / Evict] "
            } else {
                "  Yes / Evict  "
            },
            if selected {
                Theme::selected()
            } else {
                Theme::fg_style()
            },
        ),
    ]));
    rows.push(Line::from(" Y/Tab select | Enter accept | N/Esc cancel"));
    rows.push(Line::from(" R Retry (no eviction) | W No-PMU"));
    let status = if !app.eviction_available || app.no_pmu {
        "Eviction unavailable; retry first."
    } else if seen < count {
        "Review every page before Yes."
    } else {
        "All details displayed."
    };
    // Keep the page indicator and review status visible within the narrowest accepted width.
    rows.push(Line::from(format!(" {}/{} ↑↓ | {status}", page + 1, count)));
    rows.extend(details.into_iter().skip(page * capacity).take(capacity));
    (rows, count, true)
}

#[cfg(test)]
mod help_eviction_tests {
    use super::*;
    use crate::ui::app::{AppInit, WorkerEvent};
    use crossterm::event::KeyModifiers;
    use ratatui::{backend::TestBackend, Terminal};
    use zen2top_platform::{
        core::{config::Zen2Config, packs::PresetId},
        pmu::contention::{classify_occupant, PmcContentionReport, PmcOccupant},
    };

    fn app() -> App {
        App::new(AppInit {
            config: Zen2Config::default(),
            enabled_packs: PresetId::Rtss.packs().to_vec(),
            no_pmu: false,
            interval_ms: 1000,
            target: TargetState::SystemWide,
            logical_cpus: Some(12),
            active_baseline: None,
        })
    }

    fn press(app: &mut App, code: KeyCode) {
        assert!(app
            .handle_key(KeyEvent::new(code, KeyModifiers::NONE))
            .is_empty());
    }

    fn buffer(app: &App) -> String {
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

    fn contention(app: &mut App, occupants: Vec<PmcOccupant>) {
        app.apply_worker_event(WorkerEvent::Contention {
            generation: app.pmc_generation + 1,
            report: PmcContentionReport {
                detected: true,
                occupants,
                summary: "Another collector owns the hardware PMCs".into(),
                remediation: "Close the competing collector before retrying.".into(),
            },
        });
        press(app, KeyCode::Char('u'));
    }

    fn render_eviction(app: &mut App, width: u16, height: u16) -> String {
        let area = Rect::new(0, 0, width, height);
        prepare_eviction_view(area, app);
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| render(frame, frame.area(), app))
            .unwrap();
        note_eviction_rendered(area, app);
        let buf = terminal.backend().buffer();
        (0..height)
            .map(|y| (0..width).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn process(name: &str, pid: u32) -> PmcOccupant {
        classify_occupant(
            PmcOccupantKind::CompetingProcess,
            name,
            Some(pid),
            None,
            None,
        )
    }

    #[test]
    fn help_renders_keys_all_hex_codes_and_glossary_with_navigation() {
        let mut app = app();
        press(&mut app, KeyCode::Char('?'));
        let keys = buffer(&app);
        assert!(keys.contains("Keybindings"));
        assert!(keys.contains("Process picker: / filter, s sort, Enter attach"));
        assert!(keys.contains("Ctrl+C"));
        assert!(!keys.contains("0x43"));
        press(&mut app, KeyCode::Char('2'));
        let mut hex = buffer(&app);
        assert!(hex.contains("Zen 2 PMC Hex Codes"));
        // The expanded event list exceeds a single 24-line viewport.
        // Check the actual rendered pages rather than the backing strings.
        for _ in 0..help_lines(&app).len().saturating_sub(3) {
            press(&mut app, KeyCode::Down);
            hex.push_str(&buffer(&app));
        }
        for pack in MetricPack::ALL {
            for code in pack.hex_codes() {
                assert!(hex.contains(code), "Missing {code} from help");
            }
        }
        for event in FREE_BASE_L3_EVENTS {
            assert!(hex.contains(event), "Missing {event} from help");
        }
        press(&mut app, KeyCode::Tab);
        assert_eq!(app.help_tab, 3);
        let mut glossary = buffer(&app);
        for _ in 0..help_lines(&app).len().saturating_sub(3) {
            press(&mut app, KeyCode::Down);
            glossary.push_str(&buffer(&app));
        }
        assert!(glossary.contains("Glossary"));
        assert!(glossary.contains("MPKI = misses per 1,000 retired instructions"));
        assert!(glossary.contains("modeled CPI tiers are not normalized"));
        assert!(glossary.contains("OoO/MLP"));
        assert!(glossary.contains("Amdahl estimated gain"));
        assert!(glossary.contains("Flush slots"));
        assert!(glossary.contains("not measured joint stalls"));
        assert!(!glossary.contains("0x43"));
        app.config.latencies.dram_fallback = 237.5;
        press(&mut app, KeyCode::Tab);
        assert_eq!(app.help_tab, 4);
        let config = buffer(&app);
        assert!(config.contains("DRAM fallback: 237.5"));
        assert!(config.contains("Advisor gate: 10 samples"));
        press(&mut app, KeyCode::BackTab);
        press(&mut app, KeyCode::BackTab);
        assert_eq!(app.help_tab, 2);
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.open_modal, None);
    }

    #[test]
    fn help_scroll_exposes_last_counter_on_short_terminal() {
        let mut app = app();
        press(&mut app, KeyCode::Char('?'));
        press(&mut app, KeyCode::Char('2'));
        let mut terminal = Terminal::new(TestBackend::new(80, 10)).unwrap();
        terminal
            .draw(|frame| render(frame, frame.area(), &app))
            .unwrap();
        let text = |terminal: &Terminal<TestBackend>| {
            let buf = terminal.backend().buffer();
            (0..10)
                .map(|y| (0..80).map(|x| buf[(x, y)].symbol()).collect::<String>())
                .collect::<Vec<_>>()
                .join("\n")
        };
        let last_pack = *MetricPack::ALL.last().unwrap();
        let last_codes = last_pack.hex_codes();
        let last_code = *last_codes.last().unwrap();
        assert!(!text(&terminal).contains(last_code));
        press(&mut app, KeyCode::End);
        terminal
            .draw(|frame| render(frame, frame.area(), &app))
            .unwrap();
        assert!(text(&terminal).contains(last_code));
        press(&mut app, KeyCode::Tab);
        assert_eq!(app.help_scroll, 0);
    }

    #[test]
    fn eviction_renders_exact_occupants_and_default_no_then_keeps_contention() {
        let mut app = app();
        contention(
            &mut app,
            vec![
                process("collector.exe", 4123),
                classify_occupant(
                    PmcOccupantKind::EtwPmcSession,
                    "ETW collector",
                    None,
                    None,
                    Some("SHS-session-123".into()),
                ),
            ],
        );
        let warning = render_eviction(&mut app, 120, 24);
        assert!(warning.contains("[No / Cancel]"));
        assert!(warning.contains("Process collector.exe (PID 4123) [eligible]"));
        assert!(warning.contains("ETW session SHS-session-123 [eligible]"));
        assert!(warning.contains("TerminateProcess"));
        assert!(warning.contains("ControlTraceW"));
        assert!(warning.contains("lose its unsaved work"));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.open_modal, None);
        assert!(app.contention.is_some());
        assert!(app.eviction_prompt.as_ref().unwrap().is_default_no());

        press(&mut app, KeyCode::Char('u'));
        render_eviction(&mut app, 120, 24);
        press(&mut app, KeyCode::Right);
        assert!(app.eviction_prompt.as_ref().unwrap().selected_confirm());
        assert!(render_eviction(&mut app, 120, 24).contains("[Yes / Evict]"));
        let generation = app.pmc_generation;
        let cmds = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(
            matches!(&cmds[..], [WorkerCommand::ConfirmPmcEviction { generation: g, prompt }]
            if *g == generation && prompt.selected_confirm() && Some(prompt.report()) == app.contention.as_ref())
        );
        assert_eq!(app.open_modal, None);
        assert!(app.contention.is_some());
        assert!(app.eviction_prompt.as_ref().unwrap().is_default_no());
        assert!(app.eviction_pending);
        press(&mut app, KeyCode::Char('u'));
        assert_eq!(app.open_modal, None);
        app.apply_worker_event(WorkerEvent::PmcRecovery {
            generation: generation + 1,
            acquired: false,
            message: "Recovery failed".into(),
        });
        assert!(app.contention.is_some());
        assert!(!app.eviction_pending);
        assert!(!app.eviction_available);
        app.apply_worker_event(WorkerEvent::PmcRecovery {
            generation,
            acquired: true,
            message: "Stale success".into(),
        });
        assert!(app.contention.is_some());
        app.apply_worker_event(WorkerEvent::PmcRecovery {
            generation: generation + 1,
            acquired: true,
            message: "Hardware sample acquired".into(),
        });
        assert!(app.contention.is_none());
    }

    #[test]
    fn eviction_refuses_critical_and_unknown_occupants_and_cancels_selection() {
        let mut app = app();
        contention(&mut app, vec![process("winlogon.exe", 55)]);
        assert!(
            render_eviction(&mut app, 120, 24).contains("Process winlogon.exe (PID 55) [refused]")
        );
        press(&mut app, KeyCode::Char('y'));
        render_eviction(&mut app, 120, 24);
        press(&mut app, KeyCode::Enter);
        assert!(app
            .status_message
            .as_deref()
            .unwrap()
            .contains("critical OS process"));
        assert!(app.contention.is_some());
        contention(
            &mut app,
            vec![classify_occupant(
                PmcOccupantKind::UnknownProtectedHolder,
                "unknown holder",
                None,
                None,
                None,
            )],
        );
        render_eviction(&mut app, 120, 24);
        press(&mut app, KeyCode::Char('y'));
        assert!(app.eviction_prompt.as_ref().unwrap().selected_confirm());
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.open_modal, None);
        assert!(app.eviction_prompt.as_ref().unwrap().is_default_no());
        press(&mut app, KeyCode::Char('u'));
        render_eviction(&mut app, 120, 24);
        press(&mut app, KeyCode::Char('y'));
        render_eviction(&mut app, 120, 24);
        press(&mut app, KeyCode::Enter);
        assert!(app
            .status_message
            .as_deref()
            .unwrap()
            .contains("no safely identified"));
        assert!(app.contention.is_some());
    }

    #[test]
    fn eviction_requires_rendering_all_pages_and_new_warning_after_resize_or_replacement() {
        let mut app = app();
        contention(
            &mut app,
            (1..=12)
                .map(|pid| process(&format!("collector-{pid}.exe"), pid))
                .collect(),
        );
        render_eviction(&mut app, 80, 14);
        press(&mut app, KeyCode::Char('y'));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.open_modal, Some(ModalKind::PmcContention));
        assert!(!app.eviction_confirm_visible);
        render_eviction(&mut app, 80, 14);
        let mut pages = Vec::new();
        let (_, count, _) = eviction_page(&app, centered_rect(90, 90, Rect::new(0, 0, 80, 14)));
        assert!(count > 1);
        for _ in 1..count {
            press(&mut app, KeyCode::Down);
            pages.push(render_eviction(&mut app, 80, 14));
        }
        assert!(pages.iter().any(|page| page.contains("collector-12.exe")));
        assert!(app.eviction_confirm_visible);
        render_eviction(&mut app, 70, 14);
        assert!(!app.eviction_confirm_visible);
        assert!(app.eviction_prompt.as_ref().unwrap().is_default_no());
        press(&mut app, KeyCode::Char('y'));
        contention(&mut app, vec![process("new-collector.exe", 99)]);
        assert!(app.eviction_prompt.as_ref().unwrap().is_default_no());
        assert!(!app.eviction_confirm_visible);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.open_modal, None);
        assert!(!app.eviction_pending);
    }

    #[test]
    fn eviction_retry_and_no_pmu_emit_only_safe_commands() {
        let mut app = app();
        contention(&mut app, Vec::new());
        let generation = app.pmc_generation;
        let cmds = app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));
        assert_eq!(cmds, vec![WorkerCommand::RetryPmc { generation }]);
        assert!(app.eviction_pending);
        app.apply_worker_event(WorkerEvent::PmcRetrying {
            generation: generation + 1,
        });
        assert!(app.eviction_pending);
        press(&mut app, KeyCode::Char('u'));
        assert_eq!(app.open_modal, None);
        app.apply_worker_event(WorkerEvent::PmcRecovery {
            generation: generation + 1,
            acquired: false,
            message: "Retry failed".into(),
        });
        press(&mut app, KeyCode::Char('u'));
        let cmds = app.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::NONE));
        assert!(matches!(
            &cmds[..],
            [WorkerCommand::ApplyPacks { no_pmu: true, .. }]
        ));
        assert!(app.no_pmu);
        assert!(app.contention.is_some());
    }
}
