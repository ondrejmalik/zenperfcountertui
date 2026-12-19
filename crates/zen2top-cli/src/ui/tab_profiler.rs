//! Tab 7 dual-engine profiler view: live zero-PMC ETW On-CPU / Off-CPU profiler
//! (`G-21`) with a clean integration seam for on-demand AMDuProfCLI IBS bursts (`G-23`).
//!
//! Strictly borderless (`docs/ARCHITECTURE_RULES.md` §5.1 / `AG-06`): zero nested
//! cards, zero pill soup, zero raw hex prefixes in headers, and zero fabricated rows.

use std::collections::BTreeSet;

use bumpalo::Bump;
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};
use zen2top_platform::{
    etw::{CallTreeNode, EtwProfilerStatus, ProfilerSnapshot},
    headless::{OffCpuWaitEntry, ProfilerFunctionEntry},
    symbols::SymbolTier,
};

use super::{
    app::{App, TargetState, WorkerCommand},
    chrome::{render_h_rule, Theme},
    text_arena::{text, with_text_arena},
};

/// Active profiler sample domain (`o` toggles On-CPU vs. Off-CPU).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProfilerDomain {
    #[default]
    OnCpu,
    OffCpu,
}

impl ProfilerDomain {
    pub const fn label(self) -> &'static str {
        match self {
            Self::OnCpu => "On-CPU",
            Self::OffCpu => "Off-CPU",
        }
    }

    pub const fn toggle(self) -> Self {
        match self {
            Self::OnCpu => Self::OffCpu,
            Self::OffCpu => Self::OnCpu,
        }
    }
}

/// Active profiler presentation layout (`v` toggles Flat table vs. Call Tree).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProfilerLayout {
    #[default]
    Flat,
    CallTree,
}

impl ProfilerLayout {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Flat => "Flat",
            Self::CallTree => "Tree",
        }
    }

    pub const fn toggle(self) -> Self {
        match self {
            Self::Flat => Self::CallTree,
            Self::CallTree => Self::Flat,
        }
    }
}

/// Frame scope filter (`t` toggles User+Kernel vs. User-Only frames).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FrameScope {
    #[default]
    AllFrames,
    UserOnly,
}

impl FrameScope {
    pub const fn label(self) -> &'static str {
        match self {
            Self::AllFrames => "All",
            Self::UserOnly => "User",
        }
    }

    pub const fn toggle(self) -> Self {
        match self {
            Self::AllFrames => Self::UserOnly,
            Self::UserOnly => Self::AllFrames,
        }
    }
}

/// Encapsulated UI state for Tab 7 ETW profiling (kept separate from future IBS burst state).
#[derive(Debug, Clone, Default)]
pub struct ProfilerUiState {
    pub domain: ProfilerDomain,
    pub layout: ProfilerLayout,
    pub scope: FrameScope,
    pub etw_active: bool,
    pub filter_active: bool,
    pub filter_query: String,
    pub selected_row: usize,
    pub collapsed_nodes: BTreeSet<String>,
}

impl ProfilerUiState {
    pub fn sync_from_snapshot(&mut self, snapshot: &ProfilerSnapshot) {
        self.etw_active = snapshot.status.is_running();
    }

    pub fn reset_for_target_change(&mut self) {
        self.etw_active = false;
        self.filter_active = false;
        self.filter_query.clear();
        self.selected_row = 0;
        self.collapsed_nodes.clear();
    }
}

struct VisibleTreeRow<'a> {
    path_id: String,
    depth: usize,
    has_children: bool,
    collapsed: bool,
    node: &'a CallTreeNode,
}

/// Handles Tab 7 keyboard events. Returns `true` when the key is consumed.
pub fn handle_key(app: &mut App, key: KeyEvent, cmds: &mut Vec<WorkerCommand>) -> bool {
    if app.profiler_ui.filter_active {
        return handle_filter_key(app, key);
    }
    if handle_etw_key(app, key, cmds) {
        return true;
    }
    if key.code == KeyCode::Char('f') {
        app.set_status("AMDuProfCLI IBS burst (f) awaits IBS integration.");
        return true;
    }
    false
}

fn handle_filter_key(app: &mut App, key: KeyEvent) -> bool {
    match key.code {
        KeyCode::Esc => {
            app.profiler_ui.filter_active = false;
            app.profiler_ui.filter_query.clear();
            app.profiler_ui.selected_row = 0;
            true
        }
        KeyCode::Enter => {
            app.profiler_ui.filter_active = false;
            app.profiler_ui.selected_row = 0;
            true
        }
        KeyCode::Backspace => {
            app.profiler_ui.filter_query.pop();
            app.profiler_ui.selected_row = 0;
            true
        }
        KeyCode::Char(ch) if !ch.is_control() => {
            if app.profiler_ui.filter_query.chars().count() < 64 {
                app.profiler_ui.filter_query.push(ch);
                app.profiler_ui.selected_row = 0;
            }
            true
        }
        _ => true,
    }
}

/// Modular ETW profiler key handler (cleanly separated from IBS burst controls).
pub fn handle_etw_key(app: &mut App, key: KeyEvent, cmds: &mut Vec<WorkerCommand>) -> bool {
    match key.code {
        KeyCode::Char('e') => {
            if !app.target.is_attached() {
                app.set_status("Attach a target process (p) before starting ETW profiler.");
                return true;
            }
            cmds.push(WorkerCommand::ToggleEtwProfiler);
            let msg = if app.profiler_ui.etw_active {
                "Stopping live ETW profiler..."
            } else {
                "Starting live zero-PMC ETW profiler..."
            };
            app.set_status(msg);
            true
        }
        KeyCode::Char('o') => {
            app.profiler_ui.domain = app.profiler_ui.domain.toggle();
            app.profiler_ui.selected_row = 0;
            app.set_status(format!("Profiler view: {}", app.profiler_ui.domain.label()));
            true
        }
        KeyCode::Char('v') => {
            app.profiler_ui.layout = app.profiler_ui.layout.toggle();
            app.profiler_ui.selected_row = 0;
            app.set_status(format!(
                "Profiler layout: {}",
                app.profiler_ui.layout.label()
            ));
            true
        }
        KeyCode::Char('t') => {
            app.profiler_ui.scope = app.profiler_ui.scope.toggle();
            app.profiler_ui.selected_row = 0;
            app.set_status(format!(
                "Profiler frame scope: {}",
                app.profiler_ui.scope.label()
            ));
            true
        }
        KeyCode::Char('r') => {
            app.profiler_ui.selected_row = 0;
            app.profiler_ui.collapsed_nodes.clear();
            cmds.push(WorkerCommand::ClearEtwProfiler);
            app.set_status("Clearing ETW profiler samples...");
            true
        }
        KeyCode::Char('/') => {
            app.profiler_ui.filter_active = true;
            true
        }
        KeyCode::Char('j') | KeyCode::Down => {
            let count = visible_row_count(app);
            if count > 0 {
                app.profiler_ui.selected_row =
                    (app.profiler_ui.selected_row + 1).min(count.saturating_sub(1));
            }
            true
        }
        KeyCode::Char('k') | KeyCode::Up => {
            app.profiler_ui.selected_row = app.profiler_ui.selected_row.saturating_sub(1);
            true
        }
        KeyCode::Enter | KeyCode::Right | KeyCode::Left
            if app.profiler_ui.layout == ProfilerLayout::CallTree =>
        {
            toggle_selected_tree_node(app, key.code);
            true
        }
        _ => false,
    }
}

fn toggle_selected_tree_node(app: &mut App, code: KeyCode) {
    let Some(snapshot) = app.snapshot.profiler.as_ref() else {
        return;
    };
    let roots = active_tree_roots(snapshot, app.profiler_ui.domain);
    let rows = flatten_visible_tree(
        roots,
        app.profiler_ui.scope,
        &app.profiler_ui.filter_query,
        &app.profiler_ui.collapsed_nodes,
    );
    let Some(row) = rows.get(app.profiler_ui.selected_row) else {
        return;
    };
    if !row.has_children {
        return;
    }
    let id = row.path_id.clone();
    match code {
        KeyCode::Left => {
            app.profiler_ui.collapsed_nodes.insert(id);
        }
        KeyCode::Right => {
            app.profiler_ui.collapsed_nodes.remove(&id);
        }
        _ => {
            if !app.profiler_ui.collapsed_nodes.remove(&id) {
                app.profiler_ui.collapsed_nodes.insert(id);
            }
        }
    }
}

fn visible_row_count(app: &App) -> usize {
    let Some(snapshot) = app.snapshot.profiler.as_ref() else {
        return 0;
    };
    match app.profiler_ui.layout {
        ProfilerLayout::Flat => match app.profiler_ui.domain {
            ProfilerDomain::OnCpu => filtered_on_cpu_flat(
                &snapshot.on_cpu_flat,
                app.profiler_ui.scope,
                &app.profiler_ui.filter_query,
            )
            .len(),
            ProfilerDomain::OffCpu => filtered_off_cpu_flat(
                &snapshot.off_cpu_flat,
                app.profiler_ui.scope,
                &app.profiler_ui.filter_query,
            )
            .len(),
        },
        ProfilerLayout::CallTree => {
            let roots = active_tree_roots(snapshot, app.profiler_ui.domain);
            flatten_visible_tree(
                roots,
                app.profiler_ui.scope,
                &app.profiler_ui.filter_query,
                &app.profiler_ui.collapsed_nodes,
            )
            .len()
        }
    }
}

pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    with_text_arena(|arena| render_etw_section(arena, frame, area, app));
}

/// Modular Tab 7 ETW rendering entry point so IBS burst results (`#98`) can share
/// or split the Tab 7 body cleanly during integration.
pub fn render_etw_section(arena: &Bump, frame: &mut Frame, area: Rect, app: &App) {
    if area.height == 0 || area.width == 0 {
        return;
    }

    let snapshot = app.snapshot.profiler.as_ref();
    let status = snapshot.map_or(&EtwProfilerStatus::Idle, |s| &s.status);
    let (status_label, status_style) = match status {
        EtwProfilerStatus::Running => ("CAPTURING", Theme::green()),
        EtwProfilerStatus::Degraded { .. } => ("DEGRADED", Theme::red()),
        EtwProfilerStatus::Idle => ("IDLE", Theme::dim()),
    };

    let header_line = if area.width >= 56 {
        let domain = app.profiler_ui.domain.label();
        let layout = app.profiler_ui.layout.label();
        let scope = app.profiler_ui.scope.label();
        let action = if status.is_running() {
            "e Stop"
        } else {
            "e Start"
        };
        Line::from(vec![
            Span::styled(" Profiler │ ETW: ", Theme::bright()),
            Span::styled(status_label, status_style),
            Span::styled(
                text!(arena, " │ {domain} │ {layout} │ {scope} │ {action}"),
                Theme::fg_style(),
            ),
        ])
    } else if area.width >= 26 {
        Line::from(vec![
            Span::styled(" Profiler │ ", Theme::bright()),
            Span::styled(status_label, status_style),
            Span::styled(
                text!(arena, " │ {}", app.profiler_ui.domain.label()),
                Theme::dim(),
            ),
        ])
    } else {
        Line::from(vec![
            Span::styled(" ETW ", Theme::bright()),
            Span::styled(status_label, status_style),
        ])
    };

    let mut lines: Vec<Line<'_>> = vec![header_line];

    if area.height == 1 {
        frame.render_widget(Paragraph::new(lines).style(Theme::bg()), area);
        return;
    }

    lines.push(build_target_summary_line(arena, app, snapshot));

    if area.height == 2 {
        frame.render_widget(Paragraph::new(lines).style(Theme::bg()), area);
        return;
    }

    let has_rule = area.height >= 4;
    if has_rule {
        lines.push(Line::default()); // Placeholder overwritten by render_h_rule below.
    }

    let body_rows = usize::from(area.height).saturating_sub(if has_rule { 3 } else { 2 });
    render_etw_body(arena, app, snapshot, area.width, body_rows, &mut lines);

    frame.render_widget(Paragraph::new(lines).style(Theme::bg()), area);
    if has_rule {
        render_h_rule(frame, Rect::new(area.x, area.y + 2, area.width, 1));
    }
}

fn build_target_summary_line<'a>(
    arena: &'a Bump,
    app: &'a App,
    snapshot: Option<&'a ProfilerSnapshot>,
) -> Line<'a> {
    let mut spans: Vec<Span<'a>> = match &app.target {
        TargetState::Attached { pid, name } => vec![Span::styled(
            text!(arena, " PID {pid} │ {name}"),
            Theme::fg_style(),
        )],
        TargetState::Waiting { name } => {
            vec![Span::styled(
                text!(arena, " Waiting: {name}"),
                Theme::yellow(),
            )]
        }
        TargetState::SystemWide => {
            vec![Span::styled(" No target (p to attach)", Theme::dim())]
        }
    };

    if let Some(snap) = snapshot {
        if snap.on_cpu_samples > 0 || snap.off_cpu_events > 0 || snap.status.is_running() {
            spans.push(Span::styled(
                text!(
                    arena,
                    " │ On {} │ Off {} ({:.1}ms) │ Stacks {} │ Nodes {}/{}",
                    snap.on_cpu_samples,
                    snap.off_cpu_events,
                    snap.off_cpu_total_ms,
                    snap.stack_walks_matched,
                    snap.node_count,
                    snap.node_cap
                ),
                Theme::dim(),
            ));
            if snap.node_cap_hit {
                spans.push(Span::styled(" [CAP]", Theme::yellow()));
            }
            if snap.events_lost > 0 {
                spans.push(Span::styled(
                    text!(arena, " [LOST {}]", snap.events_lost),
                    Theme::yellow(),
                ));
            }
        }
    }

    if app.profiler_ui.filter_active {
        spans.push(Span::styled(
            text!(arena, " │ Filter: /{}_", app.profiler_ui.filter_query),
            Theme::cyan(),
        ));
    } else if !app.profiler_ui.filter_query.is_empty() {
        spans.push(Span::styled(
            text!(arena, " │ Filter: /{}", app.profiler_ui.filter_query),
            Theme::cyan(),
        ));
    }

    Line::from(spans)
}

fn render_etw_body<'a>(
    arena: &'a Bump,
    app: &'a App,
    snapshot: Option<&'a ProfilerSnapshot>,
    width: u16,
    body_rows: usize,
    lines: &mut Vec<Line<'a>>,
) {
    if body_rows == 0 {
        return;
    }

    if !app.target.is_attached() {
        lines.push(Line::styled(
            " Attach a target process (p) to run live zero-PMC ETW profiling.",
            Theme::dim(),
        ));
        if body_rows >= 2 {
            lines.push(Line::styled(
                " ETW captures SampledProfile (On-CPU), CSwitch/ReadyThread (Off-CPU), and StackWalk.",
                Theme::dim(),
            ));
        }
        return;
    }

    if let Some(reason) = snapshot.and_then(|s| s.status.degraded_reason()) {
        lines.push(Line::styled(
            text!(arena, " ETW profiler degraded: {reason}"),
            Theme::red(),
        ));
        if body_rows >= 2 {
            lines.push(Line::styled(
                " No synthetic samples shown; press e to retry once ETW access is available.",
                Theme::dim(),
            ));
        }
        return;
    }

    let has_samples = snapshot.is_some_and(|s| s.on_cpu_samples > 0 || s.off_cpu_events > 0);
    let is_running = snapshot.is_some_and(|s| s.status.is_running());

    if !has_samples {
        if is_running {
            lines.push(Line::styled(
                " Capturing kernel ETW SampledProfile, CSwitch, and StackWalk events...",
                Theme::fg_style(),
            ));
            if body_rows >= 2 {
                lines.push(Line::styled(
                    " Waiting for target CPU activity or context switches (press e to stop).",
                    Theme::dim(),
                ));
            }
        } else {
            lines.push(Line::from(vec![
                Span::styled(" Live ETW On/Off-CPU", Theme::bright()),
                Span::styled(" (e to start, zero PMCs)", Theme::dim()),
            ]));
            if body_rows >= 2 {
                lines.push(Line::styled(
                    "   On-CPU: SampledProfile + StackWalk hotspots and call trees",
                    Theme::dim(),
                ));
            }
            if body_rows >= 3 {
                lines.push(Line::styled(
                    "   Off-CPU: CSwitch wait durations and ReadyThread waker attribution",
                    Theme::dim(),
                ));
            }
            if body_rows >= 4 {
                lines.push(Line::from(vec![
                    Span::styled(" AMDuProfCLI IBS burst", Theme::bright()),
                    Span::styled(" (f on-demand hardware stall burst)", Theme::dim()),
                ]));
            }
        }
        return;
    }

    let snap = snapshot.expect("has_samples implies snapshot");
    match app.profiler_ui.layout {
        ProfilerLayout::Flat => match app.profiler_ui.domain {
            ProfilerDomain::OnCpu => {
                render_on_cpu_flat_table(arena, app, snap, width, body_rows, lines);
            }
            ProfilerDomain::OffCpu => {
                render_off_cpu_flat_table(arena, app, snap, width, body_rows, lines);
            }
        },
        ProfilerLayout::CallTree => {
            render_call_tree(arena, app, snap, width, body_rows, lines);
        }
    }
}

fn render_on_cpu_flat_table<'a>(
    arena: &'a Bump,
    app: &'a App,
    snap: &'a ProfilerSnapshot,
    width: u16,
    body_rows: usize,
    lines: &mut Vec<Line<'a>>,
) {
    let entries = filtered_on_cpu_flat(
        &snap.on_cpu_flat,
        app.profiler_ui.scope,
        &app.profiler_ui.filter_query,
    );
    lines.push(Line::styled(
        "   Self%   Samples  Tier  Module              Function",
        Theme::dim(),
    ));
    let max_data = body_rows.saturating_sub(1);
    if max_data == 0 {
        return;
    }
    if entries.is_empty() {
        lines.push(Line::styled(
            " No matching On-CPU samples for current filter/scope.",
            Theme::dim(),
        ));
        return;
    }
    let selected = app.profiler_ui.selected_row.min(entries.len() - 1);
    let start = selected.saturating_sub(max_data.saturating_sub(1));
    let fn_budget = usize::from(width).saturating_sub(46).max(12);
    for (idx, entry) in entries.iter().enumerate().skip(start).take(max_data) {
        let is_sel = idx == selected;
        let marker = if is_sel { ">>" } else { "  " };
        let pct_style = if is_sel {
            Theme::selected()
        } else if entry.self_pct >= 25.0 {
            Theme::yellow()
        } else {
            Theme::fg_style()
        };
        let row_style = if is_sel {
            Theme::selected()
        } else {
            Theme::fg_style()
        };
        let dim_style = if is_sel {
            Theme::selected()
        } else {
            Theme::dim()
        };
        let module = truncate_str(&entry.module, 18);
        let func = truncate_str(&entry.name, fn_budget);
        lines.push(Line::from(vec![
            Span::styled(text!(arena, " {marker}"), pct_style),
            Span::styled(text!(arena, "{:6.1}%", entry.self_pct), pct_style),
            Span::styled(text!(arena, " {:8}", entry.samples), row_style),
            Span::styled(text!(arena, "  {:4}", tier_tag(entry.tier)), dim_style),
            Span::styled(text!(arena, "  {module:<18}"), dim_style),
            Span::styled(text!(arena, "  {func}"), row_style),
        ]));
    }
}

fn render_off_cpu_flat_table<'a>(
    arena: &'a Bump,
    app: &'a App,
    snap: &'a ProfilerSnapshot,
    width: u16,
    body_rows: usize,
    lines: &mut Vec<Line<'a>>,
) {
    let entries = filtered_off_cpu_flat(
        &snap.off_cpu_flat,
        app.profiler_ui.scope,
        &app.profiler_ui.filter_query,
    );
    lines.push(Line::styled(
        "  Blocked ms   Wakes  Top Waker           Module            Function",
        Theme::dim(),
    ));
    let max_data = body_rows.saturating_sub(1);
    if max_data == 0 {
        return;
    }
    if entries.is_empty() {
        lines.push(Line::styled(
            " No matching Off-CPU wait samples for current filter/scope.",
            Theme::dim(),
        ));
        return;
    }
    let selected = app.profiler_ui.selected_row.min(entries.len() - 1);
    let start = selected.saturating_sub(max_data.saturating_sub(1));
    let fn_budget = usize::from(width).saturating_sub(62).max(12);
    for (idx, entry) in entries.iter().enumerate().skip(start).take(max_data) {
        let is_sel = idx == selected;
        let marker = if is_sel { ">>" } else { "  " };
        let ms_style = if is_sel {
            Theme::selected()
        } else if entry.blocked_ms >= 50.0 {
            Theme::yellow()
        } else {
            Theme::fg_style()
        };
        let row_style = if is_sel {
            Theme::selected()
        } else {
            Theme::fg_style()
        };
        let dim_style = if is_sel {
            Theme::selected()
        } else {
            Theme::dim()
        };
        let waker = truncate_str(entry.top_waker.as_deref().unwrap_or("unattributed"), 18);
        let module = truncate_str(&entry.module, 16);
        let func = truncate_str(&entry.name, fn_budget);
        lines.push(Line::from(vec![
            Span::styled(text!(arena, " {marker}"), ms_style),
            Span::styled(text!(arena, "{:9.1}ms", entry.blocked_ms), ms_style),
            Span::styled(text!(arena, " {:6}", entry.wakes), row_style),
            Span::styled(text!(arena, "  {waker:<18}"), dim_style),
            Span::styled(text!(arena, "  {module:<16}"), dim_style),
            Span::styled(text!(arena, "  {func}"), row_style),
        ]));
    }
}

fn render_call_tree<'a>(
    arena: &'a Bump,
    app: &'a App,
    snap: &'a ProfilerSnapshot,
    width: u16,
    body_rows: usize,
    lines: &mut Vec<Line<'a>>,
) {
    let roots = active_tree_roots(snap, app.profiler_ui.domain);
    let rows = flatten_visible_tree(
        roots,
        app.profiler_ui.scope,
        &app.profiler_ui.filter_query,
        &app.profiler_ui.collapsed_nodes,
    );
    let metric_col = match app.profiler_ui.domain {
        ProfilerDomain::OnCpu => "Total%   Self%   Samples  Call Tree",
        ProfilerDomain::OffCpu => "Total%   Self%  Blocked   Call Tree",
    };
    lines.push(Line::styled(text!(arena, "   {metric_col}"), Theme::dim()));
    let max_data = body_rows.saturating_sub(1);
    if max_data == 0 {
        return;
    }
    if rows.is_empty() {
        lines.push(Line::styled(
            " No matching call-tree frames for current filter/scope.",
            Theme::dim(),
        ));
        return;
    }
    let selected = app.profiler_ui.selected_row.min(rows.len() - 1);
    let start = selected.saturating_sub(max_data.saturating_sub(1));
    for (idx, row) in rows.iter().enumerate().skip(start).take(max_data) {
        let is_sel = idx == selected;
        let marker = if is_sel { ">>" } else { "  " };
        let pct_style: Style = if is_sel {
            Theme::selected()
        } else if row.node.total_pct >= 25.0 {
            Theme::yellow()
        } else {
            Theme::fg_style()
        };
        let row_style = if is_sel {
            Theme::selected()
        } else {
            Theme::fg_style()
        };
        let dim_style = if is_sel {
            Theme::selected()
        } else {
            Theme::dim()
        };
        let indent_len = (row.depth.min(10)) * 2;
        let indent = &"                    "[..indent_len];
        let glyph = if !row.has_children {
            "·"
        } else if row.collapsed {
            "▸"
        } else {
            "▾"
        };
        let val_str = match app.profiler_ui.domain {
            ProfilerDomain::OnCpu => text!(arena, "{:7}", row.node.total_value.round() as u64),
            ProfilerDomain::OffCpu => text!(arena, "{:6.1}ms", row.node.total_value),
        };
        let name_budget = usize::from(width).saturating_sub(30 + indent_len).max(12);
        let label = truncate_str(&row.node.name, name_budget);
        let mod_label = truncate_str(&row.node.module, 16);
        lines.push(Line::from(vec![
            Span::styled(text!(arena, " {marker}"), pct_style),
            Span::styled(text!(arena, "{:5.1}%", row.node.total_pct), pct_style),
            Span::styled(text!(arena, " {:5.1}%", row.node.self_pct), dim_style),
            Span::styled(text!(arena, " {val_str}  "), row_style),
            Span::styled(text!(arena, "{indent}{glyph} {label}"), row_style),
            Span::styled(text!(arena, " ({mod_label})"), dim_style),
        ]));
    }
}

fn active_tree_roots(snap: &ProfilerSnapshot, domain: ProfilerDomain) -> &[CallTreeNode] {
    match domain {
        ProfilerDomain::OnCpu => &snap.on_cpu_tree,
        ProfilerDomain::OffCpu => &snap.off_cpu_tree,
    }
}

fn matches_query(
    query: &str,
    haystack_a: &str,
    haystack_b: &str,
    haystack_c: Option<&str>,
) -> bool {
    let q = query.trim();
    if q.is_empty() {
        return true;
    }
    let needle = q.to_ascii_lowercase();
    haystack_a.to_ascii_lowercase().contains(&needle)
        || haystack_b.to_ascii_lowercase().contains(&needle)
        || haystack_c.is_some_and(|c| c.to_ascii_lowercase().contains(&needle))
}

fn is_kernel_module(module: &str) -> bool {
    module.eq_ignore_ascii_case("kernel") || module.eq_ignore_ascii_case("ntoskrnl.exe")
}

fn filtered_on_cpu_flat<'a>(
    entries: &'a [ProfilerFunctionEntry],
    scope: FrameScope,
    query: &str,
) -> Vec<&'a ProfilerFunctionEntry> {
    entries
        .iter()
        .filter(|e| scope == FrameScope::AllFrames || !is_kernel_module(&e.module))
        .filter(|e| matches_query(query, &e.name, &e.module, None))
        .collect()
}

fn filtered_off_cpu_flat<'a>(
    entries: &'a [OffCpuWaitEntry],
    scope: FrameScope,
    query: &str,
) -> Vec<&'a OffCpuWaitEntry> {
    entries
        .iter()
        .filter(|e| scope == FrameScope::AllFrames || !is_kernel_module(&e.module))
        .filter(|e| matches_query(query, &e.name, &e.module, e.top_waker.as_deref()))
        .collect()
}

fn tree_subtree_matches(node: &CallTreeNode, scope: FrameScope, query: &str) -> bool {
    let self_ok = (scope == FrameScope::AllFrames
        || (!node.is_kernel && !is_kernel_module(&node.module)))
        && matches_query(query, &node.name, &node.module, node.top_waker.as_deref());
    self_ok
        || node
            .children
            .iter()
            .any(|child| tree_subtree_matches(child, scope, query))
}

fn flatten_visible_tree<'a>(
    roots: &'a [CallTreeNode],
    scope: FrameScope,
    query: &str,
    collapsed_nodes: &BTreeSet<String>,
) -> Vec<VisibleTreeRow<'a>> {
    let mut rows = Vec::new();
    for (idx, root) in roots.iter().enumerate() {
        let path_id = format!("{idx}:{}", root.key);
        push_tree_rows(root, path_id, 0, scope, query, collapsed_nodes, &mut rows);
    }
    rows
}

fn push_tree_rows<'a>(
    node: &'a CallTreeNode,
    path_id: String,
    depth: usize,
    scope: FrameScope,
    query: &str,
    collapsed_nodes: &BTreeSet<String>,
    out: &mut Vec<VisibleTreeRow<'a>>,
) {
    if !tree_subtree_matches(node, scope, query) {
        return;
    }
    let skip_kernel_frame =
        scope == FrameScope::UserOnly && (node.is_kernel || is_kernel_module(&node.module));
    if skip_kernel_frame {
        for (idx, child) in node.children.iter().enumerate() {
            let child_path = format!("{path_id}/{idx}:{}", child.key);
            push_tree_rows(child, child_path, depth, scope, query, collapsed_nodes, out);
        }
        return;
    }
    let has_visible_children = node
        .children
        .iter()
        .any(|child| tree_subtree_matches(child, scope, query));
    let collapsed = has_visible_children && collapsed_nodes.contains(&path_id);
    out.push(VisibleTreeRow {
        path_id: path_id.clone(),
        depth,
        has_children: has_visible_children,
        collapsed,
        node,
    });
    if !collapsed {
        for (idx, child) in node.children.iter().enumerate() {
            let child_path = format!("{path_id}/{idx}:{}", child.key);
            push_tree_rows(
                child,
                child_path,
                depth + 1,
                scope,
                query,
                collapsed_nodes,
                out,
            );
        }
    }
}

fn tier_tag(tier: SymbolTier) -> &'static str {
    match tier {
        SymbolTier::Pdb => "PDB",
        SymbolTier::PeExport => "EXP",
        SymbolTier::SidecarMap => "MAP",
        SymbolTier::Pdata => "PD",
        SymbolTier::Raw => "RAW",
    }
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_owned();
    }
    if max_chars <= 1 {
        return s.chars().take(max_chars).collect();
    }
    let mut out: String = s.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::app::{AppInit, Tab};
    use crossterm::event::KeyModifiers;
    use ratatui::{backend::TestBackend, Terminal};
    use zen2top_platform::{core::config::Zen2Config, headless::ProfilerSummary};

    fn make_app(target: TargetState) -> App {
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

    fn populated_snapshot() -> ProfilerSnapshot {
        let on_cpu = vec![
            ProfilerFunctionEntry {
                module: "engine.exe".into(),
                name: "simulate_physics".into(),
                tier: SymbolTier::Pdb,
                self_pct: 62.5,
                samples: 500,
            },
            ProfilerFunctionEntry {
                module: "kernel".into(),
                name: "kernel!0xFFFFF8001234".into(),
                tier: SymbolTier::Raw,
                self_pct: 37.5,
                samples: 300,
            },
        ];
        let off_cpu = vec![OffCpuWaitEntry {
            module: "engine.exe".into(),
            name: "Mutex::lock_slow".into(),
            blocked_ms: 142.5,
            wakes: 19,
            top_waker: Some("worker_unlock (TID 88)".into()),
        }];
        let on_tree = vec![CallTreeNode {
            key: "engine.exe!0x1000".into(),
            module: "engine.exe".into(),
            name: "main_loop".into(),
            tier: SymbolTier::Pdb,
            is_kernel: false,
            self_value: 0.0,
            total_value: 500.0,
            self_pct: 0.0,
            total_pct: 62.5,
            samples_or_wakes: 0,
            top_waker: None,
            children: vec![CallTreeNode {
                key: "engine.exe!0x2000".into(),
                module: "engine.exe".into(),
                name: "simulate_physics".into(),
                tier: SymbolTier::Pdb,
                is_kernel: false,
                self_value: 500.0,
                total_value: 500.0,
                self_pct: 62.5,
                total_pct: 62.5,
                samples_or_wakes: 500,
                top_waker: None,
                children: Vec::new(),
            }],
        }];
        ProfilerSnapshot {
            status: EtwProfilerStatus::Running,
            target_pid: Some(4321),
            on_cpu_samples: 800,
            off_cpu_events: 19,
            off_cpu_total_ms: 142.5,
            stack_walks_matched: 790,
            events_lost: 0,
            node_count: 14,
            node_cap: 20_000,
            node_cap_hit: false,
            stack_walk_enabled: true,
            on_cpu_flat: on_cpu.clone(),
            off_cpu_flat: off_cpu.clone(),
            on_cpu_tree: on_tree,
            off_cpu_tree: Vec::new(),
            summary: ProfilerSummary {
                on_cpu_top: on_cpu,
                off_cpu_top: off_cpu,
            },
        }
    }

    #[test]
    fn idle_attached_view_is_borderless_and_never_fabricates_samples() {
        let app = make_app(TargetState::Attached {
            pid: 4321,
            name: "fixture.exe".into(),
        });
        let text = render_text(&app, 90, 12);
        for expected in [
            "ETW: IDLE",
            "On-CPU",
            "Flat",
            "PID 4321 │ fixture.exe",
            "Live ETW On/Off-CPU",
            "AMDuProfCLI IBS burst",
        ] {
            assert!(text.contains(expected), "{text}");
        }
        for forbidden in ["0.0%", "--", "┌", "┐", "└", "┘"] {
            assert!(!text.contains(forbidden), "{text}");
        }
    }

    #[test]
    fn degraded_state_renders_honest_reason_without_synthetic_rows() {
        let mut app = make_app(TargetState::Attached {
            pid: 4321,
            name: "fixture.exe".into(),
        });
        app.snapshot.profiler = Some(ProfilerSnapshot::degraded(
            Some(4321),
            20_000,
            "ERROR_ACCESS_DENIED",
        ));
        let text = render_text(&app, 90, 10);
        assert!(text.contains("DEGRADED"), "{text}");
        assert!(text.contains("ERROR_ACCESS_DENIED"), "{text}");
        assert!(text.contains("No synthetic samples shown"), "{text}");
        assert!(!text.contains("┌"), "{text}");
    }

    #[test]
    fn populated_views_toggle_on_off_cpu_flat_tree_scope_and_filter() {
        let mut app = make_app(TargetState::Attached {
            pid: 4321,
            name: "engine.exe".into(),
        });
        app.snapshot.profiler = Some(populated_snapshot());
        app.profiler_ui.etw_active = true;

        // 1. Default On-CPU Flat table shows both user and kernel rows.
        let flat_on = render_text(&app, 100, 12);
        assert!(flat_on.contains("CAPTURING"), "{flat_on}");
        assert!(flat_on.contains("simulate_physics"), "{flat_on}");
        assert!(flat_on.contains("62.5%"), "{flat_on}");
        assert!(flat_on.contains("kernel!0xFFFFF8001234"), "{flat_on}");
        assert!(!flat_on.contains("┌"), "{flat_on}");

        // 2. Scope toggle (`t`) filters out kernel frames in User-Only mode.
        let mut cmds = Vec::new();
        assert!(handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE),
            &mut cmds
        ));
        assert_eq!(app.profiler_ui.scope, FrameScope::UserOnly);
        let user_only = render_text(&app, 100, 12);
        assert!(user_only.contains("simulate_physics"), "{user_only}");
        assert!(!user_only.contains("kernel!0xFFFFF8001234"), "{user_only}");

        // 3. Layout toggle (`v`) switches to Call Tree and Enter collapses branch.
        assert!(handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE),
            &mut cmds
        ));
        let tree_expanded = render_text(&app, 100, 12);
        assert!(tree_expanded.contains("▾ main_loop"), "{tree_expanded}");
        assert!(
            tree_expanded.contains("· simulate_physics"),
            "{tree_expanded}"
        );
        assert!(handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &mut cmds
        ));
        let tree_collapsed = render_text(&app, 100, 12);
        assert!(tree_collapsed.contains("▸ main_loop"), "{tree_collapsed}");
        assert!(
            !tree_collapsed.contains("simulate_physics"),
            "{tree_collapsed}"
        );

        // 4. Domain toggle (`o`) + Flat (`v`) shows Off-CPU waits and waker.
        assert!(handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE),
            &mut cmds
        ));
        assert!(handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('o'), KeyModifiers::NONE),
            &mut cmds
        ));
        let flat_off = render_text(&app, 100, 12);
        assert!(flat_off.contains("Off-CPU"), "{flat_off}");
        assert!(flat_off.contains("Mutex::lock_slow"), "{flat_off}");
        assert!(flat_off.contains("142.5ms"), "{flat_off}");
        assert!(flat_off.contains("worker_unlock"), "{flat_off}");

        // 5. `e` and `r` emit worker commands when attached.
        assert!(handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE),
            &mut cmds
        ));
        assert!(handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE),
            &mut cmds
        ));
        assert_eq!(
            cmds,
            vec![
                WorkerCommand::ToggleEtwProfiler,
                WorkerCommand::ClearEtwProfiler
            ]
        );
    }

    #[test]
    fn detached_e_key_refuses_capture_and_narrow_viewports_stay_safe() {
        let mut app = make_app(TargetState::SystemWide);
        let mut cmds = Vec::new();
        assert!(handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE),
            &mut cmds
        ));
        assert!(cmds.is_empty());
        assert!(app
            .status_message
            .as_deref()
            .is_some_and(|m| m.contains("Attach a target")));

        for (w, h) in [(16, 1), (24, 2), (30, 4)] {
            let rendered = render_text(&app, w, h);
            assert!(!rendered.is_empty());
        }
    }

    #[test]
    fn inline_filter_intercepts_global_keys_and_target_change_resets_profiler() {
        use crate::ui::app::WorkerEvent;

        let mut app = make_app(TargetState::Attached {
            pid: 4321,
            name: "engine.exe".into(),
        });
        app.apply_worker_event(WorkerEvent::EtwProfilerUpdated(Box::new(
            populated_snapshot(),
        )));
        assert!(app.profiler_ui.etw_active);
        assert!(app.snapshot.profiler.is_some());

        // Enter filter mode via `/` and type 'q' (must NOT quit!).
        let cmds = app.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
        assert!(cmds.is_empty());
        assert!(app.profiler_ui.filter_active);

        let cmds = app.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));
        assert!(cmds.is_empty());
        assert!(!app.should_quit);
        assert_eq!(app.profiler_ui.filter_query, "q");

        // Confirm filter with Enter, then clear with Esc.
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(!app.profiler_ui.filter_active);
        assert_eq!(app.profiler_ui.filter_query, "q");

        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(app.profiler_ui.filter_query.is_empty());

        // Target change resets ETW active state and discards old target's snapshot.
        app.apply_worker_event(WorkerEvent::TargetChanged {
            target: TargetState::SystemWide,
            affinity_mask: None,
            ifeo_target: None,
        });
        assert!(!app.profiler_ui.etw_active);
        assert!(app.snapshot.profiler.is_none());
    }
}
