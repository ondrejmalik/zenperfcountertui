//! Tab 7/8 dual-engine profiler view: live zero-PMC ETW On-CPU / Off-CPU profiler
//! (`G-21`) unified with on-demand serialized `AMDuProfCLI` IBS/stall bursts (`G-23`).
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
    live::CoordinatedBurstOutcome,
    pmu::{
        uprof_burst::{
            clamp_burst_duration, BurstPhase, BurstProgress, IbsBurstReport, IbsHotFunction,
            DEFAULT_BURST_DURATION_SEC, MAX_BURST_DURATION_SEC, MIN_BURST_DURATION_SEC,
        },
        BurstKind, BurstRequest,
    },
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

/// Active keyboard scroll focus when both ETW and IBS panes have content (`s` switches).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProfilerFocus {
    #[default]
    Etw,
    Ibs,
}

impl ProfilerFocus {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Etw => "ETW",
            Self::Ibs => "IBS",
        }
    }

    pub const fn toggle(self) -> Self {
        match self {
            Self::Etw => Self::Ibs,
            Self::Ibs => Self::Etw,
        }
    }
}

/// Encapsulated UI state for Tab 7 ETW profiling and pane focus.
#[derive(Debug, Clone, Default)]
pub struct ProfilerUiState {
    pub domain: ProfilerDomain,
    pub domain_user_selected: bool,
    pub layout: ProfilerLayout,
    pub scope: FrameScope,
    pub focus: ProfilerFocus,
    pub etw_active: bool,
    pub filter_active: bool,
    pub filter_query: String,
    pub selected_row: usize,
    pub collapsed_nodes: BTreeSet<String>,
}

impl ProfilerUiState {
    pub fn sync_from_snapshot(&mut self, snapshot: &ProfilerSnapshot) {
        self.etw_active = snapshot.status.is_running();
        if !self.domain_user_selected
            && self.domain == ProfilerDomain::OnCpu
            && snapshot.on_cpu_samples == 0
            && snapshot.off_cpu_events > 0
        {
            self.domain = ProfilerDomain::OffCpu;
            self.selected_row = 0;
        }
    }

    pub fn reset_for_target_change(&mut self) {
        self.domain = ProfilerDomain::OnCpu;
        self.domain_user_selected = false;
        self.etw_active = false;
        self.filter_active = false;
        self.filter_query.clear();
        self.selected_row = 0;
        self.collapsed_nodes.clear();
        self.focus = ProfilerFocus::Etw;
    }
}

/// Encapsulated UI state for on-demand `AMDuProfCLI` IBS / hardware-stall bursts.
#[derive(Debug, Clone)]
pub struct IbsBurstUiState {
    pub selected_kind: BurstKind,
    pub duration_sec: u64,
    pub active: Option<BurstProgress>,
    pub last_report: Option<IbsBurstReport>,
    pub last_error: Option<String>,
    pub last_pcm_note: Option<String>,
    pub selected_row: usize,
}

impl Default for IbsBurstUiState {
    fn default() -> Self {
        Self {
            selected_kind: BurstKind::IbsOp,
            duration_sec: DEFAULT_BURST_DURATION_SEC,
            active: None,
            last_report: None,
            last_error: None,
            last_pcm_note: None,
            selected_row: 0,
        }
    }
}

impl IbsBurstUiState {
    pub fn cycle_kind(&mut self) -> BurstKind {
        self.selected_kind = self.selected_kind.next();
        self.selected_kind
    }

    pub fn toggle_duration(&mut self) -> u64 {
        self.duration_sec = if self.duration_sec <= MIN_BURST_DURATION_SEC {
            MAX_BURST_DURATION_SEC
        } else {
            MIN_BURST_DURATION_SEC
        };
        self.duration_sec
    }

    pub fn apply_progress(&mut self, progress: BurstProgress) {
        self.active = Some(progress);
        self.last_error = None;
    }

    pub fn apply_finished(&mut self, outcome: CoordinatedBurstOutcome) -> String {
        self.active = None;
        self.selected_row = 0;
        self.last_pcm_note = if let Some(err) = &outcome.pcm_resume_error {
            Some(format!("PCM resume failed: {err}"))
        } else if outcome.pcm_was_running && outcome.pcm_resumed {
            Some("Live PCM resumed".to_owned())
        } else {
            None
        };

        match outcome.report {
            Ok(report) => {
                let summary = report.to_burst_result().summary;
                self.last_error = None;
                self.last_report = Some(report);
                if let Some(err) = outcome.pcm_resume_error {
                    format!("{summary} (PCM resume warning: {err})")
                } else if outcome.pcm_was_running && outcome.pcm_resumed {
                    format!("{summary}; live PCM resumed.")
                } else {
                    summary
                }
            }
            Err(err) => {
                self.last_error = Some(err.clone());
                if let Some(resume_err) = outcome.pcm_resume_error {
                    format!("{err}; PCM resume also failed: {resume_err}")
                } else if outcome.pcm_was_running && outcome.pcm_resumed {
                    format!("{err} (live PCM resumed)")
                } else {
                    err
                }
            }
        }
    }

    pub fn clear_results(&mut self) {
        self.last_report = None;
        self.last_error = None;
        self.last_pcm_note = None;
        self.selected_row = 0;
    }

    pub fn reset_for_target_change(&mut self) {
        self.active = None;
        self.clear_results();
    }

    pub fn has_content(&self) -> bool {
        self.active.is_some() || self.last_error.is_some() || self.last_report.is_some()
    }

    pub fn hot_function_count(&self) -> usize {
        self.last_report
            .as_ref()
            .map_or(0, |report| report.hot_functions.len())
    }
}

pub(super) struct VisibleTreeRow<'a> {
    pub(super) path_id: String,
    pub(super) depth: usize,
    pub(super) has_children: bool,
    pub(super) collapsed: bool,
    pub(super) node: &'a CallTreeNode,
}

pub(super) fn has_etw_content(app: &App) -> bool {
    app.snapshot.profiler.as_ref().is_some_and(|s| {
        s.status.is_running()
            || s.status.degraded_reason().is_some()
            || s.on_cpu_samples > 0
            || s.off_cpu_events > 0
    })
}

pub(super) fn effective_focus(app: &App) -> ProfilerFocus {
    let etw_rows = visible_row_count(app);
    let ibs_rows = app.ibs_burst.hot_function_count();
    match (etw_rows > 0, ibs_rows > 0) {
        (true, true) => app.profiler_ui.focus,
        (true, false) => ProfilerFocus::Etw,
        (false, true) => ProfilerFocus::Ibs,
        (false, false) => {
            if app.ibs_burst.has_content() && !has_etw_content(app) {
                ProfilerFocus::Ibs
            } else {
                app.profiler_ui.focus
            }
        }
    }
}

/// Handles unified Tab 7/8 keyboard events. Returns `true` when the key is consumed.
///
/// Keybinding contract (conflict-free across ETW + IBS):
/// - `e`: toggle live zero-PMC ETW profiler (attached PID)
/// - `o`: toggle ETW On-CPU / Off-CPU domain
/// - `v`: toggle ETW Flat / Call Tree layout
/// - `t`: toggle ETW All / User frame scope
/// - `/`: inline filter (ETW rows)
/// - `f`: run on-demand serialized AMDuProfCLI IBS/stall burst
/// - `M`: cycle IBS burst mode (IBS Op / DRAM-L3 / Branch / L2 TLB)
/// - `l`: toggle IBS burst duration (5s / 10s)
/// - `s`: switch scroll focus between ETW and IBS panes when both have content
/// - `r`: clear profiler samples and completed IBS burst results
/// - `j`/`k` (`Down`/`Up`): scroll the active/focused pane
/// - `Enter`/`Left`/`Right`: collapse/expand selected call-tree node (ETW Call Tree)
/// - `Esc`: cancel filter input -> cancel active IBS burst -> clear active filter
pub fn handle_key(app: &mut App, key: KeyEvent, cmds: &mut Vec<WorkerCommand>) -> bool {
    if app.profiler_ui.filter_active {
        return handle_filter_key(app, key);
    }

    match key.code {
        KeyCode::Char('r') => {
            let had_etw = app.snapshot.profiler.is_some()
                || app.profiler_ui.etw_active
                || app.target.is_attached();
            let had_ibs = app.ibs_burst.last_report.is_some() || app.ibs_burst.last_error.is_some();
            app.profiler_ui.selected_row = 0;
            app.profiler_ui.domain_user_selected = false;
            app.profiler_ui.collapsed_nodes.clear();
            app.profiler_ui.filter_query.clear();
            app.ibs_burst.clear_results();
            if had_etw {
                cmds.push(WorkerCommand::ClearEtwProfiler);
            }
            let notice = match (had_etw, had_ibs) {
                (true, true) => "Cleared ETW profiler samples and hardware burst results.",
                (false, true) => "Cleared hardware burst results.",
                _ => "Clearing ETW profiler samples...",
            };
            app.set_status(notice);
            return true;
        }
        KeyCode::Char('s') => {
            if has_etw_content(app) && app.ibs_burst.has_content() {
                app.profiler_ui.focus = app.profiler_ui.focus.toggle();
                app.set_status(format!(
                    "Profiler scroll focus: {}",
                    app.profiler_ui.focus.label()
                ));
                return true;
            }
            return false;
        }
        KeyCode::Char('j') | KeyCode::Down => {
            match effective_focus(app) {
                ProfilerFocus::Etw => {
                    let count = visible_row_count(app);
                    if count > 0 {
                        app.profiler_ui.selected_row =
                            (app.profiler_ui.selected_row + 1).min(count.saturating_sub(1));
                    }
                }
                ProfilerFocus::Ibs => {
                    let count = app.ibs_burst.hot_function_count();
                    if count > 0 {
                        app.ibs_burst.selected_row =
                            (app.ibs_burst.selected_row + 1).min(count.saturating_sub(1));
                    }
                }
            }
            return true;
        }
        KeyCode::Char('k') | KeyCode::Up => {
            match effective_focus(app) {
                ProfilerFocus::Etw => {
                    app.profiler_ui.selected_row = app.profiler_ui.selected_row.saturating_sub(1);
                }
                ProfilerFocus::Ibs => {
                    app.ibs_burst.selected_row = app.ibs_burst.selected_row.saturating_sub(1);
                }
            }
            return true;
        }
        KeyCode::Esc => {
            if app.ibs_burst.active.is_some() {
                app.set_status("Cancelling hardware burst and resuming live PCM...");
                cmds.push(WorkerCommand::CancelHardwareBurst);
                return true;
            }
            if !app.profiler_ui.filter_query.is_empty() {
                app.profiler_ui.filter_query.clear();
                app.profiler_ui.selected_row = 0;
                return true;
            }
            return false;
        }
        _ => {}
    }

    if handle_etw_key(app, key, cmds) {
        return true;
    }
    handle_ibs_burst_key(app, key, cmds)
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
            app.profiler_ui.focus = ProfilerFocus::Etw;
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
            app.profiler_ui.focus = ProfilerFocus::Etw;
            app.profiler_ui.domain = app.profiler_ui.domain.toggle();
            app.profiler_ui.domain_user_selected = true;
            app.profiler_ui.selected_row = 0;
            app.set_status(format!("Profiler view: {}", app.profiler_ui.domain.label()));
            true
        }
        KeyCode::Char('v') => {
            app.profiler_ui.focus = ProfilerFocus::Etw;
            app.profiler_ui.layout = app.profiler_ui.layout.toggle();
            app.profiler_ui.selected_row = 0;
            app.set_status(format!(
                "Profiler layout: {}",
                app.profiler_ui.layout.label()
            ));
            true
        }
        KeyCode::Char('t') => {
            app.profiler_ui.focus = ProfilerFocus::Etw;
            app.profiler_ui.scope = app.profiler_ui.scope.toggle();
            app.profiler_ui.selected_row = 0;
            app.set_status(format!(
                "Profiler frame scope: {}",
                app.profiler_ui.scope.label()
            ));
            true
        }
        KeyCode::Char('/') => {
            app.profiler_ui.focus = ProfilerFocus::Etw;
            app.profiler_ui.filter_active = true;
            true
        }
        KeyCode::Enter | KeyCode::Right | KeyCode::Left
            if app.profiler_ui.layout == ProfilerLayout::CallTree
                && effective_focus(app) == ProfilerFocus::Etw =>
        {
            toggle_selected_tree_node(app, key.code);
            true
        }
        _ => false,
    }
}

/// Handles IBS/stall hardware burst controls on Tab 7/8.
pub fn handle_ibs_burst_key(app: &mut App, key: KeyEvent, cmds: &mut Vec<WorkerCommand>) -> bool {
    match key.code {
        KeyCode::Char('f') => {
            if app.ibs_burst.active.is_some() {
                app.set_status("Hardware burst already running (Esc to cancel).");
                return true;
            }
            if app.contention.is_some() {
                app.set_status("PMCs locked by another profiler; press u to unlock before burst.");
                return true;
            }
            let pid = match &app.target {
                TargetState::Attached { pid, .. } => Some(*pid),
                TargetState::Waiting { name } => {
                    app.set_status(format!(
                        "Waiting for {name}; attach or detach (d) before running a burst."
                    ));
                    return true;
                }
                TargetState::SystemWide => None,
            };
            let duration_sec = clamp_burst_duration(app.ibs_burst.duration_sec);
            let kind = app.ibs_burst.selected_kind;
            app.profiler_ui.focus = ProfilerFocus::Ibs;
            app.ibs_burst.apply_progress(BurstProgress {
                kind,
                phase: BurstPhase::PausingPcm,
                duration_sec,
                elapsed_sec: 0,
                remaining_sec: duration_sec,
                pid,
            });
            app.burst_remaining = Some((
                format!(
                    "{} ({})",
                    kind.short_label(),
                    BurstPhase::PausingPcm.label()
                ),
                duration_sec,
            ));
            let scope = pid.map_or_else(|| "system-wide".to_owned(), |p| format!("PID {p}"));
            app.set_status(format!(
                "Starting {} burst ({duration_sec}s, {scope}); pausing live PCM...",
                kind.short_label()
            ));
            cmds.push(WorkerCommand::StartHardwareBurst(BurstRequest {
                kind,
                pid,
                duration_sec,
            }));
            true
        }
        KeyCode::Char('M') => {
            if app.ibs_burst.active.is_some() {
                app.set_status("Cannot change burst mode while burst is running.");
                return true;
            }
            let next = app.ibs_burst.cycle_kind();
            app.set_status(format!("Hardware burst mode: {}", next.label()));
            true
        }
        KeyCode::Char('l') => {
            if app.ibs_burst.active.is_some() {
                app.set_status("Cannot change burst duration while burst is running.");
                return true;
            }
            let secs = app.ibs_burst.toggle_duration();
            app.set_status(format!("Hardware burst duration: {secs}s"));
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

/// Unified Tab 7/8 borderless renderer combining ETW On/Off-CPU and IBS Hardware Burst.
pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    with_text_arena(|arena| render_unified(arena, frame, area, app));
}

fn render_unified(arena: &Bump, frame: &mut Frame, area: Rect, app: &App) {
    if area.height == 0 || area.width == 0 {
        return;
    }

    let snapshot = app.snapshot.profiler.as_ref();
    let etw_present = has_etw_content(app);
    let ibs_present = app.ibs_burst.has_content();

    let header_line = build_unified_header_line(arena, app, snapshot, area.width);
    if area.height == 1 {
        frame.render_widget(Paragraph::new(vec![header_line]).style(Theme::bg()), area);
        return;
    }

    let target_line = build_target_summary_line(arena, app, snapshot, etw_present && ibs_present);
    if area.height == 2 {
        frame.render_widget(
            Paragraph::new(vec![header_line, target_line]).style(Theme::bg()),
            area,
        );
        return;
    }

    let header_area = Rect::new(area.x, area.y, area.width, 2);
    frame.render_widget(
        Paragraph::new(vec![header_line, target_line]).style(Theme::bg()),
        header_area,
    );

    let (body_y, body_h) = if area.height >= 4 {
        render_h_rule(frame, Rect::new(area.x, area.y + 2, area.width, 1));
        (area.y + 3, area.height - 3)
    } else {
        (area.y + 2, area.height - 2)
    };
    let body = Rect::new(area.x, body_y, area.width, body_h);
    if body.height == 0 {
        return;
    }

    match (etw_present, ibs_present) {
        (false, false) => render_idle_guide(arena, frame, body, app),
        (true, false) => {
            if body.height >= 8 {
                let etw_h = body.height - 2;
                render_etw_section(
                    arena,
                    frame,
                    Rect::new(body.x, body.y, body.width, etw_h),
                    app,
                );
                render_h_rule(frame, Rect::new(body.x, body.y + etw_h, body.width, 1));
                render_compact_ibs_strip(
                    arena,
                    frame,
                    Rect::new(body.x, body.y + etw_h + 1, body.width, 1),
                    app,
                );
            } else {
                render_etw_section(arena, frame, body, app);
            }
        }
        (false, true) => {
            if body.height >= 8 && app.ibs_burst.active.is_none() {
                let ibs_h = body.height - 2;
                render_ibs_burst_section(
                    arena,
                    frame,
                    Rect::new(body.x, body.y, body.width, ibs_h),
                    app,
                );
                render_h_rule(frame, Rect::new(body.x, body.y + ibs_h, body.width, 1));
                render_compact_etw_strip(
                    arena,
                    frame,
                    Rect::new(body.x, body.y + ibs_h + 1, body.width, 1),
                    app,
                );
            } else {
                render_ibs_burst_section(arena, frame, body, app);
            }
        }
        (true, true) => {
            if body.height < 8 {
                if app.ibs_burst.active.is_some() || effective_focus(app) == ProfilerFocus::Ibs {
                    render_ibs_burst_section(arena, frame, body, app);
                } else {
                    render_etw_section(arena, frame, body, app);
                }
            } else if app.ibs_burst.active.is_some() {
                // Active burst countdown pinned at top, live ETW continues below.
                let ibs_h = 2u16.min(body.height.saturating_sub(4));
                let etw_h = body.height - ibs_h - 1;
                render_ibs_burst_section(
                    arena,
                    frame,
                    Rect::new(body.x, body.y, body.width, ibs_h),
                    app,
                );
                render_h_rule(frame, Rect::new(body.x, body.y + ibs_h, body.width, 1));
                render_etw_section(
                    arena,
                    frame,
                    Rect::new(body.x, body.y + ibs_h + 1, body.width, etw_h),
                    app,
                );
            } else {
                let usable = body.height - 1;
                let etw_h = ((u32::from(usable) * 55) / 100).max(4) as u16;
                let etw_h = etw_h.min(usable.saturating_sub(3));
                let ibs_h = usable - etw_h;
                render_etw_section(
                    arena,
                    frame,
                    Rect::new(body.x, body.y, body.width, etw_h),
                    app,
                );
                render_h_rule(frame, Rect::new(body.x, body.y + etw_h, body.width, 1));
                render_ibs_burst_section(
                    arena,
                    frame,
                    Rect::new(body.x, body.y + etw_h + 1, body.width, ibs_h),
                    app,
                );
            }
        }
    }
}

fn build_unified_header_line<'a>(
    arena: &'a Bump,
    app: &'a App,
    snapshot: Option<&'a ProfilerSnapshot>,
    width: u16,
) -> Line<'a> {
    let status = snapshot.map_or(&EtwProfilerStatus::Idle, |s| &s.status);
    let has_captured = snapshot.is_some_and(|s| s.on_cpu_samples > 0 || s.off_cpu_events > 0);
    let (etw_label, etw_style) = match status {
        EtwProfilerStatus::Running => ("CAPTURING", Theme::green()),
        EtwProfilerStatus::Degraded { .. } => ("DEGRADED", Theme::red()),
        EtwProfilerStatus::Idle if has_captured => ("CAPTURED", Theme::fg_style()),
        EtwProfilerStatus::Idle => ("IDLE", Theme::dim()),
    };

    let (ibs_label, ibs_style) = if let Some(progress) = &app.ibs_burst.active {
        let label = match progress.phase {
            BurstPhase::PausingPcm => "PAUSING PCM",
            BurstPhase::Collecting => text!(arena, "COLLECTING {}s", progress.remaining_sec),
            BurstPhase::Reporting => text!(arena, "REPORTING {}s", progress.elapsed_sec),
            BurstPhase::ResumingPcm => "RESUMING PCM",
        };
        (label, Theme::cyan())
    } else if app.ibs_burst.last_error.is_some() {
        ("DEGRADED", Theme::yellow())
    } else if let Some(report) = &app.ibs_burst.last_report {
        (
            text!(
                arena,
                "{} ({}s)",
                report.kind.short_label(),
                report.clamped_duration_sec
            ),
            Theme::fg_style(),
        )
    } else {
        (
            text!(
                arena,
                "{} {}s",
                app.ibs_burst.selected_kind.short_label(),
                app.ibs_burst.duration_sec
            ),
            Theme::dim(),
        )
    };

    if width >= 78 {
        let domain = app.profiler_ui.domain.label();
        let layout = app.profiler_ui.layout.label();
        let scope = app.profiler_ui.scope.label();
        Line::from(vec![
            Span::styled(" Profiler │ ETW: ", Theme::bright()),
            Span::styled(etw_label, etw_style),
            Span::styled(
                text!(arena, " ({domain} {layout} {scope}) │ IBS: "),
                Theme::fg_style(),
            ),
            Span::styled(ibs_label, ibs_style),
        ])
    } else if width >= 40 {
        Line::from(vec![
            Span::styled(" Profiler │ ETW ", Theme::bright()),
            Span::styled(etw_label, etw_style),
            Span::styled(" │ IBS ", Theme::fg_style()),
            Span::styled(ibs_label, ibs_style),
        ])
    } else {
        Line::from(vec![
            Span::styled(" Prof ", Theme::bright()),
            Span::styled(etw_label, etw_style),
        ])
    }
}

fn render_idle_guide(arena: &Bump, frame: &mut Frame, area: Rect, app: &App) {
    let mut lines: Vec<Line<'_>> = Vec::new();
    let max_rows = usize::from(area.height);

    if app.target.is_attached() {
        lines.push(Line::from(vec![
            Span::styled(" Live ETW On/Off-CPU", Theme::bright()),
            Span::styled(
                " │ e Start (zero PMCs) · o On/Off · v Flat/Tree · t Scope",
                Theme::dim(),
            ),
        ]));
    } else {
        lines.push(Line::from(vec![
            Span::styled(" Live ETW On/Off-CPU", Theme::bright()),
            Span::styled(
                " │ Attach a target process (p) then press e (zero PMCs)",
                Theme::dim(),
            ),
        ]));
    }
    if lines.len() < max_rows {
        lines.push(Line::styled(
            "   On-CPU: SampledProfile + StackWalk hotspots and call trees",
            Theme::dim(),
        ));
    }
    if lines.len() < max_rows {
        lines.push(Line::styled(
            "   Off-CPU: CSwitch wait durations and ReadyThread waker attribution",
            Theme::dim(),
        ));
    }
    if lines.len() + 2 <= max_rows {
        lines.push(Line::default());
    }
    if lines.len() < max_rows {
        lines.push(Line::from(vec![
            Span::styled(" AMDuProfCLI Hardware Burst", Theme::bright()),
            Span::styled(
                text!(
                    arena,
                    " │ Mode: {} ({}s) │ f Run · M Mode · l 5/10s",
                    app.ibs_burst.selected_kind.label(),
                    app.ibs_burst.duration_sec
                ),
                Theme::fg_style(),
            ),
        ]));
    }
    if lines.len() < max_rows {
        lines.push(Line::styled(
            "   Serialized via PmuCoordinator (live PCM pauses and resumes automatically).",
            Theme::dim(),
        ));
    }
    if lines.len() < max_rows {
        lines.push(Line::styled(
            "   Load latency, cache misses, branch mispredicts, and L2 TLB walks.",
            Theme::dim(),
        ));
    }
    frame.render_widget(Paragraph::new(lines).style(Theme::bg()), area);
}

fn render_compact_ibs_strip(arena: &Bump, frame: &mut Frame, area: Rect, app: &App) {
    let line = Line::from(vec![
        Span::styled(" IBS Burst ", Theme::bright()),
        Span::styled(
            text!(
                arena,
                "│ {} ({}s) │ f Run · M Mode · l 5/10s",
                app.ibs_burst.selected_kind.label(),
                app.ibs_burst.duration_sec
            ),
            Theme::dim(),
        ),
    ]);
    frame.render_widget(Paragraph::new(vec![line]).style(Theme::bg()), area);
}

fn render_compact_etw_strip(_arena: &Bump, frame: &mut Frame, area: Rect, app: &App) {
    let hint = if app.target.is_attached() {
        "│ IDLE │ e Start (zero PMCs) · o On/Off · v Flat/Tree"
    } else {
        "│ IDLE │ p Attach process, then e Start (zero PMCs)"
    };
    let line = Line::from(vec![
        Span::styled(" ETW Profiler ", Theme::bright()),
        Span::styled(hint, Theme::dim()),
    ]);
    frame.render_widget(Paragraph::new(vec![line]).style(Theme::bg()), area);
}

/// Modular Tab 7 ETW body renderer (renders ETW status, flat table, or call tree in `area`).
pub fn render_etw_section(arena: &Bump, frame: &mut Frame, area: Rect, app: &App) {
    if area.height == 0 || area.width == 0 {
        return;
    }

    let snapshot = app.snapshot.profiler.as_ref();
    let mut lines: Vec<Line<'_>> = Vec::new();
    render_etw_body(
        arena,
        app,
        snapshot,
        area.width,
        usize::from(area.height),
        &mut lines,
    );
    frame.render_widget(Paragraph::new(lines).style(Theme::bg()), area);
}

/// Renders the self-contained IBS/hardware-stall burst status and hot-function attribution table.
///
/// Follows §5.1 (`AG-06`): borderless monochrome-first layout, zero raw PMC hex codes,
/// zero nested boxes, and zero empty `--` walls.
pub fn render_ibs_burst_section(arena: &Bump, frame: &mut Frame, area: Rect, app: &App) {
    if area.height == 0 || area.width == 0 {
        return;
    }

    let state = &app.ibs_burst;
    let mut lines: Vec<Line<'_>> = Vec::new();

    if let Some(progress) = &state.active {
        let scope = progress
            .pid
            .map_or_else(|| "system-wide".to_owned(), |p| format!("PID {p}"));
        let detail = match progress.phase {
            BurstPhase::PausingPcm => text!(
                arena,
                "Pausing live PCM for {} ({}s, {scope})... │ Esc cancel",
                progress.kind.label(),
                progress.duration_sec
            ),
            BurstPhase::Collecting => text!(
                arena,
                "Collecting {} ({}s, {scope}) · {}s remaining │ Esc cancel",
                progress.kind.label(),
                progress.duration_sec,
                progress.remaining_sec
            ),
            BurstPhase::Reporting => text!(
                arena,
                "Generating {} report ({scope}) · {}s elapsed │ Esc cancel",
                progress.kind.label(),
                progress.elapsed_sec
            ),
            BurstPhase::ResumingPcm => text!(
                arena,
                "Resuming live PCM after {} ({scope})...",
                progress.kind.label()
            ),
        };
        lines.push(Line::from(vec![
            Span::styled(" ACTIVE ", Theme::cyan()),
            Span::styled(detail, Theme::bright()),
        ]));
        if area.height >= 2 {
            let sub = match progress.phase {
                BurstPhase::Reporting => {
                    " Translating raw IBS data and resolving symbols via AMDuProfCLI (live PCM resumes on completion)."
                }
                _ => " Live AMDuProfPcm is paused via PmuCoordinator and will resume automatically.",
            };
            lines.push(Line::styled(sub, Theme::dim()));
        }
        frame.render_widget(Paragraph::new(lines).style(Theme::bg()), area);
        return;
    }

    if let Some(error) = &state.last_error {
        lines.push(Line::from(vec![
            Span::styled(" Burst degraded: ", Theme::yellow()),
            Span::styled(error.as_str(), Theme::fg_style()),
        ]));
        if let Some(note) = &state.last_pcm_note {
            lines.push(Line::styled(text!(arena, " {note}"), Theme::dim()));
        }
        if area.height >= 3 {
            lines.push(Line::styled(
                " Press f to retry, M to change mode, or l to toggle 5s/10s.",
                Theme::dim(),
            ));
        }
        frame.render_widget(Paragraph::new(lines).style(Theme::bg()), area);
        return;
    }

    let Some(report) = &state.last_report else {
        lines.push(Line::from(vec![
            Span::styled(" AMDuProfCLI Hardware Burst ", Theme::bright()),
            Span::styled(
                text!(
                    arena,
                    "│ Mode: {} │ Duration: {}s",
                    state.selected_kind.label(),
                    state.duration_sec
                ),
                Theme::fg_style(),
            ),
        ]));
        if area.height >= 2 {
            lines.push(Line::styled(
                " Press f to run a serialized 5-10s IBS/stall burst (live PCM pauses and resumes).",
                Theme::dim(),
            ));
        }
        if area.height >= 3 {
            lines.push(Line::styled(
                " Captures hot functions with load latency, cache misses, branch mispredicts, and L2 TLB walks.",
                Theme::dim(),
            ));
        }
        frame.render_widget(Paragraph::new(lines).style(Theme::bg()), area);
        return;
    };

    // Completed report summary header
    let scope = report
        .pid
        .map_or_else(|| "System-Wide".to_owned(), |p| format!("PID {p}"));
    let mut summary_parts = vec![
        format!(
            "{} ({}s, {scope})",
            report.kind.short_label(),
            report.clamped_duration_sec
        ),
        format!("{} samples", report.total_samples),
    ];
    if let Some(lat) = report.aggregate.avg_load_latency_cyc {
        summary_parts.push(format!("LdLat {lat:.0}c"));
    }
    if let Some(dc) = report.aggregate.dc_misses {
        summary_parts.push(format!("DC {dc}"));
    }
    if let Some(dram) = report.aggregate.dram_fills {
        summary_parts.push(format!("DRAM {dram}"));
    }
    if let Some(br) = report.aggregate.branch_mispredicts {
        summary_parts.push(format!("BrMisp {br}"));
    }
    if let Some(tlb) = report.aggregate.dtlb_l2_misses {
        summary_parts.push(format!("dTLB {tlb}"));
    }
    if let Some(itlb) = report.aggregate.itlb_l2_misses {
        summary_parts.push(format!("iTLB {itlb}"));
    }
    if let Some(note) = &state.last_pcm_note {
        summary_parts.push(note.clone());
    }
    let focus_tag = if has_etw_content(app) && effective_focus(app) == ProfilerFocus::Ibs {
        "▸ "
    } else {
        " "
    };
    lines.push(Line::styled(
        text!(arena, "{focus_tag}{}", summary_parts.join(" │ ")),
        Theme::bright(),
    ));

    if report.hot_functions.is_empty() {
        for warn in &report.warnings {
            lines.push(Line::styled(text!(arena, " {warn}"), Theme::yellow()));
        }
        if report.warnings.is_empty() {
            lines.push(Line::styled(
                " No hot functions reported for this burst window.",
                Theme::dim(),
            ));
        }
        frame.render_widget(Paragraph::new(lines).style(Theme::bg()), area);
        return;
    }

    if area.height < 3 {
        frame.render_widget(Paragraph::new(lines).style(Theme::bg()), area);
        return;
    }

    let show_stall_col = has_any_stall_detail(&report.hot_functions);
    let width = usize::from(area.width);
    let stall_w = if show_stall_col && width >= 72 { 24 } else { 0 };
    let mod_w = if width >= 54 { 16 } else { 0 };
    let fixed_w = 3
        + 8
        + 7
        + mod_w
        + stall_w
        + if mod_w > 0 { 2 } else { 0 }
        + if stall_w > 0 { 2 } else { 0 };
    let fn_w = width.saturating_sub(fixed_w).max(12);

    let header_row = format_table_header(arena, fn_w, mod_w, stall_w);
    lines.push(Line::styled(header_row, Theme::dim()));

    let visible_rows = usize::from(area.height).saturating_sub(2);
    let ibs_focused = effective_focus(app) == ProfilerFocus::Ibs;
    let selected = state
        .selected_row
        .min(report.hot_functions.len().saturating_sub(1));
    let scroll = selected.saturating_sub(visible_rows.saturating_sub(1));

    for (idx, func) in report
        .hot_functions
        .iter()
        .enumerate()
        .skip(scroll)
        .take(visible_rows)
    {
        let is_selected = ibs_focused && idx == selected;
        let marker = if idx == 0 {
            ">>"
        } else if is_selected {
            " >"
        } else {
            "  "
        };
        let fn_col = truncate_cell(&func.function, fn_w);
        let mod_col = if mod_w > 0 {
            truncate_cell(&func.module, mod_w)
        } else {
            String::new()
        };
        let stall_col = if stall_w > 0 {
            truncate_cell(&format_stall_summary(func), stall_w)
        } else {
            String::new()
        };
        let row_str = if mod_w > 0 && stall_w > 0 {
            text!(
                arena,
                "{marker} {fn_col:<fn_w$}  {mod_col:<mod_w$} {:>7} {:>5.1}%  {stall_col}",
                func.metrics.samples,
                func.metrics.sample_pct
            )
        } else if mod_w > 0 {
            text!(
                arena,
                "{marker} {fn_col:<fn_w$}  {mod_col:<mod_w$} {:>7} {:>5.1}%",
                func.metrics.samples,
                func.metrics.sample_pct
            )
        } else {
            text!(
                arena,
                "{marker} {fn_col:<fn_w$} {:>7} {:>5.1}%",
                func.metrics.samples,
                func.metrics.sample_pct
            )
        };
        let style = if is_selected {
            Theme::selected()
        } else if idx == 0 {
            Theme::row_hi()
        } else {
            Theme::fg_style()
        };
        lines.push(Line::styled(row_str, style));
    }

    frame.render_widget(Paragraph::new(lines).style(Theme::bg()), area);
}

fn has_any_stall_detail(rows: &[IbsHotFunction]) -> bool {
    rows.iter().any(|row| {
        let m = &row.metrics;
        m.avg_load_latency_cyc.is_some()
            || m.dc_misses.is_some()
            || m.dram_fills.is_some()
            || m.branch_mispredicts.is_some()
            || m.dtlb_l2_misses.is_some()
            || m.itlb_l2_misses.is_some()
    })
}

fn format_table_header(arena: &Bump, fn_w: usize, mod_w: usize, stall_w: usize) -> &str {
    if mod_w > 0 && stall_w > 0 {
        text!(
            arena,
            "   {:<fn_w$}  {:<mod_w$} {:>7} {:>6}  {}",
            "Function",
            "Module",
            "Samples",
            "Share",
            "Stall Attribution"
        )
    } else if mod_w > 0 {
        text!(
            arena,
            "   {:<fn_w$}  {:<mod_w$} {:>7} {:>6}",
            "Function",
            "Module",
            "Samples",
            "Share"
        )
    } else {
        text!(
            arena,
            "   {:<fn_w$} {:>7} {:>6}",
            "Function",
            "Samples",
            "Share"
        )
    }
}

fn build_target_summary_line<'a>(
    arena: &'a Bump,
    app: &'a App,
    snapshot: Option<&'a ProfilerSnapshot>,
    dual_active: bool,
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
            vec![Span::styled(" System-Wide (p to attach PID)", Theme::dim())]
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

    if dual_active {
        spans.push(Span::styled(
            text!(arena, " │ Focus: {} (s)", effective_focus(app).label()),
            Theme::dim(),
        ));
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
            if let Some(reason) = snapshot.and_then(|s| s.on_cpu_degraded_reason.as_deref()) {
                if body_rows >= 2 {
                    let note = compact_on_cpu_degraded_note(reason);
                    lines.push(Line::styled(
                        text!(
                            arena,
                            " {note} — capturing Off-CPU CSwitch/ReadyThread stacks"
                        ),
                        Theme::yellow(),
                    ));
                }
            } else if body_rows >= 2 {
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
        }
        return;
    }

    let snap = snapshot.expect("has_samples implies snapshot");
    let mut table_rows = body_rows;
    if let Some(reason) = snap.on_cpu_degraded_reason.as_deref() {
        if body_rows >= 3 {
            let note = compact_on_cpu_degraded_note(reason);
            let notice = match app.profiler_ui.domain {
                ProfilerDomain::OffCpu => {
                    text!(arena, " {note} — showing Off-CPU │ o toggle")
                }
                ProfilerDomain::OnCpu => {
                    text!(arena, " {note} — press o for Off-CPU")
                }
            };
            lines.push(Line::styled(notice, Theme::yellow()));
            table_rows = body_rows.saturating_sub(1);
        }
    }
    match app.profiler_ui.layout {
        ProfilerLayout::Flat => match app.profiler_ui.domain {
            ProfilerDomain::OnCpu => {
                render_on_cpu_flat_table(arena, app, snap, width, table_rows, lines);
            }
            ProfilerDomain::OffCpu => {
                render_off_cpu_flat_table(arena, app, snap, width, table_rows, lines);
            }
        },
        ProfilerLayout::CallTree => {
            render_call_tree(arena, app, snap, width, table_rows, lines);
        }
    }
}

fn compact_on_cpu_degraded_note(reason: &str) -> &str {
    if reason.contains("ERROR_BUSY") {
        "On-CPU unavailable (SampledProfile busy)"
    } else if reason.contains("SeSystemProfilePrivilege") {
        "On-CPU unavailable (SeSystemProfilePrivilege missing)"
    } else {
        reason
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
    let prefix = if app.ibs_burst.has_content() && effective_focus(app) == ProfilerFocus::Etw {
        "▸ "
    } else {
        "  "
    };
    lines.push(Line::styled(
        text!(
            arena,
            "{prefix} Self%   Samples  Tier  Module              Function"
        ),
        Theme::dim(),
    ));
    let max_data = body_rows.saturating_sub(1);
    if max_data == 0 {
        return;
    }
    if entries.is_empty() {
        let msg = if snap.on_cpu_samples == 0 && snap.off_cpu_events > 0 {
            text!(
                arena,
                " 0 On-CPU samples ({} Off-CPU captured — press o for Off-CPU).",
                snap.off_cpu_events
            )
        } else {
            " No matching On-CPU samples for current filter/scope."
        };
        lines.push(Line::styled(msg, Theme::dim()));
        return;
    }
    let etw_focused = effective_focus(app) == ProfilerFocus::Etw;
    let selected = app.profiler_ui.selected_row.min(entries.len() - 1);
    let start = selected.saturating_sub(max_data.saturating_sub(1));
    let fn_budget = usize::from(width).saturating_sub(46).max(12);
    for (idx, entry) in entries.iter().enumerate().skip(start).take(max_data) {
        let is_sel = etw_focused && idx == selected;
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
        let module = truncate_cell(&entry.module, 18);
        let func = truncate_cell(&entry.name, fn_budget);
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
    let prefix = if app.ibs_burst.has_content() && effective_focus(app) == ProfilerFocus::Etw {
        "▸"
    } else {
        " "
    };
    lines.push(Line::styled(
        text!(
            arena,
            "{prefix} Blocked ms   Wakes  Top Waker           Module            Function"
        ),
        Theme::dim(),
    ));
    let max_data = body_rows.saturating_sub(1);
    if max_data == 0 {
        return;
    }
    if entries.is_empty() {
        let msg = if snap.off_cpu_events == 0 && snap.on_cpu_samples > 0 {
            text!(
                arena,
                " 0 Off-CPU events ({} On-CPU captured — press o for On-CPU).",
                snap.on_cpu_samples
            )
        } else {
            " No matching Off-CPU wait samples for current filter/scope."
        };
        lines.push(Line::styled(msg, Theme::dim()));
        return;
    }
    let etw_focused = effective_focus(app) == ProfilerFocus::Etw;
    let selected = app.profiler_ui.selected_row.min(entries.len() - 1);
    let start = selected.saturating_sub(max_data.saturating_sub(1));
    let fn_budget = usize::from(width).saturating_sub(62).max(12);
    for (idx, entry) in entries.iter().enumerate().skip(start).take(max_data) {
        let is_sel = etw_focused && idx == selected;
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
        let waker = truncate_cell(entry.top_waker.as_deref().unwrap_or("unattributed"), 18);
        let module = truncate_cell(&entry.module, 16);
        let func = truncate_cell(&entry.name, fn_budget);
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
    let prefix = if app.ibs_burst.has_content() && effective_focus(app) == ProfilerFocus::Etw {
        "▸ "
    } else {
        "  "
    };
    lines.push(Line::styled(
        text!(arena, "{prefix} {metric_col}"),
        Theme::dim(),
    ));
    let max_data = body_rows.saturating_sub(1);
    if max_data == 0 {
        return;
    }
    if rows.is_empty() {
        let msg = match app.profiler_ui.domain {
            ProfilerDomain::OnCpu if snap.on_cpu_samples == 0 && snap.off_cpu_events > 0 => text!(
                arena,
                " 0 On-CPU samples ({} Off-CPU captured — press o for Off-CPU).",
                snap.off_cpu_events
            ),
            ProfilerDomain::OffCpu if snap.off_cpu_events == 0 && snap.on_cpu_samples > 0 => text!(
                arena,
                " 0 Off-CPU events ({} On-CPU captured — press o for On-CPU).",
                snap.on_cpu_samples
            ),
            _ => " No matching call-tree frames for current filter/scope.",
        };
        lines.push(Line::styled(msg, Theme::dim()));
        return;
    }
    let etw_focused = effective_focus(app) == ProfilerFocus::Etw;
    let selected = app.profiler_ui.selected_row.min(rows.len() - 1);
    let start = selected.saturating_sub(max_data.saturating_sub(1));
    for (idx, row) in rows.iter().enumerate().skip(start).take(max_data) {
        let is_sel = etw_focused && idx == selected;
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
        let label = truncate_cell(&row.node.name, name_budget);
        let mod_label = truncate_cell(&row.node.module, 16);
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

pub(super) fn active_tree_roots(
    snap: &ProfilerSnapshot,
    domain: ProfilerDomain,
) -> &[CallTreeNode] {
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

pub(super) fn filtered_on_cpu_flat<'a>(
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

pub(super) fn filtered_off_cpu_flat<'a>(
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

pub(super) fn flatten_visible_tree<'a>(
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

pub(super) fn tier_tag(tier: SymbolTier) -> &'static str {
    match tier {
        SymbolTier::Pdb => "PDB",
        SymbolTier::PeExport => "EXP",
        SymbolTier::SidecarMap => "MAP",
        SymbolTier::Pdata => "PD",
        SymbolTier::Raw => "RAW",
    }
}

pub(super) fn format_stall_summary(func: &IbsHotFunction) -> String {
    let m = &func.metrics;
    let mut parts = Vec::new();
    if let Some(lat) = m.avg_load_latency_cyc {
        parts.push(format!("{lat:.0}c ld"));
    }
    if let Some(dram) = m.dram_fills.filter(|&v| v > 0) {
        parts.push(format!("DRAM:{dram}"));
    } else if let Some(dc) = m.dc_misses.filter(|&v| v > 0) {
        parts.push(format!("DC:{dc}"));
    }
    if let Some(br) = m.branch_mispredicts.filter(|&v| v > 0) {
        if let Some(pct) = m.branch_mispredict_pct {
            parts.push(format!("Br:{br} ({pct:.1}%)"));
        } else {
            parts.push(format!("Br:{br}"));
        }
    }
    if let Some(dtlb) = m.dtlb_l2_misses.filter(|&v| v > 0) {
        parts.push(format!("dTLB:{dtlb}"));
    }
    if let Some(itlb) = m.itlb_l2_misses.filter(|&v| v > 0) {
        parts.push(format!("iTLB:{itlb}"));
    }
    parts.join(" ")
}

fn truncate_cell(value: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = value.chars().count();
    if count <= max_chars {
        return value.to_owned();
    }
    if max_chars <= 1 {
        return value.chars().take(max_chars).collect();
    }
    let mut out: String = value.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::app::{AppInit, StatusBanner, Tab, WorkerEvent};
    use crossterm::event::KeyModifiers;
    use ratatui::{backend::TestBackend, Terminal};
    use zen2top_platform::{
        core::config::Zen2Config, headless::ProfilerSummary, pmu::uprof_burst::IbsStallMetrics,
    };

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
            on_cpu_degraded_reason: None,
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

    fn populated_ibs_report(pid: Option<u32>) -> IbsBurstReport {
        IbsBurstReport {
            kind: BurstKind::IbsOp,
            pid,
            requested_duration_sec: 5,
            clamped_duration_sec: 5,
            elapsed_sec: 5.1,
            total_samples: 1000,
            hot_functions: vec![
                IbsHotFunction {
                    function: "physics::chase_pointers".into(),
                    module: "sim.exe".into(),
                    metrics: IbsStallMetrics {
                        samples: 700,
                        sample_pct: 70.0,
                        dc_misses: Some(500),
                        dram_fills: Some(320),
                        avg_load_latency_cyc: Some(214.0),
                        ..Default::default()
                    },
                },
                IbsHotFunction {
                    function: "ai::eval_branch".into(),
                    module: "sim.exe".into(),
                    metrics: IbsStallMetrics {
                        samples: 300,
                        sample_pct: 30.0,
                        branch_mispredicts: Some(120),
                        branch_mispredict_pct: Some(18.5),
                        ..Default::default()
                    },
                },
            ],
            aggregate: IbsStallMetrics {
                samples: 1000,
                sample_pct: 100.0,
                dc_misses: Some(500),
                dram_fills: Some(320),
                branch_mispredicts: Some(120),
                avg_load_latency_cyc: Some(214.0),
                ..Default::default()
            },
            warnings: Vec::new(),
        }
    }

    #[test]
    fn idle_attached_view_is_borderless_and_shows_both_engines() {
        let app = make_app(TargetState::Attached {
            pid: 4321,
            name: "fixture.exe".into(),
        });
        let text = render_text(&app, 96, 12);
        for expected in [
            "ETW: IDLE",
            "On-CPU",
            "Flat",
            "IBS: IBS Op 5s",
            "PID 4321 │ fixture.exe",
            "Live ETW On/Off-CPU",
            "AMDuProfCLI Hardware Burst",
        ] {
            assert!(text.contains(expected), "{text}");
        }
        for forbidden in ["0.0%", "--", "┌", "┐", "└", "┘", "0x"] {
            assert!(!text.contains(forbidden), "{text}");
        }
    }

    #[test]
    fn degraded_etw_state_renders_honest_reason_without_synthetic_rows() {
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
    fn populated_etw_views_toggle_on_off_cpu_flat_tree_scope_and_filter() {
        let mut app = make_app(TargetState::Attached {
            pid: 4321,
            name: "engine.exe".into(),
        });
        app.snapshot.profiler = Some(populated_snapshot());
        app.profiler_ui.etw_active = true;

        let flat_on = render_text(&app, 100, 12);
        assert!(flat_on.contains("CAPTURING"), "{flat_on}");
        assert!(flat_on.contains("simulate_physics"), "{flat_on}");
        assert!(flat_on.contains("62.5%"), "{flat_on}");
        assert!(flat_on.contains("kernel!0xFFFFF8001234"), "{flat_on}");
        assert!(!flat_on.contains("┌"), "{flat_on}");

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
    fn f_key_triggers_clamped_burst_command_and_mode_duration_cycle() {
        let mut app = make_app(TargetState::Attached {
            pid: 4242,
            name: "bench.exe".into(),
        });
        let mut cmds = Vec::new();
        assert!(handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('M'), KeyModifiers::NONE),
            &mut cmds
        ));
        assert_eq!(app.ibs_burst.selected_kind, BurstKind::DramL3);
        assert!(handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE),
            &mut cmds
        ));
        assert_eq!(app.ibs_burst.duration_sec, 10);
        assert!(cmds.is_empty());

        assert!(handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE),
            &mut cmds
        ));
        assert_eq!(
            cmds,
            vec![WorkerCommand::StartHardwareBurst(BurstRequest {
                kind: BurstKind::DramL3,
                pid: Some(4242),
                duration_sec: 10,
            })]
        );
        assert!(app.ibs_burst.active.is_some());
        assert!(app.burst_remaining.is_some());

        cmds.clear();
        assert!(handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE),
            &mut cmds
        ));
        assert!(cmds.is_empty());
        assert!(handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            &mut cmds
        ));
        assert_eq!(cmds, vec![WorkerCommand::CancelHardwareBurst]);
    }

    #[test]
    fn completed_ibs_report_renders_hot_functions_and_stall_attribution() {
        let mut app = make_app(TargetState::Attached {
            pid: 777,
            name: "sim.exe".into(),
        });
        app.ibs_burst.apply_finished(CoordinatedBurstOutcome {
            report: Ok(populated_ibs_report(Some(777))),
            degradation: None,
            pcm_was_running: true,
            pcm_resumed: true,
            pcm_resume_error: None,
        });

        let text = render_text(&app, 110, 12);
        for expected in [
            "IBS Op (5s, PID 777)",
            "1000 samples",
            "LdLat 214c",
            "Live PCM resumed",
            ">> physics::chase_pointers",
            "214c ld DRAM:320",
            "ai::eval_branch",
            "Br:120 (18.5%)",
        ] {
            assert!(text.contains(expected), "{text}");
        }
        for forbidden in ["┌", "┐", "└", "┘", "0x"] {
            assert!(!text.contains(forbidden), "{text}");
        }
    }

    #[test]
    fn degraded_burst_renders_honest_error_and_pcm_resume_note() {
        let mut app = make_app(TargetState::SystemWide);
        app.ibs_burst.apply_finished(CoordinatedBurstOutcome {
            report: Err("AMDuProfCLI unavailable: not found".into()),
            degradation: None,
            pcm_was_running: true,
            pcm_resumed: true,
            pcm_resume_error: None,
        });
        let text = render_text(&app, 80, 10);
        assert!(text.contains("Burst degraded:"), "{text}");
        assert!(text.contains("AMDuProfCLI unavailable"), "{text}");
        assert!(text.contains("Live PCM resumed"), "{text}");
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

        for (w, h) in [(12, 1), (24, 2), (24, 3), (32, 4), (60, 8)] {
            let rendered = render_text(&app, w, h);
            assert!(!rendered.is_empty());
        }
    }

    #[test]
    fn inline_filter_intercepts_global_keys_and_target_change_resets_profiler() {
        let mut app = make_app(TargetState::Attached {
            pid: 4321,
            name: "engine.exe".into(),
        });
        app.apply_worker_event(WorkerEvent::EtwProfilerUpdated(Box::new(
            populated_snapshot(),
        )));
        assert!(app.profiler_ui.etw_active);
        assert!(app.snapshot.profiler.is_some());

        let cmds = app.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
        assert!(cmds.is_empty());
        assert!(app.profiler_ui.filter_active);

        let cmds = app.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));
        assert!(cmds.is_empty());
        assert!(!app.should_quit);
        assert_eq!(app.profiler_ui.filter_query, "q");

        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(!app.profiler_ui.filter_active);
        assert_eq!(app.profiler_ui.filter_query, "q");

        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(app.profiler_ui.filter_query.is_empty());

        app.apply_worker_event(WorkerEvent::TargetChanged {
            target: TargetState::SystemWide,
            affinity_mask: None,
            ifeo_target: None,
        });
        assert!(!app.profiler_ui.etw_active);
        assert!(app.snapshot.profiler.is_none());
    }

    #[test]
    fn worker_events_update_status_banner_and_esc_cancels_active_burst() {
        let mut app = make_app(TargetState::Attached {
            pid: 1111,
            name: "app.exe".into(),
        });
        app.apply_worker_event(WorkerEvent::HardwareBurstProgress(BurstProgress {
            kind: BurstKind::IbsOp,
            phase: BurstPhase::Collecting,
            duration_sec: 5,
            elapsed_sec: 2,
            remaining_sec: 3,
            pid: Some(1111),
        }));
        assert!(matches!(
            app.status_banner(),
            Some(StatusBanner::BurstActive {
                remaining_sec: 3,
                ..
            })
        ));
        let active_text = render_text(&app, 90, 10);
        assert!(active_text.contains("ACTIVE"), "{active_text}");
        assert!(active_text.contains("3s remaining"), "{active_text}");

        let cmds = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(cmds, vec![WorkerCommand::CancelHardwareBurst]);

        app.apply_worker_event(WorkerEvent::HardwareBurstFinished(Box::new(
            CoordinatedBurstOutcome {
                report: Ok(IbsBurstReport {
                    kind: BurstKind::IbsOp,
                    pid: Some(1111),
                    requested_duration_sec: 5,
                    clamped_duration_sec: 5,
                    elapsed_sec: 5.0,
                    total_samples: 0,
                    hot_functions: Vec::new(),
                    aggregate: IbsStallMetrics::default(),
                    warnings: vec!["AMDuProfCLI burst collected 0 samples".into()],
                }),
                degradation: None,
                pcm_was_running: true,
                pcm_resumed: true,
                pcm_resume_error: None,
            },
        )));
        assert!(app.status_banner().is_none());
        let done_text = render_text(&app, 90, 10);
        assert!(done_text.contains("0 samples"), "{done_text}");
        assert!(done_text.contains("Live PCM resumed"), "{done_text}");
    }

    #[test]
    fn unified_dual_pane_renders_both_etw_and_ibs_and_switches_scroll_focus() {
        let mut app = make_app(TargetState::Attached {
            pid: 4321,
            name: "engine.exe".into(),
        });
        app.apply_worker_event(WorkerEvent::EtwProfilerUpdated(Box::new(
            populated_snapshot(),
        )));
        app.ibs_burst.apply_finished(CoordinatedBurstOutcome {
            report: Ok(populated_ibs_report(Some(4321))),
            degradation: None,
            pcm_was_running: true,
            pcm_resumed: true,
            pcm_resume_error: None,
        });

        let text = render_text(&app, 110, 18);
        for expected in [
            "ETW: CAPTURING",
            "simulate_physics",
            "IBS Op (5s, PID 4321)",
            "physics::chase_pointers",
            "Focus: ETW (s)",
        ] {
            assert!(text.contains(expected), "{text}");
        }
        for forbidden in ["┌", "┐", "└", "┘", "--"] {
            assert!(!text.contains(forbidden), "{text}");
        }

        // Scroll ETW down, switch focus to IBS via `s`, scroll IBS down, then `r` clears both.
        let mut cmds = Vec::new();
        assert!(handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),
            &mut cmds
        ));
        assert_eq!(app.profiler_ui.selected_row, 1);
        assert_eq!(app.ibs_burst.selected_row, 0);

        assert!(handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE),
            &mut cmds
        ));
        assert_eq!(app.profiler_ui.focus, ProfilerFocus::Ibs);

        assert!(handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),
            &mut cmds
        ));
        assert_eq!(app.ibs_burst.selected_row, 1);

        assert!(handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE),
            &mut cmds
        ));
        assert!(app.ibs_burst.last_report.is_none());
        assert_eq!(cmds, vec![WorkerCommand::ClearEtwProfiler]);
    }

    #[test]
    fn target_change_resets_both_etw_and_ibs_state_cleanly() {
        let mut app = make_app(TargetState::Attached {
            pid: 4321,
            name: "engine.exe".into(),
        });
        app.apply_worker_event(WorkerEvent::EtwProfilerUpdated(Box::new(
            populated_snapshot(),
        )));
        app.apply_worker_event(WorkerEvent::HardwareBurstFinished(Box::new(
            CoordinatedBurstOutcome {
                report: Ok(populated_ibs_report(Some(4321))),
                degradation: None,
                pcm_was_running: true,
                pcm_resumed: true,
                pcm_resume_error: None,
            },
        )));
        assert_eq!(app.profiler_ui.focus, ProfilerFocus::Ibs);
        assert!(app.snapshot.profiler.is_some());
        assert!(app.ibs_burst.last_report.is_some());

        app.apply_worker_event(WorkerEvent::TargetChanged {
            target: TargetState::Attached {
                pid: 9999,
                name: "other.exe".into(),
            },
            affinity_mask: None,
            ifeo_target: None,
        });
        assert!(!app.profiler_ui.etw_active);
        assert!(app.snapshot.profiler.is_none());
        assert!(app.ibs_burst.active.is_none());
        assert!(app.ibs_burst.last_report.is_none());
        assert!(app.burst_remaining.is_none());
        assert_eq!(app.profiler_ui.focus, ProfilerFocus::Etw);
    }

    #[test]
    fn partial_off_cpu_snapshot_auto_switches_from_on_cpu_and_surfaces_reason() {
        let mut app = make_app(TargetState::Attached {
            pid: 6772,
            name: "KingdomCome.exe".into(),
        });
        let off_cpu = vec![OffCpuWaitEntry {
            module: "KingdomCome.exe".into(),
            name: "CryEngine::WaitForFrame".into(),
            blocked_ms: 84_938.3,
            wakes: 17_634,
            top_waker: Some("RenderThread (TID 404)".into()),
        }];
        let partial = ProfilerSnapshot {
            status: EtwProfilerStatus::Idle,
            target_pid: Some(6772),
            on_cpu_samples: 0,
            off_cpu_events: 17_634,
            off_cpu_total_ms: 84_938.3,
            stack_walks_matched: 17_632,
            events_lost: 0,
            node_count: 5822,
            node_cap: 20_000,
            node_cap_hit: false,
            stack_walk_enabled: true,
            on_cpu_degraded_reason: Some(
                "On-CPU SampledProfile unavailable (ERROR_BUSY; another profiler or PMU driver such as AMDuProfPcm holds the hardware profile counter) — Off-CPU CSwitch/ReadyThread stacks remain active"
                    .into(),
            ),
            on_cpu_flat: Vec::new(),
            off_cpu_flat: off_cpu.clone(),
            on_cpu_tree: Vec::new(),
            off_cpu_tree: Vec::new(),
            summary: ProfilerSummary {
                on_cpu_top: Vec::new(),
                off_cpu_top: off_cpu,
            },
        };

        app.apply_worker_event(WorkerEvent::EtwProfilerUpdated(Box::new(partial.clone())));
        assert_eq!(
            app.profiler_ui.domain,
            ProfilerDomain::OffCpu,
            "should auto-switch to Off-CPU when On-CPU has 0 samples and Off-CPU has real data"
        );

        let rendered_off = render_text(&app, 110, 14);
        assert!(rendered_off.contains("ETW: CAPTURED"), "{rendered_off}");
        assert!(
            rendered_off.contains("On-CPU unavailable (SampledProfile busy)"),
            "{rendered_off}"
        );
        assert!(
            rendered_off.contains("CryEngine::WaitForFrame"),
            "{rendered_off}"
        );

        // User explicitly toggles back to On-CPU with `o`; subsequent updates must respect it.
        let mut cmds = Vec::new();
        assert!(handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('o'), KeyModifiers::NONE),
            &mut cmds
        ));
        assert_eq!(app.profiler_ui.domain, ProfilerDomain::OnCpu);
        assert!(app.profiler_ui.domain_user_selected);

        app.apply_worker_event(WorkerEvent::EtwProfilerUpdated(Box::new(partial)));
        assert_eq!(
            app.profiler_ui.domain,
            ProfilerDomain::OnCpu,
            "manual user toggle must not be overridden"
        );

        let rendered_on = render_text(&app, 110, 14);
        assert!(
            rendered_on.contains("0 On-CPU samples (17634 Off-CPU captured"),
            "{rendered_on}"
        );
        assert!(rendered_on.contains("press o for Off-CPU"), "{rendered_on}");
    }

    #[test]
    fn ibs_burst_reporting_phase_renders_live_elapsed_status() {
        let mut app = make_app(TargetState::Attached {
            pid: 6772,
            name: "KingdomCome.exe".into(),
        });
        app.apply_worker_event(WorkerEvent::HardwareBurstProgress(BurstProgress {
            kind: BurstKind::IbsOp,
            phase: BurstPhase::Reporting,
            duration_sec: 5,
            elapsed_sec: 14,
            remaining_sec: 0,
            pid: Some(6772),
        }));

        assert!(matches!(
            app.status_banner(),
            Some(StatusBanner::BurstActive {
                remaining_sec: 14,
                ..
            })
        ));
        let rendered = render_text(&app, 100, 10);
        assert!(rendered.contains("IBS: REPORTING 14s"), "{rendered}");
        assert!(
            rendered.contains("Generating IBS Op / Load Latency report (PID 6772)"),
            "{rendered}"
        );
        assert!(rendered.contains("14s elapsed"), "{rendered}");
    }
}
