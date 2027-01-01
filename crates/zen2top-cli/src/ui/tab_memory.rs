//! Tab 5: observed OS page sizes and read-only allocator evidence.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    layout::{Alignment, Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Cell, Paragraph, Row, Table},
    Frame,
};
use zen2top_platform::allocator::{
    tier0::{Tier0Block, Tier0Metrics, Tier0Status},
    LiveInspectionStatus,
};

use super::text_arena::{mib as format_mib, repeat, text, with_text_arena};
use bumpalo::{collections::String as BumpString, Bump};

use super::{
    app::{App, ProcessEntry, ProcessSort, TargetState, WorkerCommand},
    braille::{render_braille_plot, split_two_graphs, BraillePlot},
    chrome::{render_h_rule, Theme},
};

const MIB: u64 = 1024 * 1024;
const BLOCK_BYTES: u64 = 32 * MIB;

// Count logical rows without allocating strings for off-screen arena blocks.
pub(super) struct Rows<'a> {
    pub(super) offset: usize,
    pub(super) limit: usize,
    pub(super) total: usize,
    pub(super) visible: Vec<Line<'a>>,
}

impl<'a> Rows<'a> {
    fn new(offset: usize, limit: usize) -> Self {
        Self {
            offset,
            limit,
            total: 0,
            visible: Vec::new(),
        }
    }

    fn push(&mut self, line: impl FnOnce() -> Line<'a>) {
        if self.total >= self.offset && self.visible.len() < self.limit {
            self.visible.push(line());
        }
        self.total += 1;
    }

    fn heading(&mut self, label: &'static str) {
        self.push(|| Line::styled(label, Theme::bright()));
    }

    fn note(&mut self, label: &'static str) {
        self.push(|| Line::styled(label, Theme::dim()));
    }
}

fn fuzzy_match(text: &str, query: &str) -> bool {
    let text = text.to_lowercase();
    let mut chars = text.chars();
    query.chars().all(|needle| chars.any(|ch| ch == needle))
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

pub(super) fn verified_tier0_metrics(app: &App) -> Option<&Tier0Metrics> {
    let report = app.snapshot.allocator_report.as_ref()?;
    let live = report.live.as_ref()?;
    if !matches!(
        live.status,
        LiveInspectionStatus::Complete | LiveInspectionStatus::Partial
    ) {
        return None;
    }
    let tier0 = live.tier0.as_ref()?;
    if tier0.status != Tier0Status::Available || !tier0.verified_build {
        return None;
    }
    let metrics = tier0.metrics.as_ref()?;
    (metrics.arena_block_bytes == BLOCK_BYTES).then_some(metrics)
}

pub fn handle_key(app: &mut App, key: KeyEvent, cmds: &mut Vec<WorkerCommand>) -> bool {
    // Inline Process Picker interactions when detached and process snapshot is available.
    if !app.target.is_attached() && !app.processes.is_empty() {
        let editing = app.process_filter_active;
        match key.code {
            KeyCode::Char('/') => {
                app.process_filter_active = !editing;
                return true;
            }
            KeyCode::Esc if editing => {
                app.process_filter_active = false;
                return true;
            }
            KeyCode::Backspace if editing => {
                if app.filter_text.pop().is_some() {
                    app.selected_row = 0;
                }
                return true;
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
                return true;
            }
            KeyCode::Char('s') if !editing => {
                app.process_sort = match app.process_sort {
                    ProcessSort::Cpu => ProcessSort::WorkingSet,
                    ProcessSort::WorkingSet => ProcessSort::Name,
                    ProcessSort::Name => ProcessSort::Cpu,
                };
                app.selected_row = 0;
                return true;
            }
            KeyCode::Down | KeyCode::Char('j') if !editing => {
                let len = filtered_processes(app).len();
                if len > 0 {
                    app.selected_row = app.selected_row.saturating_add(1).min(len - 1);
                }
                return true;
            }
            KeyCode::Up | KeyCode::Char('k') if !editing => {
                app.selected_row = app.selected_row.saturating_sub(1);
                return true;
            }
            KeyCode::Enter => {
                let rows = filtered_processes(app);
                if let Some(entry) = rows.get(app.selected_row.min(rows.len().saturating_sub(1))) {
                    if let Some(creation_time_100ns) = entry.creation_time_100ns {
                        cmds.push(WorkerCommand::AttachPid {
                            pid: entry.pid,
                            name: entry.name.clone(),
                            creation_time_100ns,
                        });
                        app.filter_text.clear();
                        app.process_filter_active = false;
                        app.selected_row = 0;
                    } else {
                        app.status_message = Some(
                            "Cannot attach: process identity is unavailable or access denied."
                                .into(),
                        );
                    }
                }
                return true;
            }
            _ => {}
        }
    }

    if key.code == KeyCode::Char('v') {
        app.mem_show_va_map = !app.mem_show_va_map;
        app.selected_row = 0;
        app.set_status(if app.mem_show_va_map {
            "Memory view: Layer 1 OS VA Map (press v for Mimalloc)"
        } else if verified_tier0_metrics(app).is_some() {
            "Memory view: Mimalloc v2 Huge Arenas (press v for VA Map)"
        } else {
            "No Mimalloc v2 arenas observed yet (showing Layer 1 VA Map)"
        });
        return true;
    }
    let delta = match key.code {
        KeyCode::Down | KeyCode::Char('j') => 1,
        KeyCode::Up | KeyCode::Char('k') => -1,
        KeyCode::PageDown => 8,
        KeyCode::PageUp => -8,
        KeyCode::Home => {
            app.selected_row = 0;
            return true;
        }
        _ => return false,
    };
    let last = with_text_arena(|scratch| {
        memory_rows(scratch, app, 0, 0, true)
            .total
            .saturating_sub(1)
    });
    app.selected_row = app
        .selected_row
        .min(last)
        .saturating_add_signed(delta)
        .min(last);
    true
}

pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    with_text_arena(|scratch| render_inner(scratch, frame, area, app));
}

fn render_inner(scratch: &Bump, frame: &mut Frame, area: Rect, app: &App) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    // Both page-size columns and a complete 32-block arena row need this
    // width. A clipped decimal or bitmap can misrepresent the observation.
    if area.width < 39 {
        frame.render_widget(
            Paragraph::new("Widen to 39 cols for memory data.").style(Theme::bg()),
            area,
        );
        return;
    }

    // Prototype unattached view: full-height inline Process Picker when snapshot is ready.
    if !app.target.is_attached()
        && app.processes_ready
        && !app.processes.is_empty()
        && area.width >= 60
        && area.height >= 10
    {
        render_inline_picker(scratch, frame, area, app);
        return;
    }

    if area.height >= 16 && area.width >= 76 {
        let top_h = ((area.height as u32 * 38) / 100).clamp(9, 12) as u16;
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(top_h),
                Constraint::Length(1),
                Constraint::Min(0),
            ])
            .split(area);
        let (left, right) = if chunks[0].width >= 96 {
            split_two_graphs(frame, chunks[0])
        } else {
            let left_w = ((u32::from(chunks[0].width) * 58) / 100).max(42) as u16;
            let rule_x = chunks[0].x + left_w;
            let left_r = Rect::new(chunks[0].x, chunks[0].y, left_w, chunks[0].height);
            let right_r = Rect::new(
                rule_x + 1,
                chunks[0].y,
                chunks[0].width.saturating_sub(left_w + 1),
                chunks[0].height,
            );
            super::chrome::render_v_rule(
                frame,
                Rect::new(rule_x, chunks[0].y, 1, chunks[0].height),
            );
            (left_r, right_r)
        };
        render_os_telemetry_panel(scratch, frame, left, app);
        render_page_faults_graph(scratch, frame, right, app);
        render_h_rule(frame, chunks[1]);

        // Prototype Mimalloc v2 Huge Arenas + Heap Stats (Split-2 >= 152 cols; stacked on half-screen).
        if app.target.is_attached()
            && (chunks[2].width >= 115 || (chunks[2].width >= 76 && chunks[2].width < 100))
        {
            if !app.mem_show_va_map {
                if let Some(metrics) = verified_tier0_metrics(app) {
                    render_mimalloc_split(scratch, frame, chunks[2], app, metrics);
                    return;
                }
            }
            render_layer1_wide(scratch, frame, chunks[2], app);
            return;
        }

        let limit = usize::from(chunks[2].height);
        let mut rows = memory_rows(scratch, app, app.selected_row, limit, false);
        if app.selected_row >= rows.total {
            rows = memory_rows(scratch, app, rows.total.saturating_sub(limit), limit, false);
        }
        frame.render_widget(Paragraph::new(rows.visible).style(Theme::bg()), chunks[2]);
        return;
    }

    let limit = usize::from(area.height);
    let mut rows = memory_rows(scratch, app, app.selected_row, limit, true);
    // The latest observation may contain fewer arenas than the previous one.
    if app.selected_row >= rows.total {
        rows = memory_rows(scratch, app, rows.total.saturating_sub(limit), limit, true);
    }
    frame.render_widget(Paragraph::new(rows.visible).style(Theme::bg()), area);
}

fn render_inline_picker(scratch: &Bump, frame: &mut Frame, area: Rect, app: &App) {
    let entries = filtered_processes(app);
    let selected = app.selected_row.min(entries.len().saturating_sub(1));
    let sort_label = match app.process_sort {
        ProcessSort::Cpu => "CPU%",
        ProcessSort::WorkingSet => "Working Set",
        ProcessSort::Name => "Name",
    };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(0),
        ])
        .split(area);

    let filter_disp = if app.filter_text.is_empty() {
        if app.process_filter_active {
            "/ _"
        } else {
            "/ Fuzzy filter process name or PID..."
        }
    } else if app.process_filter_active {
        text!(scratch, "/ {}_", app.filter_text)
    } else {
        text!(scratch, "/ {}", app.filter_text)
    };
    let right_hint = text!(scratch, "Sort: {sort_label} (s) │ Enter Attach │ p Picker ");
    let total_w = usize::from(chunks[0].width);
    let lw = filter_disp.chars().count() + 1;
    let rw = right_hint.chars().count();
    let mut hdr_spans = vec![Span::styled(
        text!(scratch, " {filter_disp}"),
        if app.process_filter_active {
            Theme::cyan()
        } else {
            Theme::dim()
        },
    )];
    if lw + rw < total_w {
        hdr_spans.push(Span::raw(repeat(scratch, ' ', total_w - lw - rw)));
        hdr_spans.push(Span::styled(right_hint, Theme::dim()));
    }
    frame.render_widget(
        Paragraph::new(Line::from(hdr_spans)).style(Theme::bg()),
        chunks[0],
    );
    render_h_rule(frame, chunks[1]);

    let mut lines = vec![Line::styled(
        text!(
            scratch,
            "  {:>6}  {:<28} {:>7} {:>12}  {}",
            "PID",
            "PROCESS",
            "CPU%",
            "WORKING SET",
            "PATH"
        ),
        Theme::dim(),
    )];
    let cap = usize::from(chunks[2].height).saturating_sub(1);
    let start = selected.saturating_add(1).saturating_sub(cap);
    for (idx, entry) in entries.iter().enumerate().skip(start).take(cap) {
        let cpu = entry
            .cpu_basis_points
            .map_or("N/A", |v| text!(scratch, "{:.1}%", f64::from(v) / 100.0));
        let ws = entry
            .working_set_bytes
            .map_or("N/A", |v| format_mib(scratch, v as f64 / 1_048_576.0));
        let path = entry.exe_path.as_deref().unwrap_or("");
        let is_sel = idx == selected;
        let mark = if is_sel { ">" } else { " " };
        let row_str = text!(
            scratch,
            "{mark} {:>6}  {:<28} {:>7} {:>12}  {}",
            entry.pid,
            &entry.name[..entry
                .name
                .char_indices()
                .nth(28)
                .map_or(entry.name.len(), |(idx, _)| idx)],
            cpu,
            ws,
            path
        );
        lines.push(Line::styled(
            row_str,
            if is_sel {
                Theme::selected()
            } else {
                Theme::fg_style()
            },
        ));
    }
    frame.render_widget(Paragraph::new(lines).style(Theme::bg()), chunks[2]);
}

fn kv_line<'a>(scratch: &'a Bump, width: usize, key: &str, val_spans: Vec<Span<'a>>) -> Line<'a> {
    let val_w: usize = val_spans.iter().map(|s| s.content.chars().count()).sum();
    let key_str = text!(scratch, " {key}");
    let key_w = key_str.chars().count();
    let mut spans = vec![Span::styled(key_str, Theme::dim())];
    if key_w + val_w + 2 <= width {
        spans.push(Span::raw(repeat(scratch, ' ', width - key_w - val_w - 1)));
    } else {
        spans.push(Span::raw("  "));
    }
    spans.extend(val_spans);
    Line::from(spans)
}

fn fmt_iops(scratch: &Bump, v: f64) -> &str {
    if !v.is_finite() || v < 0.0 {
        return "N/A";
    }
    if v >= 1000.0 {
        text!(scratch, "{:.1}K", v / 1000.0)
    } else {
        text!(scratch, "{v:.0}")
    }
}

fn render_os_telemetry_panel(scratch: &Bump, frame: &mut Frame, area: Rect, app: &App) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let width = usize::from(area.width);
    let os = &app.snapshot.win32_etw;
    let available = |name: &str| os.available_metrics.iter().any(|metric| metric == name);
    let measured = |name: &str, value: f64, unit: &str| {
        if available(name) && value.is_finite() && value >= 0.0 {
            text!(scratch, "{value:.1}{unit}")
        } else {
            "unavailable"
        }
    };

    let tag = match &app.target {
        TargetState::Attached { pid, name } => text!(scratch, "{name} (PID {pid}) │ NtQueryInfo"),
        TargetState::Waiting { name } => text!(scratch, "Waiting: {name}"),
        TargetState::SystemWide => "Layer 1 (Win32)",
    };
    let mut hdr_spans = vec![Span::styled(
        " OS Working Set & CPU Telemetry",
        Theme::bright(),
    )];
    let hw = 31usize;
    let tw = tag.chars().count();
    if hw + tw + 2 < width {
        hdr_spans.push(Span::raw(repeat(scratch, ' ', width - hw - tw - 1)));
        hdr_spans.push(Span::styled(tag, Theme::dim()));
    }
    let mut lines = vec![Line::from(hdr_spans)];

    if app.target.is_attached() {
        let va = &os.va_map;
        let va_ready = available("jit_exec_4k_mib");
        let total_ws = os.target_ws_mib.filter(|v| v.is_finite() && *v >= 0.0);
        let priv_ws = os
            .target_private_ws_mib
            .filter(|v| v.is_finite() && *v >= 0.0)
            .or_else(|| va_ready.then_some(va.private_rw_4k_mib + va.jit_4k_mib));
        let shared_ws = os
            .target_shared_ws_mib
            .filter(|v| v.is_finite() && *v >= 0.0)
            .or_else(|| va_ready.then_some(va.mapped_4k_mib + va.image_4k_mib))
            .or_else(|| total_ws.zip(priv_ws).map(|(t, p)| (t - p).max(0.0)));
        let huge_mib = os
            .target_huge_mib
            .filter(|v| v.is_finite() && *v >= 0.0)
            .or_else(|| {
                va_ready.then_some(
                    va.private_rw_2m_mib + va.jit_2m_mib + va.mapped_2m_mib + va.image_2m_mib,
                )
            });
        let total_real = match (total_ws, huge_mib) {
            (Some(ws), Some(h)) => Some(ws + h),
            (Some(ws), None) => Some(ws),
            (None, Some(h)) => Some(h),
            (None, None) => None,
        };

        lines.push(kv_line(
            scratch,
            width,
            "Private Working Set",
            vec![Span::styled(
                priv_ws.map_or("N/A", |v| format_mib(scratch, v)),
                Theme::bright(),
            )],
        ));
        lines.push(kv_line(
            scratch,
            width,
            "Shared Working Set",
            vec![Span::styled(
                shared_ws.map_or("N/A", |v| format_mib(scratch, v)),
                Theme::dim(),
            )],
        ));
        lines.push(kv_line(
            scratch,
            width,
            "Total 4 KiB Working Set",
            vec![Span::styled(
                total_ws.map_or("N/A", |v| format_mib(scratch, v)),
                Theme::fg_style(),
            )],
        ));
        let huge_style = if huge_mib.is_some_and(|v| v > 0.0) {
            Theme::green().add_modifier(Modifier::BOLD)
        } else {
            Theme::yellow()
        };
        lines.push(kv_line(
            scratch,
            width,
            "Hardware 2 MiB Huge Pages",
            vec![Span::styled(
                huge_mib.map_or("N/A", |v| format_mib(scratch, v)),
                huge_style,
            )],
        ));
        lines.push(kv_line(
            scratch,
            width,
            "Total Real Physical RAM",
            vec![Span::styled(
                total_real.map_or("N/A", |v| format_mib(scratch, v)),
                Theme::cyan().add_modifier(Modifier::BOLD),
            )],
        ));
        let commit = os
            .target_commit_mib
            .map_or("N/A", |v| format_mib(scratch, v));
        let peak = os
            .target_peak_commit_mib
            .map_or("N/A", |v| format_mib(scratch, v));
        lines.push(kv_line(
            scratch,
            width,
            "Virtual Commit / Peak",
            vec![
                Span::styled(commit, Theme::fg_style()),
                Span::styled(text!(scratch, " / {peak}"), Theme::dim()),
            ],
        ));
        if let (Some(usr), Some(sys), Some(elap)) =
            (os.target_user_sec, os.target_sys_sec, os.target_elapsed_sec)
        {
            let logical = os.logical_cpus.unwrap_or(1).max(1) as f64;
            let pct = if elap > 0.0 {
                (((usr + sys) / (elap * logical)) * 100.0).clamp(0.0, 100.0)
            } else {
                0.0
            };
            lines.push(kv_line(
                scratch,
                width,
                "CPU (usr / sys / elapsed)",
                vec![
                    Span::styled(text!(scratch, "{usr:.1} s / {sys:.1} s"), Theme::fg_style()),
                    Span::styled(text!(scratch, " / {elap:.1} s ({pct:.1}%)"), Theme::dim()),
                ],
            ));
        }
    }

    lines.push(Line::from(vec![
        Span::styled(" RAM free: ", Theme::dim()),
        Span::styled(
            measured("free_ram_pct", os.free_ram_pct, "%"),
            if available("free_ram_pct") && os.free_ram_pct < 10.0 {
                Theme::yellow()
            } else {
                Theme::fg_style()
            },
        ),
        Span::styled(" │ Commit: ", Theme::dim()),
        Span::styled(
            measured("commit_pct", os.commit_pct, "%"),
            if available("commit_pct") && os.commit_pct > 85.0 {
                Theme::red()
            } else {
                Theme::fg_style()
            },
        ),
    ]));

    let disk_warn = available("disk_read_mb_s") && os.disk_read_mb_s >= 50.0
        || available("disk_read_iops") && os.disk_read_iops >= 1000.0;
    let disk_r = if available("disk_read_mb_s") && os.disk_read_mb_s.is_finite() {
        let iops = if available("disk_read_iops") {
            text!(scratch, " ({} IOPS)", fmt_iops(scratch, os.disk_read_iops))
        } else {
            ""
        };
        text!(scratch, "R {:.1} MB/s{iops}", os.disk_read_mb_s)
    } else {
        "R N/A"
    };
    let disk_w = if available("disk_write_mb_s") && os.disk_write_mb_s.is_finite() {
        let iops = if os.disk_write_iops.is_finite() && os.disk_write_iops > 0.0 {
            text!(scratch, " ({})", fmt_iops(scratch, os.disk_write_iops))
        } else {
            ""
        };
        text!(scratch, "/ W {:.1} MB/s{iops}", os.disk_write_mb_s)
    } else {
        "/ W N/A"
    };
    lines.push(kv_line(
        scratch,
        width,
        "Disk I/O (R / W)",
        vec![
            Span::styled(
                disk_r,
                if disk_warn {
                    Theme::yellow().add_modifier(Modifier::BOLD)
                } else {
                    Theme::fg_style()
                },
            ),
            Span::styled(text!(scratch, " {disk_w}"), Theme::dim()),
        ],
    ));

    let prio = (!os.priority_class.trim().is_empty()).then_some(os.priority_class.as_str());
    let non_default_qos =
        prio.is_some_and(|p| !p.eq_ignore_ascii_case("NORMAL")) || os.ecoqos_active == Some(true);
    if non_default_qos {
        let warn = prio.is_some_and(|p| {
            p.eq_ignore_ascii_case("BELOW_NORMAL") || p.eq_ignore_ascii_case("IDLE")
        }) || os.ecoqos_active == Some(true);
        let qos = match (prio, os.ecoqos_active == Some(true)) {
            (Some(p), true) => text!(scratch, "{p} │ EcoQoS Active"),
            (Some(p), false) => p,
            (None, true) => "EcoQoS Active",
            (None, false) => "",
        };
        lines.push(kv_line(
            scratch,
            width,
            "Priority / QoS",
            vec![Span::styled(
                qos,
                if warn {
                    Theme::red().add_modifier(Modifier::BOLD)
                } else {
                    Theme::cyan()
                },
            )],
        ));
    }

    lines.truncate(usize::from(area.height));
    frame.render_widget(Paragraph::new(lines).style(Theme::bg()), area);
}

fn render_page_faults_graph(scratch: &Bump, frame: &mut Frame, area: Rect, app: &App) {
    let os = &app.snapshot.win32_etw;
    let available = |name: &str| os.available_metrics.iter().any(|metric| metric == name);
    let soft = available("soft_page_faults_per_sec")
        .then_some(os.soft_page_faults_per_sec)
        .filter(|v| v.is_finite() && *v >= 0.0);
    let hard = available("hard_page_faults_per_sec")
        .then_some(os.hard_page_faults_per_sec)
        .filter(|v| v.is_finite() && *v >= 0.0);
    let live = soft.or(hard);
    let pf_val = live.unwrap_or(0.0);
    let pf_color = if pf_val >= 2000.0 {
        Theme::RED
    } else if pf_val >= 500.0 {
        Theme::YELLOW
    } else {
        Theme::CYAN
    };
    let pf_style = if pf_val >= 2000.0 {
        Theme::red().add_modifier(Modifier::BOLD)
    } else if pf_val >= 500.0 {
        Theme::yellow().add_modifier(Modifier::BOLD)
    } else {
        Theme::green().add_modifier(Modifier::BOLD)
    };
    let hard_style = if hard.is_some_and(|v| v >= 20.0)
        || (available("free_ram_pct") && os.free_ram_pct < 5.0)
    {
        Theme::red().add_modifier(Modifier::BOLD)
    } else if hard.is_some_and(|v| v >= 5.0) {
        Theme::yellow()
    } else {
        Theme::dim()
    };

    let mut stats = Vec::new();
    if let Some(v) = live {
        stats.push(Span::styled(text!(scratch, "+{v:.0}/s"), pf_style));
    } else {
        stats.push(Span::styled("N/A", Theme::dim()));
    }
    stats.push(Span::styled(" │ ", Theme::muted()));
    if let Some(h) = hard {
        stats.push(Span::styled("Hard ", Theme::dim()));
        stats.push(Span::styled(text!(scratch, "{h:.1}/s"), hard_style));
    } else {
        stats.push(Span::styled("Hard faults: unavailable", Theme::dim()));
    }
    if let Some(total) = os.target_page_faults_total {
        stats.push(Span::styled(" │ ", Theme::muted()));
        stats.push(Span::styled(text!(scratch, "total {total}"), Theme::dim()));
    }
    render_braille_plot(
        frame,
        area,
        BraillePlot {
            title: "Page Faults/s",
            stats,
            history: &app.history.page_faults_per_sec,
            enabled: true,
            color: pf_color,
            min_val: Some(0.0),
            min_span: 100.0,
            baseline: None,
            axis_decimals: Some(0),
        },
    );
}

fn format_signed_int(scratch: &Bump, v: i64) -> &str {
    let neg = v < 0;
    let digits = text!(scratch, "{}", v.unsigned_abs());
    let mut out =
        BumpString::with_capacity_in(digits.len() + digits.len() / 3 + usize::from(neg), scratch);
    if neg {
        out.push('-');
    }
    for (idx, ch) in digits.chars().enumerate() {
        let rem = digits.len() - idx;
        if idx > 0 && rem % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.into_bump_str()
}

fn format_signed_bytes(scratch: &Bump, v: i64) -> &str {
    let sign = if v < 0 { "-" } else { "" };
    let abs = v.unsigned_abs() as f64;
    let mib = abs / 1_048_576.0;
    if mib >= 1024.0 {
        text!(scratch, "{sign}{:.2} GiB", mib / 1024.0)
    } else if mib >= 0.05 || abs == 0.0 {
        text!(scratch, "{sign}{mib:.1} MiB")
    } else {
        text!(scratch, "{sign}{:.1} KiB", abs / 1024.0)
    }
}

fn is_byte_stat(name: &str) -> bool {
    matches!(
        name,
        "normal"
            | "huge"
            | "large"
            | "reserved"
            | "committed"
            | "touched"
            | "page_committed"
            | "reset"
            | "purged"
            | "malloc"
            | "malloc_normal"
            | "malloc_huge"
            | "huge_alloc_bytes"
            | "malloc_requested"
            | "requested"
    )
}

fn render_mimalloc_split(
    scratch: &Bump,
    frame: &mut Frame,
    area: Rect,
    app: &App,
    metrics: &Tier0Metrics,
) {
    // Side-by-side Split-2 on wide terminals (>= 152 cols); clean vertical stack on half-screen
    // so the 32-block heatmap and 5-column _mi_stats_main table never clip horizontally.
    let (left, right) = if area.width >= 152 {
        split_two_graphs(frame, area)
    } else {
        let top_h = ((u32::from(area.height) * 52) / 100)
            .clamp(6, area.height.saturating_sub(4).max(6) as u32) as u16;
        let split = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(top_h),
                Constraint::Length(1),
                Constraint::Min(0),
            ])
            .split(area);
        render_h_rule(frame, split[1]);
        (split[0], split[2])
    };
    let lw = usize::from(left.width);
    let module_name = app
        .snapshot
        .allocator_report
        .as_ref()
        .and_then(|r| r.matched_module.as_deref())
        .unwrap_or("tier0.dll");

    // Left pane: Mimalloc v2 Huge Arenas heatmap + summary KV
    let title = text!(scratch, " Mimalloc v2 Huge Arenas ({module_name})");
    let legend_w = 34usize;
    let hdr_pad = lw.saturating_sub(title.chars().count() + legend_w);
    let mut left_lines = vec![Line::from(vec![
        Span::styled(title, Theme::bright()),
        Span::raw(repeat(scratch, ' ', hdr_pad)),
        Span::styled("█", Theme::green()),
        Span::styled(" active ", Theme::dim()),
        Span::styled("▓", Theme::yellow()),
        Span::styled(" dirty ", Theme::dim()),
        Span::styled("░", Theme::muted()),
        Span::styled(" free ", Theme::dim()),
        Span::styled(" VA Map (v) ", Theme::elev()),
    ])];

    let mut total_blocks = 0usize;
    let mut active_blocks = 0usize;
    let mut dirty_blocks = 0usize;
    let mut os_arenas = 0usize;
    let mut chunk_num = 0usize;

    for arena in &metrics.arenas {
        if !arena.allocator_large {
            os_arenas += 1;
        }
        for (chunk_idx, blocks) in arena.chunks.iter().enumerate() {
            chunk_num += 1;
            let act = blocks.iter().filter(|b| b.in_use).count();
            let dirty = blocks
                .iter()
                .filter(|b| !b.in_use && b.potentially_dirty == Some(true))
                .count();
            let free = blocks.len().saturating_sub(act);
            total_blocks += blocks.len();
            active_blocks += act;
            dirty_blocks += dirty;

            let tag = if arena.allocator_large {
                text!(scratch, " GB #{chunk_num:<2}")
            } else {
                text!(scratch, " 4K #{chunk_num:<2}")
            };
            let chunk_addr = arena
                .start
                .saturating_add((chunk_idx as u64).saturating_mul(32 * BLOCK_BYTES));
            let addr_str = if lw >= 90 {
                text!(scratch, " [0x{chunk_addr:012X}]  ")
            } else {
                text!(scratch, " [0x{chunk_addr:012X}] ")
            };
            let right_str = if lw >= 86 {
                text!(
                    scratch,
                    "{:>2}/{} ({:>4} MiB, free {:>2}) ",
                    act,
                    blocks.len(),
                    act * 32,
                    free
                )
            } else {
                text!(scratch, "{:>2}/{} ({:>4}M) ", act, blocks.len(), act * 32)
            };
            let used_w = tag.chars().count() + addr_str.len() + blocks.len() + right_str.len();
            let gap = lw.saturating_sub(used_w).max(1);
            let mut spans = vec![
                Span::styled(
                    tag,
                    if arena.allocator_large {
                        Theme::bright()
                    } else {
                        Theme::yellow()
                    },
                ),
                Span::styled(addr_str, Theme::dim()),
            ];
            spans.extend(blocks.iter().map(block_span));
            spans.push(Span::raw(repeat(scratch, ' ', gap)));
            spans.push(Span::styled(right_str, Theme::dim()));
            left_lines.push(Line::from(spans));
        }
    }
    let free_blocks = total_blocks.saturating_sub(active_blocks);
    let act_pct = if total_blocks > 0 {
        (active_blocks as f64 / total_blocks as f64) * 100.0
    } else {
        0.0
    };
    let free_pct = if total_blocks > 0 {
        (free_blocks as f64 / total_blocks as f64) * 100.0
    } else {
        0.0
    };
    let free_style = if free_pct >= 20.0 {
        Theme::green()
    } else if free_pct >= 10.0 {
        Theme::yellow()
    } else {
        Theme::red()
    };
    left_lines.push(Line::styled(repeat(scratch, '─', lw), Theme::rule()));
    left_lines.push(kv_line(
        scratch,
        lw,
        "Active Huge Blocks",
        vec![Span::styled(
            text!(
                scratch,
                "{active_blocks}/{total_blocks} ({}, {act_pct:.1}%)",
                format_mib(scratch, (active_blocks * 32) as f64)
            ),
            Theme::bright(),
        )],
    ));
    left_lines.push(kv_line(
        scratch,
        lw,
        "Potentially Dirty Blocks",
        vec![Span::styled(
            text!(
                scratch,
                "{dirty_blocks}/{total_blocks} ({})",
                format_mib(scratch, (dirty_blocks * 32) as f64)
            ),
            Theme::yellow(),
        )],
    ));
    left_lines.push(kv_line(
        scratch,
        lw,
        "Real Free Headroom",
        vec![Span::styled(
            text!(
                scratch,
                "{free_blocks}/{total_blocks} ({}, {free_pct:.1}%)",
                format_mib(scratch, (free_blocks * 32) as f64)
            ),
            free_style,
        )],
    ));
    left_lines.push(kv_line(
        scratch,
        lw,
        "4 KiB OS Arenas",
        vec![if os_arenas == 0 {
            Span::styled("NONE (0.00 GiB)", Theme::green())
        } else {
            Span::styled(
                text!(scratch, "{os_arenas} active non-large arena(s)"),
                Theme::red().add_modifier(Modifier::BOLD),
            )
        }],
    ));
    let left_start = app
        .selected_row
        .min(left_lines.len().saturating_sub(usize::from(left.height)));
    let left_vis: Vec<_> = left_lines
        .into_iter()
        .skip(left_start)
        .take(usize::from(left.height))
        .collect();
    frame.render_widget(Paragraph::new(left_vis).style(Theme::bg()), left);

    // Right pane: Mimalloc Heap Stats (_mi_stats_main) full-width 5-column Table
    let stats = &metrics.global_stats;
    let right_chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(2),
        ])
        .split(right);

    let rw = usize::from(right_chunks[0].width);
    let r_left = " Mimalloc Heap Stats (_mi_stats_main)";
    let r_right = "32 MiB blocks ";
    let r_pad = rw.saturating_sub(r_left.len() + r_right.len());
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(r_left, Theme::bright()),
            Span::raw(repeat(scratch, ' ', r_pad)),
            Span::styled(r_right, Theme::dim()),
        ]))
        .style(Theme::bg()),
        right_chunks[0],
    );

    let header = Row::new([
        Cell::from(Line::from(Span::styled(" stat", Theme::dim()))),
        Cell::from(Line::from(Span::styled("peak", Theme::dim())).alignment(Alignment::Right)),
        Cell::from(Line::from(Span::styled("total", Theme::dim())).alignment(Alignment::Right)),
        Cell::from(Line::from(Span::styled("freed", Theme::dim())).alignment(Alignment::Right)),
        Cell::from(Line::from(Span::styled("current ", Theme::dim())).alignment(Alignment::Right)),
    ])
    .style(Theme::bg())
    .height(1);

    let preferred_order = [
        "normal",
        "malloc_normal",
        "huge",
        "malloc_huge",
        "reserved",
        "committed",
        "touched",
        "page_committed",
        "segments",
        "pages",
        "threads",
        "segments_abandoned",
        "pages_abandoned",
        "segments_cache",
    ];
    let mut ordered_keys: Vec<&String> = preferred_order
        .iter()
        .filter_map(|&k| stats.counts.get_key_value(k).map(|(key, _)| key))
        .collect();
    for key in stats.counts.keys() {
        if !ordered_keys.contains(&key) {
            ordered_keys.push(key);
        }
    }

    let table_rows: Vec<Row<'_>> = ordered_keys
        .into_iter()
        .filter_map(|name| {
            let count = stats.counts.get(name)?;
            let is_bytes = is_byte_stat(name);
            let fmt_v = |v: i64| {
                if is_bytes {
                    format_signed_bytes(scratch, v)
                } else {
                    format_signed_int(scratch, v)
                }
            };
            let display_name = match name.as_str() {
                "malloc_normal" => "normal",
                "malloc_huge" => "huge",
                "page_committed" => "touched",
                other => other,
            };
            let name_style = if matches!(display_name, "huge" | "committed" | "touched") {
                Theme::cyan()
            } else {
                Theme::fg_style()
            };
            let cur_style = if display_name == "huge" || display_name == "reserved" {
                Theme::green().add_modifier(Modifier::BOLD)
            } else {
                Theme::bright()
            };
            let freed_val = count
                .freed
                .or_else(|| (count.total >= count.current).then_some(count.total - count.current));
            let freed_str = freed_val.map_or("--", fmt_v);
            Some(Row::new([
                Cell::from(Line::from(Span::styled(
                    text!(scratch, " {display_name}"),
                    name_style,
                ))),
                Cell::from(
                    Line::from(Span::styled(fmt_v(count.peak), Theme::dim()))
                        .alignment(Alignment::Right),
                ),
                Cell::from(
                    Line::from(Span::styled(fmt_v(count.total), Theme::dim()))
                        .alignment(Alignment::Right),
                ),
                Cell::from(
                    Line::from(Span::styled(freed_str, Theme::dim())).alignment(Alignment::Right),
                ),
                Cell::from(
                    Line::from(Span::styled(
                        text!(scratch, "{} ", fmt_v(count.current)),
                        cur_style,
                    ))
                    .alignment(Alignment::Right),
                ),
            ]))
        })
        .collect();

    let widths = [
        Constraint::Percentage(22),
        Constraint::Percentage(19),
        Constraint::Percentage(20),
        Constraint::Percentage(19),
        Constraint::Percentage(20),
    ];
    let table = Table::new(table_rows, widths)
        .header(header)
        .column_spacing(1)
        .style(Theme::bg());
    frame.render_widget(table, right_chunks[1]);

    // Bottom footer summary matching prototype ("touched peak: ... │ arenas: ... │ mmaps: ...")
    render_h_rule(
        frame,
        Rect::new(
            right_chunks[2].x,
            right_chunks[2].y,
            right_chunks[2].width,
            1,
        ),
    );
    if right_chunks[2].height >= 2 {
        let touched_peak = stats
            .counts
            .get("touched")
            .or_else(|| stats.counts.get("page_committed"))
            .map(|c| format_signed_bytes(scratch, c.peak))
            .unwrap_or("N/A");
        let arenas_n = stats
            .counters
            .get("arenas")
            .or_else(|| stats.counters.get("arena_count"))
            .map(|c| format_signed_int(scratch, c.total))
            .unwrap_or_else(|| text!(scratch, "{}", metrics.arenas.len()));
        let mmaps_n = stats
            .counters
            .get("mmaps")
            .or_else(|| stats.counters.get("mmap_calls"))
            .map(|c| format_signed_int(scratch, c.total))
            .unwrap_or("N/A");
        let foot = Line::from(vec![
            Span::styled(" touched peak: ", Theme::dim()),
            Span::styled(touched_peak, Theme::yellow()),
            Span::styled("   │   arenas: ", Theme::dim()),
            Span::styled(arenas_n, Theme::fg_style()),
            Span::styled("   │   mmaps: ", Theme::dim()),
            Span::styled(mmaps_n, Theme::cyan()),
        ]);
        frame.render_widget(
            Paragraph::new(foot).style(Theme::bg()),
            Rect::new(
                right_chunks[2].x,
                right_chunks[2].y + 1,
                right_chunks[2].width,
                1,
            ),
        );
    }
}

/// Full-width spacious Layer 1 Virtual Memory Backing + VA Region Breakdown matching prototype.
fn render_layer1_wide(scratch: &Bump, frame: &mut Frame, area: Rect, app: &App) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let os = &app.snapshot.win32_etw;
    let va = &os.va_map;
    let va_ready = os.available_metrics.iter().any(|m| m == "jit_exec_4k_mib");
    let alloc_label = app
        .snapshot
        .allocator_report
        .as_ref()
        .map_or("OS / Unknown", |r| r.kind.generic_label());

    let mut y = area.y;
    let bottom_y = area.y.saturating_add(area.height);

    // Header row with right-aligned Allocator badge + clickable [VA Map / Allocator (v)] button.
    let w = usize::from(area.width);
    let left_hdr = " OS Virtual Memory Backing (Layer 1)";
    let right_hdr = text!(scratch, "Allocator: {alloc_label}  │   Toggle View (v)  ");
    let pad = w.saturating_sub(left_hdr.chars().count() + right_hdr.chars().count());
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(left_hdr, Theme::bright()),
            Span::raw(repeat(scratch, ' ', pad)),
            Span::styled(
                text!(scratch, "Allocator: {alloc_label}  │  "),
                Theme::dim(),
            ),
            Span::styled(" Toggle View (v) ", Theme::elev()),
            Span::raw(" "),
        ]))
        .style(Theme::bg()),
        Rect::new(area.x, y, area.width, 1),
    );
    y += 1;
    if y >= bottom_y {
        return;
    }

    // 1. Backing Distribution full-width 5-column Table (2 MiB Large / 4 KiB Private / Mapped & Image)
    let huge = os
        .target_huge_mib
        .filter(|v| v.is_finite() && *v >= 0.0)
        .or_else(|| {
            va_ready.then_some(
                va.private_rw_2m_mib + va.jit_2m_mib + va.mapped_2m_mib + va.image_2m_mib,
            )
        })
        .unwrap_or(0.0);
    let priv_4k = os
        .target_private_ws_mib
        .filter(|v| v.is_finite() && *v >= 0.0)
        .or_else(|| va_ready.then_some(va.private_rw_4k_mib + va.jit_4k_mib));
    let shared_4k = os
        .target_shared_ws_mib
        .filter(|v| v.is_finite() && *v >= 0.0)
        .or_else(|| va_ready.then_some(va.mapped_4k_mib + va.image_4k_mib))
        .or_else(|| {
            os.target_ws_mib
                .zip(priv_4k)
                .map(|(ws, p)| (ws - p).max(0.0))
        });

    if let (Some(p4k), Some(s4k)) = (priv_4k, shared_4k) {
        let total = (huge + p4k + s4k).max(1e-6);
        let dist_h = 4u16.min(bottom_y.saturating_sub(y));
        if dist_h >= 2 {
            let hdr = Row::new([
                Cell::from(Line::from(Span::styled(" BACKING TYPE", Theme::dim()))),
                Cell::from(
                    Line::from(Span::styled("SIZE", Theme::dim())).alignment(Alignment::Right),
                ),
                Cell::from(
                    Line::from(Span::styled("SHARE", Theme::dim())).alignment(Alignment::Right),
                ),
                Cell::from(Line::from(Span::styled("  DISTRIBUTION", Theme::dim()))),
                Cell::from(Line::from(Span::styled("NOTES", Theme::dim()))),
            ])
            .height(1);

            let items: [(&str, f64, Color, &str); 3] = [
                (
                    "2 MiB Large Pages",
                    huge,
                    Theme::GREEN,
                    "Locked physical huge pages (VirtualAlloc MEM_LARGE_PAGES / IFEO)",
                ),
                (
                    "4 KiB Private WS",
                    p4k,
                    Theme::FG,
                    "Process-private heap & stack (~8 MiB Zen 2 L2 dTLB reach)",
                ),
                (
                    "Mapped / Image Shared",
                    s4k,
                    Theme::CYAN,
                    "PE images, shared sections, and memory-mapped files",
                ),
            ];
            let rows: Vec<Row<'_>> = items
                .into_iter()
                .map(|(label, mib, color, note)| {
                    let pct = ((mib / total) * 100.0).clamp(0.0, 100.0);
                    let fill = ((pct / 100.0) * 20.0).round().clamp(0.0, 20.0) as usize;
                    Row::new([
                        Cell::from(Line::from(Span::styled(
                            text!(scratch, " {label}"),
                            Theme::bright(),
                        ))),
                        Cell::from(
                            Line::from(Span::styled(
                                format_mib(scratch, mib),
                                Style::default().fg(color),
                            ))
                            .alignment(Alignment::Right),
                        ),
                        Cell::from(
                            Line::from(Span::styled(text!(scratch, "{pct:.1}%"), Theme::dim()))
                                .alignment(Alignment::Right),
                        ),
                        Cell::from(Line::from(vec![
                            Span::raw("  "),
                            Span::styled(repeat(scratch, '█', fill), Style::default().fg(color)),
                            Span::styled(repeat(scratch, '·', 20 - fill), Theme::muted()),
                        ])),
                        Cell::from(Line::from(Span::styled(note, Theme::dim()))),
                    ])
                })
                .collect();

            let table = Table::new(
                rows,
                [
                    Constraint::Percentage(22),
                    Constraint::Percentage(11),
                    Constraint::Percentage(8),
                    Constraint::Percentage(21),
                    Constraint::Percentage(38),
                ],
            )
            .header(hdr)
            .column_spacing(1)
            .style(Theme::bg());
            frame.render_widget(table, Rect::new(area.x, y, area.width, dist_h));
            y += dist_h;
        }
    }

    if y < bottom_y {
        render_h_rule(frame, Rect::new(area.x, y, area.width, 1));
        y += 1;
    }
    if y >= bottom_y {
        return;
    }

    // 2. Full-width VA Region Breakdown Table
    if va_ready {
        let va_h = 5u16.min(bottom_y.saturating_sub(y));
        if va_h >= 2 {
            let hdr = Row::new([
                Cell::from(Line::from(Span::styled(" VA REGION", Theme::dim()))),
                Cell::from(
                    Line::from(Span::styled("2 MiB PAGES", Theme::dim()))
                        .alignment(Alignment::Right),
                ),
                Cell::from(
                    Line::from(Span::styled("4 KiB PAGES", Theme::dim()))
                        .alignment(Alignment::Right),
                ),
                Cell::from(Line::from(Span::styled("  NOTES", Theme::dim()))),
            ])
            .height(1);

            let breakdown = [
                (
                    "Private RW",
                    va.private_rw_2m_mib,
                    va.private_rw_4k_mib,
                    "Private heap, thread stacks, and anonymous allocations",
                ),
                (
                    "JIT (Private Exec)",
                    va.jit_2m_mib,
                    va.jit_4k_mib,
                    "Private executable pages (JIT / dynamic code; IFEO cannot back 2 MiB)",
                ),
                (
                    "Mapped",
                    va.mapped_2m_mib,
                    va.mapped_4k_mib,
                    "Memory-mapped files and shared sections",
                ),
                (
                    "Image",
                    va.image_2m_mib,
                    va.image_4k_mib,
                    "Loaded EXE and DLL PE image sections (2 MiB via IFEO LargePageDLLs)",
                ),
            ];

            let rows: Vec<Row<'_>> = breakdown
                .into_iter()
                .map(|(label, large, small, note)| {
                    let is_jit = label.starts_with("JIT");
                    let small_style = if is_jit && small >= 8.0 {
                        Theme::yellow().add_modifier(Modifier::BOLD)
                    } else if is_jit && small >= 4.0 {
                        Theme::cyan()
                    } else {
                        Theme::fg_style()
                    };
                    Row::new([
                        Cell::from(Line::from(Span::styled(
                            text!(scratch, " {label}"),
                            if is_jit && small >= 8.0 {
                                Theme::yellow().add_modifier(Modifier::BOLD)
                            } else {
                                Theme::bright()
                            },
                        ))),
                        Cell::from(
                            Line::from(Span::styled(
                                format_mib(scratch, large),
                                if large > 0.0 {
                                    Theme::green().add_modifier(Modifier::BOLD)
                                } else {
                                    Theme::dim()
                                },
                            ))
                            .alignment(Alignment::Right),
                        ),
                        Cell::from(
                            Line::from(Span::styled(format_mib(scratch, small), small_style))
                                .alignment(Alignment::Right),
                        ),
                        Cell::from(Line::from(Span::styled(
                            text!(scratch, "  {note}"),
                            Theme::dim(),
                        ))),
                    ])
                })
                .collect();

            let table = Table::new(
                rows,
                [
                    Constraint::Percentage(22),
                    Constraint::Percentage(15),
                    Constraint::Percentage(15),
                    Constraint::Percentage(48),
                ],
            )
            .header(hdr)
            .column_spacing(1)
            .style(Theme::bg());
            frame.render_widget(table, Rect::new(area.x, y, area.width, va_h));
            y += va_h;
        }
    } else {
        frame.render_widget(
            Paragraph::new(Line::styled(
                " VA map scan pending or unavailable (press r or wait for next 5s refresh).",
                Theme::dim(),
            ))
            .style(Theme::bg()),
            Rect::new(area.x, y, area.width, 1),
        );
        y += 1;
    }

    if y < bottom_y {
        render_h_rule(frame, Rect::new(area.x, y, area.width, 1));
        y += 1;
    }

    // 3. Compact Layer 2 Allocator Summary footer
    if y < bottom_y {
        let mut foot = Vec::new();
        if let Some(report) = &app.snapshot.allocator_report {
            foot.push(Line::from(vec![
                Span::styled(" Layer 2 Allocator: ", Theme::dim()),
                Span::styled(report.kind.generic_label(), Theme::cyan()),
                Span::styled("  │  ", Theme::muted()),
                Span::styled(
                    report.matched_module.as_deref().unwrap_or("OS heap"),
                    Theme::fg_style(),
                ),
                Span::styled("  │  ", Theme::muted()),
                Span::styled(report.detection_method.as_str(), Theme::dim()),
            ]));
            if let Some(live) = &report.live {
                if let Some(reason) = live.reason.as_deref().filter(|s| !s.is_empty()) {
                    foot.push(Line::from(Span::styled(
                        text!(scratch, " Note: {reason}"),
                        Theme::dim(),
                    )));
                }
            }
        } else {
            foot.push(Line::from(Span::styled(
                " Layer 2 Allocator: inspecting loaded PE exports...",
                Theme::dim(),
            )));
        }
        foot.truncate(usize::from(bottom_y.saturating_sub(y)));
        frame.render_widget(
            Paragraph::new(foot).style(Theme::bg()),
            Rect::new(area.x, y, area.width, bottom_y - y),
        );
    }
}

fn push_backing_distribution<'a>(scratch: &'a Bump, rows: &mut Rows<'a>, app: &App) {
    let os = &app.snapshot.win32_etw;
    let va = &os.va_map;
    let va_ready = os.available_metrics.iter().any(|m| m == "jit_exec_4k_mib");
    let huge = os
        .target_huge_mib
        .filter(|v| v.is_finite() && *v >= 0.0)
        .or_else(|| {
            va_ready.then_some(
                va.private_rw_2m_mib + va.jit_2m_mib + va.mapped_2m_mib + va.image_2m_mib,
            )
        });
    let priv_4k = if va_ready {
        Some(va.private_rw_4k_mib + va.jit_4k_mib)
    } else {
        os.target_private_ws_mib
            .filter(|v| v.is_finite() && *v >= 0.0)
    };
    let shared_4k = if va_ready {
        Some(va.mapped_4k_mib + va.image_4k_mib)
    } else {
        os.target_ws_mib
            .zip(priv_4k)
            .map(|(ws, p)| (ws - p).max(0.0))
    };
    let (Some(huge), Some(priv_4k), Some(shared_4k)) = (huge, priv_4k, shared_4k) else {
        return;
    };
    let total = (huge + priv_4k + shared_4k).max(1e-6);
    let alloc_label = app
        .snapshot
        .allocator_report
        .as_ref()
        .map_or("OS / Unknown", |r| r.kind.generic_label());
    rows.push(|| {
        Line::from(vec![
            Span::styled(" OS Virtual Memory Backing (Layer 1)", Theme::bright()),
            Span::styled(
                text!(scratch, "  │  Allocator: {alloc_label}  │  v Toggle"),
                Theme::dim(),
            ),
        ])
    });
    rows.push(|| {
        Line::styled(
            text!(
                scratch,
                " {:<22} {:>10} {:>7}  {:<18}  {}",
                "BACKING TYPE",
                "SIZE",
                "SHARE",
                "DISTRIBUTION",
                "NOTES"
            ),
            Theme::dim(),
        )
    });
    let items: [(&str, f64, Color, &str); 3] = [
        (
            "2 MiB Large Pages",
            huge,
            Theme::GREEN,
            "Locked physical huge pages (VirtualAlloc MEM_LARGE_PAGES)",
        ),
        (
            "4 KiB Private WS",
            priv_4k,
            Theme::FG,
            "Process-private heap & stack (~8 MiB L2 dTLB reach)",
        ),
        (
            "Mapped / Image Shared",
            shared_4k,
            Theme::CYAN,
            "PE images, shared sections, and memory-mapped files",
        ),
    ];
    for (label, mib, color, note) in items {
        let pct = ((mib / total) * 100.0).clamp(0.0, 100.0);
        let fill = ((pct / 100.0) * 18.0).round() as usize;
        let fill = fill.min(18);
        rows.push(move || {
            Line::from(vec![
                Span::styled(text!(scratch, " {label:<22} "), Theme::bright()),
                Span::styled(
                    text!(scratch, "{:>10} ", format_mib(scratch, mib)),
                    Theme::fg_style(),
                ),
                Span::styled(text!(scratch, "{pct:>6.1}%  "), Theme::dim()),
                Span::styled(repeat(scratch, '█', fill), Style::default().fg(color)),
                Span::styled(repeat(scratch, '·', 18 - fill), Theme::muted()),
                Span::styled(text!(scratch, "  {note}"), Theme::dim()),
            ])
        });
    }
}

pub(super) fn memory_rows<'a>(
    scratch: &'a Bump,
    app: &App,
    offset: usize,
    limit: usize,
    include_os_header: bool,
) -> Rows<'a> {
    let mut rows = Rows::new(offset, limit);
    let os = &app.snapshot.win32_etw;
    let available = |name: &str| os.available_metrics.iter().any(|metric| metric == name);
    let measured = |name: &str, value: f64, unit: &str| {
        if available(name) && value.is_finite() && value >= 0.0 {
            text!(scratch, "{value:.1}{unit}")
        } else {
            "unavailable"
        }
    };
    if include_os_header {
        rows.heading(" Memory & Allocator  (↑↓ / j/k scroll)");
        rows.push(|| {
            Line::from(text!(
                scratch,
                " RAM free: {} │ Commit: {}",
                measured("free_ram_pct", os.free_ram_pct, "%"),
                measured("commit_pct", os.commit_pct, "%"),
            ))
        });
        rows.push(|| {
            Line::from(text!(
                scratch,
                " Hard faults: {}",
                measured(
                    "hard_page_faults_per_sec",
                    os.hard_page_faults_per_sec,
                    "/s"
                )
            ))
        });
    }
    rows.heading(" ── Layer 1 · OS VA map ──");
    if !app.target.is_attached() {
        rows.note(" Attach a target (p) for memory inspection.");
        return rows;
    }

    // LiveWin32Sampler publishes jit_exec_4k_mib availability only when the
    // VA scan completes without failed page queries or budget exhaustion.
    // A default/partial breakdown has no separate availability marker.
    let va = &os.va_map;
    let breakdown = [
        ("Private RW", va.private_rw_2m_mib, va.private_rw_4k_mib),
        ("JIT", va.jit_2m_mib, va.jit_4k_mib),
        ("Mapped", va.mapped_2m_mib, va.mapped_4k_mib),
        ("Image", va.image_2m_mib, va.image_4k_mib),
    ];
    if available("jit_exec_4k_mib")
        && breakdown.iter().all(|(_, large, small)| {
            large.is_finite() && *large >= 0.0 && small.is_finite() && *small >= 0.0
        })
    {
        rows.push(|| {
            Line::styled(
                text!(
                    scratch,
                    " {:<10} {:>12} {:>12}",
                    "MiB",
                    "2 MiB pages",
                    "4 KiB pages"
                ),
                Theme::dim(),
            )
        });
        for (label, large, small) in breakdown {
            let is_jit = label == "JIT";
            let label_style = if is_jit && small >= 8.0 {
                Theme::yellow().add_modifier(Modifier::BOLD)
            } else if is_jit && small >= 4.0 {
                Theme::cyan()
            } else {
                Theme::bright()
            };
            let small_style = if is_jit && small >= 8.0 {
                Theme::yellow().add_modifier(Modifier::BOLD)
            } else if is_jit && small >= 4.0 {
                Theme::cyan()
            } else {
                Theme::fg_style()
            };
            rows.push(move || {
                Line::from(vec![
                    Span::styled(text!(scratch, " {label:<10} "), label_style),
                    Span::styled(
                        text!(scratch, "{large:>12.3} "),
                        if large > 0.0 {
                            Theme::green()
                        } else {
                            Theme::dim()
                        },
                    ),
                    Span::styled(text!(scratch, "{small:>12.3}"), small_style),
                ])
            });
        }
        rows.note(" Observed resident VA bytes only; unknown sizes excluded.");
        rows.note(" JIT = private executable; not proof of generated code.");
    } else {
        rows.note(" VA map unavailable or incomplete in this snapshot.");
    }
    if !app.mem_show_va_map {
        push_backing_distribution(scratch, &mut rows, app);
    }

    rows.heading(" ── Layer 2 · Allocator (read-only) ──");
    let Some(report) = &app.snapshot.allocator_report else {
        rows.note(" Allocator observation unavailable.");
        return rows;
    };
    rows.push(|| {
        Line::from(vec![
            Span::styled(" Allocator: ", Theme::dim()),
            Span::styled(report.kind.generic_label(), Theme::cyan()),
        ])
    });
    if !report.detection_method.is_empty() {
        rows.push(|| Line::from(text!(scratch, " Detection: {}", report.detection_method)));
    }
    if let Some(module) = &report.matched_module {
        rows.push(|| Line::from(text!(scratch, " Module: {module}")));
    }
    let Some(live) = &report.live else {
        rows.note(" Layer 1 classification only; no live allocator inspection.");
        return rows;
    };
    let status = match live.status {
        LiveInspectionStatus::Complete => "complete",
        LiveInspectionStatus::Partial => "partial",
        LiveInspectionStatus::AccessDenied => "access denied",
        LiveInspectionStatus::TargetUnavailable => "target unavailable",
        LiveInspectionStatus::Unavailable => "unavailable",
    };
    rows.push(|| Line::from(text!(scratch, " Live observation: {status}")));
    if let Some(reason) = &live.reason {
        rows.push(|| Line::styled(text!(scratch, " {reason}"), Theme::dim()));
    }
    if !matches!(
        live.status,
        LiveInspectionStatus::Complete | LiveInspectionStatus::Partial
    ) {
        return rows;
    }

    let Some(tier0) = &live.tier0 else {
        rows.note(" Tier0 internal metrics unavailable.");
        return rows;
    };
    let status = match tier0.status {
        Tier0Status::Available if tier0.verified_build => "exact build",
        Tier0Status::Available => "unverified build",
        Tier0Status::UnsupportedBuild => "unsupported build",
        Tier0Status::AccessDenied => "access denied",
        Tier0Status::Unavailable => "unavailable",
    };
    rows.push(|| Line::from(text!(scratch, " Tier0: {status}")));
    if !tier0.reason.is_empty() {
        rows.push(|| Line::styled(text!(scratch, " {}", tier0.reason), Theme::dim()));
    }
    if tier0.status != Tier0Status::Available || !tier0.verified_build {
        return rows;
    }
    let Some(metrics) = &tier0.metrics else {
        rows.note(" No arena or global statistics snapshot.");
        return rows;
    };
    if metrics.arena_block_bytes != BLOCK_BYTES {
        rows.note(" Unsupported allocator block size; heatmap unavailable.");
    } else {
        arena_rows(scratch, &mut rows, metrics);
    }
    stats_rows(scratch, &mut rows, metrics);
    rows
}

fn block_span<'a>(block: &Tier0Block) -> Span<'a> {
    if block.in_use {
        Span::styled("█", Theme::green())
    } else {
        match block.potentially_dirty {
            Some(true) => Span::styled("▓", Theme::yellow()),
            Some(false) => Span::styled("░", Theme::muted()),
            None => Span::styled("?", Theme::dim()),
        }
    }
}

fn arena_rows<'a>(scratch: &'a Bump, rows: &mut Rows<'a>, metrics: &Tier0Metrics) {
    rows.heading(" Arena heatmap · 32 MiB/block, 1 GiB/row");
    rows.push(|| {
        Line::from(vec![
            Span::styled(" ", Theme::bg()),
            Span::styled("█", Theme::green()),
            Span::styled(" in use  ", Theme::dim()),
            Span::styled("▓", Theme::yellow()),
            Span::styled(" free, possibly dirty  ", Theme::dim()),
            Span::styled("░", Theme::muted()),
            Span::styled(" free, not marked dirty", Theme::dim()),
        ])
    });
    rows.note(" ? free, dirtiness unknown; no historical peak bitmap.");
    rows.note(" Allocator flags do not prove physical page size.");
    if metrics.arenas.is_empty() {
        rows.note(" No arenas observed.");
    }
    for arena in &metrics.arenas {
        rows.push(|| {
            Line::from(vec![
                Span::styled(text!(scratch, " Arena {} ", arena.id), Theme::bright()),
                Span::styled(
                    text!(
                        scratch,
                        "@ 0x{:X} │ reserved {} MiB",
                        arena.start,
                        arena.reserved_bytes / MIB
                    ),
                    Theme::fg_style(),
                ),
            ])
        });
        rows.push(|| {
            Line::styled(
                text!(
                    scratch,
                    " Large flag: {} │ Pinned: {} │ NUMA: {}",
                    arena.allocator_large,
                    arena.pinned,
                    arena.numa_node
                ),
                Theme::dim(),
            )
        });
        for (chunk, blocks) in arena.chunks.iter().enumerate() {
            rows.push(|| {
                let mut spans = Vec::with_capacity(blocks.len() + 1);
                spans.push(Span::styled(text!(scratch, " {chunk:>4} "), Theme::dim()));
                spans.extend(blocks.iter().map(block_span));
                Line::from(spans)
            });
        }
    }
}

fn stats_rows<'a>(scratch: &'a Bump, rows: &mut Rows<'a>, metrics: &Tier0Metrics) {
    let stats = &metrics.global_stats;
    rows.heading(" Global statistics · raw allocator counters");
    rows.note(" May be disabled or unmerged; not process-wide totals.");
    rows.push(|| Line::styled(text!(scratch, " {}", stats.collection_note), Theme::dim()));
    for (name, count) in &stats.counts {
        rows.push(|| {
            let freed = count
                .freed
                .map_or("", |value| text!(scratch, " freed={value}"));
            Line::from(text!(
                scratch,
                " {name}: cur={} peak={} total={}{freed}",
                count.current,
                count.peak,
                count.total
            ))
        });
    }
    for (name, counter) in &stats.counters {
        rows.push(|| {
            let count = counter
                .count
                .map_or("", |value| text!(scratch, " count={value}"));
            Line::from(text!(scratch, " {name}: total={}{count}", counter.total))
        });
    }
    for (label, bins) in [
        ("Malloc bin", &stats.malloc_bins),
        ("Page bin", &stats.page_bins),
    ] {
        for (index, count) in bins.iter().enumerate() {
            rows.push(|| {
                let freed = count
                    .freed
                    .map_or("", |value| text!(scratch, " freed={value}"));
                Line::from(text!(
                    scratch,
                    " {label} {index}: cur={} peak={} total={}{freed}",
                    count.current,
                    count.peak,
                    count.total
                ))
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::app::{AppInit, TargetState};
    use crossterm::event::KeyModifiers;
    use ratatui::{backend::TestBackend, Terminal};
    use zen2top_platform::{
        allocator::{
            tier0::{
                Tier0Arena, Tier0GlobalStats, Tier0Inspection, Tier0Layout, Tier0StatCount,
                Tier0StatCounter,
            },
            AllocatorKind, AllocatorReport, LiveInspection,
        },
        core::config::Zen2Config,
        headless::VaMapBreakdown,
    };

    fn app() -> App {
        App::new(AppInit {
            config: Zen2Config::default(),
            enabled_packs: Vec::new(),
            no_pmu: true,
            interval_ms: 1000,
            target: TargetState::Attached {
                pid: 7,
                name: "fixture".into(),
            },
            logical_cpus: None,
            active_baseline: None,
        })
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
                    .trim_end()
                    .to_owned()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn report() -> AllocatorReport {
        let block = |in_use, potentially_dirty| Tier0Block {
            in_use,
            potentially_dirty,
            committed: None,
            abandoned: false,
            purge_pending: None,
        };
        AllocatorReport {
            kind: AllocatorKind::Mimalloc,
            detection_method: "Verified fixture".into(),
            live: Some(LiveInspection {
                status: LiveInspectionStatus::Partial,
                reason: Some("Other module inspection incomplete".into()),
                tier0: Some(Tier0Inspection {
                    status: Tier0Status::Available,
                    verified_build: true,
                    reason: "Exact build; best-effort snapshot".into(),
                    metrics: Some(Tier0Metrics {
                        layout: Tier0Layout::V219Release,
                        arena_block_bytes: BLOCK_BYTES,
                        arenas: vec![Tier0Arena {
                            id: 2,
                            start: 0x10000000,
                            reserved_bytes: 36 * BLOCK_BYTES,
                            allocator_large: true,
                            pinned: false,
                            numa_node: 0,
                            chunks: vec![
                                vec![block(false, Some(false)); 32],
                                vec![
                                    block(true, None),
                                    block(false, Some(true)),
                                    block(false, Some(false)),
                                    block(false, None),
                                ],
                            ],
                        }],
                        global_stats: Tier0GlobalStats {
                            format_version: None,
                            collection_note: "Fixture raw counters; may be unmerged".into(),
                            counts: [(
                                "reserved".into(),
                                Tier0StatCount {
                                    total: 123,
                                    freed: Some(23),
                                    peak: 100,
                                    current: -1,
                                },
                            )]
                            .into(),
                            counters: [(
                                "arena_count".into(),
                                Tier0StatCounter {
                                    total: 2,
                                    count: None,
                                },
                            )]
                            .into(),
                            malloc_bins: Vec::new(),
                            page_bins: Vec::new(),
                        },
                    }),
                }),
            }),
            ..AllocatorReport::default()
        }
    }

    #[test]
    fn complete_va_map_renders_all_four_buckets_and_observed_zero() {
        let mut app = app();
        app.snapshot.win32_etw.available_metrics = vec!["jit_exec_4k_mib".into()];
        app.snapshot.win32_etw.va_map = VaMapBreakdown {
            private_rw_2m_mib: 8.0,
            private_rw_4k_mib: 1.0 / 256.0,
            jit_2m_mib: 0.0,
            jit_4k_mib: 3.0,
            mapped_2m_mib: 4.0,
            mapped_4k_mib: 5.0,
            image_2m_mib: 6.0,
            image_4k_mib: 7.0,
        };
        let rendered = render_text(&app, 100, 24);
        assert!(rendered.contains("2 MiB pages"));
        assert!(rendered.contains("4 KiB pages"));
        for expected in [
            "Private RW 8.000 0.004",
            "JIT 0.000 3.000",
            "Mapped 4.000 5.000",
            "Image 6.000 7.000",
        ] {
            assert!(rendered
                .lines()
                .any(|line| { line.split_whitespace().collect::<Vec<_>>().join(" ") == expected }));
        }
        assert!(rendered.contains("unknown sizes excluded"));
        assert!(rendered.contains("RAM free: unavailable"));
        assert!(rendered.contains("Hard faults: unavailable"));
    }

    #[test]
    fn incomplete_or_detached_va_map_never_presents_unavailable_zeros() {
        let mut app = app();
        app.snapshot.win32_etw.va_map.private_rw_2m_mib = 99.0;
        app.snapshot.allocator_report = Some(report());
        let incomplete = render_text(&app, 100, 40);
        assert!(incomplete.contains("VA map unavailable or incomplete"));
        assert!(!incomplete.contains("99.000"));
        assert!(!incomplete.contains("0.000"));
        app.snapshot.win32_etw.available_metrics = vec!["jit_exec_4k_mib".into()];
        app.target = TargetState::SystemWide;
        let detached = render_text(&app, 100, 40);
        assert!(detached.contains("Attach a target"));
        assert!(!detached.contains("99.000"));
        assert!(!detached.contains("Arena 2"));
    }

    #[test]
    fn verified_arena_heatmap_preserves_block_states_and_raw_stats() {
        let mut app = app();
        app.snapshot.allocator_report = Some(report());
        let rendered = render_text(&app, 110, 40);
        assert!(rendered.contains("Live observation: partial"));
        assert!(rendered.contains("Other module inspection incomplete"));
        assert!(rendered.contains("Tier0: exact build"));
        assert!(rendered.contains("32 MiB/block, 1 GiB/row"));
        assert!(rendered.contains("Arena 2 @ 0x10000000 │ reserved 1152 MiB"));
        assert!(rendered.contains("0 ░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░"));
        assert!(rendered.lines().any(|line| line.trim() == "1 █▓░?"));
        assert!(rendered.contains("Allocator flags do not prove physical page size"));
        assert!(rendered.contains("no historical peak bitmap"));
        assert!(rendered.contains("reserved: cur=-1 peak=100 total=123 freed=23"));
        assert!(rendered.contains("arena_count: total=2"));
        assert!(rendered.contains("May be disabled or unmerged"));
    }

    #[test]
    fn unsupported_or_denied_build_never_displays_arena_data() {
        let mut app = app();
        let mut report = report();
        let tier0 = report.live.as_mut().unwrap().tier0.as_mut().unwrap();
        tier0.status = Tier0Status::UnsupportedBuild;
        tier0.verified_build = false;
        tier0.reason = "no exact Tier0 build profile".into();
        // Even an inconsistent report must never present unverified metrics.
        app.snapshot.allocator_report = Some(report);
        let unsupported = render_text(&app, 100, 40);
        assert!(unsupported.contains("Tier0: unsupported build"));
        assert!(unsupported.contains("no exact Tier0 build profile"));
        assert!(!unsupported.contains("Arena 2"));
        let tier0 = app
            .snapshot
            .allocator_report
            .as_mut()
            .unwrap()
            .live
            .as_mut()
            .unwrap()
            .tier0
            .as_mut()
            .unwrap();
        tier0.status = Tier0Status::Available;
        let unverified = render_text(&app, 100, 40);
        assert!(unverified.contains("Tier0: unverified build"));
        assert!(!unverified.contains("Arena 2"));
        let live = app
            .snapshot
            .allocator_report
            .as_mut()
            .unwrap()
            .live
            .as_mut()
            .unwrap();
        live.status = LiveInspectionStatus::AccessDenied;
        live.reason = Some("Read access denied".into());
        let denied = render_text(&app, 100, 40);
        assert!(denied.contains("Live observation: access denied"));
        assert!(denied.contains("Read access denied"));
        assert!(!denied.contains("Arena 2"));
    }

    #[test]
    fn small_viewport_can_scroll_to_heatmap_and_clamps_stale_selection() {
        let mut app = app();
        app.snapshot.allocator_report = Some(report());
        for _ in 0..2 {
            assert!(handle_key(
                &mut app,
                KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
                &mut Vec::new()
            ));
        }
        let rendered = render_text(&app, 45, 5);
        assert!(rendered.contains("Arena 2"));
        assert!(rendered.contains("0 ░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░"));
        assert!(render_text(&app, 30, 5).contains("Widen to 39 cols"));
        let _ = render_text(&app, 1, 1);
        app.snapshot.allocator_report = None;
        assert!(render_text(&app, 50, 5).contains("Allocator observation unavailable"));
    }
}
