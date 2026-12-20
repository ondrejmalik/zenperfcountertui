//! Tab 6 thread observations, DXGI/DxgKrnl frame pacing, and explicit worker-owned affinity controls.

use super::app::{App, WorkerCommand};
use crossterm::event::KeyEvent;
use ratatui::{layout::Rect, Frame};

#[cfg(windows)]
mod native {
    use super::*;
    use crate::ui::{
        app::{CoreScopeFilter, ModalKind, TargetState, ThreadSort},
        braille::{render_braille_plot, BraillePlot},
        chrome::{render_h_rule, Theme},
        text_arena::{text, with_text_arena},
    };
    use bumpalo::{collections::String as BumpString, Bump};
    use crossterm::event::{KeyCode, KeyModifiers};
    use ratatui::{
        layout::{Alignment, Constraint, Layout},
        style::Modifier,
        text::{Line, Span},
        widgets::{
            Block, Borders, Cell, Clear, HighlightSpacing, Paragraph, Row, Table, TableState, Wrap,
        },
    };
    pub use zen2top_platform::win32::threads::AffinityPreset;
    use zen2top_platform::win32::{
        threads::{ThreadIdentity, ThreadState, WaitReason},
        topology::GroupMask,
    };

    /// Cloneable observations; rates are computed using actual worker sample intervals.
    #[derive(Debug, Clone)]
    pub struct ThreadRow {
        pub identity: ThreadIdentity,
        pub cpu_pct: Option<f64>,
        pub switches_per_sec: Option<f64>,
        pub state: ThreadState,
        pub wait_reason: Option<WaitReason>,
        pub start_address: Option<usize>,
        pub name: Option<String>,
        pub affinity: Option<GroupMask>,
        pub affinity_error: Option<String>,
        /// The observed primary-group mask includes two siblings of one core.
        /// This is eligibility, not evidence of simultaneous execution.
        pub smt_eligible: Option<bool>,
        /// Ideal/current logical CPU core mapped to flat `0..N` index.
        pub current_cpu: Option<u32>,
        /// Base thread priority from `SystemProcessInformation`.
        pub base_priority: i32,
    }

    #[derive(Debug, Clone, Default)]
    pub struct ThreadView {
        pub pid: Option<u32>,
        /// Identifies the worker's current target attachment.
        pub generation: u64,
        pub rows: Vec<ThreadRow>,
        pub error: Option<String>,
    }

    const PRESETS: [AffinityPreset; 4] = [
        AffinityPreset::Ccx0,
        AffinityPreset::Ccx1,
        AffinityPreset::PhysicalOnly,
        AffinityPreset::SingleCore,
    ];

    pub const fn preset_label(preset: AffinityPreset) -> &'static str {
        match preset {
            AffinityPreset::Ccx0 => "CCX0",
            AffinityPreset::Ccx1 => "CCX1",
            AffinityPreset::PhysicalOnly => "Physical-only",
            AffinityPreset::SingleCore => "Single-core",
        }
    }

    const fn preset_detail(preset: AffinityPreset) -> &'static str {
        match preset {
            AffinityPreset::Ccx0 => "First shared L3 domain",
            AffinityPreset::Ccx1 => "Second shared L3 domain",
            AffinityPreset::PhysicalOnly => "One logical processor per physical core",
            AffinityPreset::SingleCore => "One physical core (allowed SMT siblings)",
        }
    }

    /// Captures the thread lifetime at dialog opening; None is default Cancel.
    #[derive(Debug, Clone)]
    pub struct AffinityDialog {
        pub identity: ThreadIdentity,
        pub generation: u64,
        pub preset: Option<AffinityPreset>,
    }

    fn target_view(app: &App) -> Option<&ThreadView> {
        let TargetState::Attached { pid, .. } = app.target else {
            return None;
        };
        let view = &app.snapshot.thread_view;
        (view.pid == Some(pid)).then_some(view)
    }

    fn rows(app: &App) -> &[ThreadRow] {
        target_view(app)
            .filter(|view| view.error.is_none())
            .map_or(&[], |view| view.rows.as_slice())
    }

    fn sorted_rows(app: &App) -> Vec<&ThreadRow> {
        let mut list: Vec<&ThreadRow> = rows(app).iter().collect();
        let cmp_opt_desc = |a: Option<f64>, b: Option<f64>| {
            let av = a.filter(|v| v.is_finite());
            let bv = b.filter(|v| v.is_finite());
            match (av, bv) {
                (Some(x), Some(y)) => y.total_cmp(&x),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => std::cmp::Ordering::Equal,
            }
        };
        list.sort_by(|a, b| match app.thread_sort {
            ThreadSort::Cpu => cmp_opt_desc(a.cpu_pct, b.cpu_pct)
                .then_with(|| cmp_opt_desc(a.switches_per_sec, b.switches_per_sec))
                .then_with(|| a.identity.tid.cmp(&b.identity.tid)),
            ThreadSort::CtxSw => cmp_opt_desc(a.switches_per_sec, b.switches_per_sec)
                .then_with(|| cmp_opt_desc(a.cpu_pct, b.cpu_pct))
                .then_with(|| a.identity.tid.cmp(&b.identity.tid)),
            ThreadSort::Tid => a.identity.tid.cmp(&b.identity.tid),
        });
        list
    }

    fn selected_index(app: &App) -> Option<usize> {
        rows(app)
            .len()
            .checked_sub(1)
            .map(|last| app.selected_row.min(last))
    }

    fn selected_thread(app: &App) -> Option<&ThreadRow> {
        let idx = selected_index(app)?;
        sorted_rows(app).get(idx).copied()
    }

    fn current_thread(app: &App, identity: ThreadIdentity, generation: u64) -> Option<&ThreadRow> {
        let view = target_view(app)?;
        if generation == u64::MAX
            || view.generation != generation
            || identity.pid != view.pid?
            || view.error.is_some()
        {
            return None;
        }
        view.rows.iter().find(|row| row.identity == identity)
    }

    fn dialog_current(app: &App, dialog: &AffinityDialog) -> bool {
        current_thread(app, dialog.identity, dialog.generation)
            .is_some_and(|row| row.affinity.is_some())
    }

    pub fn handle_key(app: &mut App, key: KeyEvent, cmds: &mut Vec<WorkerCommand>) -> bool {
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return false;
        }
        match key.code {
            KeyCode::Down | KeyCode::Char('j') => {
                app.selected_row =
                    selected_index(app).map_or(0, |i| (i + 1).min(rows(app).len() - 1));
            }
            KeyCode::Up | KeyCode::Char('k') => {
                app.selected_row = selected_index(app).map_or(0, |i| i.saturating_sub(1));
            }
            KeyCode::Home => app.selected_row = 0,
            KeyCode::End => app.selected_row = rows(app).len().saturating_sub(1),
            KeyCode::Char('s') => {
                app.thread_sort = match app.thread_sort {
                    ThreadSort::Cpu => ThreadSort::CtxSw,
                    ThreadSort::CtxSw => ThreadSort::Tid,
                    ThreadSort::Tid => ThreadSort::Cpu,
                };
                app.selected_row = 0;
            }
            KeyCode::Char('a') => {
                if let Some(row) = selected_thread(app) {
                    if row.affinity.is_some() {
                        app.affinity_dialog = Some(AffinityDialog {
                            identity: row.identity,
                            generation: app.snapshot.thread_view.generation,
                            preset: None,
                        });
                        app.open_modal = Some(ModalKind::Affinity);
                    } else {
                        app.status_message = Some(format!(
                            "Cannot change TID {} affinity: {}",
                            row.identity.tid,
                            row.affinity_error
                                .as_deref()
                                .unwrap_or("original mask unavailable")
                        ));
                    }
                } else {
                    app.status_message =
                        Some("Select a currently observed target thread first.".into());
                }
            }
            KeyCode::Enter | KeyCode::Char('l') => {
                if let Some(row) = selected_thread(app) {
                    if let Some(cpu) = row.current_cpu {
                        let cmd = app.toggle_core_scope(CoreScopeFilter::LogicalCpu(cpu as usize));
                        cmds.push(cmd);
                    } else {
                        app.set_status(format!(
                            "TID {} has no observed CPU yet.",
                            row.identity.tid
                        ));
                    }
                } else {
                    app.set_status("Select a currently observed target thread first.");
                }
            }
            KeyCode::Char('R') => {
                if let Some(row) = selected_thread(app) {
                    cmds.push(WorkerCommand::RevertThreadAffinity {
                        identity: row.identity,
                        generation: app.snapshot.thread_view.generation,
                    });
                } else {
                    app.status_message =
                        Some("Select a currently observed target thread first.".into());
                }
            }
            _ => return false,
        }
        true
    }

    fn close_dialog(app: &mut App) {
        app.affinity_dialog = None;
        app.open_modal = None;
    }

    fn next_preset(current: Option<AffinityPreset>, forward: bool) -> Option<AffinityPreset> {
        let i = current.map_or(0, |p| PRESETS.iter().position(|v| *v == p).unwrap_or(0) + 1);
        let i = if forward {
            (i + 1).min(PRESETS.len())
        } else {
            i.saturating_sub(1)
        };
        i.checked_sub(1).map(|i| PRESETS[i])
    }

    pub fn handle_affinity_modal(
        app: &mut App,
        key: KeyEvent,
        cmds: &mut Vec<WorkerCommand>,
    ) -> bool {
        if app.open_modal != Some(ModalKind::Affinity) {
            return false;
        }
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return true;
        }
        let Some(dialog) = app.affinity_dialog.as_ref() else {
            close_dialog(app);
            return true;
        };
        let (identity, generation, preset) = (dialog.identity, dialog.generation, dialog.preset);
        match key.code {
            KeyCode::Esc | KeyCode::Char('n' | 'N') => close_dialog(app),
            KeyCode::Char('y' | 'Y') => {
                if let Some(preset) = preset {
                    if dialog_current(app, dialog) {
                        cmds.push(WorkerCommand::ApplyThreadAffinity {
                            identity,
                            generation,
                            preset,
                        });
                    } else {
                        app.status_message = Some(
                            "Affinity cancelled: target generation changed or thread identity/mask is no longer observed."
                                .into(),
                        );
                    }
                }
                close_dialog(app);
            }
            KeyCode::Enter if preset.is_none() => close_dialog(app),
            KeyCode::Down | KeyCode::Char('j') | KeyCode::Up | KeyCode::Char('k') => {
                if let Some(dialog) = &mut app.affinity_dialog {
                    dialog.preset = next_preset(
                        preset,
                        matches!(key.code, KeyCode::Down | KeyCode::Char('j')),
                    );
                }
            }
            KeyCode::Char(ch @ '1'..='4') => {
                if let Some(dialog) = &mut app.affinity_dialog {
                    dialog.preset = Some(PRESETS[(ch as usize) - ('1' as usize)]);
                }
            }
            // Enter on a preset is inert. Only Y confirms.
            _ => {}
        }
        true
    }

    fn observation_text<'a>(arena: &'a Bump, value: &str) -> &'a str {
        let mut text = BumpString::with_capacity_in(value.len().min(160), arena);
        text.extend(
            value
                .chars()
                .take(160)
                .map(|c| if c.is_control() { ' ' } else { c }),
        );
        text.into_bump_str()
    }

    fn rate(arena: &Bump, value: Option<f64>, decimals: usize) -> &str {
        value
            .filter(|v| v.is_finite() && *v >= 0.0)
            .map_or("?", |v| text!(arena, "{v:.decimals$}"))
    }

    fn state_label<'a>(arena: &'a Bump, row: &ThreadRow) -> &'a str {
        let state = match row.state {
            ThreadState::Initialized => "Init",
            ThreadState::Ready => "Ready",
            ThreadState::Running => "Running",
            ThreadState::Standby => "Standby",
            ThreadState::Terminated => "Terminated",
            ThreadState::Waiting => "Waiting",
            ThreadState::Transition => "Transition",
            ThreadState::DeferredReady => "DeferredReady",
            ThreadState::GateWait => "GateWait",
            ThreadState::WaitingForProcessInSwap => "ProcessInSwap",
            ThreadState::Unknown(n) => return text!(arena, "State({n})"),
        };
        // KWAIT_REASON numeric values match the native scheduler snapshot.
        const WAIT_NAMES: [&str; 39] = [
            "Executive",
            "FreePage",
            "PageIn",
            "PoolAllocation",
            "DelayExecution",
            "Suspended",
            "UserRequest",
            "WrExecutive",
            "WrFreePage",
            "WrPageIn",
            "WrPoolAllocation",
            "WrDelayExecution",
            "WrSuspended",
            "WrUserRequest",
            "WrEventPair",
            "WrQueue",
            "WrLpcReceive",
            "WrLpcReply",
            "WrVirtualMemory",
            "WrPageOut",
            "WrRendezvous",
            "WrKeyedEvent",
            "WrTerminated",
            "WrProcessInSwap",
            "WrCpuRateControl",
            "WrCalloutStack",
            "WrKernel",
            "WrResource",
            "WrPushLock",
            "WrMutex",
            "WrQuantumEnd",
            "WrDispatchInt",
            "WrPreempted",
            "WrYieldExecution",
            "WrFastMutex",
            "WrGuardedMutex",
            "WrRundown",
            "WrAlertByThreadId",
            "WrDeferredPreempt",
        ];
        row.wait_reason.map_or_else(
            || state,
            |reason| {
                WAIT_NAMES.get(reason.0 as usize).map_or_else(
                    || text!(arena, "{state}/Wait({})", reason.0),
                    |label| text!(arena, "{state}/{label}"),
                )
            },
        )
    }

    fn address_label<'a>(arena: &'a Bump, row: &ThreadRow) -> &'a str {
        row.start_address
            .filter(|v| *v != 0)
            .map_or("?", |v| text!(arena, "0x{v:X}"))
    }

    fn name_label<'a>(arena: &'a Bump, row: &ThreadRow) -> &'a str {
        row.name
            .as_deref()
            .filter(|v| !v.trim().is_empty())
            .map_or("Name unavailable", |name| observation_text(arena, name))
    }

    fn affinity_label<'a>(arena: &'a Bump, row: &ThreadRow) -> &'a str {
        let Some(mask) = row.affinity else {
            return row.affinity_error.as_deref().map_or_else(
                || "?",
                |err| {
                    if err
                        .as_bytes()
                        .windows(6)
                        .any(|part| part.eq_ignore_ascii_case(b"denied"))
                    {
                        "Access denied"
                    } else {
                        "Unavailable"
                    }
                },
            );
        };
        let smt = match row.smt_eligible {
            Some(true) => " ⇄",
            Some(false) => "",
            None => " SMT?",
        };
        text!(arena, "G{}:0x{:X}{smt}", mask.group, mask.mask)
    }

    pub fn render(frame: &mut Frame, area: Rect, app: &App) {
        with_text_arena(|arena| render_inner(arena, frame, area, app));
    }

    fn render_inner(arena: &Bump, frame: &mut Frame, mut area: Rect, app: &App) {
        if area.is_empty() {
            return;
        }
        let ps = &app.snapshot.win32_etw.present_etw;
        let has_present = ps.degraded_reason.is_none()
            && ps.fps.is_finite()
            && ps.fps > 0.0
            && ps.frametime_avg_ms > 0.0;

        // Live DXGI/DxgKrnl ETW Frame Pacing Braille graph at top of Tab 6 when presenting.
        if has_present && area.height >= 12 {
            let show_spike_line = !ps.spike_correlations.is_empty() && area.height >= 14;
            let graph_h = ((u32::from(area.height) * 28) / 100).clamp(5, 8) as u16;
            let split = Layout::vertical([
                Constraint::Length(graph_h),
                Constraint::Length(u16::from(show_spike_line)),
                Constraint::Length(1),
                Constraint::Min(1),
            ])
            .split(area);
            let composed = ps.flip_mode.contains("Composed");
            let flip_style = if composed {
                Theme::yellow().add_modifier(Modifier::BOLD)
            } else {
                Theme::green()
            };
            let low1_style = if ps.frametime_p99_ms >= 16.7 {
                Theme::yellow()
            } else {
                Theme::fg_style()
            };
            let low01_style = if ps.frametime_p999_ms >= 25.0 {
                Theme::red()
            } else if ps.frametime_p999_ms >= 16.7 {
                Theme::yellow()
            } else {
                Theme::fg_style()
            };
            let ft_color = if composed {
                Theme::YELLOW
            } else if ps.frametime_p999_ms >= 25.0 {
                Theme::ORANGE
            } else {
                Theme::CYAN
            };
            let mut stats = vec![
                Span::styled("FPS ", Theme::dim()),
                Span::styled(text!(arena, "{:.1}", ps.fps), Theme::bright()),
                Span::styled(" │ Avg ", Theme::dim()),
                Span::styled(
                    text!(arena, "{:.1} ms", ps.frametime_avg_ms),
                    Theme::bright(),
                ),
            ];
            if area.width >= 112
                && ps.frametime_p50_ms.is_finite()
                && ps.frametime_p50_ms > 0.0
                && ps.frametime_p95_ms.is_finite()
                && ps.frametime_p95_ms > 0.0
            {
                stats.extend([
                    Span::styled(" │ p50 ", Theme::dim()),
                    Span::styled(
                        text!(arena, "{:.1} ms", ps.frametime_p50_ms),
                        Theme::fg_style(),
                    ),
                    Span::styled(" │ p95 ", Theme::dim()),
                    Span::styled(
                        text!(arena, "{:.1} ms", ps.frametime_p95_ms),
                        Theme::fg_style(),
                    ),
                ]);
            }
            stats.extend([
                Span::styled(" │ 1% Low ", Theme::dim()),
                Span::styled(text!(arena, "{:.1} ms", ps.frametime_p99_ms), low1_style),
                Span::styled(" │ 0.1% Low ", Theme::dim()),
                Span::styled(text!(arena, "{:.1} ms", ps.frametime_p999_ms), low01_style),
                Span::styled(" │ Flip: ", Theme::dim()),
                Span::styled(observation_text(arena, &ps.flip_mode), flip_style),
            ]);
            render_braille_plot(
                frame,
                split[0],
                BraillePlot {
                    title: "Frametime (ms)",
                    stats,
                    history: &app.history.frametime_ms,
                    enabled: true,
                    color: ft_color,
                    min_val: Some(0.0),
                    min_span: 4.0,
                    baseline: None,
                    axis_decimals: Some(1),
                },
            );
            if show_spike_line {
                if let Some((bucket_sec, spike_ms, reason)) = ps.spike_correlations.last() {
                    let spike_style = if *spike_ms >= 33.3 {
                        Theme::red()
                    } else {
                        Theme::yellow()
                    };
                    let spike_line = Line::from(vec![
                        Span::styled(
                            text!(arena, " Spikes ({}): ", ps.spike_correlations.len()),
                            Theme::dim(),
                        ),
                        Span::styled(text!(arena, "{spike_ms:.1} ms"), spike_style),
                        Span::styled(text!(arena, " @ {bucket_sec}s -> "), Theme::dim()),
                        Span::styled(observation_text(arena, reason), Theme::fg_style()),
                    ]);
                    frame.render_widget(Paragraph::new(spike_line).style(Theme::bg()), split[1]);
                }
            }
            render_h_rule(frame, split[2]);
            area = split[3];
        }

        let full = area.width >= 112;
        let medium = area.width >= 75;
        let chunks = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(if full { 1 } else { 3 }),
            Constraint::Length(usize::from(!has_present) as u16),
        ])
        .split(area);
        let sort_label = match app.thread_sort {
            ThreadSort::Cpu => "CPU%",
            ThreadSort::CtxSw => "CtxSw/s",
            ThreadSort::Tid => "TID",
        };
        let mut header_spans = match &app.target {
            TargetState::Attached { pid, name } => vec![
                Span::styled(text!(arena, " {name}"), Theme::bright()),
                Span::styled(text!(arena, " ({pid})"), Theme::dim()),
                Span::styled(" │ ", Theme::muted()),
                Span::styled(text!(arena, "{} threads", rows(app).len()), Theme::cyan()),
            ],
            _ => vec![Span::styled(" Threads & Frames", Theme::bright())],
        };
        header_spans.extend([
            Span::styled(" │ ", Theme::muted()),
            Span::styled(text!(arena, "Sort: {sort_label} (s)"), Theme::fg_style()),
            Span::styled(" │ ↑/↓ Select  a Affinity  R Revert", Theme::dim()),
        ]);
        frame.render_widget(
            Paragraph::new(Line::from(header_spans)).style(Theme::bg()),
            chunks[0],
        );
        render_h_rule(frame, chunks[1]);

        if let Some(view) = target_view(app) {
            if let Some(error) = &view.error {
                frame.render_widget(
                    Paragraph::new(text!(
                        arena,
                        " Thread sampling unavailable: {}",
                        observation_text(arena, error)
                    ))
                    .style(Theme::dim())
                    .wrap(Wrap { trim: false }),
                    chunks[2],
                );
            } else if view.rows.is_empty() {
                frame.render_widget(
                    Paragraph::new(" No target threads observed yet.").style(Theme::dim()),
                    chunks[2],
                );
            } else {
                render_table(arena, frame, chunks[2], app, full, medium);
                if let Some(row) = selected_thread(app) {
                    let mut lines = Vec::new();
                    if !full {
                        lines.push(Line::from(text!(
                            arena,
                            " TID {} │ {} │ Start {}",
                            row.identity.tid,
                            name_label(arena, row),
                            address_label(arena, row)
                        )));
                        if !medium {
                            lines.push(Line::from(text!(
                                arena,
                                " Primary affinity {}",
                                affinity_label(arena, row)
                            )));
                        }
                    }
                    lines.push(Line::from(text!(arena,
                        " ⇄ mask permits SMT siblings; not measured contention │ CPU% per logical processor │ ? unknown{}",
                        row.affinity_error
                            .as_deref()
                            .map_or("", |err| text!(arena,
                                " │ {}",
                                observation_text(arena, err)
                            ))
                    )));
                    frame.render_widget(Paragraph::new(lines).style(Theme::dim()), chunks[3]);
                }
            }
        } else {
            let message = if app.target.is_attached() {
                " Waiting for target thread observations."
            } else {
                " Attach a process (p) to inspect its threads."
            };
            frame.render_widget(Paragraph::new(message).style(Theme::dim()), chunks[2]);
        }

        if !has_present && chunks[4].height > 0 {
            let status_line = if let Some(reason) = ps.degraded_reason.as_deref() {
                text!(
                    arena,
                    " Frame pacing unavailable (ETW Present): {}",
                    observation_text(arena, reason)
                )
            } else {
                " Frame pacing: awaiting DXGI Present frames (v0.4 ETW Present: FPS, 1% / 0.1% lows, Flip mode)."
            };
            frame.render_widget(Paragraph::new(status_line).style(Theme::dim()), chunks[4]);
        }
    }

    fn render_table(
        arena: &Bump,
        frame: &mut Frame,
        area: Rect,
        app: &App,
        full: bool,
        medium: bool,
    ) {
        if area.is_empty() {
            return;
        }
        let sorted = sorted_rows(app);

        if full {
            // Full-width 7-column layout matching prototype/js/render-tabs.js
            let header = Row::new([
                Cell::from(
                    Line::from(Span::styled(" TID", Theme::dim())).alignment(Alignment::Right),
                ),
                Cell::from(Line::from(Span::styled(" Thread / Entry", Theme::dim()))),
                Cell::from(
                    Line::from(Span::styled("CPU %", Theme::dim())).alignment(Alignment::Right),
                ),
                Cell::from(
                    Line::from(Span::styled("CtxSw/s", Theme::dim())).alignment(Alignment::Right),
                ),
                Cell::from(Line::from(Span::styled(" State / Wait", Theme::dim()))),
                Cell::from(Line::from(Span::styled("CPU / Affinity", Theme::dim()))),
                Cell::from(
                    Line::from(Span::styled("Prio ", Theme::dim())).alignment(Alignment::Right),
                ),
            ])
            .height(1);

            let table_rows = sorted.into_iter().map(|row| {
                let cpu_style = match row.cpu_pct.filter(|v| v.is_finite()) {
                    Some(v) if v >= 40.0 => Theme::yellow().add_modifier(Modifier::BOLD),
                    Some(v) if v >= 10.0 => Theme::cyan(),
                    Some(v) if v > 0.0 => Theme::fg_style(),
                    _ => Theme::dim(),
                };
                let state_style = match row.state {
                    ThreadState::Running => Theme::green().add_modifier(Modifier::BOLD),
                    ThreadState::Ready | ThreadState::Standby | ThreadState::DeferredReady => {
                        Theme::cyan()
                    }
                    ThreadState::Waiting => Theme::dim(),
                    _ => Theme::fg_style(),
                };
                let entry_spans = match (
                    row.name.as_deref().filter(|v| !v.trim().is_empty()),
                    row.start_address.filter(|v| *v != 0),
                ) {
                    (Some(name), Some(addr)) => vec![
                        Span::styled(
                            text!(arena, " {}", observation_text(arena, name)),
                            Theme::fg_style(),
                        ),
                        Span::styled(text!(arena, " (0x{addr:X})"), Theme::dim()),
                    ],
                    (Some(name), None) => {
                        vec![Span::styled(
                            text!(arena, " {}", observation_text(arena, name)),
                            Theme::fg_style(),
                        )]
                    }
                    (None, Some(addr)) => {
                        vec![Span::styled(text!(arena, " 0x{addr:X}"), Theme::dim())]
                    }
                    (None, None) => vec![Span::styled(" Name unavailable (?)", Theme::dim())],
                };

                let mut cpu_aff_spans: Vec<Span<'_>> = Vec::new();
                if let Some(cpu) = row.current_cpu {
                    cpu_aff_spans.push(Span::styled(
                        text!(arena, "C{cpu:02}"),
                        Theme::cyan().add_modifier(Modifier::BOLD),
                    ));
                    cpu_aff_spans.push(Span::styled(" │ ", Theme::muted()));
                }
                if let Some(mask) = row.affinity {
                    cpu_aff_spans.push(Span::styled(
                        text!(arena, "G{}:0x{:X}", mask.group, mask.mask),
                        Theme::fg_style(),
                    ));
                    match row.smt_eligible {
                        Some(true) => cpu_aff_spans.push(Span::styled(
                            " ⇄",
                            Theme::yellow().add_modifier(Modifier::BOLD),
                        )),
                        Some(false) => {}
                        None => cpu_aff_spans.push(Span::styled(" SMT?", Theme::dim())),
                    }
                } else {
                    cpu_aff_spans.push(Span::styled(affinity_label(arena, row), Theme::dim()));
                }

                Row::new([
                    Cell::from(
                        Line::from(Span::styled(
                            text!(arena, "{}", row.identity.tid),
                            Theme::dim(),
                        ))
                        .alignment(Alignment::Right),
                    ),
                    Cell::from(Line::from(entry_spans)),
                    Cell::from(
                        Line::from(Span::styled(rate(arena, row.cpu_pct, 1), cpu_style))
                            .alignment(Alignment::Right),
                    ),
                    Cell::from(
                        Line::from(Span::styled(
                            rate(arena, row.switches_per_sec, 0),
                            Theme::fg_style(),
                        ))
                        .alignment(Alignment::Right),
                    ),
                    Cell::from(Line::from(Span::styled(
                        text!(arena, " {}", state_label(arena, row)),
                        state_style,
                    ))),
                    Cell::from(Line::from(cpu_aff_spans)),
                    Cell::from(
                        Line::from(Span::styled(
                            text!(arena, "{} ", row.base_priority),
                            if row.base_priority >= 12 {
                                Theme::cyan()
                            } else {
                                Theme::dim()
                            },
                        ))
                        .alignment(Alignment::Right),
                    ),
                ])
            });

            let widths = [
                Constraint::Percentage(7),
                Constraint::Percentage(29),
                Constraint::Percentage(8),
                Constraint::Percentage(10),
                Constraint::Percentage(17),
                Constraint::Percentage(23),
                Constraint::Percentage(6),
            ];
            let table = Table::new(table_rows, widths)
                .header(header)
                .column_spacing(1)
                .style(Theme::bg())
                .row_highlight_style(Theme::selected())
                .highlight_spacing(HighlightSpacing::Never);
            let mut state = TableState::default().with_selected(selected_index(app));
            frame.render_stateful_widget(table, area, &mut state);
            return;
        }

        let mut headers = vec!["TID", "CPU %", "CtxSw/s", "State/Wait"];
        let mut widths = vec![
            Constraint::Length(10),
            Constraint::Length(7),
            Constraint::Length(10),
            Constraint::Min(12),
        ];
        if medium {
            headers.push("CPU / Affinity");
            widths.push(Constraint::Length(28));
        }
        let table_rows = sorted.into_iter().map(|row| {
            let cpu_style = match row.cpu_pct.filter(|v| v.is_finite()) {
                Some(v) if v >= 40.0 => Theme::yellow().add_modifier(Modifier::BOLD),
                Some(v) if v >= 10.0 => Theme::cyan(),
                Some(v) if v > 0.0 => Theme::fg_style(),
                _ => Theme::dim(),
            };
            let state_style = match row.state {
                ThreadState::Running => Theme::green(),
                ThreadState::Ready | ThreadState::Standby | ThreadState::DeferredReady => {
                    Theme::cyan()
                }
                ThreadState::Waiting => Theme::dim(),
                _ => Theme::fg_style(),
            };
            let mut aff_spans = Vec::new();
            if let Some(cpu) = row.current_cpu {
                aff_spans.push(Span::styled(
                    text!(arena, "C{cpu:02}"),
                    Theme::cyan().add_modifier(Modifier::BOLD),
                ));
                aff_spans.push(Span::styled(" │ ", Theme::muted()));
            }
            if let Some(mask) = row.affinity {
                aff_spans.push(Span::styled(
                    text!(arena, "G{}:0x{:X}", mask.group, mask.mask),
                    Theme::fg_style(),
                ));
                match row.smt_eligible {
                    Some(true) => aff_spans.push(Span::styled(
                        " ⇄",
                        Theme::yellow().add_modifier(Modifier::BOLD),
                    )),
                    Some(false) => {}
                    None => aff_spans.push(Span::styled(" SMT?", Theme::dim())),
                }
            } else {
                aff_spans.push(Span::styled(affinity_label(arena, row), Theme::dim()));
            }
            let mut cells = vec![
                Cell::from(Span::styled(
                    text!(arena, "{}", row.identity.tid),
                    Theme::dim(),
                )),
                Cell::from(Span::styled(rate(arena, row.cpu_pct, 1), cpu_style)),
                Cell::from(Span::styled(
                    rate(arena, row.switches_per_sec, 0),
                    Theme::fg_style(),
                )),
                Cell::from(Span::styled(state_label(arena, row), state_style)),
            ];
            if medium {
                cells.push(Cell::from(Line::from(aff_spans)));
            }
            Row::new(cells)
        });
        let table = Table::new(table_rows, widths)
            .header(Row::new(headers).style(Theme::dim()))
            .column_spacing(1)
            .style(Theme::bg())
            .row_highlight_style(Theme::selected())
            .highlight_spacing(HighlightSpacing::Never);
        let mut state = TableState::default().with_selected(selected_index(app));
        frame.render_stateful_widget(table, area, &mut state);
    }

    fn affinity_lines(dialog: &AffinityDialog, valid: bool) -> Vec<Line<'static>> {
        let mut lines = vec![
            Line::from(format!(
                " PID {} / TID {}: runtime affinity",
                dialog.identity.pid, dialog.identity.tid
            )),
            Line::from(Span::styled(
                if valid {
                    " Choose a preset; Y confirms. N/Esc cancel."
                } else {
                    " Target generation or thread changed; apply unavailable."
                },
                if valid { Theme::dim() } else { Theme::yellow() },
            )),
            Line::from(Span::styled(
                if dialog.preset.is_none() {
                    "> Cancel (default)"
                } else {
                    "  Cancel (default)"
                },
                if dialog.preset.is_none() {
                    Theme::selected()
                } else {
                    Theme::fg_style()
                },
            )),
        ];
        for (i, preset) in PRESETS.iter().enumerate() {
            lines.push(Line::from(Span::styled(
                format!(
                    "{}{}  {:<13} {}",
                    if dialog.preset == Some(*preset) {
                        ">"
                    } else {
                        " "
                    },
                    i + 1,
                    preset_label(*preset),
                    preset_detail(*preset)
                ),
                if dialog.preset == Some(*preset) {
                    Theme::selected()
                } else {
                    Theme::fg_style()
                },
            )));
        }
        lines.push(Line::from(Span::styled(
            if valid {
                " ↑/↓ or 1–4 select │ Y Apply │ N/Esc Cancel"
            } else {
                " N/Esc Cancel"
            },
            Theme::dim(),
        )));
        lines
    }

    fn affinity_popup(area: Rect, lines: &[Line<'_>]) -> Option<Rect> {
        // Two border cells in each dimension; no wrapping or clipped rows.
        let w = u16::try_from(lines.iter().map(Line::width).max().unwrap_or(0) + 2)
            .ok()?
            .max(20);
        let h = u16::try_from(lines.len() + 2).ok()?;
        if area.width < w || area.height < h {
            return None;
        }
        Some(Rect::new(
            area.x + (area.width - w) / 2,
            area.y + (area.height - h) / 2,
            w,
            h,
        ))
    }

    /// The caller must gate Y on the actual drawn area and current selection.
    /// A valid target, selected preset, and all visible prompt rows are required.
    pub fn confirmation_fits(area: Rect, app: &App) -> bool {
        if app.open_modal != Some(ModalKind::Affinity) {
            return false;
        }
        app.affinity_dialog.as_ref().is_some_and(|dialog| {
            dialog.preset.is_some()
                && dialog_current(app, dialog)
                && affinity_popup(area, &affinity_lines(dialog, true)).is_some()
        })
    }

    pub fn render_affinity_modal(frame: &mut Frame, area: Rect, app: &App) {
        if area.is_empty() || app.open_modal != Some(ModalKind::Affinity) {
            return;
        }
        let Some(dialog) = &app.affinity_dialog else {
            return;
        };
        let valid = dialog_current(app, dialog);
        let lines = affinity_lines(dialog, valid);
        let Some(popup) = affinity_popup(area, &lines) else {
            // Never render a partially visible confirmation prompt.
            frame.render_widget(Clear, area);
            frame.render_widget(
                Paragraph::new(if valid {
                    "Resize to confirm; Esc cancels."
                } else {
                    "Affinity unavailable; Esc cancels."
                })
                .style(Theme::elev())
                .wrap(Wrap { trim: false }),
                area,
            );
            return;
        };
        frame.render_widget(Clear, popup);
        frame.render_widget(
            Paragraph::new(lines).style(Theme::elev()).block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Theme::rule())
                    .title(" Affinity Sandbox "),
            ),
            popup,
        );
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::ui::app::AppInit;
        use crossterm::event::KeyModifiers;
        use ratatui::{backend::TestBackend, Terminal};
        use zen2top_platform::core::config::Zen2Config;

        fn fixture() -> App {
            let mut app = App::new(AppInit {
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
            });
            app.snapshot.thread_view = ThreadView {
                pid: Some(7),
                generation: 42,
                error: None,
                rows: vec![
                    ThreadRow {
                        identity: ThreadIdentity {
                            pid: 7,
                            tid: 12,
                            creation_time_100ns: 44,
                        },
                        cpu_pct: Some(42.5),
                        switches_per_sec: Some(123.0),
                        state: ThreadState::Waiting,
                        wait_reason: Some(WaitReason(29)),
                        start_address: Some(0x1234),
                        name: Some("render-worker".into()),
                        affinity: Some(GroupMask {
                            group: 2,
                            mask: 0b0101,
                        }),
                        affinity_error: None,
                        smt_eligible: Some(true),
                        current_cpu: Some(4),
                        base_priority: 8,
                    },
                    ThreadRow {
                        identity: ThreadIdentity {
                            pid: 7,
                            tid: 13,
                            creation_time_100ns: 45,
                        },
                        cpu_pct: None,
                        switches_per_sec: None,
                        state: ThreadState::Unknown(99),
                        wait_reason: None,
                        start_address: None,
                        name: None,
                        affinity: None,
                        affinity_error: Some("scheduler access denied".into()),
                        smt_eligible: None,
                        current_cpu: None,
                        base_priority: 8,
                    },
                ],
            };
            app
        }

        fn render_text(app: &App, w: u16, h: u16, modal: bool) -> String {
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            terminal
                .draw(|frame| {
                    if modal {
                        render_affinity_modal(frame, frame.area(), app);
                    } else {
                        render(frame, frame.area(), app);
                    }
                })
                .unwrap();
            let buffer = terminal.backend().buffer();
            (0..h)
                .map(|y| (0..w).map(|x| buffer[(x, y)].symbol()).collect::<String>())
                .collect::<Vec<_>>()
                .join("\n")
        }

        fn key(code: KeyCode) -> KeyEvent {
            KeyEvent::new(code, KeyModifiers::NONE)
        }

        #[test]
        fn renders_observations_and_unavailable_data() {
            let app = fixture();
            let text = render_text(&app, 132, 16, false);
            for expected in [
                "42.5",
                "123",
                "Waiting/WrMutex",
                "render-worker",
                "0x1234",
                "G2:0x5 ⇄",
                "Access denied",
                "State(99)",
                "v0.4 ETW Present",
                "not measured contention",
            ] {
                assert!(text.contains(expected), "missing {expected}: {text}");
            }
            assert!(text.contains('?'));
            let compact = render_text(&app, 68, 12, false);
            assert!(compact.contains("render-worker"));
            assert!(compact.contains("0x1234"));
        }

        #[test]
        fn selection_clamps_and_stale_target_rows_are_hidden() {
            let mut app = fixture();
            let mut commands = Vec::new();
            app.selected_row = usize::MAX;
            handle_key(&mut app, key(KeyCode::Down), &mut commands);
            assert_eq!(app.selected_row, 1);
            handle_key(&mut app, key(KeyCode::Up), &mut commands);
            assert_eq!(app.selected_row, 0);
            app.target = TargetState::Attached {
                pid: 8,
                name: "other".into(),
            };
            let text = render_text(&app, 100, 8, false);
            assert!(text.contains("Waiting for target thread observations"));
            assert!(!text.contains("render-worker"));
            handle_key(&mut app, key(KeyCode::Char('a')), &mut commands);
            handle_key(&mut app, key(KeyCode::Char('R')), &mut commands);
            assert!(commands.is_empty());
            assert!(app.open_modal.is_none());
        }

        #[test]
        fn confirmation_retains_identity_across_row_reorder() {
            let mut app = fixture();
            let identity = app.snapshot.thread_view.rows[0].identity;
            let generation = app.snapshot.thread_view.generation;
            let mut commands = Vec::new();
            handle_key(&mut app, key(KeyCode::Char('a')), &mut commands);
            let text = render_text(&app, 100, 16, true);
            for expected in [
                "Cancel (default)",
                "PID 7 / TID 12",
                "CCX0",
                "CCX1",
                "Physical-only",
                "Single-core",
                "Y confirms",
            ] {
                assert!(text.contains(expected), "{text}");
            }
            handle_affinity_modal(&mut app, key(KeyCode::Enter), &mut commands);
            assert!(commands.is_empty());
            assert!(app.open_modal.is_none());
            handle_key(&mut app, key(KeyCode::Char('a')), &mut commands);
            handle_affinity_modal(&mut app, key(KeyCode::Char('3')), &mut commands);
            handle_affinity_modal(&mut app, key(KeyCode::Enter), &mut commands);
            assert!(commands.is_empty());
            app.snapshot.thread_view.rows[1].cpu_pct = Some(80.0);
            app.snapshot.thread_view.rows.swap(0, 1);
            handle_affinity_modal(&mut app, key(KeyCode::Char('y')), &mut commands);
            assert_eq!(
                commands,
                vec![WorkerCommand::ApplyThreadAffinity {
                    identity,
                    generation,
                    preset: AffinityPreset::PhysicalOnly
                }]
            );
            app.selected_row = 1;
            handle_key(&mut app, key(KeyCode::Char('R')), &mut commands);
            assert_eq!(
                commands[1],
                WorkerCommand::RevertThreadAffinity {
                    identity,
                    generation
                }
            );
        }

        #[test]
        fn recycled_or_denied_thread_does_not_dispatch_apply() {
            let mut app = fixture();
            let mut commands = Vec::new();
            handle_key(&mut app, key(KeyCode::Char('a')), &mut commands);
            handle_affinity_modal(&mut app, key(KeyCode::Char('2')), &mut commands);
            app.snapshot.thread_view.rows[0]
                .identity
                .creation_time_100ns += 1;
            handle_affinity_modal(&mut app, key(KeyCode::Char('y')), &mut commands);
            assert!(commands.is_empty());
            assert!(app
                .status_message
                .as_deref()
                .unwrap()
                .contains("no longer observed"));
            app.selected_row = 1;
            handle_key(&mut app, key(KeyCode::Char('a')), &mut commands);
            assert!(app.open_modal.is_none());
            assert!(app
                .status_message
                .as_deref()
                .unwrap()
                .contains("access denied"));
        }

        #[test]
        fn same_identity_in_new_generation_cannot_confirm_old_dialog() {
            let mut app = fixture();
            let mut commands = Vec::new();
            let identity = app.snapshot.thread_view.rows[0].identity;
            handle_key(&mut app, key(KeyCode::Char('a')), &mut commands);
            handle_affinity_modal(&mut app, key(KeyCode::Char('1')), &mut commands);
            assert!(confirmation_fits(Rect::new(0, 0, 100, 16), &app));
            app.snapshot.thread_view.generation += 1;
            assert!(!confirmation_fits(Rect::new(0, 0, 100, 16), &app));
            let text = render_text(&app, 100, 16, true);
            assert!(text.contains("apply unavailable"));
            assert!(!text.contains("Y Apply"));
            handle_affinity_modal(&mut app, key(KeyCode::Char('y')), &mut commands);
            assert!(commands.is_empty());
            assert!(app
                .status_message
                .as_deref()
                .unwrap()
                .contains("generation changed"));
            handle_key(&mut app, key(KeyCode::Char('R')), &mut commands);
            assert_eq!(
                commands,
                vec![WorkerCommand::RevertThreadAffinity {
                    identity,
                    generation: 43
                }]
            );
        }

        #[test]
        fn confirmation_requires_all_prompt_rows_and_visible_selection() {
            let mut app = fixture();
            let mut commands = Vec::new();
            handle_key(&mut app, key(KeyCode::Char('a')), &mut commands);
            assert!(!confirmation_fits(Rect::new(0, 0, 100, 16), &app));
            handle_affinity_modal(&mut app, key(KeyCode::Char('4')), &mut commands);
            let lines = affinity_lines(app.affinity_dialog.as_ref().unwrap(), true);
            let popup = affinity_popup(Rect::new(0, 0, 100, 16), &lines).unwrap();
            assert!(confirmation_fits(
                Rect::new(0, 0, popup.width, popup.height),
                &app
            ));
            assert!(!confirmation_fits(
                Rect::new(0, 0, popup.width - 1, popup.height),
                &app
            ));
            assert!(!confirmation_fits(
                Rect::new(0, 0, popup.width, popup.height - 1),
                &app
            ));
            let full = render_text(&app, popup.width, popup.height, true);
            for expected in [
                ">4  Single-core",
                "allowed SMT siblings",
                "CCX0",
                "CCX1",
                "Physical-only",
                "Cancel (default)",
                "Y Apply",
            ] {
                assert!(full.contains(expected), "missing {expected}: {full}");
            }
            for (w, h) in [
                (popup.width - 1, popup.height),
                (popup.width, popup.height - 1),
                (12, 3),
                (1, 1),
            ] {
                let narrow = render_text(&app, w, h, true);
                assert!(!narrow.contains("Y Apply"));
                assert!(!narrow.contains("Single-core"));
                assert!(!confirmation_fits(Rect::new(0, 0, w, h), &app));
            }
        }

        #[test]
        fn renders_present_etw_percentiles_flip_mode_and_spike_correlation() {
            let mut app = fixture();
            app.snapshot.win32_etw.present_etw = zen2top_platform::headless::PresentEtwSummary {
                fps: 60.0,
                frametime_avg_ms: 16.7,
                frametime_p50_ms: 16.6,
                frametime_p95_ms: 17.4,
                frametime_p99_ms: 19.2,
                frametime_p999_ms: 38.5,
                fps_1pct_low: 52.1,
                fps_01pct_low: 26.0,
                flip_mode: "Hardware: Independent Flip".into(),
                composed_flip_pct: Some(0.0),
                spike_correlations: vec![(12, 38.5, "DPC/IRQ 11.2%, HardPF 35/s".into())],
                degraded_reason: None,
            };
            app.history.frametime_ms.push_observation(Some(16.7));
            let text = render_text(&app, 140, 20, false);
            for expected in [
                "Frametime (ms)",
                "FPS 60.0",
                "Avg 16.7 ms",
                "p50 16.6 ms",
                "p95 17.4 ms",
                "1% Low 19.2 ms",
                "0.1% Low 38.5 ms",
                "Hardware: Independent Flip",
                "Spikes (1):",
                "38.5 ms @ 12s -> DPC/IRQ 11.2%, HardPF 35/s",
            ] {
                assert!(text.contains(expected), "missing {expected}: {text}");
            }
            assert!(!text.contains("awaiting DXGI Present frames"));
        }

        #[test]
        fn renders_graceful_degradation_when_present_etw_unavailable() {
            let mut app = fixture();
            app.snapshot.win32_etw.present_etw =
                zen2top_platform::headless::PresentEtwSummary::degraded(
                    "access denied (requires Administrator or Performance Log Users)",
                );
            let text = render_text(&app, 132, 16, false);
            assert!(
                text.contains("Frame pacing unavailable (ETW Present): access denied"),
                "missing degraded notice: {text}"
            );
            assert!(!text.contains("Frametime (ms)"));
        }
    }
}

#[cfg(windows)]
pub use native::*;

#[cfg(not(windows))]
pub fn handle_key(_app: &mut App, _key: KeyEvent, _cmds: &mut Vec<WorkerCommand>) -> bool {
    false
}

#[cfg(not(windows))]
pub fn confirmation_fits(_area: Rect, _app: &App) -> bool {
    false
}

#[cfg(not(windows))]
pub fn render(frame: &mut Frame, area: Rect, _app: &App) {
    frame.render_widget(
        ratatui::widgets::Paragraph::new(" Threads & Frames requires Windows native telemetry."),
        area,
    );
}
