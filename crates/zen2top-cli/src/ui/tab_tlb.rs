//! Tab 4: active TLB counters and confirmed per-image IFEO settings.

use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    layout::{Alignment, Constraint, Direction, Layout, Rect},
    style::Modifier,
    text::{Line, Span},
    widgets::{Block, Borders, Cell, Clear, Paragraph, Row, Table, Wrap},
    Frame,
};
use zen2top_platform::core::{
    csv_parser::{checked_ratio, CoreCounters, CounterId},
    packs::MetricPack,
};

use super::text_arena::{repeat, text, with_text_arena};
use bumpalo::Bump;

use super::{
    app::{App, ModalKind, WorkerCommand},
    braille::{render_braille_plot, split_two_graphs, BraillePlot},
    chrome::{format_delta_span, render_h_rule, Theme},
};

/// Identity of one UI attachment. The worker must also verify the retained
/// process identity before performing native operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IfeoTarget {
    pub pid: u32,
    pub exe_name: String,
    pub generation: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleIdentity {
    pub path: PathBuf,
    pub base_address: usize,
    pub size_bytes: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModuleObservation {
    Loaded(ModuleIdentity),
    Unloaded,
    /// Ambiguous basename, incomplete path, or another unverifiable identity.
    Unverified,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IfeoModule {
    pub name: String,
    pub size_bytes: u32,
    pub configured: Option<bool>,
    pub protected: bool,
    pub observation: ModuleObservation,
    /// Observed hardware page backing from `K32QueryWorkingSetEx`: `Some(true)` = 2 MiB, `Some(false)` = 4 KiB.
    pub large_page: Option<bool>,
    /// Observed working-set share flag (`WS_SHARED`).
    pub shared: Option<bool>,
    /// Observed primary memory protection label (`RX`, `RWX`, `RO`, `RW`).
    pub prot: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IfeoSnapshot {
    pub elevated: bool,
    pub exe_identity: ModuleIdentity,
    pub master: Option<bool>,
    pub modules: Vec<IfeoModule>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IfeoSetting {
    Master,
    Dll(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IfeoChange {
    pub target: IfeoTarget,
    exe_identity: ModuleIdentity,
    setting: IfeoSetting,
    expected: Option<bool>,
    enabled: bool,
    protected: bool,
    module_identity: Option<ModuleObservation>,
}

#[derive(Debug, Clone, Default)]
pub struct IfeoState {
    target: Option<IfeoTarget>,
    pub(super) snapshot: Option<IfeoSnapshot>,
    pub(super) loading: bool,
    pub(super) error: Option<String>,
    proposed: Option<IfeoChange>,
    writing: Option<IfeoChange>,
    pub(super) pending: Vec<(IfeoSetting, bool)>,
    pub(super) readback: bool,
    selected: usize,
    selected_name: Option<String>,
    sort_by_name: bool,
}

impl IfeoState {
    /// Discard stale responses, selections and unconfirmed edits on every
    /// attachment transition, including another attachment with the same PID.
    pub fn set_target(&mut self, target: Option<IfeoTarget>) {
        if self.target == target {
            return;
        }
        *self = Self {
            loading: target.is_some(),
            target,
            ..Self::default()
        };
    }

    pub fn target(&self) -> Option<&IfeoTarget> {
        self.target.as_ref()
    }

    pub fn apply_loaded(&mut self, target: IfeoTarget, result: Result<IfeoSnapshot, String>) {
        if self.target.as_ref() != Some(&target) || !self.loading {
            return;
        }
        self.loading = false;
        let readback = std::mem::take(&mut self.readback);
        match result {
            Ok(mut snapshot) => {
                sort_modules(&mut snapshot.modules, self.sort_by_name);
                self.selected = self
                    .selected_name
                    .as_ref()
                    .and_then(|name| {
                        snapshot
                            .modules
                            .iter()
                            .position(|m| m.name.eq_ignore_ascii_case(name))
                    })
                    .unwrap_or_else(|| self.selected.min(snapshot.modules.len().saturating_sub(1)));
                self.selected_name = snapshot.modules.get(self.selected).map(|m| m.name.clone());
                let mut changed = false;
                self.pending.retain(|(setting, expected)| {
                    let value = match setting {
                        IfeoSetting::Master => snapshot.master,
                        IfeoSetting::Dll(name) => snapshot
                            .modules
                            .iter()
                            .find(|m| m.name.eq_ignore_ascii_case(name))
                            .and_then(|m| m.configured),
                    };
                    changed |= value != Some(*expected);
                    value == Some(*expected)
                });
                self.snapshot = Some(snapshot);
                self.error = changed
                    .then(|| "IFEO setting changed since write; restart status unknown.".into());
            }
            Err(error) => {
                self.snapshot = None;
                self.error = Some(if readback {
                    format!("IFEO write succeeded; readback failed: {error}")
                } else {
                    error
                });
            }
        }
    }

    pub fn apply_written(&mut self, change: IfeoChange, result: Result<(), String>) {
        if self.target.as_ref() != Some(&change.target) || self.writing.as_ref() != Some(&change) {
            return;
        }
        self.writing = None;
        match result {
            Ok(()) => {
                self.pending
                    .retain(|(setting, _)| setting != &change.setting);
                self.pending.push((change.setting, change.enabled));
                self.snapshot = None;
                self.loading = true;
                self.readback = true;
                self.error = None;
            }
            Err(error) => {
                // Invalidate the observed settings on failure. A fresh read
                // is required before another toggle can be proposed.
                self.snapshot = None;
                self.error = Some(error);
            }
        }
    }

    fn refresh(&mut self) -> Option<IfeoTarget> {
        if self.loading || self.writing.is_some() {
            return None;
        }
        self.loading = self.target.is_some();
        self.error = None;
        self.snapshot = None;
        self.target.clone()
    }

    fn propose(&mut self, master: bool) -> bool {
        if self.loading || self.writing.is_some() {
            return false;
        }
        let (Some(target), Some(snapshot)) = (&self.target, &self.snapshot) else {
            return false;
        };
        if !snapshot.elevated {
            self.error = Some("ERROR_ACCESS_DENIED: Administrator elevation required.".into());
            return false;
        }
        let (setting, expected, protected, module_identity) = if master {
            // Enabling the master also activates existing DLL settings.
            (
                IfeoSetting::Master,
                snapshot.master,
                master_warns(snapshot),
                None,
            )
        } else {
            let Some(module) = snapshot.modules.get(self.selected) else {
                return false;
            };
            if module.observation == ModuleObservation::Unverified {
                self.error =
                    Some("DLL basename or full module path is ambiguous or incomplete.".into());
                return false;
            }
            (
                IfeoSetting::Dll(module.name.clone()),
                module.configured,
                module.protected,
                Some(module.observation.clone()),
            )
        };
        self.proposed = Some(IfeoChange {
            target: target.clone(),
            exe_identity: snapshot.exe_identity.clone(),
            setting,
            expected,
            enabled: !expected.unwrap_or(false),
            protected,
            module_identity,
        });
        true
    }

    fn confirm(&mut self, yes: bool) -> Option<IfeoChange> {
        let change = self.proposed.take()?;
        if !yes || self.target.as_ref() != Some(&change.target) || self.writing.is_some() {
            return None;
        }
        self.writing = Some(change.clone());
        Some(change)
    }

    pub fn selected_index(&self) -> usize {
        self.selected
    }

    pub fn module_count(&self) -> usize {
        self.snapshot.as_ref().map_or(0, |s| s.modules.len())
    }

    pub fn select_index(&mut self, index: usize) {
        self.select(index);
    }

    fn select(&mut self, index: usize) {
        if let Some(snapshot) = &self.snapshot {
            self.selected = index.min(snapshot.modules.len().saturating_sub(1));
            self.selected_name = snapshot.modules.get(self.selected).map(|m| m.name.clone());
        }
    }

    fn toggle_sort(&mut self) {
        self.sort_by_name = !self.sort_by_name;
        if let Some(snapshot) = &mut self.snapshot {
            sort_modules(&mut snapshot.modules, self.sort_by_name);
            self.selected = self
                .selected_name
                .as_ref()
                .and_then(|name| {
                    snapshot
                        .modules
                        .iter()
                        .position(|m| m.name.eq_ignore_ascii_case(name))
                })
                .unwrap_or_else(|| self.selected.min(snapshot.modules.len().saturating_sub(1)));
            self.selected_name = snapshot.modules.get(self.selected).map(|m| m.name.clone());
        }
    }
}

fn sort_modules(modules: &mut [IfeoModule], by_name: bool) {
    modules.sort_by(|a, b| {
        let name_order = || {
            a.name
                .bytes()
                .map(|b| b.to_ascii_lowercase())
                .cmp(b.name.bytes().map(|b| b.to_ascii_lowercase()))
                .then_with(|| a.name.cmp(&b.name))
        };
        if by_name {
            name_order()
        } else {
            b.size_bytes.cmp(&a.size_bytes).then_with(name_order)
        }
    });
}

fn master_warns(snapshot: &IfeoSnapshot) -> bool {
    snapshot.modules.iter().any(|m| {
        m.configured == Some(true)
            && (m.protected || !matches!(m.observation, ModuleObservation::Loaded(_)))
    })
}

#[cfg(windows)]
fn native_error(error: std::io::Error) -> String {
    if error.raw_os_error() == Some(5) || error.kind() == std::io::ErrorKind::PermissionDenied {
        format!("ERROR_ACCESS_DENIED: {error}")
    } else {
        error.to_string()
    }
}

#[cfg(windows)]
fn protected_dll(name: &str) -> bool {
    // Core system and common GPU loader/driver images. This is a conservative
    // warning list, not a claim that other DLLs are safe for large pages.
    matches!(
        name.to_ascii_lowercase().as_str(),
        "ntdll.dll"
            | "kernel32.dll"
            | "kernelbase.dll"
            | "ucrtbase.dll"
            | "nvoglv64.dll"
            | "amdxc64.dll"
            | "dxil.dll"
            | "d3d11.dll"
            | "vulkan-1.dll"
            | "dxgi.dll"
            | "d3d12.dll"
            | "atidxx64.dll"
            | "nvwgf2umx.dll"
            | "igc64.dll"
    )
}

#[cfg(windows)]
fn valid_dll_name(name: &str) -> bool {
    name.to_ascii_lowercase().ends_with(".dll")
        && !name.chars().any(|c| {
            c.is_control() || matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
        })
}

#[cfg(windows)]
fn module_identity(
    module: &zen2top_platform::win32::modules::LoadedModule,
) -> Option<ModuleIdentity> {
    let name = module.name.to_str()?;
    let path_name = module.path.file_name()?.to_str()?;
    if module.path_may_be_truncated
        || !module.path.is_absolute()
        || module.path.to_str().is_none()
        || !path_name.eq_ignore_ascii_case(name)
        || module.base_address == 0
        || module.size_bytes == 0
    {
        return None;
    }
    Some(ModuleIdentity {
        path: module.path.clone(),
        base_address: module.base_address,
        size_bytes: module.size_bytes,
    })
}

/// Called on the telemetry worker, never during rendering.
#[cfg(windows)]
pub fn load_ifeo(target: &IfeoTarget) -> Result<IfeoSnapshot, String> {
    use zen2top_platform::win32::{
        modules::{enumerate_modules, is_elevated, read_ifeo},
        process::{open_process, ProcessAccess, ProcessOpen},
        va_map::{query_module_backing, ModuleBacking},
    };

    // Rust ASCII equality cannot reproduce Windows registry ordinal case
    // comparison for Unicode basenames. Fail closed instead of presenting
    // an incorrect prior value or issuing a write to an ambiguous key.
    if !target.exe_name.is_ascii() {
        return Err("IFEO requires unambiguous ASCII image/DLL basenames; Unicode key matching is unsupported.".into());
    }
    let modules = enumerate_modules(target.pid).map_err(native_error)?;
    let mut exe_modules = modules.iter().filter(|m| {
        m.name
            .to_str()
            .is_some_and(|name| name.eq_ignore_ascii_case(&target.exe_name))
    });
    let exe_identity = exe_modules
        .next()
        .and_then(module_identity)
        .ok_or_else(|| {
            "Attached image identity could not be verified in module snapshot.".to_owned()
        })?;
    if exe_modules.next().is_some() {
        return Err("Attached image basename is ambiguous.".into());
    }
    let elevated = is_elevated().map_err(native_error)?;
    let settings = read_ifeo(&target.exe_name).map_err(native_error)?;
    let proc_handle = match open_process(target.pid, ProcessAccess::ReadMemory) {
        Ok(ProcessOpen::Opened(handle)) => Some(handle),
        _ => None,
    };
    let mut rows: Vec<IfeoModule> = Vec::new();
    for module in modules {
        let name = module
            .name
            .to_str()
            .ok_or_else(|| "Non-representable loaded module basename.".to_owned())?;
        if !name.is_ascii() {
            return Err("Unicode loaded module basename: IFEO key matching is unsupported.".into());
        }
        if !valid_dll_name(name) {
            continue;
        }
        let configured = settings
            .large_page_dlls
            .iter()
            .find(|s| {
                s.name
                    .to_str()
                    .is_some_and(|n| n.eq_ignore_ascii_case(name))
            })
            .map(|s| s.enabled);
        let protected = protected_dll(name)
            || module.path.components().any(|component| {
                component
                    .as_os_str()
                    .to_str()
                    .is_some_and(|part| part.eq_ignore_ascii_case("DriverStore"))
            });
        if let Some(row) = rows
            .iter_mut()
            .find(|row| row.name.eq_ignore_ascii_case(name))
        {
            row.observation = ModuleObservation::Unverified;
            row.protected |= protected;
            continue;
        }
        let backing = proc_handle.as_ref().map_or(ModuleBacking::default(), |h| {
            query_module_backing(h, module.base_address, module.size_bytes)
        });
        rows.push(IfeoModule {
            name: name.into(),
            size_bytes: module.size_bytes,
            configured,
            protected,
            observation: module_identity(&module)
                .map_or(ModuleObservation::Unverified, ModuleObservation::Loaded),
            large_page: backing.large_page,
            shared: backing.shared,
            prot: backing.prot,
        });
    }
    // Include configured DLLs even when they are not currently loaded. A zero
    // size denotes no observed mapping; it is not a measured zero-byte image.
    for setting in settings.large_page_dlls {
        let name = setting
            .name
            .to_str()
            .ok_or_else(|| "Non-representable IFEO DLL basename.".to_owned())?;
        if !name.is_ascii() {
            return Err("Unicode registry DLL basename: IFEO key matching is unsupported.".into());
        }
        if valid_dll_name(name) && !rows.iter().any(|m| m.name.eq_ignore_ascii_case(name)) {
            rows.push(IfeoModule {
                name: name.into(),
                size_bytes: 0,
                configured: Some(setting.enabled),
                protected: protected_dll(name),
                observation: ModuleObservation::Unloaded,
                large_page: None,
                shared: None,
                prot: None,
            });
        }
    }
    sort_modules(&mut rows, false);
    Ok(IfeoSnapshot {
        elevated,
        exe_identity,
        master: settings.use_large_pages,
        modules: rows,
    })
}

#[cfg(not(windows))]
pub fn load_ifeo(_target: &IfeoTarget) -> Result<IfeoSnapshot, String> {
    Err("IFEO is available only on Windows.".into())
}

/// Called only for a change that the UI explicitly confirmed. The platform
/// independently checks current elevation before touching HKLM.
#[cfg(windows)]
pub fn write_ifeo(
    change: &IfeoChange,
    validate_target: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    use zen2top_platform::win32::modules::{
        set_large_page_dll, set_use_large_pages, IfeoConfirmation,
    };
    let snapshot = load_ifeo(&change.target)?;
    validate_change(change, &snapshot)?;
    validate_target()?;
    match &change.setting {
        IfeoSetting::Master => set_use_large_pages(
            &change.target.exe_name,
            change.enabled,
            IfeoConfirmation::Confirmed,
        ),
        IfeoSetting::Dll(name) => set_large_page_dll(
            &change.target.exe_name,
            name,
            change.enabled,
            IfeoConfirmation::Confirmed,
        ),
    }
    .map_err(native_error)
}

#[cfg(not(windows))]
pub fn write_ifeo(
    _change: &IfeoChange,
    _validate_target: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    Err("IFEO is available only on Windows.".into())
}

#[cfg(any(windows, test))]
fn validate_change(change: &IfeoChange, snapshot: &IfeoSnapshot) -> Result<(), String> {
    if !snapshot.elevated {
        return Err("ERROR_ACCESS_DENIED: Administrator elevation required.".into());
    }
    if snapshot.exe_identity != change.exe_identity {
        return Err("IFEO executable identity changed; refresh and confirm again.".into());
    }
    let (expected, protected, identity) = match &change.setting {
        IfeoSetting::Master => (snapshot.master, master_warns(snapshot), None),
        IfeoSetting::Dll(name) => {
            let module = snapshot
                .modules
                .iter()
                .find(|m| m.name == *name)
                .ok_or_else(|| "DLL no longer present in IFEO snapshot.".to_owned())?;
            if module.observation == ModuleObservation::Unverified {
                return Err("DLL identity is ambiguous or incomplete.".into());
            }
            (
                module.configured,
                module.protected,
                Some(module.observation.clone()),
            )
        }
    };
    if expected != change.expected
        || protected != change.protected
        || identity != change.module_identity
        || change.enabled == expected.unwrap_or(false)
    {
        return Err(
            "IFEO value, module identity or warning changed; refresh and confirm again.".into(),
        );
    }
    Ok(())
}

pub fn handle_key(app: &mut App, key: KeyEvent, cmds: &mut Vec<WorkerCommand>) -> bool {
    if !app.target.is_attached() {
        return false;
    }
    match key.code {
        KeyCode::Char('r') => {
            if let Some(target) = app.ifeo.refresh() {
                cmds.push(WorkerCommand::RefreshIfeo { target });
            }
        }
        KeyCode::Down | KeyCode::Char('j') => {
            app.ifeo.select(app.ifeo.selected.saturating_add(1));
        }
        KeyCode::Up | KeyCode::Char('k') => {
            app.ifeo.select(app.ifeo.selected.saturating_sub(1));
        }
        KeyCode::Char('s') => app.ifeo.toggle_sort(),
        KeyCode::Char('U') | KeyCode::Char(' ') | KeyCode::Enter => {
            if app.ifeo.propose(key.code == KeyCode::Char('U')) {
                app.open_modal = Some(ModalKind::IfeoConfirm);
            }
        }
        _ => return false,
    }
    true
}

pub fn handle_confirm(app: &mut App, key: KeyEvent, cmds: &mut Vec<WorkerCommand>) -> bool {
    let yes = match key.code {
        KeyCode::Char('y') | KeyCode::Char('Y')
            if (key.modifiers - KeyModifiers::SHIFT).is_empty() =>
        {
            true
        }
        KeyCode::Esc | KeyCode::Enter | KeyCode::Char('n') | KeyCode::Char('N') => false,
        _ => return false,
    };
    if let Some(change) = app.ifeo.confirm(yes) {
        cmds.push(WorkerCommand::WriteIfeo(change));
    }
    app.open_modal = None;
    true
}

pub fn confirmation_lines(app: &App) -> Vec<Line<'static>> {
    let Some(change) = &app.ifeo.proposed else {
        return vec![Line::from("No pending IFEO change. Press N or Esc.")];
    };
    let setting = match &change.setting {
        IfeoSetting::Master => "UseLargePages".to_owned(),
        IfeoSetting::Dll(name) => format!("LargePageDLLs\\{name}"),
    };
    let mut lines = vec![
        Line::from(format!(" HKLM IFEO: {}", change.target.exe_name)),
        Line::from(format!(" {setting} = {}", u8::from(change.enabled))),
        Line::from(format!(" Current value: {}", flag(change.expected))),
        Line::from(" Applies to future launches of this image name."),
        Line::from(" Restart required; large-page backing is not guaranteed."),
        Line::from(Span::styled(
            " Anti-cheat: use offline / -insecure testing only.",
            Theme::yellow(),
        )),
    ];
    if change.protected {
        lines.push(Line::from(Span::styled(
            " WARNING: protected OS/GPU or unverified DLL; instability possible.",
            Theme::red(),
        )));
    }
    lines.push(Line::from(" Write registry setting? [y/N]"));
    lines
}

/// Match the exact layout used by render_confirmation. Conservatively require
/// every line to fit without clipping (including wide Unicode names).
pub fn confirmation_fits(area: Rect, app: &App) -> bool {
    let width = usize::from(area.width.saturating_sub(2));
    let height = usize::from(area.height.saturating_sub(2));
    let lines = confirmation_lines(app);
    app.ifeo.proposed.is_some()
        && width >= " Confirm IFEO Registry Write ".len()
        && height >= lines.len()
        && lines.iter().all(|line| line.width() <= width)
}

pub fn render_confirmation(frame: &mut Frame, area: Rect, app: &App) {
    frame.render_widget(Clear, area);
    let lines = if confirmation_fits(area, app) {
        confirmation_lines(app)
    } else {
        vec![Line::from(
            "Resize terminal to read full confirmation; N/Esc cancel.",
        )]
    };
    frame.render_widget(
        Paragraph::new(lines)
            .block(
                Block::default()
                    .title(" Confirm IFEO Registry Write ")
                    .borders(Borders::ALL),
            )
            .style(Theme::bg())
            .wrap(Wrap { trim: false }),
        area,
    );
}

fn observed(c: &CoreCounters, id: CounterId, value: f64) -> Option<f64> {
    (c.has_counter(id) && value.is_finite() && value >= 0.0).then_some(value)
}

fn metric(arena: &Bump, value: Option<f64>, decimals: usize) -> &str {
    value
        .filter(|v| v.is_finite())
        .map_or("N/A", |v| text!(arena, "{v:.decimals$}"))
}

pub(super) fn baseline_value(app: &App, metric_name: &str) -> Option<f64> {
    app.snapshot
        .baseline_diff
        .as_ref()?
        .deltas
        .iter()
        .find(|d| d.key == metric_name)
        .map(|d| d.baseline)
        .filter(|v| v.is_finite())
}

pub(super) fn itlb_metrics(app: &App) -> (Option<f64>, Option<f64>) {
    let c = &app.snapshot.core_counters;
    let inst = observed(c, CounterId::Inst, c.inst);
    let hit = observed(c, CounterId::L1ItlbHit, c.l1_itlb_hit);
    let l2_hit = observed(c, CounterId::L1ItlbMissL2Hit, c.l1_itlb_miss_l2_hit);
    let walk = observed(c, CounterId::L2ItlbMiss, c.l2_itlb_miss);
    let mpki = walk
        .zip(inst)
        .and_then(|(w, i)| checked_ratio(w, i))
        .map(|r| r * 1000.0);
    let miss_pct = hit
        .zip(l2_hit)
        .zip(walk)
        .and_then(|((h, m), w)| checked_ratio(m + w, h + m + w))
        .map(|r| r * 100.0);
    (mpki, miss_pct)
}

pub(super) fn dtlb_metrics(app: &App) -> (Option<f64>, Option<f64>) {
    let c = &app.snapshot.core_counters;
    let inst = observed(c, CounterId::Inst, c.inst);
    let l2_hit = observed(c, CounterId::L1DtlbMissL2Hit, c.l1_dtlb_miss_l2_hit);
    let walk = observed(c, CounterId::L2DtlbMiss, c.l2_dtlb_miss);
    let to_mpki = |value: Option<f64>| {
        value
            .zip(inst)
            .and_then(|(n, i)| checked_ratio(n, i))
            .map(|r| r * 1000.0)
    };
    // No L1 dTLB access denominator exists in this pack. Report MPKI,
    // never infer an L1 miss percentage from instruction count.
    (to_mpki(walk), to_mpki(l2_hit))
}

fn build_itlb_plot<'a>(arena: &'a Bump, app: &'a App) -> BraillePlot<'a> {
    let (mpki, miss_pct) = itlb_metrics(app);
    let base = baseline_value(app, "l2_itlb_mpki");
    let mut stats = vec![
        Span::styled(
            text!(arena, "{} MPKI", metric(arena, mpki, 3)),
            Theme::cyan(),
        ),
        Span::styled(" │ ", Theme::muted()),
        Span::styled(
            text!(arena, "L1 miss {}%", metric(arena, miss_pct, 2)),
            Theme::fg_style(),
        ),
    ];
    if let Some(avg) = app.history.l2_itlb_mpki.mean() {
        stats.push(Span::styled(" │ ", Theme::muted()));
        stats.push(Span::styled(text!(arena, "avg {avg:.3}"), Theme::dim()));
    }
    if base.is_some() {
        stats.push(Span::styled(" ", Theme::bg()));
        stats.push(format_delta_span(mpki, base, false));
    }
    BraillePlot {
        title: "iTLB L2 walks",
        stats,
        history: &app.history.l2_itlb_mpki,
        enabled: !app.no_pmu,
        color: Theme::CYAN,
        min_val: Some(0.0),
        min_span: 0.2,
        baseline: base,
        axis_decimals: Some(2),
    }
}

fn build_dtlb_plot<'a>(arena: &'a Bump, app: &'a App) -> BraillePlot<'a> {
    let (walk_mpki, l1_to_l2_mpki) = dtlb_metrics(app);
    let base = baseline_value(app, "l2_dtlb_mpki");
    let mut stats = vec![
        Span::styled(
            text!(arena, "{} MPKI", metric(arena, walk_mpki, 3)),
            Theme::fg_style(),
        ),
        Span::styled(" │ ", Theme::muted()),
        Span::styled(
            text!(
                arena,
                "L1 misses hitting L2 {} MPKI",
                metric(arena, l1_to_l2_mpki, 3)
            ),
            Theme::dim(),
        ),
    ];
    if let Some(avg) = app.history.l2_dtlb_mpki.mean() {
        stats.push(Span::styled(" │ ", Theme::muted()));
        stats.push(Span::styled(text!(arena, "avg {avg:.3}"), Theme::dim()));
    }
    if base.is_some() {
        stats.push(Span::styled(" ", Theme::bg()));
        stats.push(format_delta_span(walk_mpki, base, false));
    }
    BraillePlot {
        title: "dTLB L2 walks",
        stats,
        history: &app.history.l2_dtlb_mpki,
        enabled: !app.no_pmu,
        color: Theme::BLUE,
        min_val: Some(0.0),
        min_span: 0.5,
        baseline: base,
        axis_decimals: Some(2),
    }
}

fn flag(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "1",
        Some(false) => "0",
        None => "unset",
    }
}

fn render_lr_line<'a>(
    arena: &'a Bump,
    frame: &mut Frame,
    area: Rect,
    left: Vec<Span<'a>>,
    right: Vec<Span<'a>>,
) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let lw: usize = left.iter().map(|s| s.content.chars().count()).sum();
    let rw: usize = right.iter().map(|s| s.content.chars().count()).sum();
    let pad = usize::from(area.width).saturating_sub(lw + rw);
    let mut spans = left;
    if pad > 0 {
        spans.push(Span::styled(repeat(arena, ' ', pad), Theme::bg()));
    }
    spans.extend(right);
    frame.render_widget(Paragraph::new(Line::from(spans)).style(Theme::bg()), area);
}

pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    with_text_arena(|arena| render_inner(arena, frame, area, app));
}

fn render_inner(arena: &Bump, frame: &mut Frame, area: Rect, app: &App) {
    if area.height == 0 || area.width == 0 {
        return;
    }

    let has_itlb = app.has_pack(MetricPack::ItlbFull);
    let has_dtlb = app.has_pack(MetricPack::DtlbFull);

    // Top TLB Braille graph band (only active packs rendered; no disabled "--" walls).
    let graph_h: u16 = if !has_itlb && !has_dtlb {
        2
    } else if area.height >= 16 {
        ((u32::from(area.height) * 36) / 100).clamp(6, 11) as u16
    } else if area.height >= 10 {
        5
    } else {
        2
    };

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(graph_h),
            Constraint::Length(1),
            Constraint::Min(0),
        ])
        .split(area);

    if !has_itlb && !has_dtlb {
        let empty = vec![
            Line::from(Span::styled(" TLB & Large Pages", Theme::bright())),
            Line::from(Span::styled(
                " Press m to enable iTLB / dTLB packs",
                Theme::dim(),
            )),
        ];
        frame.render_widget(Paragraph::new(empty).style(Theme::bg()), chunks[0]);
    } else if has_itlb && has_dtlb && chunks[0].width >= 56 {
        let (left, right) = split_two_graphs(frame, chunks[0]);
        render_braille_plot(frame, left, build_itlb_plot(arena, app));
        render_braille_plot(frame, right, build_dtlb_plot(arena, app));
    } else if has_itlb && has_dtlb {
        let mid = chunks[0].height / 2;
        let top = Rect::new(chunks[0].x, chunks[0].y, chunks[0].width, mid.max(1));
        let bot = Rect::new(
            chunks[0].x,
            chunks[0].y + top.height,
            chunks[0].width,
            chunks[0].height.saturating_sub(top.height),
        );
        render_braille_plot(frame, top, build_itlb_plot(arena, app));
        if bot.height > 0 {
            render_braille_plot(frame, bot, build_dtlb_plot(arena, app));
        }
    } else if has_itlb {
        render_braille_plot(frame, chunks[0], build_itlb_plot(arena, app));
    } else {
        render_braille_plot(frame, chunks[0], build_dtlb_plot(arena, app));
    }

    render_h_rule(frame, chunks[1]);

    let lower = chunks[2];
    if lower.height == 0 {
        return;
    }

    let state = &app.ifeo;
    if !app.target.is_attached() {
        frame.render_widget(
            Paragraph::new(Line::styled(
                " Attach a target (p) to inspect PE modules, 2 MiB backing, and IFEO.",
                Theme::dim(),
            ))
            .style(Theme::bg()),
            lower,
        );
        return;
    }

    if state.loading {
        let mut msg = vec![Line::styled(
            if state.readback {
                " IFEO write succeeded; reading back registry settings..."
            } else {
                " Reading loaded modules, page backing, and IFEO registry settings..."
            },
            Theme::dim(),
        )];
        if let Some(error) = &state.error {
            msg.insert(
                0,
                Line::from(Span::styled(text!(arena, " {error}"), Theme::red())),
            );
        }
        frame.render_widget(Paragraph::new(msg).style(Theme::bg()), lower);
        return;
    }

    let Some(snapshot) = &state.snapshot else {
        let mut msg = Vec::new();
        if let Some(error) = &state.error {
            msg.push(Line::from(Span::styled(
                text!(arena, " {error}"),
                Theme::red(),
            )));
        }
        msg.push(Line::styled(
            if state.target.is_some() {
                " Press r to refresh IFEO settings."
            } else {
                " IFEO unavailable: attached image identity is unverified."
            },
            Theme::dim(),
        ));
        frame.render_widget(Paragraph::new(msg).style(Theme::bg()), lower);
        return;
    };

    // ── Summary strip matching prototype Screenshot 4 ──
    let mut y = lower.y;
    let bottom_y = lower.y.saturating_add(lower.height);

    // Line 1: IFEO\<exe>\UseLargePages: ENABLED/DISABLED (N DLLs in LargePageDLLs)  |  [Sort: ...] [Toggle Master (U)]
    if y < bottom_y {
        let master_pending = state
            .pending
            .iter()
            .any(|(setting, _)| setting == &IfeoSetting::Master);
        let (master_text, master_style) = match snapshot.master {
            Some(true) => ("ENABLED", Theme::green().add_modifier(Modifier::BOLD)),
            Some(false) => ("DISABLED", Theme::dim()),
            None => ("unset", Theme::muted()),
        };
        let dll_count = snapshot
            .modules
            .iter()
            .filter(|m| m.configured == Some(true))
            .count();
        let exe = state.target().map_or("", |t| t.exe_name.as_str());
        let mut left = vec![
            Span::styled(text!(arena, " IFEO\\{exe}\\UseLargePages: "), Theme::dim()),
            Span::styled(master_text, master_style),
            Span::styled(
                text!(arena, " ({dll_count} DLLs in LargePageDLLs)"),
                Theme::dim(),
            ),
        ];
        if master_pending {
            left.push(Span::styled(" (pending restart*)", Theme::yellow()));
        }
        let sort_label = if state.sort_by_name { "name" } else { "size" };
        let right = vec![
            Span::styled(text!(arena, " Sort: {sort_label} "), Theme::elev()),
            Span::styled(" ", Theme::bg()),
            Span::styled(" Toggle Master (U) ", Theme::elev()),
            Span::styled(" ", Theme::bg()),
        ];
        render_lr_line(
            arena,
            frame,
            Rect::new(lower.x, y, lower.width, 1),
            left,
            right,
        );
        y += 1;
    }

    // Line 2: 2 MiB / 4 KiB / iTLB Saved summary  |  Space/Enter or dbl-click: toggle DLL
    if y < bottom_y {
        let mut bytes_2m = 0u64;
        let mut mods_2m = 0usize;
        let mut bytes_4k = 0u64;
        let mut mods_4k = 0usize;
        for m in &snapshot.modules {
            match m.large_page {
                Some(true) => {
                    bytes_2m += u64::from(m.size_bytes);
                    mods_2m += 1;
                }
                Some(false) => {
                    bytes_4k += u64::from(m.size_bytes);
                    mods_4k += 1;
                }
                None => {}
            }
        }
        let win32 = &app.snapshot.win32_etw;
        let va = &win32.va_map;
        let left = if mods_2m + mods_4k > 0 {
            let mib_2m = bytes_2m as f64 / 1_048_576.0;
            let mib_4k = bytes_4k as f64 / 1_048_576.0;
            let ent_2m = bytes_2m.div_ceil(2 * 1024 * 1024);
            let ent_4k = bytes_4k.div_ceil(4096);
            let equiv_4k_for_2m = bytes_2m.div_ceil(4096);
            let saved = equiv_4k_for_2m.saturating_sub(ent_2m);
            let total_4k_equiv = ent_4k + equiv_4k_for_2m;
            let saved_pct = if total_4k_equiv > 0 {
                (saved as f64 / total_4k_equiv as f64) * 100.0
            } else {
                0.0
            };
            vec![
                Span::styled(" 2 MiB: ", Theme::dim()),
                Span::styled(
                    text!(arena, "{mib_2m:.1} MiB ({mods_2m} mods, ~{ent_2m} ent)"),
                    if mods_2m > 0 {
                        Theme::green()
                    } else {
                        Theme::fg_style()
                    },
                ),
                Span::styled("  │  ", Theme::muted()),
                Span::styled("4 KiB: ", Theme::dim()),
                Span::styled(
                    text!(arena, "{mib_4k:.1} MiB ({mods_4k} mods, ~{ent_4k} ent)"),
                    Theme::fg_style(),
                ),
                Span::styled("  │  ", Theme::muted()),
                Span::styled("iTLB Saved: ", Theme::dim()),
                Span::styled(
                    text!(arena, "-{saved} ({saved_pct:.1}%)"),
                    if saved > 0 {
                        Theme::green()
                    } else {
                        Theme::dim()
                    },
                ),
            ]
        } else if win32
            .available_metrics
            .iter()
            .any(|m| m == "jit_exec_4k_mib")
        {
            vec![
                Span::styled(" Image backing: ", Theme::dim()),
                Span::styled(
                    text!(arena, "2 MiB {:.1} MiB", va.image_2m_mib),
                    Theme::green(),
                ),
                Span::styled("  │  ", Theme::muted()),
                Span::styled(
                    text!(arena, "4 KiB {:.1} MiB", va.image_4k_mib),
                    Theme::fg_style(),
                ),
            ]
        } else {
            vec![Span::styled(
                " Page backing not yet measured (per-DLL WorkingSetEx unavailable).",
                Theme::dim(),
            )]
        };
        let right = vec![Span::styled(
            "Space/Enter or dbl-click: toggle DLL ",
            Theme::muted(),
        )];
        render_lr_line(
            arena,
            frame,
            Rect::new(lower.x, y, lower.width, 1),
            left,
            right,
        );
        y += 1;
    }

    // Line 3 (optional): Private JIT/RWX Code warning
    let jit_4k = app.snapshot.win32_etw.va_map.jit_4k_mib;
    if y < bottom_y && jit_4k >= 1.0 {
        let left = vec![
            Span::styled(" Private JIT/RWX Code: ", Theme::dim()),
            Span::styled(text!(arena, "{jit_4k:.1} MiB (4 KiB)"), Theme::cyan()),
            Span::styled(
                " (dynamic executable pages outside PE images; IFEO cannot back with 2 MiB)",
                Theme::muted(),
            ),
        ];
        let right = vec![Span::styled("VA Map ", Theme::dim())];
        render_lr_line(
            arena,
            frame,
            Rect::new(lower.x, y, lower.width, 1),
            left,
            right,
        );
        y += 1;
    }

    // Optional error / read-only / writing status lines.
    if y < bottom_y {
        if let Some(error) = &state.error {
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    text!(arena, " {error}"),
                    Theme::red(),
                )))
                .style(Theme::bg()),
                Rect::new(lower.x, y, lower.width, 1),
            );
            y += 1;
        }
    }
    if y < bottom_y && !snapshot.elevated {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                " Administrator required; IFEO registry settings are read-only.",
                Theme::yellow(),
            )))
            .style(Theme::bg()),
            Rect::new(lower.x, y, lower.width, 1),
        );
        y += 1;
    }
    if y < bottom_y && state.writing.is_some() {
        frame.render_widget(
            Paragraph::new(Line::styled(
                " Applying confirmed change...",
                Theme::yellow(),
            ))
            .style(Theme::bg()),
            Rect::new(lower.x, y, lower.width, 1),
        );
        y += 1;
    }

    if y < bottom_y {
        render_h_rule(frame, Rect::new(lower.x, y, lower.width, 1));
        y += 1;
    }

    if y >= bottom_y {
        return;
    }

    // ── Full-width Module Table matching prototype (7 cols wide; 6 cols compact half-screen) ──
    let table_area = Rect::new(lower.x, y, lower.width, bottom_y - y);
    let show_base_addr = table_area.width >= 108;
    let visible = usize::from(table_area.height).saturating_sub(1).max(1);
    let start = state.selected.saturating_add(1).saturating_sub(visible);

    let mut header_cells = vec![
        Cell::from(Line::from(Span::styled(" Module", Theme::dim()))),
        Cell::from(Line::from(Span::styled("Image", Theme::dim())).alignment(Alignment::Right)),
        Cell::from(Line::from(Span::styled("Page", Theme::dim())).alignment(Alignment::Right)),
        Cell::from(Line::from(Span::styled("IFEO Reg", Theme::dim())).alignment(Alignment::Right)),
        Cell::from(Line::from(Span::styled("Prot", Theme::dim())).alignment(Alignment::Right)),
        Cell::from(
            Line::from(Span::styled(
                if show_base_addr { "Shared" } else { "Shared " },
                Theme::dim(),
            ))
            .alignment(Alignment::Right),
        ),
    ];
    if show_base_addr {
        header_cells.push(Cell::from(
            Line::from(Span::styled("Base Address ", Theme::dim())).alignment(Alignment::Right),
        ));
    }
    let header = Row::new(header_cells).style(Theme::bg()).height(1);

    let table_rows: Vec<Row<'_>> = snapshot
        .modules
        .iter()
        .enumerate()
        .skip(start)
        .take(visible)
        .map(|(idx, module)| {
            let selected = idx == state.selected;
            let pending = state.pending.iter().any(|(setting, _)| {
                matches!(setting, IfeoSetting::Dll(name) if name.eq_ignore_ascii_case(&module.name))
            });

            let (prefix, prefix_style) = if selected {
                (" > ", Theme::bright())
            } else if module.large_page == Some(true) {
                (" * ", Theme::green().add_modifier(Modifier::BOLD))
            } else {
                ("   ", Theme::dim())
            };

            let mut mod_spans = vec![
                Span::styled(prefix, prefix_style),
                Span::styled(
                    module.name.as_str(),
                    if selected {
                        Theme::bright()
                    } else if module.protected {
                        Theme::dim()
                    } else {
                        Theme::fg_style()
                    },
                ),
            ];
            if module.protected {
                mod_spans.push(Span::styled(" [OS/DRV]", Theme::muted()));
            }
            if module.observation == ModuleObservation::Unverified {
                mod_spans.push(Span::styled(" [unverified]", Theme::yellow()));
            }

            let image_text = if module.size_bytes == 0 {
                "not loaded"
            } else {
                text!(
                    arena,
                    "{:.2} MiB",
                    f64::from(module.size_bytes) / 1_048_576.0
                )
            };

            let (page_text, page_style) = match module.large_page {
                Some(true) => ("2 MiB", Theme::green().add_modifier(Modifier::BOLD)),
                Some(false) => ("4 KiB", Theme::dim()),
                None => ("N/A", Theme::muted()),
            };

            let (reg_text, reg_style) = if pending {
                if module.configured == Some(true) {
                    ("-> 2MiB*", Theme::yellow())
                } else {
                    ("-> 4KiB*", Theme::yellow())
                }
            } else {
                match module.configured {
                    Some(true) => {
                        if snapshot.master == Some(true) && module.large_page == Some(false) {
                            ("1 (4K FAIL)", Theme::red().add_modifier(Modifier::BOLD))
                        } else {
                            ("1 (2MiB)", Theme::cyan())
                        }
                    }
                    Some(false) => ("0", Theme::dim()),
                    None => ("unset", Theme::muted()),
                }
            };

            let (prot_text, prot_style) = match module.prot {
                Some(p) => (p, Theme::cyan()),
                None => ("--", Theme::muted()),
            };

            let (shared_text, shared_style) = match module.shared {
                Some(true) => ("Yes", Theme::dim()),
                Some(false) => ("No", Theme::dim()),
                None => ("--", Theme::muted()),
            };

            let base_text = match &module.observation {
                ModuleObservation::Loaded(id) if id.base_address != 0 => {
                    text!(arena, "0x{:014X} ", id.base_address)
                }
                _ => "-- ",
            };

            let mut cells = vec![
                Cell::from(Line::from(mod_spans)),
                Cell::from(
                    Line::from(Span::styled(image_text, Theme::bright()))
                        .alignment(Alignment::Right),
                ),
                Cell::from(
                    Line::from(Span::styled(page_text, page_style)).alignment(Alignment::Right),
                ),
                Cell::from(
                    Line::from(Span::styled(reg_text, reg_style)).alignment(Alignment::Right),
                ),
                Cell::from(
                    Line::from(Span::styled(prot_text, prot_style)).alignment(Alignment::Right),
                ),
                Cell::from(
                    Line::from(Span::styled(
                        if show_base_addr {
                            shared_text
                        } else {
                            text!(arena, "{shared_text} ")
                        },
                        shared_style,
                    ))
                    .alignment(Alignment::Right),
                ),
            ];
            if show_base_addr {
                cells.push(Cell::from(
                    Line::from(Span::styled(base_text, Theme::dim())).alignment(Alignment::Right),
                ));
            }
            let row = Row::new(cells);
            if selected {
                row.style(Theme::selected())
            } else {
                row.style(Theme::bg())
            }
        })
        .collect();

    let widths: Vec<Constraint> = if show_base_addr {
        vec![
            Constraint::Percentage(28),
            Constraint::Percentage(11),
            Constraint::Percentage(10),
            Constraint::Percentage(14),
            Constraint::Percentage(7),
            Constraint::Percentage(8),
            Constraint::Percentage(22),
        ]
    } else {
        vec![
            Constraint::Percentage(37),
            Constraint::Percentage(15),
            Constraint::Percentage(12),
            Constraint::Percentage(18),
            Constraint::Percentage(9),
            Constraint::Percentage(9),
        ]
    };

    let table = Table::new(table_rows, widths)
        .header(header)
        .column_spacing(1)
        .style(Theme::bg());
    frame.render_widget(table, table_area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::app::{AppInit, TargetState};
    use ratatui::{backend::TestBackend, Terminal};
    use zen2top_platform::core::config::Zen2Config;

    fn app(packs: Vec<MetricPack>) -> App {
        App::new(AppInit {
            config: Zen2Config::default(),
            enabled_packs: packs,
            no_pmu: false,
            interval_ms: 1000,
            target: TargetState::Attached {
                pid: 123,
                name: "fixture.exe".into(),
            },
            logical_cpus: Some(12),
            active_baseline: None,
        })
    }

    fn fixture(app: &mut App, elevated: bool) -> IfeoTarget {
        let target = IfeoTarget {
            pid: 123,
            exe_name: "fixture.exe".into(),
            generation: app.ifeo.target().map_or(1, |old| old.generation + 1),
        };
        app.ifeo.set_target(Some(target.clone()));
        app.ifeo.apply_loaded(
            target.clone(),
            Ok(fixture_snapshot(elevated, Some(false), None)),
        );
        target
    }

    fn fixture_snapshot(
        elevated: bool,
        master: Option<bool>,
        configured: Option<bool>,
    ) -> IfeoSnapshot {
        IfeoSnapshot {
            elevated,
            exe_identity: ModuleIdentity {
                path: "C:\\fixture.exe".into(),
                base_address: 0x10000,
                size_bytes: 4096,
            },
            master,
            modules: vec![IfeoModule {
                name: "ntdll.dll".into(),
                size_bytes: 2_097_152,
                configured,
                protected: true,
                observation: ModuleObservation::Loaded(ModuleIdentity {
                    path: "C:\\Windows\\System32\\ntdll.dll".into(),
                    base_address: 0x20000,
                    size_bytes: 2_097_152,
                }),
                large_page: None,
                shared: None,
                prot: None,
            }],
        }
    }

    fn buffer(app: &App, confirmation: bool) -> String {
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
        terminal
            .draw(|frame| {
                if confirmation {
                    render_confirmation(frame, frame.area(), app);
                } else {
                    render(frame, frame.area(), app);
                }
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        (0..24)
            .map(|y| (0..100).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn only_active_tlb_packs_render() {
        let mut itlb = app(vec![MetricPack::ItlbFull]);
        let counters = &mut itlb.snapshot.core_counters;
        counters.inst = 10_000.0;
        counters.l1_itlb_hit = 900.0;
        counters.l1_itlb_miss_l2_hit = 90.0;
        counters.l2_itlb_miss = 10.0;
        counters.present = [
            CounterId::Inst,
            CounterId::L1ItlbHit,
            CounterId::L1ItlbMissL2Hit,
            CounterId::L2ItlbMiss,
        ]
        .into_iter()
        .collect();
        let text = buffer(&itlb, false);
        assert!(text.contains("iTLB L2 walks"), "{text}");
        assert!(text.contains("1.000 MPKI"), "{text}");
        assert!(text.contains("L1 miss 10.00%"), "{text}");
        assert!(!text.contains("dTLB L2 walks"));
        let mut dtlb = app(vec![MetricPack::DtlbFull]);
        let counters = &mut dtlb.snapshot.core_counters;
        counters.inst = 10_000.0;
        counters.l1_dtlb_miss_l2_hit = 50.0;
        counters.l2_dtlb_miss = 10.0;
        counters.present = [
            CounterId::Inst,
            CounterId::L1DtlbMissL2Hit,
            CounterId::L2DtlbMiss,
        ]
        .into_iter()
        .collect();
        let text = buffer(&dtlb, false);
        assert!(text.contains("dTLB L2 walks"), "{text}");
        assert!(text.contains("1.000 MPKI"), "{text}");
        assert!(text.contains("L1 misses hitting L2 5.000 MPKI"), "{text}");
        assert!(!text.contains("iTLB L2 walks"));
        assert!(!text.contains("0x"));
    }

    #[test]
    fn protected_warning_confirmation_and_pending_restart() {
        let mut app = app(vec![MetricPack::ItlbFull]);
        fixture(&mut app, true);
        let mut commands = Vec::new();
        assert!(handle_key(&mut app, key(KeyCode::Char(' ')), &mut commands));
        assert!(commands.is_empty());
        assert_eq!(app.open_modal, Some(ModalKind::IfeoConfirm));
        let text = buffer(&app, true);
        assert!(text.contains("fixture.exe"));
        assert!(text.contains("LargePageDLLs\\ntdll.dll = 1"));
        assert!(text.contains("protected OS/GPU"));
        assert!(text.contains("[y/N]"));
        assert!(confirmation_fits(Rect::new(0, 0, 100, 24), &app));
        assert!(!confirmation_fits(Rect::new(0, 0, 40, 8), &app));
        handle_confirm(
            &mut app,
            KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL),
            &mut commands,
        );
        assert!(commands.is_empty());
        assert_eq!(app.open_modal, Some(ModalKind::IfeoConfirm));
        handle_confirm(&mut app, key(KeyCode::Enter), &mut commands);
        assert!(commands.is_empty());
        assert!(app.open_modal.is_none());

        handle_key(&mut app, key(KeyCode::Enter), &mut commands);
        handle_confirm(&mut app, key(KeyCode::Char('y')), &mut commands);
        let [WorkerCommand::WriteIfeo(change)] = commands.as_slice() else {
            panic!("expected exactly one confirmed command");
        };
        assert!(!buffer(&app, false).contains("-> 2MiB*"));
        app.ifeo.apply_written(change.clone(), Ok(()));
        assert!(buffer(&app, false).contains("write succeeded"));
        app.ifeo.apply_loaded(
            change.target.clone(),
            Ok(fixture_snapshot(true, Some(false), Some(true))),
        );
        assert!(buffer(&app, false).contains("-> 2MiB*"));

        commands.clear();
        handle_key(&mut app, key(KeyCode::Enter), &mut commands);
        handle_confirm(&mut app, key(KeyCode::Char('y')), &mut commands);
        let [WorkerCommand::WriteIfeo(change)] = commands.as_slice() else {
            panic!("expected disable command");
        };
        app.ifeo.apply_written(change.clone(), Ok(()));
        app.ifeo.apply_loaded(
            change.target.clone(),
            Ok(fixture_snapshot(true, Some(false), Some(false))),
        );
        assert!(buffer(&app, false).contains("-> 4KiB*"));
    }

    #[test]
    fn denial_and_stale_results_do_not_authorize_edits() {
        let mut app = app(vec![MetricPack::ItlbFull]);
        fixture(&mut app, false);
        let mut commands = Vec::new();
        handle_key(&mut app, key(KeyCode::Char('U')), &mut commands);
        assert!(app.open_modal.is_none());
        assert!(commands.is_empty());
        assert!(buffer(&app, false).contains("ERROR_ACCESS_DENIED"));

        let old = fixture(&mut app, true);
        handle_key(&mut app, key(KeyCode::Char('U')), &mut commands);
        handle_confirm(&mut app, key(KeyCode::Char('y')), &mut commands);
        let [WorkerCommand::WriteIfeo(change)] = commands.as_slice() else {
            panic!("expected master command");
        };
        assert_eq!(change.target, old);
        app.ifeo
            .apply_written(change.clone(), Err("ERROR_ACCESS_DENIED".into()));
        assert!(buffer(&app, false).contains("ERROR_ACCESS_DENIED"));
        assert!(!buffer(&app, false).contains("pending restart*"));

        let new = fixture(&mut app, true);
        assert_ne!(old, new);
        app.ifeo.apply_written(change.clone(), Ok(()));
        assert!(!buffer(&app, false).contains("pending restart*"));
    }

    #[test]
    fn write_revalidation_rejects_changed_value_identity_and_warnings() {
        let mut app = app(vec![MetricPack::ItlbFull]);
        fixture(&mut app, true);
        let mut commands = Vec::new();
        handle_key(&mut app, key(KeyCode::Enter), &mut commands);
        handle_confirm(&mut app, key(KeyCode::Char('y')), &mut commands);
        let [WorkerCommand::WriteIfeo(change)] = commands.as_slice() else {
            panic!("expected confirmed DLL command");
        };
        assert_eq!(
            validate_change(change, &fixture_snapshot(true, Some(false), None)),
            Ok(())
        );
        assert!(
            validate_change(change, &fixture_snapshot(true, Some(false), Some(false))).is_err()
        );
        let mut changed = fixture_snapshot(true, Some(false), None);
        changed.modules[0].observation = ModuleObservation::Unverified;
        assert!(validate_change(change, &changed).is_err());
        let mut changed = fixture_snapshot(true, Some(false), None);
        changed.modules[0].protected = false;
        assert!(validate_change(change, &changed).is_err());
        let mut changed = fixture_snapshot(true, Some(false), None);
        changed.exe_identity.base_address += 4096;
        assert!(validate_change(change, &changed).is_err());
        assert!(validate_change(change, &fixture_snapshot(false, Some(false), None)).is_err());
        app.ifeo.apply_written(change.clone(), Ok(()));
        app.ifeo
            .apply_loaded(change.target.clone(), Err("ERROR_ACCESS_DENIED".into()));
        assert!(buffer(&app, false).contains("write succeeded; readback failed"));
        commands.clear();
        handle_key(&mut app, key(KeyCode::Enter), &mut commands);
        assert!(commands.is_empty());
        assert!(app.open_modal.is_none());
    }

    #[test]
    fn sorting_preserves_selection_and_master_warns_for_unloaded_configured_dll() {
        let mut app = app(vec![MetricPack::ItlbFull]);
        let target = fixture(&mut app, true);
        let mut snapshot = fixture_snapshot(true, Some(false), None);
        snapshot.modules.push(IfeoModule {
            name: "aaa.dll".into(),
            size_bytes: 0,
            configured: Some(true),
            protected: false,
            observation: ModuleObservation::Unloaded,
            large_page: None,
            shared: None,
            prot: None,
        });
        app.ifeo.refresh().unwrap();
        app.ifeo.apply_loaded(target, Ok(snapshot));
        assert_eq!(app.ifeo.selected_name.as_deref(), Some("ntdll.dll"));
        assert_eq!(app.ifeo.selected, 0);
        let mut commands = Vec::new();
        handle_key(&mut app, key(KeyCode::Char('s')), &mut commands);
        assert_eq!(app.ifeo.selected_name.as_deref(), Some("ntdll.dll"));
        assert_eq!(app.ifeo.selected, 1);
        assert!(buffer(&app, false).contains("Sort: name"));
        handle_key(&mut app, key(KeyCode::Char('U')), &mut commands);
        assert!(commands.is_empty());
        assert!(buffer(&app, true).contains("unverified DLL"));
    }
}
