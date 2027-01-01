//! Borderless `ratatui` TUI shell, panic-safe terminal RAII guard, and non-blocking live worker.

pub mod app;
pub mod braille;
pub mod chrome;
#[cfg(feature = "window-ui")]
pub(crate) mod desktop;
pub mod modals;
#[cfg(all(windows, zen2top_pgo_training))]
pub(crate) mod pgo_training;
mod pipeline_bars;
#[cfg(windows)]
pub(super) mod rtss_metrics;
pub mod tab_advisor;
pub mod tab_cache;
pub mod tab_memory;
pub mod tab_overview;
pub mod tab_pipeline;
pub mod tab_profiler;
pub mod tab_threads;
pub mod tab_tlb;
mod text_arena;

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender},
        Arc, Once,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::Context;
use crossterm::{
    cursor::{Hide, Show},
    event::{self, DisableMouseCapture, EnableMouseCapture, Event, KeyEventKind},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    backend::CrosstermBackend,
    layout::{Constraint, Direction, Layout},
    widgets::Block,
    Frame, Terminal,
};
use zen2top_platform::{
    allocator::{AllocatorInspector, AllocatorReport, Layer1AllocatorInspector},
    core::{
        baseline::{
            compare_baselines, deserialize_baseline_json, serialize_baseline_json,
            BaselineSnapshot, RawCumulativeCounters,
        },
        config::{parse_config, Zen2Config},
        csv_parser::{
            aggregate_filtered_core_rows, checked_ratio, checked_raw_count, filter_parsed_core,
            filter_parsed_l3_ccx, merge_core_samples_into, merge_l3_samples_into,
            parse_report_core_csv, parse_report_l3_csv, CcxL3Row, CoreCounters, CounterId,
            CsvSampleOptions, ParsedCoreCsv, ParsedL3Csv,
        },
        diagnostics::{
            DiagnosticCcxLatency, DiagnosticCpu, DiagnosticEngine, DiagnosticInput, TierCpiSummary,
        },
        metrics::{
            aggregate_smt_pairs, compute_core_metrics, summarize_ccx, CcxSummary, CoreMetrics,
            SmtPair, StallStackDynamics, StallStackTracker,
        },
        packs::{pack_core_pmcs_for_family, MetricPack, PackPlan},
        HeadlessExitCode,
    },
    etw::{EtwProfilerStatus, ProfilerSnapshot},
    headless::map_pmu_diagnostics,
    headless_host::attach_target,
    live::{
        build_target_symbol_resolver, discover_topology, discover_uprof_cli, discover_uprof_pcm,
        run_coordinated_ibs_burst, sync_observed_modules_into_resolver, CoordinatedBurstOutcome,
        DiscoveredTopology, LiveEtwProfiler, LiveWin32Sampler, RetainedTarget,
    },
    pmu::{
        contention::{EvictionDecision, EvictionPromptState},
        uprof::UprofBackend,
        uprof_burst::{BurstDegradationReason, BurstProgress},
        BurstRequest, PmuBackend, PmuCoordinator, PmuSample, SAMPLING_INTERVALS_MS,
    },
    symbols::{SymbolLoadOptions, TieredSymbolResolver},
};

use self::{
    app::{
        App, AppInit, CoreScopeFilter, LiveSnapshot, ModalKind, ProcessEntry, Tab, TargetState,
        WorkerCommand, WorkerEvent, MAX_SMOOTH_SAMPLES,
    },
    chrome::Theme,
};
use crate::Cli;

#[cfg(windows)]
use zen2top_platform::win32::threads::{
    apply_thread_affinity_preset, AffinityPreset, SchedulerError, ThreadAffinityRevert,
    ThreadIdentity, ThreadSampler,
};

const UI_POLL_INTERVAL: Duration = Duration::from_millis(25);
const WORKER_POLL_SLICE: Duration = Duration::from_millis(16);
const MIN_LIVE_OS_DELTA: Duration = Duration::from_millis(20);
const ALLOCATOR_REFRESH_INTERVAL: Duration = Duration::from_secs(1);
const TUI_VA_REFRESH_INTERVAL: Duration = Duration::from_secs(15);
#[cfg(windows)]
const TUI_THREAD_REFRESH_INTERVAL: Duration = Duration::from_secs(1);
const ETW_PROFILER_REFRESH_INTERVAL: Duration = Duration::from_secs(1);
const WORKER_CHANNEL_BOUND: usize = 32;

static TERMINAL_ACTIVE: AtomicBool = AtomicBool::new(false);
static PANIC_HOOK_INSTALLED: Once = Once::new();

/// Generic RAII guard running a cleanup callback on normal drop and panic unwind.
pub struct RestoreOnDrop<F: FnOnce()> {
    cleanup: Option<F>,
}

impl<F: FnOnce()> RestoreOnDrop<F> {
    pub fn new(cleanup: F) -> Self {
        Self {
            cleanup: Some(cleanup),
        }
    }
}

impl<F: FnOnce()> Drop for RestoreOnDrop<F> {
    fn drop(&mut self) {
        if let Some(cleanup) = self.cleanup.take() {
            cleanup();
        }
    }
}

/// Panic-safe terminal RAII guard managing raw mode and the alternate screen buffer.
pub struct TerminalGuard {
    terminal: Terminal<CrosstermBackend<io::Stdout>>,
    _restore: RestoreOnDrop<fn()>,
}

impl TerminalGuard {
    pub fn enter() -> anyhow::Result<Self> {
        install_panic_restore_hook();
        enable_raw_mode().context("enable terminal raw mode")?;
        TERMINAL_ACTIVE.store(true, Ordering::SeqCst);
        let restore = RestoreOnDrop::new(restore_terminal_best_effort as fn());

        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen, EnableMouseCapture, Hide)
            .context("enter alternate terminal screen")?;
        let backend = CrosstermBackend::new(stdout);
        let mut terminal = Terminal::new(backend).context("initialize ratatui terminal")?;
        terminal.clear().context("clear terminal screen")?;
        Ok(Self {
            terminal,
            _restore: restore,
        })
    }

    pub fn draw(&mut self, app: &mut App) -> io::Result<Option<ratatui::layout::Rect>> {
        let mut visible_confirmation = None;
        self.terminal.draw(|frame| {
            let area = frame.area();
            modals::prepare_eviction_view(area, app);
            if confirmation_fits(area, app) {
                visible_confirmation = Some(area);
            }
            draw_ui(frame, app);
        })?;
        if let Some(area) = app.eviction_viewport {
            modals::note_eviction_rendered(area, app);
        }
        Ok(visible_confirmation)
    }
}

fn confirmation_fits(area: ratatui::layout::Rect, app: &App) -> bool {
    match app.open_modal {
        Some(ModalKind::IfeoConfirm) => tab_tlb::confirmation_fits(area, app),
        Some(ModalKind::ProcessPicker) => modals::process_picker_fits(area, app),
        #[cfg(windows)]
        Some(ModalKind::Affinity) => tab_threads::confirmation_fits(area, app),
        _ => false,
    }
}

fn install_panic_restore_hook() {
    PANIC_HOOK_INSTALLED.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            restore_terminal_best_effort();
            prev(info);
        }));
    });
}

fn restore_terminal_best_effort() {
    if TERMINAL_ACTIVE.swap(false, Ordering::SeqCst) {
        let _ = disable_raw_mode();
        let mut stdout = io::stdout();
        let _ = execute!(stdout, DisableMouseCapture, Show, LeaveAlternateScreen);
        let _ = stdout.flush();
    }
}

/// Pure render entry point shared between the live `CrosstermBackend` and `TestBackend` tests.
pub fn draw_ui(frame: &mut Frame, app: &App) {
    let area = frame.area();
    frame.render_widget(Block::default().style(Theme::bg()), area);
    if area.height < 3 || area.width == 0 {
        return;
    }

    // Strictly <= 2 top chrome lines and 1 bottom chrome line (AG-06).
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .split(area);

    chrome::render_top_chrome(frame, vertical[0], app);

    let main_area = vertical[1];
    let after_banner = if let Some(banner) = app.status_banner() {
        let split = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(1), Constraint::Min(0)])
            .split(main_area);
        chrome::render_status_banner(frame, split[0], &banner);
        split[1]
    } else {
        main_area
    };

    let body_area = if app.ccx_open && after_banner.height >= 6 {
        let ccx_height = chrome::ccx_strip_height(app).min(after_banner.height.saturating_sub(3));
        let split = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(ccx_height),
                Constraint::Length(1),
                Constraint::Min(0),
            ])
            .split(after_banner);
        chrome::render_ccx_strip(frame, split[0], app);
        chrome::render_h_rule(frame, split[1]);
        split[2]
    } else {
        after_banner
    };

    match app.active_tab {
        Tab::Overview => tab_overview::render(frame, body_area, app),
        Tab::Cache => tab_cache::render(frame, body_area, app),
        Tab::Tlb => tab_tlb::render(frame, body_area, app),
        Tab::Memory => tab_memory::render(frame, body_area, app),
        Tab::Advisor => tab_advisor::render(frame, body_area, app),
        Tab::Threads => tab_threads::render(frame, body_area, app),
        Tab::Profiler => tab_profiler::render(frame, body_area, app),
        Tab::UPipe => tab_pipeline::render(frame, body_area, app),
    }

    if app.open_modal.is_none() {
        if let Some(msg) = &app.status_message {
            if main_area.height > 0 {
                let toast_area = ratatui::layout::Rect::new(
                    main_area.x,
                    main_area.y + main_area.height.saturating_sub(1),
                    main_area.width,
                    1,
                );
                chrome::render_toast(frame, toast_area, msg);
            }
        }
    }

    chrome::render_bottom_chrome(frame, vertical[2], app);

    if app.open_modal == Some(ModalKind::IfeoConfirm) {
        tab_tlb::render_confirmation(frame, area, app);
    } else if app.open_modal.is_some() {
        #[cfg(windows)]
        if app.open_modal == Some(ModalKind::Affinity) {
            tab_threads::render_affinity_modal(frame, area, app);
            return;
        }
        modals::render(frame, area, app);
    }
}

#[cfg(windows)]
fn update_rtss(
    app: &App,
    changed: bool,
    last_sample: &mut Option<Instant>,
    mut publish: impl FnMut(&[(&str, Option<f64>)]) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    // Reset observations on scope changes, pauses, and prolonged sampling gaps.
    let ready = !app.paused && app.accepts_live_snapshot() && app.snapshot.sample_count > 0;
    if ready && changed {
        publish(&rtss_metrics::values(&app.snapshot))?;
        *last_sample = Some(Instant::now());
    } else if last_sample.is_some_and(|last| {
        !ready
            || last.elapsed() > Duration::from_millis(app.interval_ms.saturating_mul(4).max(5_000))
    }) {
        publish(&[])?;
        *last_sample = None;
    }
    Ok(())
}

#[cfg(windows)]
fn run_rtss_stream(
    app: &mut App,
    event_rx: &Receiver<WorkerEvent>,
    duration: Option<Duration>,
    stop: impl Fn() -> bool,
    mut publish: impl FnMut(&[(&str, Option<f64>)]) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let started = Instant::now();
    let mut last_sample = None;
    while !stop() && duration.is_none_or(|limit| started.elapsed() < limit) {
        let timeout = duration.map_or(UI_POLL_INTERVAL, |limit| {
            UI_POLL_INTERVAL.min(limit.saturating_sub(started.elapsed()))
        });
        let changed = match event_rx.recv_timeout(timeout) {
            Ok(ev) => {
                match &ev {
                    WorkerEvent::StatusNotice(message)
                    | WorkerEvent::PmcRecovery { message, .. } => {
                        eprintln!("zen2top: {message}");
                    }
                    WorkerEvent::Contention { .. } => {
                        eprintln!("zen2top: PMU contention; streaming available Win32 metrics only. Use the TUI to review recovery.");
                    }
                    _ => {}
                }
                let changed =
                    app.accepts_live_snapshot() && matches!(&ev, WorkerEvent::Snapshot(_));
                app.apply_worker_event(ev);
                changed
            }
            Err(mpsc::RecvTimeoutError::Timeout) => false,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                anyhow::bail!("telemetry worker disconnected")
            }
        };
        update_rtss(app, changed, &mut last_sample, &mut publish)?;
    }
    Ok(())
}

/// Keep the worker alive for exactly one live session, including startup errors.
struct LiveWorker {
    commands: mpsc::Sender<WorkerCommand>,
    handle: Option<JoinHandle<()>>,
}

impl LiveWorker {
    fn stop(&mut self) -> anyhow::Result<()> {
        if let Some(handle) = self.handle.take() {
            let _ = self.commands.send(WorkerCommand::Shutdown);
            anyhow::ensure!(handle.join().is_ok(), "telemetry worker panicked");
        }
        Ok(())
    }
}

impl Drop for LiveWorker {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

fn start_session(cli: &Cli) -> anyhow::Result<(App, Receiver<WorkerEvent>, LiveWorker)> {
    let config = if let Some(path) = cli.config.as_deref() {
        let text = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        parse_config(&text).with_context(|| format!("parse {}", path.display()))?
    } else {
        let default_path = zen2top_platform::live::resolve_config_path(None);
        fs::read_to_string(&default_path)
            .ok()
            .and_then(|text| parse_config(&text).ok())
            .unwrap_or_default()
    };

    let enabled_packs = config.resolve_default_packs(
        cli.effective_preset(),
        cli.packs.as_ref().map(|selection| selection.0.as_slice()),
    )?;
    let active_baseline = cli
        .baseline
        .as_deref()
        .map(|path| {
            let text =
                fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
            deserialize_baseline_json(&text).with_context(|| format!("parse {}", path.display()))
        })
        .transpose()?;

    let topology = discover_topology();
    let interval_ms = cli.sampling_interval_ms(&enabled_packs, topology.cpu_family)?;
    let initial_target = cli
        .target
        .as_deref()
        .map(|name| TargetState::Waiting {
            name: name.to_string(),
        })
        .unwrap_or(TargetState::SystemWide);

    let mut app = App::new(AppInit {
        config: config.clone(),
        enabled_packs: enabled_packs.clone(),
        no_pmu: cli.no_pmu,
        interval_ms,
        target: initial_target,
        logical_cpus: topology.logical_cpus,
        active_baseline: active_baseline.clone(),
    });
    if let Some(brand) = &topology.cpu_brand {
        app.cpu_label = brand.clone();
    }
    app.smooth_samples = cli.smooth.clamp(1, MAX_SMOOTH_SAMPLES);
    app.set_cpu_family(topology.cpu_family);

    let (event_tx, event_rx) = mpsc::sync_channel::<WorkerEvent>(WORKER_CHANNEL_BOUND);
    let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerCommand>();
    let (recycle_tx, recycle_rx) = mpsc::sync_channel(WORKER_CHANNEL_BOUND);
    app.snapshot_recycle = Some(recycle_tx);
    // Overlay-only consumers never display TUI history.
    app.retain_history = !cli.headless;

    if let Some(target_spec) = cli.target.clone() {
        let _ = cmd_tx.send(WorkerCommand::AttachTarget(target_spec));
    }

    let worker_handle = spawn_telemetry_worker(
        WorkerConfig {
            config,
            topology,
            enabled_packs,
            no_pmu: cli.no_pmu,
            headless_rtss: (cli.rtss || cli.traffic_monitor) && cli.headless,
            interval_ms,
            smooth_samples: app.smooth_samples,
            baseline: active_baseline,
        },
        cmd_rx,
        event_tx,
        recycle_rx,
    );

    Ok((
        app,
        event_rx,
        LiveWorker {
            commands: cmd_tx,
            handle: Some(worker_handle),
        },
    ))
}

/// Runs the shared live telemetry worker with a TUI or a headless RTSS/TrafficMonitor consumer.
pub(crate) fn run(cli: Cli) -> anyhow::Result<HeadlessExitCode> {
    // Lower priority to reduce scheduling contention with normal-priority targets.
    #[cfg(windows)]
    let _ = zen2top_platform::win32::threads::lower_current_process_priority();

    #[cfg(windows)]
    let stop = if cli.headless {
        Some(
            zen2top_platform::win32::console_stop::ConsoleStop::new()
                .context("install headless console interrupt handler")?,
        )
    } else {
        None
    };
    #[cfg(windows)]
    let mut rtss = if cli.rtss {
        let mut publisher =
            zen2top_platform::win32::rtss::Publisher::new().context("initialize RTSS provider")?;
        publisher.publish(&rtss_metrics::values(&app::LiveSnapshot::default()))?;
        Some(publisher)
    } else {
        None
    };
    #[cfg(windows)]
    let mut traffic_monitor = if cli.traffic_monitor {
        Some(
            zen2top_platform::win32::traffic_monitor::Publisher::new(0)
                .context("initialize TrafficMonitor publisher")?,
        )
    } else {
        None
    };
    #[cfg(not(windows))]
    anyhow::ensure!(!cli.rtss, "RTSS data publishing requires Windows");
    #[cfg(not(windows))]
    anyhow::ensure!(
        !cli.traffic_monitor,
        "TrafficMonitor data publishing requires Windows"
    );
    let (mut app, event_rx, mut worker) = start_session(&cli)?;
    let cmd_tx = &worker.commands;
    #[cfg(windows)]
    let interval_ms = app.interval_ms;

    #[cfg(windows)]
    if let Some(publisher) = traffic_monitor.as_mut() {
        publisher.publish(
            &rtss_metrics::values(&app::LiveSnapshot::default()),
            interval_ms as u32,
        )?;
    }

    let loop_result = (|| -> anyhow::Result<()> {
        #[cfg(windows)]
        if let Some(stop) = &stop {
            anyhow::ensure!(
                rtss.is_some() || traffic_monitor.is_some(),
                "headless live publisher not initialized"
            );
            let target_label = match (rtss.is_some(), traffic_monitor.is_some()) {
                (true, true) => "RTSS and TrafficMonitor",
                (true, false) => "RTSS",
                (false, true) => "TrafficMonitor",
                (false, false) => unreachable!(),
            };
            eprintln!("zen2top: streaming {target_label} metrics without TUI; Ctrl+C to stop.");
            let stream_interval_ms = app.interval_ms as u32;
            return run_rtss_stream(
                &mut app,
                &event_rx,
                cli.duration.map(Duration::from_secs),
                || stop.requested(),
                |values| {
                    if let Some(publisher) = rtss.as_mut() {
                        publisher.publish(values)?;
                    }
                    if let Some(publisher) = traffic_monitor.as_mut() {
                        publisher.publish(values, stream_interval_ms)?;
                    }
                    Ok(())
                },
            );
        }
        let mut guard = TerminalGuard::enter()?;
        let mut last_confirmation_area = guard.draw(&mut app)?;
        #[cfg(windows)]
        let mut rtss_last_sample = None::<Instant>;

        while !app.should_quit {
            let mut dirty = false;
            #[cfg(windows)]
            let mut rtss_changed = false;
            #[cfg(windows)]
            let publishing = rtss.is_some() || traffic_monitor.is_some();

            // At high sample rates, process a bounded batch before polling input.
            // Every received sample can still update history, without redrawing
            // the entire terminal at 100 Hz.
            for _ in 0..WORKER_CHANNEL_BOUND {
                let Ok(ev) = event_rx.try_recv() else {
                    break;
                };
                #[cfg(windows)]
                if publishing
                    && app.accepts_live_snapshot()
                    && matches!(&ev, WorkerEvent::Snapshot(_))
                {
                    rtss_changed = true;
                }
                app.apply_worker_event(ev);
                dirty = true;
            }
            if app.expire_stale_status() {
                dirty = true;
            }

            #[cfg(windows)]
            if publishing {
                let publish_interval_ms = app.interval_ms as u32;
                update_rtss(&app, rtss_changed, &mut rtss_last_sample, |values| {
                    if let Some(publisher) = rtss.as_mut() {
                        publisher.publish(values)?;
                    }
                    if let Some(publisher) = traffic_monitor.as_mut() {
                        publisher.publish(values, publish_interval_ms)?;
                    }
                    Ok(())
                })?;
            }

            // Crossterm 0.28's Windows timed poll repeatedly opens CONIN$
            // near the end of its timeout (sub-millisecond waits round down).
            // One nonblocking check per idle UI tick avoids that heap/handle
            // churn while retaining the existing 25 ms input budget. Unix
            // can continue to use its native blocking poll.
            #[cfg(windows)]
            let input_ready = event::poll(Duration::ZERO).context("poll terminal events")?;
            #[cfg(not(windows))]
            let input_ready = event::poll(UI_POLL_INTERVAL).context("poll terminal events")?;
            if input_ready {
                match event::read().context("read terminal event")? {
                    Event::Key(key) if key.kind == KeyEventKind::Press => {
                        if app.open_modal == Some(ModalKind::ProcessPicker)
                            && key.code == event::KeyCode::Enter
                        {
                            let size = guard
                                .terminal
                                .size()
                                .context("read process picker viewport")?;
                            let area = ratatui::layout::Rect::new(0, 0, size.width, size.height);
                            if dirty
                                || last_confirmation_area != Some(area)
                                || !modals::process_picker_fits(area, &app)
                            {
                                last_confirmation_area = guard.draw(&mut app)?;
                                continue;
                            }
                        }
                        if app.open_modal == Some(ModalKind::PmcContention)
                            && key.code == event::KeyCode::Enter
                            && app
                                .eviction_prompt
                                .as_ref()
                                .is_some_and(|p| p.selected_confirm())
                        {
                            let size =
                                guard.terminal.size().context("read PMC warning viewport")?;
                            let area = ratatui::layout::Rect::new(0, 0, size.width, size.height);
                            if app.eviction_viewport != Some(area) || !app.eviction_confirm_visible
                            {
                                last_confirmation_area = guard.draw(&mut app)?;
                                continue;
                            }
                        }
                        if matches!(
                            app.open_modal,
                            Some(ModalKind::IfeoConfirm | ModalKind::Affinity)
                        ) && matches!(key.code, event::KeyCode::Char('y' | 'Y'))
                        {
                            let size = guard
                                .terminal
                                .size()
                                .context("read confirmation viewport")?;
                            let area = ratatui::layout::Rect::new(0, 0, size.width, size.height);
                            if last_confirmation_area != Some(area)
                                || !confirmation_fits(area, &app)
                            {
                                last_confirmation_area = guard.draw(&mut app)?;
                                continue;
                            }
                        }
                        for cmd in app.handle_key(key) {
                            let _ = cmd_tx.send(cmd);
                        }
                        dirty = true;
                    }
                    Event::Mouse(mouse) => {
                        let size = guard.terminal.size().context("read terminal viewport")?;
                        let area = ratatui::layout::Rect::new(0, 0, size.width, size.height);
                        let cmds = app.handle_mouse(mouse, area);
                        for cmd in cmds {
                            let _ = cmd_tx.send(cmd);
                        }
                        dirty = true;
                    }
                    Event::Resize(_, _) => {
                        dirty = true;
                    }
                    _ => {}
                }
            }

            if dirty && !app.should_quit {
                last_confirmation_area = guard.draw(&mut app)?;
            }
            #[cfg(windows)]
            if !input_ready && !app.should_quit {
                std::thread::sleep(UI_POLL_INTERVAL);
            }
        }
        Ok(())
    })();

    #[cfg(windows)]
    drop(rtss);
    #[cfg(windows)]
    drop(traffic_monitor);
    let worker_result = worker.stop();
    loop_result?;
    worker_result?;
    Ok(HeadlessExitCode::Ok)
}

struct WorkerConfig {
    config: Zen2Config,
    topology: DiscoveredTopology,
    enabled_packs: Vec<MetricPack>,
    no_pmu: bool,
    headless_rtss: bool,
    interval_ms: u64,
    smooth_samples: u8,
    baseline: Option<BaselineSnapshot>,
}

fn spawn_telemetry_worker(
    cfg: WorkerConfig,
    cmd_rx: Receiver<WorkerCommand>,
    event_tx: SyncSender<WorkerEvent>,
    recycle_rx: Receiver<Box<LiveSnapshot>>,
) -> JoinHandle<()> {
    thread::spawn(move || telemetry_worker_loop(cfg, cmd_rx, event_tx, recycle_rx))
}

#[derive(Default)]
struct BaselineWindow {
    snapshot: Option<BaselineSnapshot>,
    last_end_ms: Option<u64>,
    measured_ms: u64,
}

impl BaselineWindow {
    fn push(
        &mut self,
        sample: &BaselineSnapshot,
        start_ms: u64,
        end_ms: u64,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            end_ms > start_ms && self.last_end_ms.is_none_or(|end| start_ms >= end),
            "PMU interval overlaps or runs backwards"
        );
        anyhow::ensure!(sample.is_measured(), "invalid measurement");
        let measured_ms = self
            .measured_ms
            .checked_add(end_ms - start_ms)
            .context("measurement duration overflow")?;
        let next = if let Some(previous) = &self.snapshot {
            anyhow::ensure!(
                previous.same_cpu_scope(sample)
                    && previous.target_name == sample.target_name
                    && previous.enabled_packs == sample.enabled_packs
                    && previous.mux_groups == sample.mux_groups
                    && previous.core_pmc_slots == sample.core_pmc_slots
                    && previous.ifeo_summary == sample.ifeo_summary
                    && previous.counters.base_mhz == sample.counters.base_mhz,
                "measurement scope changed"
            );
            let mut next = previous.clone();
            merge_raw_baseline(&mut next.counters, &sample.counters)?;
            next.sample_count = next
                .sample_count
                .checked_add(sample.sample_count)
                .context("sample count overflow")?;
            next.elapsed_sec = measured_ms as f64 / 1000.0;
            anyhow::ensure!(next.is_measured(), "cumulative PMU evidence is invalid");
            next
        } else {
            sample.clone()
        };
        self.snapshot = Some(next);
        self.last_end_ms = Some(end_ms);
        self.measured_ms = measured_ms;
        Ok(())
    }
}

struct TimedBaseline {
    seconds: u64,
    not_before_ms: u64,
    started: Instant,
    timeout: Duration,
    window: BaselineWindow,
    remaining_sec: u64,
    note: String,
}

impl TimedBaseline {
    fn new(seconds: u64, interval_ms: u64, note: String) -> Self {
        // Live uProf runs last 2 * interval + 1 seconds, but partial rows can
        // leave only one complete interval per report. Allow one extra run for
        // the in-flight pre-request measurement, plus the backend's 10s report
        // grace and a sampling interval for delivery of each batch. This is a
        // wall-clock ceiling, not the amount of measured PMU time to save.
        // A live PCM run is at least a whole second. Keep the existing
        // conservative wall budget for subsecond intervals rather than
        // multiplying per-run report grace by 100 samples per second.
        let interval_sec = interval_ms.div_ceil(1000);
        let runs = seconds.div_ceil(interval_sec) + 1;
        let run_budget = 3 * interval_sec + 11;
        Self {
            seconds,
            not_before_ms: epoch_ms(),
            started: Instant::now(),
            timeout: Duration::from_secs(runs * run_budget + 10),
            window: BaselineWindow::default(),
            remaining_sec: seconds,
            note,
        }
    }
}

fn epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| u64::try_from(duration.as_millis()).ok())
        .unwrap_or(0)
}

fn baseline_timestamp(seconds: u64) -> String {
    // Gregorian UTC, using 400-year cycles so even an unusual clock cannot
    // cause an unbounded year-by-year conversion.
    let mut days = seconds / 86_400;
    let cycles = days / 146_097;
    let mut year = 1970 + cycles * 400;
    days %= 146_097;
    let leap = |year: u64| year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    while days >= 365 + u64::from(leap(year)) {
        days -= 365 + u64::from(leap(year));
        year += 1;
    }
    let mut month = 1;
    for len in [
        31,
        28 + u64::from(leap(year)),
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ] {
        if days < len {
            break;
        }
        days -= len;
        month += 1;
    }
    let day = days + 1;
    let hour = seconds / 3600 % 24;
    let minute = seconds / 60 % 60;
    let second = seconds % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

fn persist_baseline(
    directory: &Path,
    mut snapshot: BaselineSnapshot,
) -> anyhow::Result<(BaselineSnapshot, PathBuf)> {
    anyhow::ensure!(snapshot.is_measured(), "cannot persist unmeasured baseline");
    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH)?;
    snapshot.timestamp_utc = baseline_timestamp(timestamp.as_secs());
    let slug: String = snapshot
        .target_name
        .as_deref()
        .unwrap_or("system-wide")
        .chars()
        .take(48)
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' {
                ch
            } else {
                '_'
            }
        })
        .collect();
    fs::create_dir_all(directory)?;
    for suffix in 0..100 {
        let filename = format!("{}_{slug}_{suffix}.json", timestamp.as_millis());
        snapshot.name = filename.clone();
        let data = serialize_baseline_json(&snapshot)?;
        let path = directory.join(filename);
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                let result = file
                    .write_all(data.as_bytes())
                    .and_then(|()| file.sync_all());
                drop(file);
                if let Err(error) = result {
                    let _ = fs::remove_file(&path);
                    return Err(error.into());
                }
                return Ok((snapshot, path));
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    }
    anyhow::bail!("could not allocate a unique baseline filename")
}

fn load_baseline_file(path: &Path) -> anyhow::Result<BaselineSnapshot> {
    // Baselines are small JSON files. Do not follow an interactive device
    // or allocate memory without a bound when a user supplies a path.
    const LIMIT: u64 = 1024 * 1024;
    let metadata = fs::metadata(path).with_context(|| format!("inspect {}", path.display()))?;
    anyhow::ensure!(
        metadata.is_file() && metadata.len() <= LIMIT,
        "expected a regular baseline JSON file of at most 1 MiB"
    );
    let file = fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    anyhow::ensure!(file.metadata()?.is_file(), "not a regular baseline file");
    let mut text = String::new();
    file.take(LIMIT + 1).read_to_string(&mut text)?;
    anyhow::ensure!(text.len() as u64 <= LIMIT, "baseline JSON exceeds 1 MiB");
    deserialize_baseline_json(&text)
}

fn raw_baseline_sample(
    core: &ParsedCoreCsv,
    l3: Option<&ParsedL3Csv>,
    opts: &CsvSampleOptions,
    scope: CoreScopeFilter,
) -> anyhow::Result<RawCumulativeCounters> {
    let ids: BTreeSet<_> = core.per_cpu.iter().map(|row| row.cpu_id).collect();
    let expected = opts.topology.cpu_ids().filter(|&id| {
        opts.affinity_mask
            .is_none_or(|mask| id < 64 && mask & (1u64 << id) != 0)
            && opts
                .topology
                .ccx_for_cpu(id)
                .is_some_and(|ccx| scope.matches_cpu(id, ccx))
    });
    anyhow::ensure!(
        !ids.is_empty() && ids.iter().copied().eq(expected),
        "incomplete PMU logical CPU coverage"
    );
    let mut raw = RawCumulativeCounters {
        cpu_ids: ids,
        base_mhz: opts.base_mhz,
        ..RawCumulativeCounters::default()
    };
    let counters = &core.total.counters;
    macro_rules! copy_counter {
        ($source:expr, $id:ident, $field:ident) => {
            if $source.has_counter(CounterId::$id) {
                raw.$field = checked_raw_count($source.$field)?;
                raw.present.insert_counter(CounterId::$id);
            }
        };
    }
    copy_counter!(counters, Inst, inst);
    copy_counter!(counters, Aperf, aperf);
    copy_counter!(counters, Mperf, mperf);
    copy_counter!(counters, Cycles, cycles);
    copy_counter!(counters, RetUops, ret_uops);
    copy_counter!(counters, FeQueueEmpty, fe_queue_empty);
    copy_counter!(counters, BeStallAe, be_stall_ae);
    copy_counter!(counters, BeStallAf, be_stall_af);
    copy_counter!(counters, BeStallAfAll, be_stall_af_all);
    copy_counter!(counters, BeRetire, be_retire);
    copy_counter!(counters, BeAlu, be_alu);
    copy_counter!(counters, BeIntAgu, be_int_agu);
    copy_counter!(counters, BeIntMisc, be_int_misc);
    copy_counter!(counters, BeLoadQueue, be_load_queue);
    copy_counter!(counters, BeStoreQueue, be_store_queue);
    copy_counter!(counters, BeFpSched, be_fp_sched);
    copy_counter!(counters, BePrf, be_prf);
    copy_counter!(counters, BeIntPrf, be_int_prf);
    copy_counter!(counters, L2DcHit, l2_dc_hit);
    copy_counter!(counters, L2IcHit, l2_ic_hit);
    copy_counter!(counters, DcDemL3, dc_dem_l3);
    copy_counter!(counters, DcDemDram, dc_dem_dram);
    copy_counter!(counters, DcHwpfL3, dc_hwpf_l3);
    copy_counter!(counters, DcHwpfDram, dc_hwpf_dram);
    copy_counter!(counters, L1DcAccess, l1_dc_access);
    copy_counter!(counters, L1DcMiss, l1_dc_miss);
    copy_counter!(counters, L2DcMiss, l2_dc_miss);
    copy_counter!(counters, L1IcMiss, l1_ic_miss);
    copy_counter!(counters, L2IcMiss, l2_ic_miss);
    copy_counter!(counters, L2PfL3, l2_pf_l3);
    copy_counter!(counters, L2PfDram, l2_pf_dram);
    copy_counter!(counters, Branches, branches);
    copy_counter!(counters, BranchMiss, branch_miss);
    copy_counter!(counters, L1ItlbHit, l1_itlb_hit);
    copy_counter!(counters, L1ItlbMissL2Hit, l1_itlb_miss_l2_hit);
    copy_counter!(counters, L2ItlbMiss, l2_itlb_miss);
    copy_counter!(counters, L1DtlbMissL2Hit, l1_dtlb_miss_l2_hit);
    copy_counter!(counters, L2DtlbMiss, l2_dtlb_miss);
    copy_counter!(counters, DcCrossCcx, dc_cross_ccx);
    copy_counter!(counters, LocksSerial, locks_serial);
    copy_counter!(counters, DecUops, dec_uops);
    copy_counter!(counters, OcUops, oc_uops);
    copy_counter!(counters, StlfInterlock, stlf_interlock);
    copy_counter!(counters, MisalAccess, misal_access);
    // CCX uncore counters cover the whole CCX. Never compare a subset's
    // core denominator against a full CCX or include an unrelated CCX.
    if let Some(l3) = l3 {
        let ccxs: BTreeSet<_> = core.per_cpu.iter().map(|row| row.ccx_id).collect();
        let full = opts
            .topology
            .cpu_ids()
            .filter(|id| {
                opts.topology
                    .ccx_for_cpu(*id)
                    .is_some_and(|ccx| ccxs.contains(&ccx))
            })
            .all(|id| raw.cpu_ids.contains(&id));
        let mut rows = l3.per_ccx.iter().filter(|row| ccxs.contains(&row.ccx_id));
        if full && rows.clone().count() == ccxs.len() {
            if let Some(first) = rows.next() {
                let mut total = first.clone();
                for row in rows {
                    total.add_assign(row);
                }
                copy_counter!(total, L3Access, l3_access);
                copy_counter!(total, L3Miss, l3_miss);
                copy_counter!(total, L3Lat, l3_lat);
                copy_counter!(total, L3Mtype, l3_mtype);
            }
        }
    }
    Ok(raw)
}

fn merge_raw_baseline(
    dst: &mut RawCumulativeCounters,
    src: &RawCumulativeCounters,
) -> anyhow::Result<()> {
    // A counter absent from any constituent interval is unavailable for the
    // entire window. Clear it permanently instead of presenting partial totals.
    macro_rules! merge_counter {
        ($field:ident) => {
            if dst.has(stringify!($field)) && src.has(stringify!($field)) {
                let sum = dst
                    .$field
                    .checked_add(src.$field)
                    .context("raw counter overflow")?;
                checked_raw_count(sum as f64)?;
                dst.$field = sum;
            } else {
                dst.present.remove_counter(
                    CounterId::from_name(stringify!($field)).expect("canonical baseline counter"),
                );
                dst.$field = 0;
            }
        };
    }
    merge_counter!(inst);
    merge_counter!(aperf);
    merge_counter!(mperf);
    merge_counter!(cycles);
    merge_counter!(ret_uops);
    merge_counter!(fe_queue_empty);
    merge_counter!(be_stall_ae);
    merge_counter!(be_stall_af);
    merge_counter!(be_stall_af_all);
    merge_counter!(be_retire);
    merge_counter!(be_alu);
    merge_counter!(be_int_agu);
    merge_counter!(be_int_misc);
    merge_counter!(be_load_queue);
    merge_counter!(be_store_queue);
    merge_counter!(be_fp_sched);
    merge_counter!(be_prf);
    merge_counter!(be_int_prf);
    merge_counter!(l2_dc_hit);
    merge_counter!(l2_ic_hit);
    merge_counter!(dc_dem_l3);
    merge_counter!(dc_dem_dram);
    merge_counter!(dc_hwpf_l3);
    merge_counter!(dc_hwpf_dram);
    merge_counter!(l1_dc_access);
    merge_counter!(l1_dc_miss);
    merge_counter!(l2_dc_miss);
    merge_counter!(l1_ic_miss);
    merge_counter!(l2_ic_miss);
    merge_counter!(l2_pf_l3);
    merge_counter!(l2_pf_dram);
    merge_counter!(branches);
    merge_counter!(branch_miss);
    merge_counter!(l1_itlb_hit);
    merge_counter!(l1_itlb_miss_l2_hit);
    merge_counter!(l2_itlb_miss);
    merge_counter!(l1_dtlb_miss_l2_hit);
    merge_counter!(l2_dtlb_miss);
    merge_counter!(dc_cross_ccx);
    merge_counter!(locks_serial);
    merge_counter!(dec_uops);
    merge_counter!(oc_uops);
    merge_counter!(stlf_interlock);
    merge_counter!(misal_access);
    merge_counter!(l3_access);
    merge_counter!(l3_miss);
    merge_counter!(l3_lat);
    merge_counter!(l3_mtype);
    Ok(())
}

/// Move validated acquisition data into baseline/smoothing when the context
/// matches; otherwise parse once for the current affinity and configuration.
fn parse_worker_pmu(
    state: &WorkerState,
    sample: &mut PmuSample,
    affinity: Option<u64>,
) -> anyhow::Result<RawPmuWindow> {
    anyhow::ensure!(sample.effective_interval_ms() > 0, "PMU interval is zero");
    let interval_sec = sample.effective_interval_sec();
    let opts = CsvSampleOptions {
        affinity_mask: affinity,
        base_mhz: state.config.base_mhz,
        interval_sec,
        topology: state
            .topology
            .ccx_topology
            .clone()
            .context("missing CPU topology")?,
    };
    let (parsed_core, parsed_l3) = if let Some((core, l3)) = sample.take_validated(&opts) {
        (core, Some(l3))
    } else {
        let core =
            parse_report_core_csv(sample.raw_csv_core().context("missing core CSV")?, &opts)?;
        let l3 = sample
            .raw_csv_l3()
            .and_then(|csv| parse_report_l3_csv(csv, core.total.eff_ghz).ok());
        (core, l3)
    };
    Ok(RawPmuWindow {
        parsed_core,
        parsed_l3,
        interval_sec,
        affinity_mask: affinity,
    })
}

struct RawPmuWindow {
    parsed_core: ParsedCoreCsv,
    parsed_l3: Option<ParsedL3Csv>,
    interval_sec: f64,
    affinity_mask: Option<u64>,
}

#[derive(Clone, Default)]
struct CachedPmuObservation {
    eff_ghz: Option<f64>,
    avg_c0_pct: Option<f64>,
    core_counters: CoreCounters,
    core_metrics: CoreMetrics,
    stall_dynamics: StallStackDynamics,
    l3_hit_pct: Option<f64>,
    l3_lat_cyc: Option<f64>,
    l3_lat_ns: Option<f64>,
    l3_access: Option<f64>,
    l3_miss: Option<f64>,
    l3_interval_sec: f64,
    ccx_summary: Vec<CcxSummary>,
    smt_pairs: Vec<SmtPair>,
    cpu_topology: Vec<DiagnosticCpu>,
    ccx_latency: Vec<DiagnosticCcxLatency>,
}

#[derive(Debug, Default, Clone)]
struct CpuInterruptAccum {
    dpc_sum: f64,
    irq_sum: f64,
    count: u64,
}

#[derive(Default)]
struct EtwProfilerWorker {
    session: Option<LiveEtwProfiler>,
    resolver: Option<TieredSymbolResolver>,
    last_snapshot_at: Option<Instant>,
    cached_snapshot: Option<ProfilerSnapshot>,
    cached_generation: u64,
}

impl EtwProfilerWorker {
    fn stop_and_reset(&mut self) {
        if let Some(mut session) = self.session.take() {
            session.stop();
        }
        self.resolver = None;
        self.last_snapshot_at = None;
        self.cached_snapshot = None;
    }

    fn toggle(
        &mut self,
        target: Option<&RetainedTarget>,
        generation: u64,
        critical_events: &mut VecDeque<WorkerEvent>,
    ) {
        if let Some(session) = self.session.as_mut() {
            if session.status().is_running() {
                session.stop();
                let resolver = self.resolver.get_or_insert_with(TieredSymbolResolver::new);
                let _ = sync_observed_modules_into_resolver(
                    &session.observed_modules(),
                    resolver,
                    &SymbolLoadOptions::default(),
                );
                let snap = session.snapshot(resolver);
                self.cached_snapshot = Some(snap.clone());
                self.cached_generation = generation;
                self.last_snapshot_at = Some(Instant::now());
                critical_events.push_back(WorkerEvent::EtwProfilerUpdated(Box::new(snap)));
                critical_events.push_back(WorkerEvent::StatusNotice(
                    "ETW profiler stopped; samples retained (r to clear).".into(),
                ));
                return;
            }
        }

        let Some(target) = target else {
            critical_events.push_back(WorkerEvent::StatusNotice(
                "Attach a target process (p) before starting ETW profiler.".into(),
            ));
            return;
        };
        if !target.is_alive().unwrap_or(false) {
            critical_events.push_back(WorkerEvent::StatusNotice(
                "Target process exited; cannot start ETW profiler.".into(),
            ));
            return;
        }

        let pid = target.pid();
        let resolver = build_target_symbol_resolver(pid);
        let mut session = LiveEtwProfiler::start_for_pid(pid);
        let snap = session.snapshot(&resolver);
        let notice = match session.status() {
            EtwProfilerStatus::Running => {
                "ETW profiler started (zero-PMC SampledProfile/CSwitch/StackWalk).".to_owned()
            }
            EtwProfilerStatus::Degraded { reason } => {
                format!("ETW profiler degraded: {reason}")
            }
            EtwProfilerStatus::Idle => "ETW profiler idle.".to_owned(),
        };
        self.session = Some(session);
        self.resolver = Some(resolver);
        self.cached_snapshot = Some(snap.clone());
        self.cached_generation = generation;
        self.last_snapshot_at = Some(Instant::now());
        critical_events.push_back(WorkerEvent::EtwProfilerUpdated(Box::new(snap)));
        critical_events.push_back(WorkerEvent::StatusNotice(notice));
    }

    fn clear(&mut self, generation: u64, critical_events: &mut VecDeque<WorkerEvent>) {
        if let Some(session) = self.session.as_mut() {
            session.clear();
            let resolver = self.resolver.get_or_insert_with(TieredSymbolResolver::new);
            let snap = session.snapshot(resolver);
            self.cached_snapshot = Some(snap.clone());
            self.cached_generation = generation;
            self.last_snapshot_at = Some(Instant::now());
            critical_events.push_back(WorkerEvent::EtwProfilerUpdated(Box::new(snap)));
        } else {
            self.cached_snapshot = None;
        }
        critical_events.push_back(WorkerEvent::StatusNotice(
            "Cleared ETW profiler samples.".into(),
        ));
    }

    fn snapshot_throttled(&mut self, generation: u64) -> Option<ProfilerSnapshot> {
        if self.cached_generation != generation {
            return None;
        }
        if let Some(session) = self.session.as_mut() {
            if session.status().is_running() {
                let stale = self
                    .last_snapshot_at
                    .is_none_or(|at| at.elapsed() >= ETW_PROFILER_REFRESH_INTERVAL);
                if stale {
                    let resolver = self.resolver.get_or_insert_with(TieredSymbolResolver::new);
                    let _ = sync_observed_modules_into_resolver(
                        &session.observed_modules(),
                        resolver,
                        &SymbolLoadOptions::default(),
                    );
                    let snap = session.snapshot(resolver);
                    self.cached_snapshot = Some(snap);
                    self.last_snapshot_at = Some(Instant::now());
                }
            }
        }
        self.cached_snapshot.clone()
    }
}

struct BurstThreadCompletion {
    coordinator: Option<PmuCoordinator<UprofBackend>>,
    outcome: CoordinatedBurstOutcome,
}

struct ActiveHardwareBurst {
    cancel: Arc<AtomicBool>,
    progress_rx: Receiver<BurstProgress>,
    done_rx: Receiver<BurstThreadCompletion>,
    handle: Option<JoinHandle<()>>,
}

struct WorkerState {
    config: Zen2Config,
    topology: DiscoveredTopology,
    enabled_packs: Vec<MetricPack>,
    pack_plan_cache: Option<(Vec<MetricPack>, Option<u32>, Option<PackPlan>)>,
    no_pmu: bool,
    headless_rtss: bool,
    interval_ms: u64,
    smooth_samples: u8,
    paused: bool,
    baseline: Option<BaselineSnapshot>,
    retained_target: Option<RetainedTarget>,
    target_name: Option<String>,
    waiting_target: Option<String>,
    target_generation: u64,
    cached_allocator_report: Option<(u64, Instant, AllocatorReport)>,
    critical_events: VecDeque<WorkerEvent>,
    #[cfg(windows)]
    process_sampler: zen2top_platform::win32::process::ProcessSampler,
    #[cfg(windows)]
    process_refresh_at: Option<Instant>,
    #[cfg(windows)]
    thread_sampler: ThreadSampler,
    #[cfg(windows)]
    thread_sample_at: Option<Instant>,
    #[cfg(windows)]
    cached_thread_view: tab_threads::ThreadView,
    #[cfg(windows)]
    thread_affinities: std::collections::HashMap<ThreadIdentity, ThreadAffinityRevert>,
    etw_profiler: EtwProfilerWorker,
    coordinator: Option<PmuCoordinator<UprofBackend>>,
    active_burst: Option<ActiveHardwareBurst>,
    pmu_smooth_buf: VecDeque<RawPmuWindow>,
    smooth_core: ParsedCoreCsv,
    smooth_l3: ParsedL3Csv,
    diagnostic_scratch: DiagnosticInput,
    core_scope: CoreScopeFilter,
    stall_tracker: StallStackTracker,
    cached_pmu: Option<CachedPmuObservation>,
    pmu_unavailable_reason: Option<String>,
    win32_cpu_interrupts: BTreeMap<u32, CpuInterruptAccum>,
    baseline_window: BaselineWindow,
    timed_baseline: Option<TimedBaseline>,
    baseline_not_before_ms: u64,
    baseline_ifeo_summary: String,
    baseline_directory: PathBuf,
    pmc_generation: u64,
    pmc_locked: bool,
    pmc_polling: bool,
    pending_contention: Option<anyhow::Error>,
    recovery_sample: Option<PmuSample>,
    sample_count: u64,
    elapsed_sec: f64,
}

impl WorkerState {
    fn new(cfg: WorkerConfig) -> Self {
        Self {
            config: cfg.config,
            topology: cfg.topology,
            enabled_packs: cfg.enabled_packs,
            pack_plan_cache: None,
            no_pmu: cfg.no_pmu,
            headless_rtss: cfg.headless_rtss,
            interval_ms: cfg.interval_ms,
            smooth_samples: cfg.smooth_samples.clamp(1, MAX_SMOOTH_SAMPLES),
            paused: false,
            baseline: cfg.baseline,
            retained_target: None,
            target_name: None,
            waiting_target: None,
            target_generation: 0,
            cached_allocator_report: None,
            critical_events: VecDeque::new(),
            #[cfg(windows)]
            process_sampler: Default::default(),
            #[cfg(windows)]
            process_refresh_at: None,
            #[cfg(windows)]
            thread_sampler: ThreadSampler::default(),
            #[cfg(windows)]
            thread_sample_at: None,
            #[cfg(windows)]
            cached_thread_view: tab_threads::ThreadView::default(),
            #[cfg(windows)]
            thread_affinities: std::collections::HashMap::new(),
            etw_profiler: EtwProfilerWorker::default(),
            coordinator: None,
            active_burst: None,
            pmu_smooth_buf: VecDeque::with_capacity(usize::from(MAX_SMOOTH_SAMPLES)),
            smooth_core: ParsedCoreCsv::default(),
            smooth_l3: ParsedL3Csv::default(),
            diagnostic_scratch: DiagnosticInput::default(),
            core_scope: CoreScopeFilter::All,
            stall_tracker: StallStackTracker::new(),
            cached_pmu: None,
            pmu_unavailable_reason: None,
            win32_cpu_interrupts: BTreeMap::new(),
            baseline_window: BaselineWindow::default(),
            timed_baseline: None,
            baseline_not_before_ms: epoch_ms(),
            baseline_ifeo_summary: "Not applicable (system-wide)".into(),
            baseline_directory: PathBuf::from("baselines"),
            pmc_generation: 0,
            pmc_locked: false,
            pmc_polling: false,
            pending_contention: None,
            recovery_sample: None,
            sample_count: 0,
            elapsed_sec: 0.0,
        }
    }

    fn stop_pmu(&mut self) -> anyhow::Result<()> {
        self.pmc_polling = false;
        self.pending_contention = None;
        if let Some(coordinator) = &mut self.coordinator {
            coordinator.stop()?;
        }
        self.coordinator = None;
        Ok(())
    }

    fn start_hardware_burst(&mut self, req: BurstRequest) {
        if self.active_burst.is_some() {
            self.critical_events.push_back(WorkerEvent::StatusNotice(
                "Hardware burst already in progress (Esc to cancel).".into(),
            ));
            return;
        }
        if self.pmc_locked {
            self.critical_events
                .push_back(WorkerEvent::HardwareBurstFinished(Box::new(
                    CoordinatedBurstOutcome {
                        report: Err(
                            "PMCs are locked by another profiler; press u to unlock before burst."
                                .into(),
                        ),
                        degradation: Some(BurstDegradationReason::PmcContention(
                            "PMC hardware locked".into(),
                        )),
                        pcm_was_running: false,
                        pcm_resumed: false,
                        pcm_resume_error: None,
                    },
                )));
            return;
        }

        let pcm_hint = self
            .coordinator
            .as_ref()
            .map(|coord| coord.backend().executable().to_path_buf());
        let cli_exe = match discover_uprof_cli(pcm_hint.as_deref()) {
            Ok(path) => path,
            Err(err) => {
                let message = format!("{err:#}");
                self.critical_events
                    .push_back(WorkerEvent::HardwareBurstFinished(Box::new(
                        CoordinatedBurstOutcome {
                            report: Err(message.clone()),
                            degradation: Some(BurstDegradationReason::BinaryNotFound(message)),
                            pcm_was_running: false,
                            pcm_resumed: false,
                            pcm_resume_error: None,
                        },
                    )));
                return;
            }
        };

        // Move exclusive PmuCoordinator ownership to the burst thread so live PCM
        // polling and AMDuProfCLI can never execute concurrently (AG-08).
        self.reset_baseline_window("hardware burst paused live PCM");
        self.pmc_polling = false;
        self.recovery_sample = None;
        let mut coordinator = self.coordinator.take();

        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_thread = Arc::clone(&cancel);
        let (progress_tx, progress_rx) = mpsc::sync_channel::<BurstProgress>(16);
        let (done_tx, done_rx) = mpsc::sync_channel::<BurstThreadCompletion>(1);
        let handle = thread::spawn(move || {
            let outcome = run_coordinated_ibs_burst(
                coordinator.as_mut(),
                cli_exe,
                &req,
                Some(cancel_thread),
                Some(Box::new(move |progress| {
                    let _ = progress_tx.try_send(progress);
                })),
            );
            let _ = done_tx.send(BurstThreadCompletion {
                coordinator,
                outcome,
            });
        });

        self.active_burst = Some(ActiveHardwareBurst {
            cancel,
            progress_rx,
            done_rx,
            handle: Some(handle),
        });
    }

    fn cancel_hardware_burst(&mut self) {
        if let Some(burst) = &self.active_burst {
            burst.cancel.store(true, Ordering::Release);
        }
    }

    fn complete_hardware_burst(&mut self, completion: BurstThreadCompletion) {
        self.coordinator = completion.coordinator;
        self.baseline_not_before_ms = epoch_ms();
        if let Some(resume_err) = &completion.outcome.pcm_resume_error {
            self.record_pmc_failure(anyhow::anyhow!("{resume_err}"), "PMU post-burst resume");
        } else if !self.no_pmu
            && self
                .coordinator
                .as_ref()
                .is_some_and(|coord| coord.backend().is_running())
        {
            self.pmc_polling = true;
            self.pmu_unavailable_reason = None;
        }
        self.critical_events
            .push_back(WorkerEvent::HardwareBurstFinished(Box::new(
                completion.outcome,
            )));
    }

    fn poll_hardware_burst(&mut self, event_tx: &SyncSender<WorkerEvent>) {
        let Some(burst) = self.active_burst.as_mut() else {
            return;
        };
        while let Ok(progress) = burst.progress_rx.try_recv() {
            let _ = event_tx.try_send(WorkerEvent::HardwareBurstProgress(progress));
        }
        match burst.done_rx.try_recv() {
            Ok(completion) => {
                if let Some(mut finished) = self.active_burst.take() {
                    if let Some(handle) = finished.handle.take() {
                        let _ = handle.join();
                    }
                }
                self.complete_hardware_burst(completion);
            }
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => {
                if let Some(mut finished) = self.active_burst.take() {
                    if let Some(handle) = finished.handle.take() {
                        let _ = handle.join();
                    }
                }
                self.critical_events
                    .push_back(WorkerEvent::HardwareBurstFinished(Box::new(
                        CoordinatedBurstOutcome {
                            report: Err("Hardware burst worker terminated unexpectedly.".into()),
                            degradation: Some(BurstDegradationReason::UnsupportedOrFailed(
                                "burst worker disconnected".into(),
                            )),
                            pcm_was_running: false,
                            pcm_resumed: false,
                            pcm_resume_error: None,
                        },
                    )));
            }
        }
    }

    fn cancel_and_join_hardware_burst(&mut self, emit_event: bool) {
        let Some(mut burst) = self.active_burst.take() else {
            return;
        };
        burst.cancel.store(true, Ordering::Release);
        if let Some(handle) = burst.handle.take() {
            let _ = handle.join();
        }
        if let Ok(completion) = burst.done_rx.try_recv() {
            if emit_event {
                self.complete_hardware_burst(completion);
            } else {
                self.coordinator = completion.coordinator;
            }
        }
    }

    /// Packing constructs event strings and bin vectors. The selection and
    /// detected CPU family change rarely; never rebuild them for each sample.
    fn refresh_pack_plan(&mut self) {
        if self.no_pmu {
            return;
        }
        if self
            .pack_plan_cache
            .as_ref()
            .is_some_and(|(packs, family, _)| {
                packs == &self.enabled_packs && *family == self.topology.cpu_family
            })
        {
            return;
        }
        self.pack_plan_cache = Some((
            self.enabled_packs.clone(),
            self.topology.cpu_family,
            pack_core_pmcs_for_family(&self.enabled_packs, self.topology.cpu_family).ok(),
        ));
    }

    fn cached_pack_plan(&self) -> Option<&PackPlan> {
        if self.no_pmu {
            return None;
        }
        self.pack_plan_cache
            .as_ref()
            .and_then(|(_, _, plan)| plan.as_ref())
    }

    fn start_pmu_if_enabled(&mut self, _event_tx: &SyncSender<WorkerEvent>) {
        self.recovery_sample = None;
        self.pmu_smooth_buf.clear();
        self.stall_tracker.reset();
        self.cached_pmu = None;
        self.pmu_unavailable_reason = None;
        if self.pmc_locked {
            self.pmc_generation += 1;
            if !self.no_pmu {
                self.critical_events.push_back(WorkerEvent::PmcRetrying {
                    generation: self.pmc_generation,
                });
            }
        }
        if let Err(err) = self.stop_pmu() {
            let message = format!("PMC cleanup failed; restart refused: {err:#}");
            self.pmu_unavailable_reason = Some(message.clone());
            if self.pmc_locked {
                self.publish_pmc_recovery(false, message);
            } else {
                self.critical_events
                    .push_back(WorkerEvent::StatusNotice(message));
            }
            return;
        }
        if self.no_pmu {
            if self.pmc_locked {
                self.publish_pmc_recovery(
                    false,
                    "No-PMU selected; previous hardware lock remains unverified.",
                );
            }
            return;
        }
        let Some(ccx_topology) = self.topology.ccx_topology.clone() else {
            self.pmc_start_failure("CCX topology unavailable; running Win32-only live telemetry.");
            return;
        };
        let plan = match pack_core_pmcs_for_family(&self.enabled_packs, self.topology.cpu_family) {
            Ok(plan) => plan,
            Err(err) => {
                self.pmc_start_failure(format!("PMU pack plan error: {err:#}"));
                return;
            }
        };
        let uprof_exe = match discover_uprof_pcm() {
            Ok(path) => path,
            Err(_) => {
                self.pmc_start_failure(
                    "AMDuProfPcm.exe not found; degraded to Win32-only telemetry.",
                );
                return;
            }
        };
        let options = CsvSampleOptions {
            affinity_mask: None,
            base_mhz: self.config.base_mhz,
            interval_sec: self.interval_ms as f64 / 1000.0,
            topology: ccx_topology,
        };
        let backend_result =
            UprofBackend::new(uprof_exe, &plan, options, (self.interval_ms / 1000).max(1))
                .and_then(|backend| backend.with_live_interval_ms(self.interval_ms))
                .map(UprofBackend::with_live_streaming);
        match backend_result {
            Ok(backend) => {
                let mut coordinator = PmuCoordinator::new(backend);
                let result = coordinator.start();
                self.coordinator = Some(coordinator);
                if let Err(err) = result {
                    self.record_pmc_failure(err, "PMU start");
                } else {
                    self.pmc_polling = true;
                }
            }
            Err(err) => {
                self.pmc_start_failure(format!("PMU init degraded to Win32-only: {err:#}"));
            }
        }
    }

    fn pmc_start_failure(&mut self, message: impl Into<String>) {
        let message = message.into();
        self.pmu_unavailable_reason = Some(message.clone());
        if self.pmc_locked {
            self.publish_pmc_recovery(false, message);
        } else {
            self.critical_events
                .push_back(WorkerEvent::StatusNotice(message));
        }
    }

    fn publish_pmc_recovery(&mut self, acquired: bool, message: impl Into<String>) {
        if acquired {
            self.pmc_locked = false;
        }
        self.critical_events.push_back(WorkerEvent::PmcRecovery {
            generation: self.pmc_generation,
            acquired,
            message: message.into(),
        });
    }

    fn record_pmc_failure(&mut self, err: anyhow::Error, context: &str) {
        self.reset_baseline_window("PMU collection stopped");
        self.recovery_sample = None;
        self.pmu_smooth_buf.clear();
        self.cached_pmu = None;
        self.pmc_polling = false;
        self.pmu_unavailable_reason = Some(format!("{context}: {err:#}"));
        if let Some(report) = extract_uprof_contention(&err) {
            self.pmc_locked = true;
            self.pmc_generation += 1;
            // Keep the original discovery evidence and the same stopped coordinator.
            if let Some(coordinator) = &mut self.coordinator {
                if let Err(stop_err) = coordinator.stop() {
                    self.critical_events
                        .push_back(WorkerEvent::StatusNotice(format!(
                        "PCM cleanup failed: {stop_err:#}. Eviction requires a successful stop."
                    )));
                }
            }
            self.pending_contention = Some(err);
            self.critical_events.push_back(WorkerEvent::Contention {
                generation: self.pmc_generation,
                report,
            });
        } else {
            let mut message = format!("{context} degraded to Win32-only: {err:#}");
            if let Err(cleanup) = self.stop_pmu() {
                message.push_str(&format!("; PCM cleanup failed: {cleanup:#}"));
            }
            if self.pmc_locked {
                self.publish_pmc_recovery(false, message);
            } else {
                self.critical_events
                    .push_back(WorkerEvent::StatusNotice(message));
            }
        }
    }

    fn pmc_confirmation_matches(
        &self,
        generation: u64,
        prompt: &EvictionPromptState,
        retained_report: Option<&zen2top_platform::pmu::contention::PmcContentionReport>,
    ) -> bool {
        !self.no_pmu
            && self.pmc_locked
            && generation == self.pmc_generation
            && retained_report == Some(prompt.report())
            && prompt.resolve_interactive() == EvictionDecision::ConfirmedEvict
    }

    fn record_pmc_recovery_sample(&mut self, sample: PmuSample, message: &str) {
        self.pmc_polling = true;
        self.pmu_unavailable_reason = None;
        self.recovery_sample = Some(sample);
        self.publish_pmc_recovery(true, message);
    }

    fn confirm_pmc_eviction(&mut self, generation: u64, prompt: EvictionPromptState) {
        let report = self
            .pending_contention
            .as_ref()
            .and_then(extract_uprof_contention);
        if !self.pmc_confirmation_matches(generation, &prompt, report.as_ref()) {
            return;
        }
        #[cfg(windows)]
        {
            // Consume the authorization before attempting any side effects.
            self.reset_baseline_window("PMC recovery restarted sampling");
            let error = self.pending_contention.take().expect("checked contention");
            self.pmc_generation += 1;
            let result = (|| {
                let original = error
                    .chain()
                    .find_map(|cause| {
                        cause.downcast_ref::<zen2top_platform::pmu::uprof::UprofContentionError>()
                    })
                    .context("original PMC discovery missing")?;
                let coordinator = self
                    .coordinator
                    .as_mut()
                    .context("PCM coordinator missing")?;
                anyhow::ensure!(!coordinator.is_burst_active(), "PMC burst active");
                coordinator.stop()?;
                coordinator
                    .backend_mut()
                    .resume_after_confirmed_eviction(original, &prompt, false)
            })();
            match result {
                Ok((EvictionDecision::ConfirmedEvict, Some(sample))) => {
                    self.record_pmc_recovery_sample(
                        sample,
                        "PMC eviction completed; hardware sampling resumed.",
                    );
                }
                Ok((decision, _)) => {
                    let mut message =
                        format!("PMC recovery refused: {decision:?}. Retry or choose No-PMU.");
                    if let Err(cleanup) = self.stop_pmu() {
                        message.push_str(&format!("; PCM cleanup failed: {cleanup:#}"));
                    }
                    self.publish_pmc_recovery(false, message);
                }
                Err(err) => self.record_pmc_failure(err, "PMC eviction/reacquisition"),
            }
        }
    }

    fn reset_window(&mut self) {
        self.cached_allocator_report = None;
        self.sample_count = 0;
        self.elapsed_sec = 0.0;
        self.pmu_smooth_buf.clear();
        self.stall_tracker.reset();
        self.cached_pmu = None;
        self.reset_baseline_window("measurement window reset");
    }

    fn recompute_smoothed_pmu(
        &mut self,
        os_cpu_topology: &[DiagnosticCpu],
        advance_tracker: bool,
    ) -> bool {
        let take_n = usize::from(self.smooth_samples.clamp(1, MAX_SMOOTH_SAMPLES));
        let len = self.pmu_smooth_buf.len();
        if len == 0 {
            return false;
        }
        let start = len.saturating_sub(take_n);
        self.refresh_pack_plan();
        // At most MAX_SMOOTH_SAMPLES references; no per-tick temporary Vec.
        let latest = self
            .pmu_smooth_buf
            .back()
            .expect("nonempty smoothing buffer");
        let mut core_inputs =
            [(&latest.parsed_core, latest.interval_sec); MAX_SMOOTH_SAMPLES as usize];
        let core_len = len - start;
        for (dst, w) in core_inputs
            .iter_mut()
            .zip(self.pmu_smooth_buf.iter().skip(start))
        {
            *dst = (&w.parsed_core, w.interval_sec);
        }
        let Some(core_interval_sec) = merge_core_samples_into(
            &core_inputs[..core_len],
            self.config.base_mhz,
            &mut self.smooth_core,
        ) else {
            return false;
        };
        let parsed_core = &self.smooth_core;
        // Keep only the contiguous trailing L3 observations.
        let mut l3_inputs = [None; MAX_SMOOTH_SAMPLES as usize];
        let mut l3_len = 0;
        let mut l3_interval_sec = 0.0_f64;
        for w in self.pmu_smooth_buf.iter().skip(start).rev() {
            let Some(l3) = w.parsed_l3.as_ref() else {
                break;
            };
            l3_inputs[l3_len] = Some(l3);
            l3_len += 1;
            l3_interval_sec += w.interval_sec;
        }
        let parsed_l3_full = if let Some(latest_l3) = l3_inputs[0] {
            let mut chronological = [latest_l3; MAX_SMOOTH_SAMPLES as usize];
            for (dst, src) in chronological
                .iter_mut()
                .zip(l3_inputs[..l3_len].iter().rev())
            {
                *dst = src.expect("filled L3 input");
            }
            merge_l3_samples_into(
                &chronological[..l3_len],
                parsed_core.total.eff_ghz,
                &mut self.smooth_l3,
            )
            .map(|()| &self.smooth_l3)
        } else {
            None
        };

        // CCX / SMT strip and per-CPU topology always reflect the full machine view so
        // users can compare cores side by side and switch the active filter at any time.
        let ccx_summary = parsed_l3_full
            .as_ref()
            .map(|l3| summarize_ccx(parsed_core, l3))
            .unwrap_or_default();
        let smt_pairs = aggregate_smt_pairs(&parsed_core.per_cpu, &self.topology.smt_pairs);

        // Apply optional Core/CPU/CCX scope filter to the primary aggregated telemetry.
        let agg = if self.core_scope.is_filtered() {
            aggregate_filtered_core_rows(parsed_core, self.config.base_mhz, |r| {
                self.core_scope.matches_cpu(r.cpu_id, r.ccx_id)
            })
            .unwrap_or_default()
        } else {
            parsed_core.total.clone()
        };
        let scoped_l3: Option<CcxL3Row> = if self.core_scope.is_filtered() {
            agg.ccx_id.and_then(|ccx_id| {
                parsed_l3_full
                    .as_ref()
                    .and_then(|l3| filter_parsed_l3_ccx(l3, ccx_id, agg.eff_ghz))
                    .map(|filtered| filtered.total)
            })
        } else {
            parsed_l3_full.as_ref().map(|l3| l3.total.clone())
        };
        let l3_row: Option<&CcxL3Row> = scoped_l3.as_ref();

        let active_packs = self
            .cached_pack_plan()
            .map_or(self.enabled_packs.as_slice(), |p| {
                p.effective_packs.as_slice()
            });
        let core_metrics = compute_core_metrics(
            &agg.counters,
            &self.config,
            active_packs,
            l3_row,
            core_interval_sec,
        );

        let mut cpu_topology = Vec::with_capacity(parsed_core.per_cpu.len());
        for row in &parsed_core.per_cpu {
            if row.valid.c0_pct {
                let physical_core = self
                    .topology
                    .cpu_to_physical_core
                    .get(&row.cpu_id)
                    .copied()
                    .unwrap_or(row.cpu_id as u32 / 2);
                let os_cpu = os_cpu_topology
                    .iter()
                    .find(|c| c.logical_cpu == row.cpu_id as u32);
                cpu_topology.push(DiagnosticCpu {
                    logical_cpu: row.cpu_id as u32,
                    physical_core,
                    ccx: row.ccx_id as u32,
                    c0_pct: row.c0_pct,
                    dpc_pct: os_cpu.and_then(|c| c.dpc_pct),
                    irq_pct: os_cpu.and_then(|c| c.irq_pct),
                });
            }
        }
        let ccx_latency: Vec<DiagnosticCcxLatency> = ccx_summary
            .iter()
            .filter_map(|c| {
                c.l3_lat_ns.map(|latency_ns| DiagnosticCcxLatency {
                    ccx: c.ccx_id as u32,
                    latency_ns,
                })
            })
            .collect();

        let latest_dt = self
            .pmu_smooth_buf
            .back()
            .map_or(core_interval_sec, |w| w.interval_sec);
        let stall_dynamics = if advance_tracker {
            self.stall_tracker
                .update(&core_metrics.cpi_stack, latest_dt)
        } else {
            self.stall_tracker.snapshot(&core_metrics.cpi_stack)
        };

        self.cached_pmu = Some(CachedPmuObservation {
            eff_ghz: agg.valid.eff_ghz.then_some(agg.eff_ghz),
            avg_c0_pct: agg.valid.c0_pct.then_some(agg.c0_pct),
            core_counters: agg.counters.clone(),
            core_metrics,
            stall_dynamics,
            l3_hit_pct: l3_row.filter(|r| r.hit_valid).map(|r| r.l3_hit_pct),
            l3_lat_cyc: l3_row.filter(|r| r.lat_cyc_valid).map(|r| r.lat_cyc),
            l3_lat_ns: l3_row.filter(|r| r.lat_ns_valid).map(|r| r.lat_ns),
            l3_access: l3_row
                .filter(|r| r.has_counter(CounterId::L3Access))
                .map(|r| r.l3_access),
            l3_miss: l3_row
                .filter(|r| r.has_counter(CounterId::L3Miss))
                .map(|r| r.l3_miss),
            l3_interval_sec: if l3_interval_sec > 0.0 {
                l3_interval_sec
            } else {
                core_interval_sec
            },
            ccx_summary,
            smt_pairs,
            cpu_topology,
            ccx_latency,
        });
        true
    }

    fn reset_baseline_window(&mut self, reason: &str) {
        if self.baseline_window.snapshot.is_some() {
            self.critical_events
                .push_back(WorkerEvent::BaselineMeasurementReset);
        }
        self.baseline_window = BaselineWindow::default();
        self.win32_cpu_interrupts.clear();
        self.baseline_not_before_ms = epoch_ms();
        self.cancel_timed_baseline(reason);
    }

    fn baseline_notice(&mut self, notice: impl Into<String>) {
        self.critical_events
            .push_back(WorkerEvent::StatusNotice(notice.into()));
    }

    fn cancel_timed_baseline(&mut self, reason: &str) {
        if self.timed_baseline.take().is_some() {
            self.critical_events
                .push_back(WorkerEvent::BaselineCaptureProgress(None));
            self.baseline_notice(format!("Timed baseline cancelled: {reason}."));
        }
    }

    fn replace_baseline(&mut self, baseline: Option<BaselineSnapshot>) {
        self.baseline = baseline;
        self.critical_events.push_back(WorkerEvent::BaselineChanged(
            self.baseline.clone().map(Box::new),
        ));
    }

    fn save_baseline(&mut self, snapshot: BaselineSnapshot) {
        match persist_baseline(&self.baseline_directory, snapshot) {
            Ok((snapshot, path)) => {
                self.replace_baseline(Some(snapshot));
                self.baseline_notice(format!("Pinned and saved {}", path.display()));
            }
            Err(error) => self.baseline_notice(format!("Baseline save failed: {error:#}")),
        }
    }

    fn pin_baseline(&mut self, note: String) {
        let Some(mut snapshot) = self.baseline_window.snapshot.clone() else {
            self.baseline_notice("Cannot pin: no measured PMU window.");
            return;
        };
        if self.no_pmu || !snapshot.is_measured() {
            self.baseline_notice("Cannot pin: no valid measured PMU window.");
            return;
        }
        snapshot.note = note;
        self.cancel_timed_baseline("pinning current session");
        self.save_baseline(snapshot);
    }

    fn start_timed_baseline(&mut self, seconds: u64, note: String) {
        if !matches!(seconds, 15 | 30)
            || self.no_pmu
            || self.paused
            || !self.pmc_polling
            || self.waiting_target.is_some()
        {
            self.baseline_notice(
                "Timed baseline needs live PMU sampling and a resolved target (15s or 30s).",
            );
            return;
        }
        self.cancel_timed_baseline("replaced by a new capture");
        self.timed_baseline = Some(TimedBaseline::new(seconds, self.interval_ms, note));
        self.critical_events
            .push_back(WorkerEvent::BaselineCaptureProgress(Some(seconds)));
        self.baseline_notice(format!("Capturing {seconds}s of measured PMU intervals."));
    }

    fn check_timed_baseline_timeout(&mut self, now: Instant) {
        if self
            .timed_baseline
            .as_ref()
            .is_some_and(|capture| now.duration_since(capture.started) >= capture.timeout)
        {
            self.cancel_timed_baseline("not enough measured PMU intervals before timeout");
        }
    }

    #[cfg(test)]
    fn observe_baseline_sample(&mut self, sample: &PmuSample, affinity: Option<u64>) {
        let parsed = parse_worker_pmu(self, &mut sample.clone(), affinity);
        self.observe_baseline_parsed(sample, affinity, &parsed);
    }

    fn observe_baseline_parsed(
        &mut self,
        sample: &PmuSample,
        affinity: Option<u64>,
        parsed: &anyhow::Result<RawPmuWindow>,
    ) {
        let interval_ms = sample.effective_interval_ms();
        let interval_sec = sample.effective_interval_sec();
        let Some(start_ms) = sample.timestamp_ms.checked_sub(interval_ms) else {
            self.reset_baseline_window("invalid PMU timestamp");
            return;
        };
        if start_ms < self.baseline_not_before_ms {
            return;
        }
        if self.waiting_target.is_some() {
            return;
        }
        self.refresh_pack_plan();
        let result = (|| -> anyhow::Result<BaselineSnapshot> {
            anyhow::ensure!(
                !self.no_pmu && interval_ms > 0,
                "PMU interval or plan changed"
            );
            let topology = self
                .topology
                .ccx_topology
                .clone()
                .context("missing CPU topology")?;
            let plan = self
                .cached_pack_plan()
                .context("cannot build Core PMC pack plan from an empty pack selection")?;
            let options = CsvSampleOptions {
                affinity_mask: affinity,
                base_mhz: self.config.base_mhz,
                interval_sec,
                topology,
            };
            let parsed = parsed
                .as_ref()
                .map_err(|error| anyhow::anyhow!("{error:#}"))?;
            let scoped_core = if self.core_scope.is_filtered() {
                Some(
                    filter_parsed_core(&parsed.parsed_core, self.config.base_mhz, |r| {
                        self.core_scope.matches_cpu(r.cpu_id, r.ccx_id)
                    })
                    .context("missing PMU rows for selected core scope")?,
                )
            } else {
                None
            };
            let core = scoped_core.as_ref().unwrap_or(&parsed.parsed_core);
            let counters =
                raw_baseline_sample(core, parsed.parsed_l3.as_ref(), &options, self.core_scope)?;
            let snapshot = BaselineSnapshot {
                name: "live".into(),
                elapsed_sec: parsed.interval_sec,
                sample_count: 1,
                target_name: self.target_name.clone(),
                affinity_mask: affinity,
                enabled_packs: plan.effective_packs.clone(),
                core_pmc_slots: plan.core_slots,
                mux_groups: plan.mux_groups,
                ifeo_summary: self.baseline_ifeo_summary.clone(),
                counters,
                ..BaselineSnapshot::default()
            };
            anyhow::ensure!(
                snapshot.is_measured(),
                "PMU sample has no valid measured counter evidence"
            );
            Ok(snapshot)
        })();
        let snapshot = match result {
            Ok(snapshot) => snapshot,
            Err(error) => {
                self.reset_baseline_window(&format!("invalid PMU measurement: {error:#}"));
                return;
            }
        };
        if self
            .baseline_window
            .push(&snapshot, start_ms, sample.timestamp_ms)
            .is_err()
        {
            self.reset_baseline_window("PMU coverage or counter provenance changed");
            return;
        }
        let mut completed = None;
        if let Some(capture) = &mut self.timed_baseline {
            if start_ms < capture.not_before_ms {
                return;
            }
            if let Err(error) = capture
                .window
                .push(&snapshot, start_ms, sample.timestamp_ms)
            {
                self.cancel_timed_baseline(&format!("measurement changed: {error:#}"));
                return;
            }
            let remaining = (capture.seconds * 1000)
                .saturating_sub(capture.window.measured_ms)
                .div_ceil(1000);
            if remaining == 0 {
                completed = capture.window.snapshot.take().map(|mut snapshot| {
                    snapshot.note = std::mem::take(&mut capture.note);
                    snapshot
                });
            } else if remaining != capture.remaining_sec {
                capture.remaining_sec = remaining;
                self.critical_events
                    .push_back(WorkerEvent::BaselineCaptureProgress(Some(remaining)));
            }
        }
        if let Some(snapshot) = completed {
            self.timed_baseline = None;
            self.critical_events
                .push_back(WorkerEvent::BaselineCaptureProgress(None));
            self.save_baseline(snapshot);
        }
    }

    #[cfg(windows)]
    fn reset_thread_sampling(&mut self) {
        self.thread_sampler = ThreadSampler::default();
        self.thread_sample_at = None;
        self.cached_thread_view = tab_threads::ThreadView::default();
    }

    #[cfg(windows)]
    fn sample_threads_throttled(&mut self) -> tab_threads::ThreadView {
        if self.headless_rtss {
            return tab_threads::ThreadView::default();
        }
        if self.retained_target.is_none() {
            self.reset_thread_sampling();
            return tab_threads::ThreadView::default();
        }
        if self.cached_thread_view.generation == self.target_generation
            && self
                .thread_sample_at
                .is_some_and(|at| at.elapsed() < TUI_THREAD_REFRESH_INTERVAL)
        {
            return self.cached_thread_view.clone();
        }
        let view = self.sample_threads();
        self.cached_thread_view = view.clone();
        view
    }

    #[cfg(windows)]
    fn sample_threads(&mut self) -> tab_threads::ThreadView {
        use zen2top_platform::win32::modules::enumerate_modules;

        let Some(target) = self.retained_target.as_ref() else {
            self.reset_thread_sampling();
            return tab_threads::ThreadView::default();
        };
        let pid = target.pid();
        let mut view = tab_threads::ThreadView {
            pid: Some(pid),
            generation: self.target_generation,
            ..Default::default()
        };
        let now = Instant::now();
        let elapsed = self
            .thread_sample_at
            .map(|prev| now.duration_since(prev).as_secs_f64());
        let observed = match target.is_alive() {
            Ok(true) => self
                .thread_sampler
                .sample(pid)
                .map_err(|error| error.to_string()),
            Ok(false) => Err("Target exited".into()),
            Err(error) => Err(format!("Cannot verify target: {error:#}")),
        };
        let samples = match observed {
            Ok(samples) => samples,
            Err(error) => {
                view.error = Some(error);
                self.reset_thread_sampling();
                return view;
            }
        };
        let modules = if samples
            .iter()
            .any(|row| row.description.is_none() && row.start_address != 0)
        {
            enumerate_modules(pid).unwrap_or_default()
        } else {
            Vec::new()
        };
        // PID-based snapshots are accepted only while the original retained process is alive.
        if !matches!(target.is_alive(), Ok(true)) {
            view.error = Some("Target exited or cannot be verified".into());
            self.reset_thread_sampling();
            return view;
        }
        self.thread_sample_at = Some(now);
        let elapsed = elapsed.filter(|seconds| *seconds > 0.0 && seconds.is_finite());
        for sample in samples {
            let (affinity, affinity_error) = match sample.affinity {
                Ok(mask) if mask.mask != 0 => (Some(mask), None),
                Ok(_) => (None, Some("Empty affinity mask".into())),
                Err(error) => (None, Some(error.to_string())),
            };
            let name = sample.description.or_else(|| {
                modules.iter().find_map(|module| {
                    let offset = sample.start_address.checked_sub(module.base_address)?;
                    (offset < module.size_bytes as usize)
                        .then(|| format!("{}+0x{offset:X}", module.name.to_string_lossy()))
                })
            });
            let current_cpu = sample.ideal_processor.and_then(|(group, proc_idx)| {
                self.topology
                    .group_cpu_to_logical
                    .get(&(group, proc_idx))
                    .and_then(|&id| u32::try_from(id).ok())
            });
            view.rows.push(tab_threads::ThreadRow {
                identity: sample.identity,
                cpu_pct: elapsed
                    .zip(sample.cpu_delta)
                    .map(|(seconds, delta)| delta.total_100ns() as f64 / (seconds * 100_000.0)),
                switches_per_sec: elapsed
                    .zip(sample.context_switch_delta)
                    .map(|(seconds, delta)| f64::from(delta) / seconds),
                state: sample.state,
                wait_reason: sample.wait_reason,
                start_address: (sample.start_address != 0).then_some(sample.start_address),
                name,
                affinity,
                affinity_error,
                smt_eligible: affinity.and_then(|mask| smt_eligible(&self.topology, mask)),
                current_cpu,
                base_priority: sample.base_priority,
            });
        }
        view.rows
            .sort_unstable_by_key(|row| (row.identity.tid, row.identity.creation_time_100ns));
        view
    }

    #[cfg(windows)]
    fn validate_thread_target(
        &self,
        identity: ThreadIdentity,
        generation: u64,
    ) -> Result<(), String> {
        let target = self.retained_target.as_ref().ok_or("No attached target")?;
        if generation == u64::MAX
            || generation != self.target_generation
            || target.pid() != identity.pid
        {
            return Err("Target changed; select a current thread before retrying".into());
        }
        match target.is_alive() {
            Ok(true) => Ok(()),
            Ok(false) => Err("Target exited".into()),
            Err(error) => Err(format!("Cannot verify target: {error:#}")),
        }
    }

    #[cfg(windows)]
    fn apply_thread_preset(
        &mut self,
        identity: ThreadIdentity,
        generation: u64,
        preset: AffinityPreset,
    ) {
        let result = self
            .validate_thread_target(identity, generation)
            .and_then(|()| {
                let token = match self.thread_affinities.entry(identity) {
                    std::collections::hash_map::Entry::Occupied(entry) => {
                        let token = entry.into_mut();
                        token
                            .apply_preset(&self.topology, preset)
                            .map_err(|error| error.to_string())?;
                        token
                    }
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        let token = apply_thread_affinity_preset(identity, &self.topology, preset)
                            .map_err(|error| error.to_string())?;
                        entry.insert(token)
                    }
                };
                Ok(token.applied())
            });
        let notice = match result {
            Ok(mask) => {
                self.reset_baseline_window("thread affinity changed");
                format!(
                    "TID {}: {} applied (G{}:0x{:X}); R restores original",
                    identity.tid,
                    tab_threads::preset_label(preset),
                    mask.group,
                    mask.mask
                )
            }
            Err(error) => format!("TID {} affinity unchanged: {error}", identity.tid),
        };
        self.critical_events
            .push_back(WorkerEvent::StatusNotice(notice));
    }

    #[cfg(windows)]
    fn revert_thread_preset(&mut self, identity: ThreadIdentity, generation: u64) {
        let notice = if let Err(error) = self.validate_thread_target(identity, generation) {
            format!("TID {} revert refused: {error}", identity.tid)
        } else if let Some(token) = self.thread_affinities.get(&identity) {
            match token.revert() {
                Ok(()) => {
                    self.thread_affinities.remove(&identity);
                    self.reset_baseline_window("thread affinity restored");
                    format!("TID {}: original affinity restored", identity.tid)
                }
                Err(SchedulerError::NotFound) => {
                    self.thread_affinities.remove(&identity);
                    format!("TID {} exited; no affinity to restore", identity.tid)
                }
                Err(error) => format!("TID {} revert failed: {error}", identity.tid),
            }
        } else {
            format!("TID {} has no saved affinity", identity.tid)
        };
        self.critical_events
            .push_back(WorkerEvent::StatusNotice(notice));
    }

    #[cfg(windows)]
    fn restore_thread_affinities(&mut self) -> Vec<String> {
        let mut errors = Vec::new();
        self.thread_affinities
            .retain(|identity, token| match token.revert() {
                Ok(()) | Err(SchedulerError::NotFound) => false,
                Err(error) => {
                    errors.push(format!("TID {} restore failed: {error}", identity.tid));
                    true
                }
            });
        errors
    }

    /// Target changes and registry results must not disappear behind a full
    /// telemetry channel. Retry them in FIFO order without blocking shutdown.
    fn flush_critical_events(&mut self, event_tx: &SyncSender<WorkerEvent>) -> bool {
        while let Some(event) = self.critical_events.pop_front() {
            match event_tx.try_send(event) {
                Ok(()) => {}
                Err(mpsc::TrySendError::Full(event)) => {
                    self.critical_events.push_front(event);
                    break;
                }
                Err(mpsc::TrySendError::Disconnected(_)) => return false,
            }
        }
        true
    }

    fn ifeo_target(&self) -> Option<tab_tlb::IfeoTarget> {
        let retained = self.retained_target.as_ref()?;
        let name = self.target_name.as_ref()?;
        // A saturated generation cannot safely identify subsequent attachments.
        if self.target_generation == u64::MAX || name.is_empty() || name.contains('\u{fffd}') {
            return None;
        }
        Some(tab_tlb::IfeoTarget {
            pid: retained.pid(),
            exe_name: name.clone(),
            generation: self.target_generation,
        })
    }

    fn validate_ifeo_target(&self, target: &tab_tlb::IfeoTarget) -> Result<(), String> {
        if self.ifeo_target().as_ref() != Some(target) {
            return Err("IFEO target changed; refresh before retrying.".to_string());
        }
        let retained = self
            .retained_target
            .as_ref()
            .ok_or_else(|| "No retained IFEO target.".to_string())?;
        match retained.is_alive() {
            Ok(true) => Ok(()),
            Ok(false) => Err("IFEO target exited; no write performed.".to_string()),
            Err(error) => Err(format!("Cannot verify IFEO target: {error:#}")),
        }
    }

    fn refresh_ifeo(&mut self, target: tab_tlb::IfeoTarget) {
        let result = self.validate_ifeo_target(&target).and_then(|()| {
            let snapshot = tab_tlb::load_ifeo(&target)?;
            self.validate_ifeo_target(&target)?;
            Ok(snapshot)
        });
        if self.ifeo_target().as_ref() == Some(&target) {
            let summary = result.as_ref().map_or_else(
                |_| "IFEO unavailable".to_string(),
                |snapshot| {
                    let master = match snapshot.master {
                        Some(true) => "enabled",
                        Some(false) => "disabled",
                        None => "unknown",
                    };
                    let mut modules: Vec<_> = snapshot
                        .modules
                        .iter()
                        .map(|module| {
                            format!(
                                "{}={}",
                                module.name,
                                match module.configured {
                                    Some(true) => "enabled",
                                    Some(false) => "disabled",
                                    None => "unknown",
                                }
                            )
                        })
                        .collect();
                    modules.sort();
                    format!("UseLargePages={master}; DLLs: {}", modules.join(", "))
                },
            );
            if summary != self.baseline_ifeo_summary {
                self.reset_baseline_window("observed IFEO configuration changed");
                self.baseline_ifeo_summary = summary;
            }
        }
        self.critical_events
            .push_back(WorkerEvent::IfeoLoaded { target, result });
    }

    fn publish_target_change(&mut self, target: TargetState) {
        self.reset_baseline_window("target changed");
        self.etw_profiler.stop_and_reset();
        self.cancel_and_join_hardware_burst(true);
        self.cached_allocator_report = None;
        self.baseline_ifeo_summary = if target.is_attached() {
            "IFEO unavailable".into()
        } else {
            "Not applicable (system-wide)".into()
        };
        #[cfg(windows)]
        {
            self.reset_thread_sampling();
            for error in self.restore_thread_affinities() {
                self.critical_events
                    .push_back(WorkerEvent::StatusNotice(error));
            }
        }
        self.target_generation = self.target_generation.saturating_add(1);
        let ifeo_target = self.ifeo_target();
        self.critical_events.push_back(WorkerEvent::TargetChanged {
            target,
            affinity_mask: None,
            ifeo_target: ifeo_target.clone(),
        });
        if let Some(target) = ifeo_target {
            self.refresh_ifeo(target);
        }
    }

    fn try_attach(&mut self, selector: &str, event_tx: &SyncSender<WorkerEvent>) {
        match attach_target(selector) {
            Ok(Some(process)) => {
                let pid = process.pid;
                let name = process.name.clone();
                match RetainedTarget::from_attached(&process) {
                    Ok(retained) => {
                        self.retained_target = Some(retained);
                        self.target_name = Some(name.clone());
                        self.waiting_target = None;
                        self.publish_target_change(TargetState::Attached { pid, name });
                    }
                    Err(err) => {
                        let _ = event_tx.try_send(WorkerEvent::StatusNotice(format!(
                            "Attach failed ({selector}): {err:#}"
                        )));
                    }
                }
            }
            Ok(None) => {
                let changed = self.retained_target.is_some()
                    || self.waiting_target.as_deref() != Some(selector);
                self.retained_target = None;
                self.target_name = None;
                self.waiting_target = Some(selector.to_string());
                if changed {
                    self.publish_target_change(TargetState::Waiting {
                        name: selector.to_string(),
                    });
                }
            }
            Err(err) => {
                let _ = event_tx.try_send(WorkerEvent::StatusNotice(format!(
                    "Process lookup failed ({selector}): {err:#}"
                )));
            }
        }
    }

    fn refresh_processes(&mut self, initial: bool, event_tx: &SyncSender<WorkerEvent>) {
        #[cfg(windows)]
        let rows = match self.process_sampler.sample(self.topology.logical_cpus) {
            Ok(rows) => rows
                .into_iter()
                .map(|row| ProcessEntry {
                    pid: row.info.pid,
                    name: row.info.name,
                    exe_path: row.info.exe_path.map(|path| path.display().to_string()),
                    creation_time_100ns: row.creation_time_100ns,
                    cpu_basis_points: row.cpu_basis_points,
                    working_set_bytes: row.working_set_bytes,
                })
                .collect(),
            Err(error) => {
                self.process_sampler.clear();
                self.critical_events
                    .push_back(WorkerEvent::StatusNotice(format!(
                        "Process snapshot failed: {error}"
                    )));
                Vec::new()
            }
        };
        #[cfg(not(windows))]
        let rows: Vec<ProcessEntry> = Vec::new();
        #[cfg(windows)]
        {
            self.process_refresh_at = Some(Instant::now() + Duration::from_secs(1));
        }
        let event = WorkerEvent::Processes(rows);
        if initial {
            self.critical_events.push_back(event);
        } else if self.critical_events.is_empty() {
            let _ = event_tx.try_send(event);
        }
    }

    fn close_process_picker(&mut self) {
        #[cfg(windows)]
        {
            self.process_refresh_at = None;
            self.process_sampler.clear();
        }
    }

    fn attach_picker_process(&mut self, pid: u32, name: &str, creation: u64) {
        #[cfg(windows)]
        let result = self
            .process_sampler
            .attach_selected(pid, creation)
            .and_then(|process| {
                let name = process.name.clone();
                let retained = RetainedTarget::from_attached(&process)?;
                anyhow::ensure!(retained.is_alive()?, "Selected process exited");
                Ok((retained, name))
            });
        #[cfg(not(windows))]
        let result: anyhow::Result<(RetainedTarget, String)> = {
            let _ = creation;
            Err(anyhow::anyhow!("Process picker requires Windows"))
        };
        self.close_process_picker();
        match result {
            Ok((retained, name)) => {
                self.retained_target = Some(retained);
                self.target_name = Some(name.clone());
                self.publish_target_change(TargetState::Attached { pid, name });
            }
            Err(error) => self
                .critical_events
                .push_back(WorkerEvent::StatusNotice(format!(
                    "Attach failed ({name}, PID {pid}): {error:#}"
                ))),
        }
    }
}

#[cfg(windows)]
fn smt_eligible(
    topology: &DiscoveredTopology,
    affinity: zen2top_platform::win32::topology::GroupMask,
) -> Option<bool> {
    let mut mask = affinity.mask;
    let mut cores = std::collections::BTreeSet::new();
    let mut unknown = false;
    while mask != 0 {
        let bit = mask.trailing_zeros() as u8;
        mask &= mask - 1;
        match topology
            .group_cpu_to_logical
            .get(&(affinity.group, bit))
            .and_then(|cpu| topology.cpu_to_physical_core.get(cpu))
        {
            Some(core) if !cores.insert(*core) => return Some(true),
            Some(_) => {}
            None => unknown = true,
        }
    }
    (!unknown && affinity.mask != 0).then_some(false)
}

/// Interactive sessions refresh every 15s or four sample intervals, while
/// headless overlays avoid repeated successful working-set scans. Failed or
/// incomplete scans are retried at the same bounded cadence in either mode.
fn should_refresh_va_map(
    headless_rtss: bool,
    last_refresh: Option<(Instant, bool)>,
    target_interval: Duration,
    now: Instant,
) -> bool {
    match last_refresh {
        None => true,
        Some((_, true)) if headless_rtss => false,
        Some((last, _)) => {
            now.saturating_duration_since(last)
                >= target_interval
                    .saturating_mul(4)
                    .max(TUI_VA_REFRESH_INTERVAL)
        }
    }
}

/// Decides whether the telemetry worker should emit a snapshot on this poll cycle.
/// When live hardware PMU streaming is active, emissions track real arriving PMU
/// samples (preventing multi-tick `pmu_held` stalls where `#N` iterates while
/// metrics stay frozen) while falling back to an OS heartbeat if no sample
/// arrives within a bounded grace window.
fn live_tick_due(
    pmu_live: bool,
    has_ready_pmu: bool,
    elapsed: Duration,
    target_interval: Duration,
    sample_count: u64,
) -> bool {
    if pmu_live {
        let stall_grace = target_interval
            .saturating_mul(2)
            .max(Duration::from_millis(750));
        (has_ready_pmu && (sample_count == 0 || elapsed >= MIN_LIVE_OS_DELTA))
            || elapsed >= stall_grace
    } else {
        elapsed >= target_interval
    }
}

/// Return ownership on a full event queue without blocking sampling.
fn publish_snapshot(
    tx: &SyncSender<WorkerEvent>,
    snapshot: Box<LiveSnapshot>,
) -> Option<Box<LiveSnapshot>> {
    match tx.try_send(WorkerEvent::Snapshot(snapshot)) {
        Ok(()) => None,
        Err(
            mpsc::TrySendError::Full(WorkerEvent::Snapshot(snap))
            | mpsc::TrySendError::Disconnected(WorkerEvent::Snapshot(snap)),
        ) => Some(snap),
        Err(_) => unreachable!("only a snapshot was sent"),
    }
}

fn telemetry_worker_loop(
    cfg: WorkerConfig,
    cmd_rx: Receiver<WorkerCommand>,
    event_tx: SyncSender<WorkerEvent>,
    recycle_rx: Receiver<Box<LiveSnapshot>>,
) {
    let mut state = WorkerState::new(cfg);
    let mut spare_snapshot = None;
    state.start_pmu_if_enabled(&event_tx);

    let mut sampler = LiveWin32Sampler::new(state.topology.clone());
    sampler.begin(state.retained_target.as_ref());
    let mut interval_started = Instant::now();
    let mut last_wait_poll = Instant::now() - Duration::from_secs(1);
    let mut last_va_refresh: Option<(Instant, bool)> = None;
    let mut pending_pmu: VecDeque<PmuSample> = VecDeque::new();

    loop {
        state.poll_hardware_burst(&event_tx);
        if !state.flush_critical_events(&event_tx) {
            break;
        }
        state.check_timed_baseline_timeout(Instant::now());
        // Handle pending UI commands without blocking the worker for long.
        let target_interval = Duration::from_millis(state.interval_ms);
        let pmu_live = !state.no_pmu && state.pmc_polling && !state.pmc_locked;
        let has_ready_pmu = !pending_pmu.is_empty() || state.recovery_sample.is_some();
        let poll_slice = if state.paused {
            WORKER_POLL_SLICE
        } else if pmu_live {
            if has_ready_pmu {
                if state.sample_count == 0 {
                    Duration::ZERO
                } else {
                    WORKER_POLL_SLICE
                        .min(MIN_LIVE_OS_DELTA.saturating_sub(interval_started.elapsed()))
                }
            } else {
                WORKER_POLL_SLICE
            }
        } else {
            WORKER_POLL_SLICE.min(target_interval.saturating_sub(interval_started.elapsed()))
        };
        match cmd_rx.recv_timeout(poll_slice) {
            Ok(cmd) => {
                let control_only = matches!(
                    &cmd,
                    WorkerCommand::SetSmoothing(_)
                        | WorkerCommand::SetStallGearLock(_)
                        | WorkerCommand::SetCoreScope(_)
                        | WorkerCommand::RefreshIfeo { .. }
                        | WorkerCommand::WriteIfeo(_)
                        | WorkerCommand::RefreshProcesses
                        | WorkerCommand::PinBaseline { .. }
                        | WorkerCommand::StartTimedBaseline { .. }
                        | WorkerCommand::CancelTimedBaseline
                        | WorkerCommand::LoadBaseline(_)
                        | WorkerCommand::ClearBaseline
                        | WorkerCommand::StartHardwareBurst(_)
                        | WorkerCommand::CancelHardwareBurst
                        | WorkerCommand::RunCalibration
                        | WorkerCommand::ToggleEtwProfiler
                        | WorkerCommand::ClearEtwProfiler
                );
                #[cfg(windows)]
                let control_only = control_only
                    || matches!(
                        &cmd,
                        WorkerCommand::ApplyThreadAffinity { .. }
                            | WorkerCommand::RevertThreadAffinity { .. }
                    );
                let discard_pmu = matches!(
                    &cmd,
                    WorkerCommand::ApplyPacks { .. }
                        | WorkerCommand::SetInterval(_)
                        | WorkerCommand::AttachTarget(_)
                        | WorkerCommand::AttachPid { .. }
                        | WorkerCommand::DetachTarget
                        | WorkerCommand::SetPaused(_)
                        | WorkerCommand::ResetWindow
                );
                if !handle_worker_command(cmd, &mut state, &event_tx) {
                    break;
                }
                if discard_pmu {
                    pending_pmu.clear();
                    state.recovery_sample = None;
                }
                if !control_only {
                    sampler = LiveWin32Sampler::new(state.topology.clone());
                    sampler.begin(state.retained_target.as_ref());
                    interval_started = Instant::now();
                    last_va_refresh = None;
                }
                continue;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }

        #[cfg(windows)]
        if state
            .process_refresh_at
            .is_some_and(|at| Instant::now() >= at)
        {
            state.refresh_processes(false, &event_tx);
        }

        if state.paused {
            interval_started = Instant::now();
            continue;
        }

        // Poll waiting target non-blockingly at most twice per second.
        if last_wait_poll.elapsed() >= Duration::from_millis(500) {
            if let Some(waiting) = state.waiting_target.clone() {
                last_wait_poll = Instant::now();
                let previous_generation = state.target_generation;
                state.try_attach(&waiting, &event_tx);
                if state.target_generation != previous_generation {
                    state.reset_window();
                    pending_pmu.clear();
                    state.recovery_sample = None;
                    sampler = LiveWin32Sampler::new(state.topology.clone());
                    sampler.begin(state.retained_target.as_ref());
                    interval_started = Instant::now();
                    last_va_refresh = None;
                    continue;
                }
            }
        }

        // Poll active PMU backend non-blockingly and drain all ready contiguous intervals.
        if state.pmc_polling && state.recovery_sample.is_none() {
            if let Some(coordinator) = state.coordinator.as_mut() {
                loop {
                    match coordinator.poll_sample() {
                        Ok(Some(sample)) => {
                            if state.pmc_locked {
                                state.record_pmc_recovery_sample(
                                    sample,
                                    "PMC hardware sampling resumed.",
                                );
                                pending_pmu.clear();
                                break;
                            } else {
                                pending_pmu.push_back(sample);
                            }
                        }
                        Ok(None) if state.pmc_locked && !coordinator.backend().is_running() => {
                            pending_pmu.clear();
                            state.record_pmc_failure(
                                anyhow::anyhow!(
                                    "PCM collector ended before acquisition was confirmed"
                                ),
                                "PMU poll",
                            );
                            break;
                        }
                        Ok(None) => break,
                        Err(err) => {
                            pending_pmu.clear();
                            state.record_pmc_failure(err, "PMU poll");
                            break;
                        }
                    }
                }
            }
        }

        let pmu_live = !state.no_pmu && state.pmc_polling && !state.pmc_locked;
        let has_ready_pmu = !pending_pmu.is_empty() || state.recovery_sample.is_some();
        if !live_tick_due(
            pmu_live,
            has_ready_pmu,
            interval_started.elapsed(),
            target_interval,
            state.sample_count,
        ) {
            continue;
        }

        let elapsed = interval_started.elapsed();
        interval_started = Instant::now();

        // Check if attached target exited gracefully.
        if let Some(target) = &state.retained_target {
            if !target.is_alive().unwrap_or(false) {
                let exited_name = state
                    .target_name
                    .take()
                    .unwrap_or_else(|| format!("PID {}", target.pid()));
                state.retained_target = None;
                state.publish_target_change(TargetState::SystemWide);
                let _ = event_tx.try_send(WorkerEvent::StatusNotice(format!(
                    "Target {exited_name} exited; returned to SYSTEM-WIDE."
                )));
                state.reset_window();
                pending_pmu.clear();
                state.recovery_sample = None;
                sampler = LiveWin32Sampler::new(state.topology.clone());
                sampler.begin(None);
                interval_started = Instant::now();
                continue;
            }
        }

        sampler.set_latest_dram_lat_ns(
            (!state.no_pmu)
                .then(|| {
                    state
                        .cached_pmu
                        .as_ref()
                        .and_then(|cached| cached.l3_lat_ns)
                })
                .flatten(),
        );
        let sampled_os = sampler.sample_interval(state.retained_target.as_ref(), elapsed);
        if let Some(target) = state.retained_target.as_ref() {
            let now = Instant::now();
            if should_refresh_va_map(state.headless_rtss, last_va_refresh, target_interval, now) {
                let complete = sampler.refresh_va_map(target);
                last_va_refresh = Some((Instant::now(), complete));
            } else if state.headless_rtss
                && last_va_refresh.is_some_and(|(at, complete)| {
                    complete && now.saturating_duration_since(at) >= TUI_VA_REFRESH_INTERVAL
                })
            {
                // A successful initial scan is historical after its normal refresh
                // interval; headless mode must not publish it indefinitely as live.
                sampler.clear_va_snapshot();
            }
        }
        let mut snapshot = spare_snapshot
            .take()
            .or_else(|| recycle_rx.try_recv().ok())
            .unwrap_or_default();
        let win32_result =
            sampler.take_interval_result_reusing(std::mem::take(&mut snapshot.win32_etw));

        if let Some(sample) = state.recovery_sample.take() {
            pending_pmu.push_front(sample);
        }
        // A fast PCM report can contain up to two seconds of subsecond samples.
        // Pace those at the requested interval instead of discarding almost the
        // whole batch from history. Bound backlog by time, retaining the existing
        // four-sample allowance at slower rates.
        let pending_limit = 2000_u64.div_ceil(state.interval_ms).max(4) as usize;
        while pending_pmu.len() > pending_limit {
            if let Some(mut sample) = pending_pmu.pop_front() {
                let parsed = parse_worker_pmu(&state, &mut sample, win32_result.affinity_mask);
                state.observe_baseline_parsed(&sample, win32_result.affinity_mask, &parsed);
            }
        }
        if let Some(mut sample) = pending_pmu.pop_front() {
            let parsed = parse_worker_pmu(&state, &mut sample, win32_result.affinity_mask);
            state.observe_baseline_parsed(&sample, win32_result.affinity_mask, &parsed);
            state.sample_count += 1;
            state.elapsed_sec += elapsed.as_secs_f64();
            fill_live_snapshot(&mut state, win32_result, parsed.ok(), false, &mut snapshot);
            if !state.flush_critical_events(&event_tx) {
                break;
            }
            if state.critical_events.is_empty() {
                spare_snapshot = publish_snapshot(&event_tx, snapshot);
            } else {
                spare_snapshot = Some(snapshot);
            }
        } else if sampled_os {
            state.sample_count += 1;
            state.elapsed_sec += elapsed.as_secs_f64();
            let pmu_held = !state.no_pmu
                && (state.cached_pmu.is_some()
                    || state.pmc_polling
                    || state.active_burst.is_some());
            fill_live_snapshot(&mut state, win32_result, None, pmu_held, &mut snapshot);
            // A snapshot must never overtake a pending attachment change or
            // registry result, even if the UI freed a slot during sampling.
            if !state.flush_critical_events(&event_tx) {
                break;
            }
            if state.critical_events.is_empty() {
                spare_snapshot = publish_snapshot(&event_tx, snapshot);
            } else {
                spare_snapshot = Some(snapshot);
            }
        } else {
            snapshot.win32_etw = win32_result.win32_etw;
            spare_snapshot = Some(snapshot);
            #[cfg(windows)]
            if !state.headless_rtss && state.retained_target.is_some() {
                let view = state.sample_threads_throttled();
                if !state.flush_critical_events(&event_tx) {
                    break;
                }
                if state.critical_events.is_empty() {
                    let _ = event_tx.try_send(WorkerEvent::ThreadsObserved(view));
                }
            }
        }
    }

    state.etw_profiler.stop_and_reset();
    state.cancel_and_join_hardware_burst(false);
    #[cfg(windows)]
    for error in state.restore_thread_affinities() {
        eprintln!("Affinity sandbox cleanup: {error}");
    }
    if let Err(err) = state.stop_pmu() {
        eprintln!("PCM cleanup failed: {err:#}");
    }
}

fn handle_worker_command(
    cmd: WorkerCommand,
    state: &mut WorkerState,
    event_tx: &SyncSender<WorkerEvent>,
) -> bool {
    let sampling_changed = matches!(
        &cmd,
        WorkerCommand::ApplyPacks { .. }
            | WorkerCommand::SetInterval(_)
            | WorkerCommand::ResetWindow
            | WorkerCommand::SetCoreScope(_)
    );
    match cmd {
        WorkerCommand::Shutdown => return false,
        WorkerCommand::SetPaused(paused) => {
            if paused != state.paused {
                state.reset_baseline_window("sampling pause/resume");
            }
            state.paused = paused;
            #[cfg(windows)]
            state.reset_thread_sampling();
        }
        WorkerCommand::SetInterval(interval) => {
            if SAMPLING_INTERVALS_MS.contains(&interval) {
                state.cancel_and_join_hardware_burst(true);
                state.reset_baseline_window("sampling interval changed");
                state.sample_count = 0;
                state.elapsed_sec = 0.0;
                state.interval_ms = interval;
                state.start_pmu_if_enabled(event_tx);
            }
        }
        WorkerCommand::SetSmoothing(samples) => {
            state.smooth_samples = samples.clamp(1, MAX_SMOOTH_SAMPLES);
            state.recompute_smoothed_pmu(&[], false);
        }
        WorkerCommand::SetStallGearLock(lock) => {
            state.stall_tracker.set_lock(lock);
            if let Some(cached) = &mut state.cached_pmu {
                cached.stall_dynamics =
                    state.stall_tracker.snapshot(&cached.core_metrics.cpi_stack);
            }
        }
        WorkerCommand::SetCoreScope(scope) => {
            if scope != state.core_scope {
                state.core_scope = scope;
                state.stall_tracker.reset();
                state.reset_baseline_window("core scope filter changed");
                state.recompute_smoothed_pmu(&[], false);
            }
        }
        WorkerCommand::ApplyPacks {
            packs,
            no_pmu,
            interval_ms,
        } => {
            state.cancel_and_join_hardware_burst(true);
            state.enabled_packs = packs;
            state.no_pmu = no_pmu;
            state.interval_ms = interval_ms;
            state.reset_window();
            state.start_pmu_if_enabled(event_tx);
        }
        WorkerCommand::AttachTarget(selector) => {
            state.close_process_picker();
            state.reset_window();
            state.retained_target = None;
            state.target_name = None;
            state.waiting_target = None;
            state.publish_target_change(TargetState::SystemWide);
            state.try_attach(&selector, event_tx);
        }
        WorkerCommand::AttachPid {
            pid,
            name,
            creation_time_100ns,
        } => {
            state.reset_window();
            state.retained_target = None;
            state.target_name = None;
            state.waiting_target = None;
            state.publish_target_change(TargetState::SystemWide);
            state.attach_picker_process(pid, &name, creation_time_100ns);
        }
        WorkerCommand::DetachTarget => {
            state.close_process_picker();
            state.retained_target = None;
            state.target_name = None;
            state.waiting_target = None;
            state.reset_window();
            state.publish_target_change(TargetState::SystemWide);
        }
        WorkerCommand::ResetWindow => {
            state.reset_window();
        }
        WorkerCommand::StartHardwareBurst(req) => {
            state.start_hardware_burst(req);
        }
        WorkerCommand::CancelHardwareBurst => {
            state.cancel_hardware_burst();
        }
        WorkerCommand::RunCalibration => {
            match zen2top_platform::live::run_calibrate(None, None, &mut io::sink()) {
                Ok(report) => {
                    let mut updated = state.config.clone();
                    if let Err(err) = report.apply_to_config(&mut updated) {
                        state
                            .critical_events
                            .push_back(WorkerEvent::StatusNotice(format!(
                                "Calibration apply failed: {err}"
                            )));
                    } else {
                        let lat = &updated.latencies;
                        let ghz_tag = report
                            .measured_core_ghz
                            .map_or_else(String::new, |ghz| format!(" @ {ghz:.2} GHz"));
                        let summary = format!(
                            "Calibrated{ghz_tag}: L2 {:.1} / L3 {:.1} / DRAM {:.0} / Br {:.1} cyc (saved)",
                            lat.l2_hit, lat.l3_hit, lat.dram_fallback, lat.branch_mispredict
                        );
                        state.config = updated.clone();
                        // Immediately recompute cached CPI stack with the new latencies so
                        // Tab 1 never displays stale cycle multipliers after calibrating.
                        if let Some(cached) = &mut state.cached_pmu {
                            let plan = (!state.no_pmu)
                                .then(|| {
                                    pack_core_pmcs_for_family(
                                        &state.enabled_packs,
                                        state.topology.cpu_family,
                                    )
                                    .ok()
                                })
                                .flatten();
                            let active_packs =
                                plan.as_ref().map_or(state.enabled_packs.as_slice(), |p| {
                                    p.effective_packs.as_slice()
                                });
                            let l3_row = cached.l3_lat_cyc.map(|lat_cyc| CcxL3Row {
                                lat_cyc,
                                lat_cyc_valid: true,
                                ..CcxL3Row::default()
                            });
                            cached.core_metrics = compute_core_metrics(
                                &cached.core_counters,
                                &state.config,
                                active_packs,
                                l3_row.as_ref(),
                                cached.l3_interval_sec,
                            );
                            cached.stall_dynamics =
                                state.stall_tracker.snapshot(&cached.core_metrics.cpi_stack);
                        }
                        state.critical_events.push_back(WorkerEvent::Calibrated {
                            config: Box::new(updated),
                            summary,
                        });
                    }
                }
                Err(err) => {
                    state
                        .critical_events
                        .push_back(WorkerEvent::StatusNotice(format!(
                            "Calibration failed: {err}"
                        )));
                }
            }
        }
        WorkerCommand::PinBaseline { note } => state.pin_baseline(note),
        WorkerCommand::StartTimedBaseline { seconds, note } => {
            state.start_timed_baseline(seconds, note)
        }
        WorkerCommand::CancelTimedBaseline => state.cancel_timed_baseline("user request"),
        WorkerCommand::LoadBaseline(path) => {
            state.cancel_timed_baseline("loading another baseline");
            match load_baseline_file(&path) {
                Ok(mut baseline) => {
                    if baseline.name.is_empty() {
                        baseline.name = path
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned();
                    }
                    let notice = if baseline.is_measured() {
                        format!("Loaded baseline {}", path.display())
                    } else {
                        format!(
                            "Loaded {} (no valid PMU measurement; deltas unavailable)",
                            path.display()
                        )
                    };
                    state.replace_baseline(Some(baseline));
                    state.baseline_notice(notice);
                }
                Err(error) => state.baseline_notice(format!("Baseline load failed: {error:#}")),
            }
        }
        WorkerCommand::ClearBaseline => {
            state.cancel_timed_baseline("clearing baseline");
            state.replace_baseline(None);
            state.baseline_notice("Cleared active baseline; saved files retained.");
        }
        WorkerCommand::RefreshProcesses => {
            state.refresh_processes(true, event_tx);
        }
        WorkerCommand::ConfirmPmcEviction { generation, prompt } => {
            state.confirm_pmc_eviction(generation, prompt);
        }
        WorkerCommand::RetryPmc { generation } => {
            if state.pmc_locked && generation == state.pmc_generation && !state.no_pmu {
                state.reset_baseline_window("PMC retry restarted sampling");
                state.start_pmu_if_enabled(event_tx);
            }
        }
        WorkerCommand::RefreshIfeo { target } => state.refresh_ifeo(target),
        WorkerCommand::WriteIfeo(change) => {
            let target = change.target.clone();
            let result = state.validate_ifeo_target(&target).and_then(|()| {
                tab_tlb::write_ifeo(&change, || state.validate_ifeo_target(&target))
            });
            let succeeded = result.is_ok();
            state
                .critical_events
                .push_back(WorkerEvent::IfeoWritten { change, result });
            if succeeded {
                state.reset_baseline_window("IFEO configuration changed");
                state.refresh_ifeo(target);
            }
        }
        WorkerCommand::ToggleEtwProfiler => {
            state.etw_profiler.toggle(
                state.retained_target.as_ref(),
                state.target_generation,
                &mut state.critical_events,
            );
        }
        WorkerCommand::ClearEtwProfiler => {
            state
                .etw_profiler
                .clear(state.target_generation, &mut state.critical_events);
        }
        #[cfg(windows)]
        WorkerCommand::ApplyThreadAffinity {
            identity,
            generation,
            preset,
        } => {
            state.apply_thread_preset(identity, generation, preset);
        }
        #[cfg(windows)]
        WorkerCommand::RevertThreadAffinity {
            identity,
            generation,
        } => {
            state.revert_thread_preset(identity, generation);
        }
    }
    if sampling_changed {
        state
            .critical_events
            .push_back(WorkerEvent::SamplingChanged);
    }
    true
}

fn extract_uprof_contention(
    err: &anyhow::Error,
) -> Option<zen2top_platform::pmu::contention::PmcContentionReport> {
    #[cfg(windows)]
    {
        err.chain()
            .find_map(|cause| {
                cause.downcast_ref::<zen2top_platform::pmu::uprof::UprofContentionError>()
            })
            .map(|contention| contention.report().clone())
    }
    #[cfg(not(windows))]
    {
        let _ = err;
        None
    }
}

fn core_counters_from_cumulative(c: &RawCumulativeCounters) -> CoreCounters {
    CoreCounters {
        present: c.present,
        inst: c.inst as f64,
        aperf: c.aperf as f64,
        mperf: c.mperf as f64,
        cycles: c.cycles as f64,
        ret_uops: c.ret_uops as f64,
        fe_queue_empty: c.fe_queue_empty as f64,
        be_stall_ae: c.be_stall_ae as f64,
        be_stall_af: c.be_stall_af as f64,
        be_stall_af_all: c.be_stall_af_all as f64,
        be_retire: c.be_retire as f64,
        be_alu: c.be_alu as f64,
        be_int_agu: c.be_int_agu as f64,
        be_int_misc: c.be_int_misc as f64,
        be_load_queue: c.be_load_queue as f64,
        be_store_queue: c.be_store_queue as f64,
        be_fp_sched: c.be_fp_sched as f64,
        be_prf: c.be_prf as f64,
        be_int_prf: c.be_int_prf as f64,
        l2_dc_hit: c.l2_dc_hit as f64,
        l2_ic_hit: c.l2_ic_hit as f64,
        dc_dem_l3: c.dc_dem_l3 as f64,
        dc_dem_dram: c.dc_dem_dram as f64,
        dc_hwpf_l3: c.dc_hwpf_l3 as f64,
        dc_hwpf_dram: c.dc_hwpf_dram as f64,
        l1_dc_access: c.l1_dc_access as f64,
        l1_dc_miss: c.l1_dc_miss as f64,
        l2_dc_miss: c.l2_dc_miss as f64,
        l1_ic_miss: c.l1_ic_miss as f64,
        l2_ic_miss: c.l2_ic_miss as f64,
        l2_pf_l3: c.l2_pf_l3 as f64,
        l2_pf_dram: c.l2_pf_dram as f64,
        branches: c.branches as f64,
        branch_miss: c.branch_miss as f64,
        l1_itlb_hit: c.l1_itlb_hit as f64,
        l1_itlb_miss_l2_hit: c.l1_itlb_miss_l2_hit as f64,
        l2_itlb_miss: c.l2_itlb_miss as f64,
        l1_dtlb_miss_l2_hit: c.l1_dtlb_miss_l2_hit as f64,
        l2_dtlb_miss: c.l2_dtlb_miss as f64,
        dc_cross_ccx: c.dc_cross_ccx as f64,
        locks_serial: c.locks_serial as f64,
        dec_uops: c.dec_uops as f64,
        oc_uops: c.oc_uops as f64,
        stlf_interlock: c.stlf_interlock as f64,
        misal_access: c.misal_access as f64,
    }
}

#[cfg(test)]
fn build_live_snapshot(
    state: &mut WorkerState,
    win32: zen2top_platform::live::LiveWin32Result,
    pmu: Option<PmuSample>,
    pmu_held: bool,
) -> LiveSnapshot {
    let parsed =
        pmu.and_then(|mut sample| parse_worker_pmu(state, &mut sample, win32.affinity_mask).ok());
    build_live_snapshot_parsed(state, win32, parsed, pmu_held)
}

#[cfg(any(test, zen2top_pgo_training))]
fn build_live_snapshot_parsed(
    state: &mut WorkerState,
    win32: zen2top_platform::live::LiveWin32Result,
    pmu: Option<RawPmuWindow>,
    pmu_held: bool,
) -> LiveSnapshot {
    let mut snap = LiveSnapshot::default();
    fill_live_snapshot(state, win32, pmu, pmu_held, &mut snap);
    snap
}

fn fill_live_snapshot(
    state: &mut WorkerState,
    win32: zen2top_platform::live::LiveWin32Result,
    pmu: Option<RawPmuWindow>,
    pmu_held: bool,
    snap: &mut LiveSnapshot,
) {
    // Preserve allocation capacity for the frequently cloned PMU strip data.
    // All scalar and optional observations are reset, even after scope changes.
    let ccx_summary = std::mem::take(&mut snap.ccx_summary);
    let smt_pairs = std::mem::take(&mut snap.smt_pairs);
    let mut pmu_unavailable_reason = snap.pmu_unavailable_reason.take();
    pmu_unavailable_reason.clone_from(&state.pmu_unavailable_reason);
    let profiler_snap = if state.headless_rtss {
        None
    } else {
        state
            .etw_profiler
            .snapshot_throttled(state.target_generation)
    };
    *snap = LiveSnapshot {
        sample_count: state.sample_count,
        elapsed_sec: state.elapsed_sec,
        pmu_held,
        pmu_unavailable_reason,
        avg_c0_pct: win32.avg_c0_override_pct,
        win32_etw: win32.win32_etw,
        observed_affinity_mask: win32.affinity_mask,
        ccx_summary,
        smt_pairs,
        #[cfg(windows)]
        thread_view: state.sample_threads_throttled(),
        profiler: profiler_snap.clone(),
        ..LiveSnapshot::default()
    };
    snap.ccx_summary.clear();
    snap.smt_pairs.clear();

    // Accumulate per-CPU DPC/IRQ percentages across the measurement window so Windows's
    // 64 Hz (15.625 ms) clock-tick quantization does not collapse 500 ms samples to 0.0%.
    for cpu in &snap.win32_etw.cpu_topology {
        if let (Some(dpc), Some(irq)) = (cpu.dpc_pct, cpu.irq_pct) {
            if dpc.is_finite()
                && irq.is_finite()
                && (0.0..=100.0).contains(&dpc)
                && (0.0..=100.0).contains(&irq)
            {
                let acc = state
                    .win32_cpu_interrupts
                    .entry(cpu.logical_cpu)
                    .or_default();
                acc.dpc_sum += dpc;
                acc.irq_sum += irq;
                acc.count += 1;
            }
        }
    }

    if let Some(obs) = win32
        .allocator_obs
        .as_ref()
        .filter(|_| !state.headless_rtss)
    {
        let now = Instant::now();
        let cached = state
            .cached_allocator_report
            .as_ref()
            .filter(|(gen, at, _)| {
                *gen == state.target_generation
                    && now.saturating_duration_since(*at) < ALLOCATOR_REFRESH_INTERVAL
            });
        snap.allocator_report = if let Some((_, at, report)) = cached {
            let mut held = report.clone();
            held.refresh_eligibility(obs);
            if let Some(live) = &mut held.live {
                let age_ms = now.saturating_duration_since(*at).as_millis();
                let note = format!("Held allocator observation ({age_ms} ms old)");
                live.reason = Some(match live.reason.take() {
                    Some(reason) => format!("{reason}; {note}"),
                    None => note,
                });
            }
            Some(held)
        } else {
            #[cfg(windows)]
            let fresh = state
                .retained_target
                .as_ref()
                .and_then(RetainedTarget::build_allocator_inspector)
                .and_then(|insp| insp.inspect(obs).ok())
                .or_else(|| Layer1AllocatorInspector.inspect(obs).ok());
            #[cfg(not(windows))]
            let fresh = Layer1AllocatorInspector.inspect(obs).ok();
            state.cached_allocator_report = fresh
                .as_ref()
                .map(|rep| (state.target_generation, Instant::now(), rep.clone()));
            fresh
        };
    } else {
        state.cached_allocator_report = None;
    }

    let mut pmu_refreshed = false;
    if let Some(window) = pmu {
        if state
            .pmu_smooth_buf
            .back()
            .is_some_and(|prev| prev.affinity_mask != window.affinity_mask)
        {
            state.pmu_smooth_buf.clear();
        }
        if state.pmu_smooth_buf.len() >= usize::from(MAX_SMOOTH_SAMPLES) {
            state.pmu_smooth_buf.pop_front();
        }
        state.pmu_smooth_buf.push_back(window);
        pmu_refreshed = state.recompute_smoothed_pmu(&snap.win32_etw.cpu_topology, true);
    }

    if !state.no_pmu {
        if let Some(cached) = &state.cached_pmu {
            // A failed parse (or absent core report) reuses the previous observation.
            // Treat it like an OS-only tick so histories and publishers see it as held.
            snap.pmu_held |= !pmu_refreshed;
            snap.core_counters = cached.core_counters.clone();
            snap.core_metrics = cached.core_metrics;
            snap.stall_dynamics = cached.stall_dynamics;
            snap.eff_ghz = cached.eff_ghz;
            if cached.avg_c0_pct.is_some() {
                snap.avg_c0_pct = cached.avg_c0_pct;
            }
            snap.l3_hit_pct = cached.l3_hit_pct;
            snap.l3_lat_cyc = cached.l3_lat_cyc;
            snap.l3_lat_ns = cached.l3_lat_ns;
            snap.l3_access = cached.l3_access;
            snap.l3_miss = cached.l3_miss;
            snap.l3_interval_sec = cached.l3_interval_sec;
            snap.ccx_summary.clone_from(&cached.ccx_summary);
            snap.smt_pairs.clone_from(&cached.smt_pairs);
        }
    }

    let image_mib = snap.win32_etw.va_map.image_2m_mib + snap.win32_etw.va_map.image_4k_mib;
    state.refresh_pack_plan();
    let scratch = std::mem::take(&mut state.diagnostic_scratch);
    let plan = state.cached_pack_plan();
    let mut available_metrics = scratch.available_metrics;
    available_metrics.clear();
    let mut cpu_topology = scratch.cpu_topology;
    cpu_topology.clone_from(&snap.win32_etw.cpu_topology);
    let mut enabled_packs = scratch.enabled_packs;
    enabled_packs.clear();
    enabled_packs.extend_from_slice(plan.map_or(state.enabled_packs.as_slice(), |p| {
        p.effective_packs.as_slice()
    }));
    let mut ccx_latency = scratch.ccx_latency;
    ccx_latency.clear();
    let mut diag_input = DiagnosticInput {
        config: state.config.clone(),
        available_metrics,
        cpu_topology,
        enabled_packs,
        ccx_latency,
        no_pmu: state.no_pmu,
        mux_groups: plan.map_or(0, |p| p.mux_groups),
        sample_count: if state.no_pmu {
            state.sample_count
        } else {
            state
                .baseline_window
                .snapshot
                .as_ref()
                .map_or(0, |s| s.sample_count)
        },
        avg_c0_pct: snap.avg_c0_pct.unwrap_or(0.0),
        cpu_usr_pct: snap.win32_etw.cpu_usr_pct,
        cpu_sys_pct: snap.win32_etw.cpu_sys_pct,
        avail_phys_pct: snap.win32_etw.free_ram_pct,
        commit_pct: snap.win32_etw.commit_pct,
        hard_page_faults_per_sec: snap.win32_etw.hard_page_faults_per_sec,
        soft_page_faults_per_sec: snap.win32_etw.soft_page_faults_per_sec,
        disk_read_mb_s: snap.win32_etw.disk_read_mb_s,
        disk_read_iops: snap.win32_etw.disk_read_iops,
        ctx_sw_per_sec: snap.win32_etw.ctx_sw_per_sec,
        sync_wait_pct: snap.win32_etw.sync_wait_pct,
        top_wait_reason: snap.win32_etw.top_wait_reason.clone(),
        priority_class: snap.win32_etw.priority_class.clone(),
        ecoqos_active: snap.win32_etw.ecoqos_active,
        gpu_3d_pct: snap.win32_etw.gpu_3d_pct,
        composed_flip_pct: snap.win32_etw.composed_flip_pct,
        frametime_spikes: snap.win32_etw.present_etw.spike_correlations.len() as u64,
        target_present: state.retained_target.is_some(),
        target_pid: state.retained_target.as_ref().map(RetainedTarget::pid),
        target_name: state.target_name.clone(),
        target_ws_mib: snap.win32_etw.target_ws_mib.unwrap_or(0.0),
        target_huge_mib: snap.win32_etw.target_huge_mib.unwrap_or(0.0),
        jit_exec_4k_mib: snap.win32_etw.va_map.jit_4k_mib,
        image_large_2m_pct: if image_mib > 0.0 {
            (snap.win32_etw.va_map.image_2m_mib / image_mib) * 100.0
        } else {
            0.0
        },
        top_on_cpu_fn: profiler_snap
            .as_ref()
            .and_then(|p| p.summary.on_cpu_top.first())
            .map(|f| format!("{} ({:.1}%)", f.name, f.self_pct)),
        top_off_cpu_wait: profiler_snap
            .as_ref()
            .and_then(|p| p.summary.off_cpu_top.first())
            .map(|o| format!("{} ({:.1}ms)", o.name, o.blocked_ms)),
        ..DiagnosticInput::default()
    };
    for name in &snap.win32_etw.available_metrics {
        let mapped = match name.as_ref() {
            "free_ram_pct" => "avail_phys_pct".into(),
            _ => name.clone(),
        };
        diag_input.available_metrics.push(mapped);
    }
    if let Some(count) = state.topology.logical_cpus.filter(|&c| c > 0) {
        diag_input.config.logical_cpus = count;
        diag_input.available_metrics.push("logical_cpus".into());
    }
    if snap.avg_c0_pct.is_some() {
        diag_input.available_metrics.push("avg_c0_pct".into());
    }
    if snap.win32_etw.target_ws_mib.is_some_and(|v| v > 0.0) {
        diag_input.available_metrics.push("target_ws_mib".into());
    }
    if snap
        .win32_etw
        .target_huge_mib
        .is_some_and(|v| v.is_finite() && v >= 0.0)
    {
        diag_input.available_metrics.push("target_huge_mib".into());
    }

    if let Some(current) = &state.baseline_window.snapshot {
        snap.raw_cumulative = current.counters.clone();
        snap.pmu_sample_count = current.sample_count;
        snap.pmu_elapsed_sec = current.elapsed_sec;
        snap.baseline_pin_ready = current.is_measured() && !state.no_pmu;
        let rates = current.counters.derived_rates(&current.enabled_packs);
        if !state.no_pmu {
            map_pmu_diagnostics(&mut diag_input, &rates, &current.counters);
            if rates.available.contains("ipc") {
                diag_input.ipc = rates.ipc;
                diag_input.available_metrics.push("ipc".into());
            }
            if rates.available.contains("actual_cpi") {
                diag_input.actual_cpi = rates.actual_cpi;
                diag_input.available_metrics.push("actual_cpi".into());
            }
            if rates.available.contains("eff_ghz") {
                diag_input.eff_ghz = rates.eff_ghz;
                diag_input.available_metrics.push("eff_ghz".into());
            }
            if current.elapsed_sec > 0.0 && current.counters.has("inst") {
                if let Some(ips) = checked_ratio(current.counters.inst as f64, current.elapsed_sec)
                {
                    diag_input.inst_per_sec = ips;
                    diag_input.available_metrics.push("inst_per_sec".into());
                }
            }
            if rates.available.contains("l3_hit_pct") {
                diag_input.l3_hit_pct = rates.l3_hit_pct;
                diag_input.available_metrics.push("l3_hit_pct".into());
            }
            if rates.available.contains("l3_lat_cyc") {
                diag_input.l3_lat_cyc = rates.l3_lat_cyc;
                diag_input.available_metrics.push("l3_lat_cyc".into());
            }
            if rates.available.contains("l3_lat_ns") {
                diag_input.l3_lat_ns = rates.l3_lat_ns;
                diag_input.available_metrics.push("l3_lat_ns".into());
            }
            let cum_core_metrics = if current.counters.has("inst") && current.counters.inst > 0 {
                let cum_counters = core_counters_from_cumulative(&current.counters);
                let cum_l3 = rates.available.contains("l3_lat_cyc").then_some(CcxL3Row {
                    lat_cyc: rates.l3_lat_cyc,
                    lat_cyc_valid: true,
                    ..CcxL3Row::default()
                });
                Some(compute_core_metrics(
                    &cum_counters,
                    &state.config,
                    &current.enabled_packs,
                    cum_l3.as_ref(),
                    current.elapsed_sec,
                ))
            } else {
                None
            };
            let advisor_metrics =
                cum_core_metrics.or_else(|| state.cached_pmu.as_ref().map(|c| c.core_metrics));
            if let Some(metrics) = advisor_metrics {
                if metrics.retiring.valid {
                    diag_input.retiring_pct = metrics.retiring.pct;
                    diag_input.retiring_exact = metrics.retiring.exact;
                    diag_input.available_metrics.push("retiring_pct".into());
                }
                let stack = &metrics.cpi_stack;
                diag_input.modeled_cpi = stack.modeled_cpi;
                diag_input.modeled_cpi_partial = !stack.modeled_complete;
                diag_input.ooo_hidden_cpi = stack.hidden_ooo_mlp;
                diag_input.tier_cpi = TierCpiSummary::from(stack);
                if stack.modeled_complete || (stack.has_any_valid_tier() && stack.modeled_cpi > 0.0)
                {
                    diag_input.available_metrics.push("modeled_cpi".into());
                }
                if stack.modeled_complete
                    && diag_input
                        .available_metrics
                        .iter()
                        .any(|m| m == "actual_cpi")
                {
                    diag_input.available_metrics.push("ooo_hidden_cpi".into());
                }
                for (name, valid) in [
                    ("tier_cpi.dram", stack.dram.valid),
                    ("tier_cpi.l3_hit", stack.l3_hit.valid),
                    ("tier_cpi.l2_dc", stack.l2_dc.valid),
                    ("tier_cpi.l2_ic", stack.l2_ic.valid),
                    ("tier_cpi.l2_ic_l3", stack.l2_ic_l3.valid),
                    ("tier_cpi.branch", stack.branch.valid),
                    ("tier_cpi.l2_dtlb", stack.l2_dtlb.valid),
                    ("tier_cpi.l2_itlb", stack.l2_itlb.valid),
                ] {
                    if valid {
                        diag_input.available_metrics.push(name.into());
                    }
                }
            }
            if let Some(cached) = &state.cached_pmu {
                if !cached.cpu_topology.is_empty() {
                    diag_input.cpu_topology.clone_from(&cached.cpu_topology);
                    diag_input.available_metrics.push("cpu_topology".into());
                }
                diag_input.ccx_latency.clone_from(&cached.ccx_latency);
            }
        }
        snap.cumulative_rates = Some(rates);
        if let Some(base) = &state.baseline {
            if base.is_measured() && snap.baseline_pin_ready {
                let diff = compare_baselines(base, current);
                diag_input.baseline_diff = Some(diff.clone());
                snap.baseline_diff = Some(diff);
            }
        }
    }

    if !state.win32_cpu_interrupts.is_empty() {
        let mut peak_hot_dpc_irq = 0.0_f64;
        for cpu in &mut diag_input.cpu_topology {
            if let Some(acc) = state
                .win32_cpu_interrupts
                .get(&cpu.logical_cpu)
                .filter(|a| a.count > 0)
            {
                let dpc = (acc.dpc_sum / acc.count as f64).clamp(0.0, 100.0);
                let irq = (acc.irq_sum / acc.count as f64).clamp(0.0, 100.0);
                cpu.dpc_pct = Some(dpc);
                cpu.irq_pct = Some(irq);
                if cpu.c0_pct >= 60.0 {
                    peak_hot_dpc_irq = peak_hot_dpc_irq.max((dpc + irq).min(100.0));
                }
            }
        }
        snap.win32_etw.max_hot_core_dpc_irq_pct = peak_hot_dpc_irq;
    }

    diag_input.available_metrics.sort();
    diag_input.available_metrics.dedup();
    let measured_sec = if state.no_pmu {
        state
            .elapsed_sec
            .min(state.sample_count as f64 * state.interval_ms as f64 / 1000.0)
    } else {
        snap.pmu_elapsed_sec
    };
    snap.advisor = DiagnosticEngine::evaluate_with_duration(&diag_input, measured_sec, 500);
    state.diagnostic_scratch = diag_input;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::backend::TestBackend;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    use zen2top_platform::{
        core::{
            diagnostics::{ActionScope, Finding, Severity},
            packs::PresetId,
        },
        pmu::contention::PmcContentionReport,
    };

    fn make_test_app() -> App {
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

    #[test]
    fn spec_display_holds_only_a_recent_valid_observation_without_filling_history() {
        let mut app = App::new(AppInit {
            config: Zen2Config::default(),
            enabled_packs: PresetId::KitchenSink.packs().to_vec(),
            no_pmu: false,
            interval_ms: 500,
            target: TargetState::SystemWide,
            logical_cpus: Some(12),
            active_baseline: None,
        });
        let mut snap = LiveSnapshot::default();
        snap.core_counters.present = [CounterId::DecUops, CounterId::OcUops, CounterId::RetUops]
            .into_iter()
            .collect();
        snap.core_counters.dec_uops = 25.0;
        snap.core_counters.oc_uops = 75.0;
        snap.core_counters.ret_uops = 90.0;
        snap.core_metrics.pipeline_stalls.speculation_ops_pct = Some(10.0);
        app.apply_worker_event(WorkerEvent::Snapshot(Box::new(snap.clone())));
        assert_eq!(app.speculation_display(), Some((10.0, false)));
        snap.pmu_held = true;
        app.apply_worker_event(WorkerEvent::Snapshot(Box::new(snap.clone())));
        assert_eq!(app.speculation_display(), Some((10.0, true)));
        snap.pmu_held = false;
        snap.core_counters.ret_uops = 101.0;
        snap.core_metrics.pipeline_stalls.speculation_ops_pct = None;
        for _ in 0..2 {
            app.apply_worker_event(WorkerEvent::Snapshot(Box::new(snap.clone())));
            assert_eq!(app.speculation_display(), Some((10.0, true)));
        }
        assert_eq!(
            app.history
                .overview("Speculation ops proxy")
                .unwrap()
                .latest(),
            None
        );
        snap.pmu_held = true;
        app.apply_worker_event(WorkerEvent::Snapshot(Box::new(snap.clone())));
        assert_eq!(app.speculation_display(), Some((10.0, true)));
        snap.pmu_held = false;
        app.apply_worker_event(WorkerEvent::Snapshot(Box::new(snap.clone())));
        assert_eq!(app.speculation_display(), None);
        let _ = app.apply_core_scope(CoreScopeFilter::LogicalCpu(0));
        app.apply_worker_event(WorkerEvent::Snapshot(Box::new(snap)));
        assert_eq!(app.speculation_display(), None);
    }

    #[test]
    fn slot_display_holds_entire_budget_not_a_stale_flush_on_new_retiring() {
        let mut app = App::new(AppInit {
            config: Zen2Config::default(),
            enabled_packs: PresetId::KitchenSink.packs().to_vec(),
            no_pmu: false,
            interval_ms: 500,
            target: TargetState::SystemWide,
            logical_cpus: Some(12),
            active_baseline: None,
        });
        let mut snap = LiveSnapshot::default();
        snap.core_counters.present = [CounterId::DecUops, CounterId::OcUops, CounterId::RetUops]
            .into_iter()
            .collect();
        snap.core_counters.dec_uops = 25.0;
        snap.core_counters.oc_uops = 75.0;
        snap.core_counters.ret_uops = 90.0;
        snap.core_metrics.retiring = zen2top_platform::core::metrics::Retiring {
            pct: 15.0,
            exact: true,
            valid: true,
        };
        snap.core_metrics.pipeline_stalls.flush_slots_pct = Some(5.0 / 3.0);
        snap.core_metrics.pipeline_stalls.undispatched_slots_pct = Some(250.0 / 3.0);
        app.apply_worker_event(WorkerEvent::Snapshot(Box::new(snap.clone())));
        assert_eq!(
            app.slot_budget_display(),
            Some((15.0, 5.0 / 3.0, 250.0 / 3.0, false))
        );
        snap.core_metrics.retiring.pct = 20.0;
        snap.core_counters.ret_uops = 120.0;
        snap.core_metrics.pipeline_stalls.flush_slots_pct = None;
        snap.core_metrics.pipeline_stalls.undispatched_slots_pct = None;
        for _ in 0..2 {
            app.apply_worker_event(WorkerEvent::Snapshot(Box::new(snap.clone())));
            assert_eq!(
                app.slot_budget_display(),
                Some((15.0, 5.0 / 3.0, 250.0 / 3.0, true))
            );
        }
        assert_eq!(
            app.snapshot.core_metrics.pipeline_stalls.flush_slots_pct,
            None
        );
        app.apply_worker_event(WorkerEvent::Snapshot(Box::new(snap)));
        assert_eq!(app.slot_budget_display(), None);
    }

    fn render_lines(app: &App, width: u16, height: u16) -> Vec<String> {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("test backend terminal");
        terminal
            .draw(|frame| draw_ui(frame, app))
            .expect("draw should succeed");
        let buf = terminal.backend().buffer();
        (0..height)
            .map(|y| (0..width).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect()
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn snapshot_recycling_returns_old_contents_and_rejected_snapshots() {
        let mut app = make_test_app();
        let (tx, rx) = mpsc::sync_channel(1);
        app.snapshot_recycle = Some(tx);
        app.retain_history = false;
        app.snapshot.sample_count = 11;
        let incoming = Box::new(LiveSnapshot {
            sample_count: 12,
            ..Default::default()
        });
        let address = (&*incoming) as *const LiveSnapshot;
        app.apply_worker_event(WorkerEvent::Snapshot(incoming));
        let returned = rx.try_recv().unwrap();
        assert_eq!((&*returned) as *const LiveSnapshot, address);
        assert_eq!(returned.sample_count, 11);
        assert_eq!(app.snapshot.sample_count, 12);
        let (tx, rx) = mpsc::sync_channel(1);
        tx.try_send(WorkerEvent::SamplingChanged).unwrap();
        let returned = publish_snapshot(&tx, returned).expect("queue full returns ownership");
        assert_eq!((&*returned) as *const LiveSnapshot, address);
        assert!(matches!(
            rx.try_recv().unwrap(),
            WorkerEvent::SamplingChanged
        ));
        assert!(publish_snapshot(&tx, returned).is_none());
        assert!(matches!(rx.try_recv().unwrap(), WorkerEvent::Snapshot(_)));
    }

    #[test]
    fn chrome_matches_prototype_2_top_1_bottom_and_ag06_limits() {
        assert!(
            chrome::PRIMARY_BOTTOM_ITEMS.len() <= 7,
            "AG-06 mandates <= 7 primary bottom chrome items"
        );

        let mut app = make_test_app();
        app.snapshot.eff_ghz = Some(4.22);
        app.snapshot.sample_count = 42;
        app.snapshot.advisor.ready = true;
        app.snapshot.advisor.findings.push(Finding {
            severity: Severity::Hi,
            scope: ActionScope::OsTui,
            title: "iTLB page walks elevated".to_string(),
            key_metric: "1.40 MPKI".to_string(),
            jump_tab: 4,
            ..Finding::default()
        });

        let lines = render_lines(&app, 180, 24);
        assert_eq!(lines.len(), 24);

        // Top chrome line 1: brand, target, pack plan, GHz, baseline, LIVE state
        assert!(lines[0].contains("zen2top"));
        assert!(lines[0].contains("SYSTEM-WIDE"));
        let groups = app.pack_plan.as_ref().unwrap().mux_groups;
        let duty = (100.0 / f64::from(groups)).round() as u32;
        assert!(lines[0].contains(&format!("RTSS Overlay {groups}-Mux ({duty}%)")));
        assert!(lines[0].contains("4.22 GHz"));
        assert!(lines[0].contains("Base: none"));
        assert!(lines[0].contains("LIVE"));

        // Top chrome line 2: eight tabs in numeric order and telemetry status.
        assert!(lines[1].contains("[1] Overview"));
        assert!(lines[1].contains("3 Cache"));
        assert!(lines[1].contains("6 Advisor(1)"));
        assert!(lines[1].contains("8 Profiler"));
        assert!(lines[1].contains("2 uPipe & 6Q"));
        assert!(!lines[1].contains("Old vs New"));
        assert!(lines[1].contains("All 12T"));
        assert!(lines[1].contains("req 1000ms (1Hz)"));
        assert!(lines[1].contains("sm 1x"));
        assert!(lines[1].contains("#42"));

        // Bottom chrome (last line): <= 7 primary items + context hint
        let bottom = &lines[23];
        for (k, label) in chrome::primary_bottom_items(app.active_tab) {
            assert!(
                bottom.contains(&format!("{k} {label}")),
                "missing bottom item '{k} {label}' in '{bottom}'"
            );
        }
        assert!(bottom.contains("Space Pause"));
    }

    #[test]
    fn key_navigation_covers_all_8_tabs_modals_pause_detach_ccx_and_quit() {
        let mut app = make_test_app();
        assert_eq!(app.active_tab, Tab::Overview);
        assert!(!app.ccx_open, "AG-06: CCX strip must default OFF");

        // Numeric and sequential navigation match the displayed order.
        for (index, tab) in Tab::ALL.into_iter().enumerate() {
            app.handle_key(key(KeyCode::Char(char::from(b'1' + index as u8))));
            assert_eq!(app.active_tab, tab);
            assert_eq!(tab.number(), index as u8 + 1);
            if app.open_modal.is_some() {
                app.handle_key(key(KeyCode::Esc));
            }
        }
        app.handle_key(key(KeyCode::Char('1')));
        app.handle_key(key(KeyCode::Tab));
        assert_eq!(app.active_tab, Tab::UPipe);
        app.handle_key(key(KeyCode::Tab));
        assert_eq!(app.active_tab, Tab::Cache);
        app.handle_key(key(KeyCode::BackTab));
        assert_eq!(app.active_tab, Tab::UPipe);
        app.handle_key(key(KeyCode::Char('1')));
        app.handle_key(key(KeyCode::Char('v')));
        assert_eq!(app.active_tab, Tab::UPipe);
        app.handle_key(key(KeyCode::Char('v')));
        assert_eq!(app.active_tab, Tab::Overview);
        app.handle_key(key(KeyCode::Char('2')));
        assert_eq!(app.active_tab, Tab::UPipe);
        app.handle_key(key(KeyCode::Esc));
        assert_eq!(app.active_tab, Tab::Overview);
        app.handle_key(key(KeyCode::Char('9')));
        assert_eq!(app.active_tab, Tab::Overview);
        app.handle_key(key(KeyCode::Char('6')));
        assert_eq!(app.active_tab, Tab::Advisor);
        app.handle_key(key(KeyCode::Tab));
        assert_eq!(app.active_tab, Tab::Threads);
        assert_eq!(app.open_modal, Some(ModalKind::ProcessPicker));
        app.handle_key(key(KeyCode::Esc));
        app.handle_key(key(KeyCode::Tab));
        assert_eq!(app.active_tab, Tab::Profiler);
        assert_eq!(app.open_modal, Some(ModalKind::ProcessPicker));
        app.handle_key(key(KeyCode::Esc));
        app.handle_key(key(KeyCode::Tab));
        assert_eq!(app.active_tab, Tab::Overview);
        app.handle_key(key(KeyCode::BackTab));
        assert_eq!(app.active_tab, Tab::Profiler);
        assert_eq!(app.open_modal, Some(ModalKind::ProcessPicker));
        app.handle_key(key(KeyCode::Esc));

        // Toggle CCX strip
        app.handle_key(key(KeyCode::Char('c')));
        assert!(app.ccx_open);
        app.handle_key(key(KeyCode::Char('c')));
        assert!(!app.ccx_open);

        // Pause toggle dispatches SetPaused
        let cmds = app.handle_key(key(KeyCode::Char(' ')));
        assert!(app.paused);
        assert_eq!(cmds, vec![WorkerCommand::SetPaused(true)]);

        // Modals p / m / b / ? and Esc dismissal
        for (ch, expected) in [
            ('p', app::ModalKind::ProcessPicker),
            ('m', app::ModalKind::PackPicker),
            ('b', app::ModalKind::Baseline),
            ('?', app::ModalKind::Help),
        ] {
            app.handle_key(key(KeyCode::Char(ch)));
            assert_eq!(app.open_modal, Some(expected));
            app.handle_key(key(KeyCode::Esc));
            assert_eq!(app.open_modal, None);
        }

        // Detach resets to SYSTEM-WIDE
        app.target = TargetState::Attached {
            pid: 1234,
            name: "app.exe".to_string(),
        };
        let cmds = app.handle_key(key(KeyCode::Char('d')));
        assert_eq!(app.target, TargetState::SystemWide);
        assert_eq!(cmds, vec![WorkerCommand::DetachTarget]);

        // Quit sets should_quit and dispatches Shutdown
        let cmds = app.handle_key(key(KeyCode::Char('q')));
        assert!(app.should_quit);
        assert_eq!(cmds, vec![WorkerCommand::Shutdown]);
    }

    #[test]
    fn all_8_tabs_render_cleanly_without_raw_pmc_hex_prefixes() {
        let mut app = make_test_app();
        for tab in Tab::ALL {
            app.active_tab = tab;
            let lines = render_lines(&app, 120, 24);
            let joined = lines.join("\n");
            assert!(
                joined.contains(&format!("[{}] {}", tab.number(), tab.label())),
                "tab header missing for {tab:?}"
            );
            assert!(
                !joined.contains("0x43"),
                "AG-06 violation: raw PMC hex prefix leaked into main tab {tab:?}"
            );
        }

        // Verify Help tab 2 intentionally holds PMC hex codes instead.
        app.open_modal = Some(app::ModalKind::Help);
        app.help_tab = 2;
        let help_lines = render_lines(&app, 120, 24).join("\n");
        assert!(help_lines.contains("0x430843"));
    }

    #[test]
    fn prototype_tabs_are_visible_and_clickable_at_narrow_and_normal_widths() {
        use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};

        for width in [40, 80, 128] {
            let mut app = make_test_app();
            let area = ratatui::layout::Rect::new(0, 0, width, 24);
            for tab in Tab::ALL {
                let column = (0..width)
                    .find(|&col| chrome::tab_at_column(&app, width, usize::from(col)) == Some(tab))
                    .expect("tab must fit in viewport");
                let line = &render_lines(&app, width, 24)[1];
                assert_eq!(
                    line.chars().nth(usize::from(column)),
                    Some(if app.active_tab == tab {
                        '['
                    } else {
                        char::from(b'0' + tab.number())
                    })
                );
                app.handle_mouse(
                    MouseEvent {
                        kind: MouseEventKind::Down(MouseButton::Left),
                        column,
                        row: 1,
                        modifiers: KeyModifiers::NONE,
                    },
                    area,
                );
                assert_eq!(app.active_tab, tab);
                if app.open_modal.is_some() {
                    app.handle_key(key(KeyCode::Esc));
                }
            }
        }
    }

    /// Deterministic render fixture shared by both interfaces with a synthetic
    /// counter stream. This is a visual fixture, never a hardware sample.
    pub(super) fn populated_dashboard() -> (App, zen2top_platform::core::metrics::StallStackTracker)
    {
        use zen2top_platform::core::metrics::StallStackTracker;
        let mut app = App::new(AppInit {
            config: Zen2Config::default(),
            enabled_packs: PresetId::KitchenSink.packs().to_vec(),
            no_pmu: false,
            interval_ms: 500,
            target: TargetState::SystemWide,
            logical_cpus: Some(12),
            active_baseline: None,
        });
        app.set_cpu_family(Some(0x17));
        let mut tracker = StallStackTracker::default();
        for i in 0..140 {
            let v = f64::from((i * 13 + i / 7 * 9) % 37);
            let mut counters = CoreCounters {
                inst: 1_000_000_000.0 + v * 8_000_000.0,
                aperf: 2_000_000_000.0,
                mperf: 1_900_000_000.0,
                ret_uops: 1_876_000_000.0 + v * 4_000_000.0,
                dec_uops: 720_000_000.0,
                oc_uops: 1_280_000_000.0 + v * 4_000_000.0,
                fe_queue_empty: 778_000_000.0 + v * 6_000_000.0,
                be_stall_ae: 546_000_000.0 + v * 2_000_000.0,
                be_stall_af_all: 270_000_000.0 + v * 3_000_000.0,
                be_int_agu: 240_000_000.0,
                be_retire: 120_000_000.0,
                be_load_queue: 460_000_000.0 + v * 1_000_000.0,
                be_store_queue: 90_000_000.0,
                be_fp_sched: 80_000_000.0,
                be_int_prf: 140_000_000.0,
                dc_dem_l3: 7_000_000.0,
                dc_dem_dram: 2_000_000.0,
                dc_hwpf_l3: 2_000_000.0,
                dc_hwpf_dram: 400_000.0,
                l1_dc_access: 600_000_000.0,
                l1_dc_miss: 30_000_000.0,
                l2_dc_miss: 9_000_000.0,
                l2_dc_hit: 21_000_000.0,
                l1_ic_miss: 30_000_000.0,
                l2_ic_miss: 11_000_000.0 + v * 40_000.0,
                l2_ic_hit: 19_000_000.0,
                branches: 180_000_000.0,
                branch_miss: 3_000_000.0 + v * 20_000.0,
                l1_itlb_hit: 20_000_000.0,
                l1_itlb_miss_l2_hit: 500_000.0,
                l2_itlb_miss: 300_000.0,
                l1_dtlb_miss_l2_hit: 800_000.0,
                l2_dtlb_miss: 250_000.0,
                stlf_interlock: 180_000.0,
                misal_access: 270_000.0,
                locks_serial: 30_000.0,
                l2_pf_l3: 1_000_000.0,
                l2_pf_dram: 300_000.0,
                ..CoreCounters::default()
            };
            counters.present = [
                CounterId::Inst,
                CounterId::Aperf,
                CounterId::Mperf,
                CounterId::RetUops,
                CounterId::DecUops,
                CounterId::OcUops,
                CounterId::FeQueueEmpty,
                CounterId::BeStallAe,
                CounterId::BeStallAfAll,
                CounterId::BeIntAgu,
                CounterId::BeRetire,
                CounterId::BeLoadQueue,
                CounterId::BeStoreQueue,
                CounterId::BeFpSched,
                CounterId::BeIntPrf,
                CounterId::DcDemL3,
                CounterId::DcDemDram,
                CounterId::DcHwpfL3,
                CounterId::DcHwpfDram,
                CounterId::L1DcAccess,
                CounterId::L1DcMiss,
                CounterId::L2DcMiss,
                CounterId::L2DcHit,
                CounterId::L1IcMiss,
                CounterId::L2IcMiss,
                CounterId::L2IcHit,
                CounterId::Branches,
                CounterId::BranchMiss,
                CounterId::L1ItlbHit,
                CounterId::L1ItlbMissL2Hit,
                CounterId::L2ItlbMiss,
                CounterId::L1DtlbMissL2Hit,
                CounterId::L2DtlbMiss,
                CounterId::StlfInterlock,
                CounterId::MisalAccess,
                CounterId::LocksSerial,
                CounterId::L2PfL3,
                CounterId::L2PfDram,
            ]
            .into_iter()
            .collect();
            let metrics =
                compute_core_metrics(&counters, &app.config, &app.enabled_packs, None, 0.5);
            let dynamics = tracker.update(&metrics.cpi_stack, 0.5);
            app.apply_worker_event(WorkerEvent::Snapshot(Box::new(LiveSnapshot {
                sample_count: i as u64 + 1,
                elapsed_sec: (f64::from(i) + 1.0) * 0.5,
                core_metrics: metrics,
                core_counters: counters,
                stall_dynamics: dynamics,
                eff_ghz: Some(4.05),
                avg_c0_pct: Some(75.0),
                l3_hit_pct: Some(82.0),
                l3_lat_cyc: Some(42.0),
                l3_lat_ns: Some(10.4),
                ..LiveSnapshot::default()
            })));
        }

        (app, tracker)
    }

    #[test]
    #[ignore = "set ZEN2TOP_CAPTURE_DIR to save fixture terminal frames"]
    fn capture_prototype_terminal_frames() {
        use ratatui::style::{Color, Modifier};
        fn rgb(color: Color, fallback: Color) -> [u8; 3] {
            const PALETTE: [[u8; 3]; 16] = [
                [0, 0, 0],
                [128, 0, 0],
                [0, 128, 0],
                [128, 128, 0],
                [0, 0, 128],
                [128, 0, 128],
                [0, 128, 128],
                [192, 192, 192],
                [128, 128, 128],
                [255, 0, 0],
                [0, 255, 0],
                [255, 255, 0],
                [0, 0, 255],
                [255, 0, 255],
                [0, 255, 255],
                [255, 255, 255],
            ];
            match color {
                Color::Rgb(r, g, b) => [r, g, b],
                Color::Reset => match fallback {
                    Color::Rgb(r, g, b) => [r, g, b],
                    _ => [0, 0, 0],
                },
                Color::Black => PALETTE[0],
                Color::Red => PALETTE[1],
                Color::Green => PALETTE[2],
                Color::Yellow => PALETTE[3],
                Color::Blue => PALETTE[4],
                Color::Magenta => PALETTE[5],
                Color::Cyan => PALETTE[6],
                Color::Gray => PALETTE[7],
                Color::DarkGray => PALETTE[8],
                Color::LightRed => PALETTE[9],
                Color::LightGreen => PALETTE[10],
                Color::LightYellow => PALETTE[11],
                Color::LightBlue => PALETTE[12],
                Color::LightMagenta => PALETTE[13],
                Color::LightCyan => PALETTE[14],
                Color::White => PALETTE[15],
                Color::Indexed(i @ 0..=15) => PALETTE[usize::from(i)],
                Color::Indexed(i @ 16..=231) => {
                    let n = i - 16;
                    let level = |v| if v == 0 { 0 } else { 55 + 40 * v };
                    [level(n / 36), level((n / 6) % 6), level(n % 6)]
                }
                Color::Indexed(i) => [8 + (i - 232) * 10; 3],
            }
        }

        let out = PathBuf::from(
            std::env::var_os("ZEN2TOP_CAPTURE_DIR").expect("explicit frame output path"),
        );
        fs::create_dir_all(&out).unwrap();
        let (mut app, mut tracker) = populated_dashboard();
        let capture = |app: &mut App, suffix: &str| {
            for (width, height) in [(140, 43), (100, 30), (80, 24)] {
                for (tab, name) in [(Tab::Overview, "overview"), (Tab::UPipe, "upipe")] {
                    app.active_tab = tab;
                    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                    terminal.draw(|frame| draw_ui(frame, app)).unwrap();
                    let buf = terminal.backend().buffer();
                    let mut cells = Vec::with_capacity(usize::from(width) * usize::from(height));
                    let mut lines = Vec::new();
                    for y in 0..height {
                        let mut line = String::new();
                        for x in 0..width {
                            let cell = &buf[(x, y)];
                            line.push_str(cell.symbol());
                            let mut fg = rgb(cell.fg, chrome::Theme::FG);
                            let mut bg = rgb(cell.bg, chrome::Theme::BG);
                            if cell.modifier.contains(Modifier::REVERSED) {
                                std::mem::swap(&mut fg, &mut bg);
                            }
                            cells.push(serde_json::json!({
                                "x": x, "y": y, "symbol": cell.symbol(),
                                "fg": fg, "bg": bg,
                                "bold": cell.modifier.contains(Modifier::BOLD),
                            }));
                        }
                        lines.push(line);
                    }
                    let stem = format!("{name}{suffix}-{width}x{height}");
                    fs::write(out.join(format!("{stem}.txt")), lines.join("\n")).unwrap();
                    fs::write(
                        out.join(format!("{stem}.json")),
                        serde_json::to_vec(&serde_json::json!({
                            "width": width, "height": height, "cells": cells,
                        }))
                        .unwrap(),
                    )
                    .unwrap();
                }
            }
        };
        capture(&mut app, "");

        // An OS-only refresh holds the last real measurement and must not
        // insert another sample into the pipeline graph.
        let mut held = app.snapshot.clone();
        held.pmu_held = true;
        app.apply_worker_event(WorkerEvent::Snapshot(Box::new(held)));
        capture(&mut app, "-held");

        // A fresh measurement with missing events has a genuine history gap.
        // Keep the remaining observations intact to exercise partial coverage.
        let mut missing = app.snapshot.clone();
        missing.pmu_held = false;
        missing.sample_count += 1;
        missing.elapsed_sec += 0.5;
        for event in [
            CounterId::FeQueueEmpty,
            CounterId::BeStallAfAll,
            CounterId::OcUops,
            CounterId::BeLoadQueue,
        ] {
            missing.core_counters.present.remove_counter(event);
        }
        missing.core_metrics = compute_core_metrics(
            &missing.core_counters,
            &app.config,
            &app.enabled_packs,
            None,
            0.5,
        );
        missing.stall_dynamics = tracker.update(&missing.core_metrics.cpi_stack, 0.5);
        app.apply_worker_event(WorkerEvent::Snapshot(Box::new(missing)));
        capture(&mut app, "-missing");
    }

    #[test]
    fn ccx_strip_renders_only_when_toggled_on() {
        let mut app = make_test_app();
        let off = render_lines(&app, 120, 24).join("\n");
        assert!(!off.contains("CCX / SMT Strip"));

        app.handle_key(key(KeyCode::Char('c')));
        let on = render_lines(&app, 120, 24).join("\n");
        assert!(on.contains("CCX / SMT Strip"));
    }

    #[test]
    fn pmc_contention_banner_and_default_no_modal_render_cleanly() {
        let mut app = make_test_app();
        app.apply_worker_event(WorkerEvent::Contention {
            generation: 1,
            report: PmcContentionReport {
                detected: true,
                occupants: Vec::new(),
                summary: "SHS-2026 ETW session holds PMCs".to_string(),
                remediation: "logman stop SHS-2026 -ets".to_string(),
            },
        });

        let lines = render_lines(&app, 120, 24);
        assert!(lines[0].contains("PMC LOCKED"));
        assert!(lines[2].contains("[LOCKED]"));
        assert!(app
            .eviction_prompt
            .as_ref()
            .is_some_and(|p| p.is_default_no()));

        app.handle_key(key(KeyCode::Char('u')));
        assert_eq!(app.open_modal, Some(app::ModalKind::PmcContention));
        let modal_buf = render_lines(&app, 120, 24).join("\n");
        assert!(modal_buf.contains("Default: Cancel"));
        app.handle_key(key(KeyCode::Char('n')));
        assert_eq!(app.open_modal, None);
    }

    #[test]
    fn terminal_raii_guard_restores_on_normal_drop_and_panic_unwind() {
        let restored_normal = Arc::new(AtomicBool::new(false));
        {
            let flag = Arc::clone(&restored_normal);
            let _guard = RestoreOnDrop::new(move || flag.store(true, Ordering::SeqCst));
        }
        assert!(restored_normal.load(Ordering::SeqCst));

        let restored_panic = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&restored_panic);
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _guard = RestoreOnDrop::new(move || flag.store(true, Ordering::SeqCst));
            panic!("simulated TUI panic");
        }));
        assert!(outcome.is_err());
        assert!(
            restored_panic.load(Ordering::SeqCst),
            "RAII guard must restore terminal state during panic unwind"
        );
    }

    #[test]
    fn non_blocking_snapshot_ingestion_updates_app_and_history() {
        let mut app = make_test_app();
        let (tx, rx) = mpsc::sync_channel::<WorkerEvent>(4);

        let mut snap = LiveSnapshot {
            sample_count: 1,
            elapsed_sec: 1.0,
            eff_ghz: Some(4.15),
            ..LiveSnapshot::default()
        };
        snap.core_metrics.throughput.ipc = 1.42;
        snap.core_metrics.throughput.ipc_valid = true;

        tx.try_send(WorkerEvent::Snapshot(Box::new(snap)))
            .expect("send snapshot");
        while let Ok(ev) = rx.try_recv() {
            app.apply_worker_event(ev);
        }

        assert_eq!(app.snapshot.sample_count, 1);
        assert_eq!(app.snapshot.eff_ghz, Some(4.15));
        assert_eq!(app.history.ipc.latest(), Some(1.42));
    }

    #[cfg(windows)]
    #[test]
    fn headless_rtss_stream_publishes_and_clears_on_scope_change() {
        let mut app = make_test_app();
        let (tx, rx) = mpsc::sync_channel::<WorkerEvent>(4);
        let mut snap = LiveSnapshot {
            sample_count: 1,
            ..LiveSnapshot::default()
        };
        snap.core_metrics.throughput.ipc = 1.42;
        snap.core_metrics.throughput.ipc_valid = true;
        tx.send(WorkerEvent::Snapshot(Box::new(snap))).unwrap();
        tx.send(WorkerEvent::TargetChanged {
            target: TargetState::SystemWide,
            affinity_mask: None,
            ifeo_target: None,
        })
        .unwrap();
        let count = std::cell::Cell::new(0);
        run_rtss_stream(
            &mut app,
            &rx,
            Some(Duration::from_secs(1)),
            || count.get() == 2,
            |values| {
                if count.get() == 0 {
                    assert!(values
                        .iter()
                        .any(|&(name, value)| name == "PMU_IPC" && value == Some(1.42)));
                } else {
                    assert!(values.is_empty());
                }
                count.set(count.get() + 1);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(count.get(), 2);
    }

    #[cfg(windows)]
    #[test]
    fn headless_rtss_stream_stops_on_deadline_or_interrupt_and_reports_disconnect() {
        let mut app = make_test_app();
        let (tx, rx) = mpsc::sync_channel::<WorkerEvent>(1);
        let start = Instant::now();
        run_rtss_stream(
            &mut app,
            &rx,
            Some(Duration::from_millis(20)),
            || false,
            |_| panic!("no samples"),
        )
        .unwrap();
        assert!(start.elapsed() >= Duration::from_millis(20));
        run_rtss_stream(&mut app, &rx, None, || true, |_| panic!("already stopped")).unwrap();
        drop(tx);
        assert!(run_rtss_stream(&mut app, &rx, None, || false, |_| Ok(())).is_err());
    }

    #[test]
    fn overview_histories_follow_fresh_samples_not_current_stall_rank() {
        use zen2top_platform::core::metrics::TierStall;

        let mut app = make_test_app();
        let mut snap = LiveSnapshot::default();
        let tier = |mpki, cpi| TierStall {
            mpki,
            cpi,
            valid: true,
            latency_cyc: 100.0,
        };
        snap.core_metrics.cpi_stack.dram = tier(10.0, 1.0);
        snap.core_metrics.cpi_stack.l3_hit = tier(2.0, 0.2);
        app.apply_worker_event(WorkerEvent::Snapshot(Box::new(snap.clone())));
        snap.core_metrics.cpi_stack.dram = tier(1.0, 0.1);
        snap.core_metrics.cpi_stack.l3_hit = tier(20.0, 2.0);
        app.apply_worker_event(WorkerEvent::Snapshot(Box::new(snap.clone())));
        snap.pmu_held = true;
        app.apply_worker_event(WorkerEvent::Snapshot(Box::new(snap)));

        assert_eq!(
            app.history.overview("DRAM Demand").unwrap().to_vec(),
            vec![Some(10.0), Some(1.0)]
        );
        assert_eq!(
            app.history
                .overview("Data: LLC/peer cache")
                .unwrap()
                .to_vec(),
            vec![Some(2.0), Some(20.0)]
        );
        let _ = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.overview_detail, Some("Data: LLC/peer cache"));
        let _ = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(app.overview_detail, None);
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
        assert!(app.history.overview("DRAM Demand").is_none());
    }

    #[test]
    fn mux_diff_paused_attached_and_narrow_terminal_render_cleanly() {
        let mut app = make_test_app();
        app.paused = true;
        app.target = TargetState::Attached {
            pid: 4242,
            name: "workload.exe".to_string(),
        };
        app.affinity_mask = Some(0x003F);
        app.active_baseline = Some(BaselineSnapshot {
            name: "4K-Default".to_string(),
            mux_groups: 2,
            ..BaselineSnapshot::default()
        });

        let wide = render_lines(&app, 140, 24);
        assert!(wide[0].contains("workload.exe (4242)"));
        let groups = app.pack_plan.as_ref().unwrap().mux_groups;
        assert!(wide[0].contains(&format!("[MUX DIFF ({groups}-Mux vs 2-Mux)]")));
        assert!(wide[0].contains("PAUSED"));
        assert!(wide[1].contains("Affinity 6T"));

        // Narrow 80x24 viewport must render without wrapping top/bottom chrome or panicking.
        let narrow = render_lines(&app, 80, 24);
        assert_eq!(narrow.len(), 24);
        assert!(narrow[0].contains("zen2top"));
        assert!(narrow[1].contains("[1] Overview"));
        assert!(narrow[23].contains("q Quit"));
    }

    #[test]
    fn telemetry_worker_handles_refresh_and_shuts_down_cleanly() {
        let (event_tx, event_rx) = mpsc::sync_channel::<WorkerEvent>(8);
        let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerCommand>();
        let handle = spawn_telemetry_worker(
            WorkerConfig {
                config: Zen2Config::default(),
                topology: DiscoveredTopology::default(),
                enabled_packs: PresetId::Balanced.packs().to_vec(),
                no_pmu: true,
                headless_rtss: false,
                interval_ms: 1000,
                smooth_samples: 1,
                baseline: None,
            },
            cmd_rx,
            event_tx,
            mpsc::sync_channel(1).1,
        );

        cmd_tx
            .send(WorkerCommand::RefreshProcesses)
            .expect("send refresh");
        let received = event_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("worker should reply with process snapshot");
        assert!(matches!(received, WorkerEvent::Processes(_)));

        cmd_tx.send(WorkerCommand::Shutdown).expect("send shutdown");
        handle.join().expect("worker should exit cleanly");
    }

    fn make_test_worker() -> WorkerState {
        WorkerState::new(WorkerConfig {
            config: Zen2Config::default(),
            topology: DiscoveredTopology::default(),
            enabled_packs: PresetId::Balanced.packs().to_vec(),
            no_pmu: true,
            headless_rtss: false,
            interval_ms: 1000,
            smooth_samples: 1,
            baseline: None,
        })
    }

    #[test]
    fn sampling_picker_selects_every_supported_interval_and_resets_observations() {
        let mut app = make_test_app();
        app.no_pmu = true;
        app.pack_plan = None;
        app.interval_ms = 1000;
        app.handle_key(key(KeyCode::Char('b')));
        assert_eq!(app.open_modal, Some(ModalKind::Baseline));
        let (tx, _rx) = mpsc::sync_channel(8);
        let mut worker = make_test_worker();

        for (index, &interval) in SAMPLING_INTERVALS_MS.iter().enumerate() {
            app.snapshot.sample_count = 42;
            worker.sample_count = 42;
            assert!(app.handle_key(key(KeyCode::Char('i'))).is_empty());
            assert_eq!(app.open_modal, Some(ModalKind::IntervalPicker));
            assert!(app.handle_key(key(KeyCode::Home)).is_empty());
            for _ in 0..index {
                assert!(app.handle_key(key(KeyCode::Down)).is_empty());
            }
            assert_eq!(app.snapshot.sample_count, 42);
            let cmds = app.handle_key(key(KeyCode::Enter));
            assert_eq!(cmds, vec![WorkerCommand::SetInterval(interval)]);
            assert_eq!(app.open_modal, Some(ModalKind::Baseline));
            assert_eq!(app.interval_ms, interval);
            assert_eq!(app.snapshot.sample_count, 0);
            assert!(handle_worker_command(
                WorkerCommand::SetInterval(interval),
                &mut worker,
                &tx,
            ));
            assert_eq!(worker.interval_ms, interval);
            assert_eq!(worker.sample_count, 0);
            app.apply_worker_event(WorkerEvent::SamplingChanged);
        }
        assert!(app.handle_key(key(KeyCode::Char('i'))).is_empty());
        assert!(app.handle_key(key(KeyCode::End)).is_empty());
        let last = render_lines(&app, 80, 12).join("\n");
        assert!(last.contains("> [x] 1000ms (1Hz)"));
        assert!(app.handle_key(key(KeyCode::Home)).is_empty());
        let first = render_lines(&app, 80, 12).join("\n");
        assert!(first.contains("> [ ] 125ms (8Hz)"));
        assert!(app.handle_key(key(KeyCode::Up)).is_empty());
        assert_eq!(app.interval_selection, 0);
        assert!(app.handle_key(key(KeyCode::Esc)).is_empty());
        assert_eq!(app.open_modal, Some(ModalKind::Baseline));
        assert_eq!(app.interval_ms, 1000);
        assert!(app.handle_key(key(KeyCode::Esc)).is_empty());
        assert!(app.handle_key(key(KeyCode::Char('i'))).is_empty());
        assert_eq!(app.open_modal, Some(ModalKind::IntervalPicker));
        assert!(app.handle_key(key(KeyCode::Esc)).is_empty());
        assert_eq!(app.open_modal, None);
        let click = crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: (0..180)
                .find(|&col| chrome::interval_at_column(&app, 180, usize::from(col)))
                .expect("sampling interval visible"),
            row: 1,
            modifiers: KeyModifiers::NONE,
        };
        assert!(app
            .handle_mouse(click, ratatui::layout::Rect::new(0, 0, 180, 24))
            .is_empty());
        assert_eq!(app.open_modal, Some(ModalKind::IntervalPicker));
        assert!(app.handle_key(key(KeyCode::Home)).is_empty());
        assert_eq!(
            app.handle_key(key(KeyCode::Enter)),
            vec![WorkerCommand::SetInterval(125)]
        );
        assert_eq!(app.open_modal, None);
        assert_eq!(app::interval_label(300), "300ms (3.33Hz)");
    }

    #[test]
    fn preset_selection_uses_one_atomic_command_and_filters_intervals() {
        use zen2top_platform::pmu::{
            recommended_sampling_interval_ms, sampling_interval_available,
        };
        let mut app = make_test_app();
        app.set_cpu_family(Some(zen2top_platform::core::packs::AMD_FAMILY_ZEN2));
        for (index, preset) in PresetId::ALL.iter().enumerate() {
            app.interval_ms = 1000;
            app.open_modal = Some(ModalKind::PackPicker);
            let cmd = app.handle_key(key(KeyCode::Char(char::from(b'1' + index as u8))));
            let groups = app.pack_plan.as_ref().unwrap().mux_groups;
            let ms = recommended_sampling_interval_ms(groups);
            assert_eq!(app.enabled_packs, preset.packs());
            assert_eq!(app.interval_ms, ms);
            assert_eq!(
                cmd,
                [WorkerCommand::ApplyPacks {
                    packs: preset.packs().to_vec(),
                    no_pmu: false,
                    interval_ms: ms
                }]
            );
            let (tx, _rx) = mpsc::sync_channel(8);
            let mut worker = make_test_worker();
            worker.topology.cpu_family = app.cpu_family;
            // Avoid starting a real PMU collector in a unit test.
            assert!(handle_worker_command(
                WorkerCommand::ApplyPacks {
                    packs: preset.packs().to_vec(),
                    no_pmu: true,
                    interval_ms: ms
                },
                &mut worker,
                &tx
            ));
            assert_eq!(worker.interval_ms, ms);
            assert!(app
                .interval_choices()
                .iter()
                .all(|&value| sampling_interval_available(value, groups)));
            assert!(app.interval_choices().contains(&ms));
            if groups == 4 {
                assert!(!app.interval_choices().contains(&250));
            }
        }
        app.open_modal = None;
        let cmd = app.fast_cycle_preset();
        assert!(
            matches!(cmd, WorkerCommand::ApplyPacks { interval_ms, .. } if interval_ms == app.recommended_interval_ms())
        );
    }

    fn baseline_fixture_worker(interval: u64) -> WorkerState {
        let mut state = make_test_worker();
        state.no_pmu = false;
        state.interval_ms = interval * 1000;
        state.topology.ccx_topology = Some(
            zen2top_platform::core::csv_parser::CcxTopology::from_cpu_ccx_pairs(&[
                (0, 0),
                (1, 0),
                (2, 1),
            ]),
        );
        state.baseline_not_before_ms = 0;
        state.target_name = Some("fixture.exe".into());
        state.baseline_ifeo_summary = "UseLargePages=enabled; DLLs: fixture.dll=disabled".into();
        state
    }

    fn baseline_fixture_sample(timestamp_ms: u64, interval_sec: u64, optional: bool) -> PmuSample {
        let core = if optional {
            "cpu,inst,aperf,mperf,cycles,ret_uops,dc_dem_l3,dc_dem_dram,dc_hwpf_l3,dc_hwpf_dram,l1_dc_miss,l2_dc_miss,l1_ic_miss,l2_ic_miss,l2_pf_l3,l2_pf_dram,branches,branch_miss,l1_itlb_hit,l1_itlb_miss_l2_hit,l2_itlb_miss,l1_dtlb_miss_l2_hit,l2_dtlb_miss,dc_cross_ccx,locks_serial,dec_uops,oc_uops,stlf_interlock,misal_access\n0,100,200,300,200,40,1,1,1,1,1,1,1,1,1,1,10,1,1,1,1,1,1,1,1,1,1,1,1\n1,200,400,600,400,80,2,2,2,2,2,2,2,2,2,2,20,2,2,2,2,2,2,2,2,2,2,2,2"
        } else {
            "cpu,inst,aperf,mperf,branches\n0,100,200,300,10\n1,200,400,600,20"
        };
        PmuSample::new(
            timestamp_ms,
            Some(core.into()),
            optional.then(|| {
                "ccx,l3_access,l3_miss,l3_lat,l3_mtype\n0,100,10,200,20\n1,900,90,900,90".into()
            }),
            interval_sec,
            None,
        )
    }

    #[test]
    fn fast_advisor_uses_measured_duration_not_tick_count() {
        let mut state = make_test_worker();
        state.no_pmu = true;
        state.interval_ms = 10;
        let win32 = zen2top_platform::live::LiveWin32Result {
            avg_c0_override_pct: Some(75.0),
            ..Default::default()
        };
        state.sample_count = 100;
        state.elapsed_sec = 1.0;
        let short = build_live_snapshot(&mut state, win32.clone(), None, false);
        assert_eq!(short.sample_count, 100);
        assert!(!short.advisor.evidence_gate_passed);
        assert!(short.advisor.evidence_gate_reason.contains("1.000/5.000 s"));
        state.sample_count = 500;
        state.elapsed_sec = 5.0;
        let ready = build_live_snapshot(&mut state, win32, None, false);
        assert_eq!(ready.sample_count, 500);
        assert!(ready.advisor.evidence_gate_passed);

        let mut state = baseline_fixture_worker(1);
        state.interval_ms = 10;
        state.sample_count = 1000;
        state.elapsed_sec = 10.0;
        for i in 1..=100 {
            let mut sample = baseline_fixture_sample(i * 10, 1, true);
            sample.interval_ms = Some(10);
            state.observe_baseline_sample(&sample, Some(3));
        }
        let short = build_live_snapshot(
            &mut state,
            zen2top_platform::live::LiveWin32Result {
                affinity_mask: Some(3),
                ..Default::default()
            },
            None,
            false,
        );
        assert_eq!(short.pmu_sample_count, 100);
        assert_eq!(short.pmu_elapsed_sec, 1.0);
        assert!(!short.advisor.evidence_gate_passed);
        assert!(short.advisor.evidence_gate_reason.contains("1.000/5.000 s"));
    }

    #[test]
    fn subsecond_samples_use_actual_duration_and_do_not_repeat_held_observations() {
        let mut state = baseline_fixture_worker(1);
        state.interval_ms = 10;
        let mut sample = baseline_fixture_sample(10, 1, true);
        sample.interval_ms = Some(10);
        state.observe_baseline_sample(&sample, Some(3));
        let baseline = state.baseline_window.snapshot.as_ref().unwrap();
        assert_eq!(baseline.elapsed_sec, 0.01);
        assert_eq!(baseline.counters.inst, 300);
        let win32 = zen2top_platform::live::LiveWin32Result {
            affinity_mask: Some(3),
            ..Default::default()
        };
        let snap = build_live_snapshot(&mut state, win32.clone(), Some(sample), false);
        assert_eq!(snap.l3_interval_sec, 0.01);
        assert!(snap.core_metrics.throughput.inst_per_sec_valid);
        assert_eq!(snap.core_metrics.throughput.inst_per_sec, 30_000.0);
        let mut app = make_test_app();
        app.apply_worker_event(WorkerEvent::Snapshot(Box::new(snap)));
        let previous = app.history.inst_per_sec.len();
        let held = build_live_snapshot(&mut state, win32, None, true);
        app.apply_worker_event(WorkerEvent::Snapshot(Box::new(held)));
        assert_eq!(app.history.inst_per_sec.len(), previous);
        assert_eq!(app.snapshot.l3_interval_sec, 0.01);
    }

    #[test]
    fn failed_pmu_parse_marks_reused_cache_as_held() {
        let mut state = baseline_fixture_worker(1);
        let win32 = zen2top_platform::live::LiveWin32Result {
            affinity_mask: Some(3),
            ..Default::default()
        };
        let valid = baseline_fixture_sample(1000, 1, true);
        let fresh = build_live_snapshot(&mut state, win32.clone(), Some(valid), false);
        assert!(!fresh.pmu_held);
        assert!(fresh.core_metrics.throughput.ipc_valid);

        let mut malformed = baseline_fixture_sample(2000, 1, true);
        malformed = PmuSample::new(
            malformed.timestamp_ms,
            Some("invalid header".into()),
            malformed.raw_csv_l3().map(str::to_owned),
            malformed.interval_sec,
            malformed.interval_ms,
        );
        let held = build_live_snapshot(&mut state, win32.clone(), Some(malformed.clone()), false);
        assert!(held.pmu_held);
        assert_eq!(held.core_metrics, fresh.core_metrics);
        assert_eq!(held.l3_hit_pct, fresh.l3_hit_pct);
        #[cfg(windows)]
        {
            let sources: std::collections::BTreeMap<_, _> =
                rtss_metrics::values(&held).into_iter().collect();
            assert_eq!(sources["PMU_held"], Some(1.0));
        }

        let recovered = build_live_snapshot(
            &mut state,
            win32.clone(),
            Some(baseline_fixture_sample(3000, 1, true)),
            false,
        );
        assert!(!recovered.pmu_held);

        state.no_pmu = true;
        let os_only = build_live_snapshot(&mut state, win32.clone(), None, false);
        assert!(!os_only.pmu_held);
        assert!(!os_only.core_metrics.throughput.ipc_valid);

        let mut empty_state = baseline_fixture_worker(1);
        let missing = build_live_snapshot(&mut empty_state, win32, Some(malformed), false);
        assert!(!missing.pmu_held);
        assert!(!missing.core_metrics.throughput.ipc_valid);
    }

    struct BaselineTestDirectory(PathBuf);

    impl BaselineTestDirectory {
        fn new() -> Self {
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir()
                .join(format!("zen2top-baseline-{}-{nonce}", std::process::id()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for BaselineTestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn baseline_fixture_preserves_exact_cpu_scope_and_full_counter_provenance() {
        let mut state = baseline_fixture_worker(1);
        state.sample_count = 99; // OS-only ticks cannot count as PMU evidence.
        state.elapsed_sec = 99.0;
        state.observe_baseline_sample(&baseline_fixture_sample(1000, 1, true), Some(3));
        let first = state.baseline_window.snapshot.as_ref().unwrap();
        assert!(first.is_measured());
        assert_eq!(first.counters.cpu_ids, BTreeSet::from([0, 1]));
        assert_eq!(first.counters.present.len(), 32);
        assert_eq!(first.counters.inst, 300);
        assert_eq!(
            first.counters.l3_access, 100,
            "unrelated CCX must be excluded"
        );
        assert_eq!(first.counters.dc_hwpf_dram, 3);
        assert_eq!(first.counters.misal_access, 3);
        assert_eq!(first.affinity_mask, Some(3));
        assert_eq!(first.target_name.as_deref(), Some("fixture.exe"));
        assert!(first.ifeo_summary.contains("fixture.dll=disabled"));

        state.observe_baseline_sample(&baseline_fixture_sample(2000, 1, false), Some(3));
        state.observe_baseline_sample(&baseline_fixture_sample(4000, 1, true), Some(3));
        let total = state.baseline_window.snapshot.as_ref().unwrap();
        assert_eq!(total.sample_count, 3);
        assert_eq!(
            total.elapsed_sec, 3.0,
            "wall gaps and OS ticks are not measured seconds"
        );
        assert_eq!(total.counters.inst, 900);
        assert_eq!(total.counters.branches, 90);
        assert_eq!(total.counters.present.len(), 4);
        assert!(!total.counters.has("branch_miss"));
        assert!(!total.counters.has("l3_access"));
        assert_eq!(total.counters.l3_access, 0);
        assert_eq!(total.counters.misal_access, 0);
        assert!(total.is_measured());
    }

    #[test]
    fn baseline_fixture_rejects_partial_cpu_coverage_and_partial_ccx_l3() {
        let mut state = baseline_fixture_worker(1);
        state.observe_baseline_sample(&baseline_fixture_sample(1000, 1, true), Some(1));
        let partial_ccx = state.baseline_window.snapshot.as_ref().unwrap();
        assert_eq!(partial_ccx.counters.cpu_ids, BTreeSet::from([0]));
        assert!(!partial_ccx.counters.has("l3_access"));
        state.timed_baseline = Some(TimedBaseline::new(15, 1000, String::new()));
        // The requested CPU 2 is missing from this CSV.
        state.observe_baseline_sample(&baseline_fixture_sample(2000, 1, true), None);
        assert!(state.baseline_window.snapshot.is_none());
        assert!(state.timed_baseline.is_none());
        assert!(state
            .critical_events
            .iter()
            .any(|event| matches!(event, WorkerEvent::BaselineCaptureProgress(None))));
    }

    #[test]
    fn baseline_timed_capture_measures_only_post_request_intervals_and_saves_both_durations() {
        for duration in [15, 30] {
            let directory = BaselineTestDirectory::new();
            let mut state = baseline_fixture_worker(5);
            state.baseline_directory = directory.0.clone();
            state.observe_baseline_sample(&baseline_fixture_sample(5000, 5, true), Some(3));
            let mut timed = TimedBaseline::new(duration, 5000, "timed fixture note".into());
            timed.not_before_ms = 10_000;
            state.timed_baseline = Some(timed);
            state.observe_baseline_sample(&baseline_fixture_sample(10_000, 5, true), Some(3));
            assert!(state
                .timed_baseline
                .as_ref()
                .unwrap()
                .window
                .snapshot
                .is_none());
            for idx in 1..=duration / 5 {
                state.observe_baseline_sample(
                    &baseline_fixture_sample(10_000 + idx * 5000, 5, true),
                    Some(3),
                );
                if idx < duration / 5 {
                    assert!(
                        state.baseline.is_none(),
                        "must not pin before measured duration"
                    );
                    assert!(state.timed_baseline.is_some());
                }
            }
            assert!(state.timed_baseline.is_none());
            let saved = state.baseline.as_ref().unwrap();
            assert_eq!(saved.elapsed_sec, duration as f64);
            assert_eq!(saved.sample_count, duration / 5);
            assert_eq!(saved.counters.inst, duration / 5 * 300);
            assert_eq!(saved.note, "timed fixture note");
            assert_eq!(
                state
                    .baseline_window
                    .snapshot
                    .as_ref()
                    .unwrap()
                    .sample_count,
                duration / 5 + 2
            );
            let file = directory.0.join(&saved.name);
            assert_eq!(load_baseline_file(&file).unwrap(), *saved);
            assert!(saved.timestamp_utc.ends_with('Z'));
            assert!(state
                .critical_events
                .iter()
                .any(|event| matches!(event, WorkerEvent::BaselineChanged(Some(_)))));
        }
    }

    #[test]
    fn baseline_timed_capture_survives_partial_uprof_reports_and_worker_delivery() {
        // uprof.rs records [0, 2002, 3522] ms at the 2s interval: one
        // full sample and a 1520ms tail. Model repeated nominal 5s runs,
        // including a worker poll delay and an in-flight pre-request run.
        for duration in [15_u64, 30] {
            let directory = BaselineTestDirectory::new();
            let mut state = baseline_fixture_worker(2);
            state.baseline_directory = directory.0.clone();
            let mut capture = TimedBaseline::new(duration, 2000, String::new());
            capture.not_before_ms = 10_000;
            let started = capture.started;
            let not_before = capture.not_before_ms;
            state.timed_baseline = Some(capture);
            let first_arrival = 2_020;
            let cadence = 5_050;
            let sample_tail = 1_520;
            let samples = duration.div_ceil(2);
            for idx in 0..=samples {
                let wall_ms = first_arrival + idx * cadence;
                state.check_timed_baseline_timeout(started + Duration::from_millis(wall_ms));
                assert!(
                    state.timed_baseline.is_some(),
                    "expired before report {idx}"
                );
                state.observe_baseline_sample(
                    &baseline_fixture_sample(not_before + wall_ms - sample_tail, 2, true),
                    Some(3),
                );
                if idx < samples {
                    assert!(state.baseline.is_none());
                    let measured = state
                        .timed_baseline
                        .as_ref()
                        .unwrap()
                        .window
                        .snapshot
                        .as_ref();
                    assert_eq!(measured.map_or(0, |snapshot| snapshot.sample_count), idx);
                }
            }
            assert!(state.timed_baseline.is_none());
            let saved = state.baseline.as_ref().unwrap();
            assert_eq!(saved.elapsed_sec, (samples * 2) as f64);
            assert_eq!(saved.sample_count, samples);
            assert_eq!(saved.counters.inst, samples * 300);
            assert_eq!(
                load_baseline_file(&directory.0.join(&saved.name)).unwrap(),
                *saved
            );
        }
    }

    #[test]
    fn baseline_timed_capture_without_reports_expires_at_bounded_deadline() {
        let mut state = baseline_fixture_worker(2);
        let capture = TimedBaseline::new(30, 2000, String::new());
        let deadline = capture.started + capture.timeout;
        state.timed_baseline = Some(capture);
        state.check_timed_baseline_timeout(deadline - Duration::from_millis(1));
        assert!(state.timed_baseline.is_some());
        state.check_timed_baseline_timeout(deadline);
        assert!(state.timed_baseline.is_none());
        assert!(state.baseline.is_none());
        assert!(state.critical_events.iter().any(|event| matches!(
            event,
            WorkerEvent::StatusNotice(message) if message.contains("before timeout")
        )));
    }

    #[test]
    fn baseline_worker_pin_load_clear_and_pause_are_authoritative() {
        let directory = BaselineTestDirectory::new();
        let mut state = baseline_fixture_worker(1);
        state.baseline_directory = directory.0.clone();
        let (tx, _rx) = mpsc::sync_channel(4);
        assert!(handle_worker_command(
            WorkerCommand::PinBaseline {
                note: String::new()
            },
            &mut state,
            &tx
        ));
        assert!(state.baseline.is_none());
        state.observe_baseline_sample(&baseline_fixture_sample(1000, 1, true), Some(3));
        assert!(handle_worker_command(
            WorkerCommand::PinBaseline {
                note: "pin fixture".into()
            },
            &mut state,
            &tx
        ));
        let pinned = state.baseline.clone().unwrap();
        let path = directory.0.join(&pinned.name);
        assert_eq!(load_baseline_file(&path).unwrap(), pinned);
        // A second pin must never overwrite the first file.
        state.pin_baseline("second".into());
        assert_ne!(state.baseline.as_ref().unwrap().name, pinned.name);
        assert_eq!(load_baseline_file(&path).unwrap().note, "pin fixture");
        let bad = directory.0.join("bad.json");
        fs::write(&bad, "{broken").unwrap();
        let previous = state.baseline.clone();
        handle_worker_command(WorkerCommand::LoadBaseline(bad), &mut state, &tx);
        assert_eq!(state.baseline, previous);
        handle_worker_command(WorkerCommand::LoadBaseline(path.clone()), &mut state, &tx);
        assert_eq!(state.baseline.as_ref().unwrap(), &pinned);
        state.timed_baseline = Some(TimedBaseline::new(30, 1000, String::new()));
        handle_worker_command(WorkerCommand::SetPaused(true), &mut state, &tx);
        assert!(state.timed_baseline.is_none());
        assert!(state.baseline_window.snapshot.is_none());
        assert_eq!(state.baseline.as_ref().unwrap(), &pinned);
        assert!(state
            .critical_events
            .iter()
            .any(|event| matches!(event, WorkerEvent::BaselineMeasurementReset)));
        handle_worker_command(WorkerCommand::ClearBaseline, &mut state, &tx);
        assert!(state.baseline.is_none());
        assert!(path.is_file(), "clear only removes the active baseline");
    }

    #[test]
    fn baseline_change_clears_old_diff_and_timed_events_update_ui() {
        let mut state = baseline_fixture_worker(1);
        state.observe_baseline_sample(&baseline_fixture_sample(1000, 1, true), Some(3));
        let baseline = state.baseline_window.snapshot.unwrap();
        let mut app = make_test_app();
        app.active_baseline = Some(baseline.clone());
        app.snapshot.baseline_diff = Some(compare_baselines(&baseline, &baseline));
        assert!(!app
            .snapshot
            .baseline_diff
            .as_ref()
            .unwrap()
            .deltas
            .is_empty());
        app.apply_worker_event(WorkerEvent::BaselineChanged(None));
        assert!(app.active_baseline.is_none());
        assert!(app.snapshot.baseline_diff.is_none());
        app.apply_worker_event(WorkerEvent::BaselineCaptureProgress(Some(15)));
        assert_eq!(app.timed_capture_remaining_sec, Some(15));
        app.apply_worker_event(WorkerEvent::BaselineCaptureProgress(None));
        assert_eq!(app.timed_capture_remaining_sec, None);
        app.snapshot.baseline_pin_ready = true;
        app.snapshot.pmu_sample_count = 7;
        app.snapshot.pmu_elapsed_sec = 7.0;
        app.apply_worker_event(WorkerEvent::BaselineMeasurementReset);
        assert!(!app.snapshot.baseline_pin_ready);
        assert_eq!(app.snapshot.pmu_sample_count, 0);
        assert_eq!(app.snapshot.pmu_elapsed_sec, 0.0);
    }

    #[test]
    fn pmc_worker_requires_exact_generation_report_and_explicit_confirmation() {
        use zen2top_platform::pmu::contention::{classify_occupant, PmcOccupantKind};
        let mut state = make_test_worker();
        state.pmc_locked = true;
        state.no_pmu = false;
        state.pmc_generation = 5;
        let report = PmcContentionReport {
            detected: true,
            occupants: vec![classify_occupant(
                PmcOccupantKind::CompetingProcess,
                "fixture-collector.exe",
                Some(1234),
                None,
                None,
            )],
            summary: "Fixture contention".into(),
            remediation: "Retry safely".into(),
        };
        let mut prompt = EvictionPromptState::new(report.clone());
        assert!(!state.pmc_confirmation_matches(5, &prompt, Some(&report)));
        prompt.set_confirm(true);
        assert!(state.pmc_confirmation_matches(5, &prompt, Some(&report)));
        assert!(!state.pmc_confirmation_matches(4, &prompt, Some(&report)));
        assert!(!state.pmc_confirmation_matches(5, &prompt, None));
        let mut changed = report.clone();
        changed.occupants[0].pid = Some(4321);
        assert!(!state.pmc_confirmation_matches(5, &prompt, Some(&changed)));
        // Even a matching UI prompt cannot act without the original platform error.
        state.confirm_pmc_eviction(5, prompt.clone());
        assert_eq!(state.pmc_generation, 5);
        assert!(state.pmc_locked);
        state.no_pmu = true;
        assert!(!state.pmc_confirmation_matches(5, &prompt, Some(&report)));
    }

    #[test]
    fn pmc_recovery_status_is_fifo_and_first_sample_is_retained() {
        let mut state = make_test_worker();
        state.pmc_generation = 3;
        state.pmc_locked = true;
        let (tx, rx) = mpsc::sync_channel(1);
        tx.send(WorkerEvent::StatusNotice("queued earlier".into()))
            .unwrap();
        state.publish_pmc_recovery(false, "Acquisition not yet confirmed");
        assert!(state.pmc_locked);
        assert!(state.flush_critical_events(&tx));
        assert_eq!(state.critical_events.len(), 1);
        let sample = PmuSample::new(123, Some("fixture sample".into()), None, 1, None);
        state.record_pmc_recovery_sample(sample.clone(), "Sample acquired");
        assert!(!state.pmc_locked);
        assert_eq!(state.recovery_sample.as_ref(), Some(&sample));
        assert!(matches!(
            rx.try_recv().unwrap(),
            WorkerEvent::StatusNotice(_)
        ));
        assert!(state.flush_critical_events(&tx));
        assert!(matches!(
            rx.try_recv().unwrap(),
            WorkerEvent::PmcRecovery {
                generation: 3,
                acquired: false,
                ..
            }
        ));
        assert!(state.flush_critical_events(&tx));
        assert!(matches!(
            rx.try_recv().unwrap(),
            WorkerEvent::PmcRecovery {
                generation: 3,
                acquired: true,
                ..
            }
        ));
        assert_eq!(state.recovery_sample.take(), Some(sample));
        assert!(state.recovery_sample.is_none());
    }

    #[cfg(windows)]
    #[test]
    fn affinity_worker_rejects_stale_generation_and_restores_on_detach() {
        use zen2top_platform::win32::threads::{open_thread, thread_affinity};

        let (ready_tx, ready_rx) = mpsc::channel();
        let (stop_tx, stop_rx) = mpsc::channel();
        let fixture = std::thread::Builder::new()
            .name("zen2top-affinity-fixture".into())
            .spawn(move || {
                ready_tx.send(()).unwrap();
                let _ = stop_rx.recv_timeout(Duration::from_secs(30));
            })
            .unwrap();
        ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let mut state = make_test_worker();
        state.topology = discover_topology();
        let process = attach_target(&std::process::id().to_string())
            .unwrap()
            .unwrap();
        state.retained_target = Some(RetainedTarget::from_attached(&process).unwrap());
        state.target_name = Some(process.name);
        state.target_generation = 2;
        let view = state.sample_threads();
        assert!(view.error.is_none(), "{:?}", view.error);
        let identity = view
            .rows
            .iter()
            .find(|row| row.name.as_deref() == Some("zen2top-affinity-fixture"))
            .expect("native fixture thread")
            .identity;
        let handle = open_thread(identity, false).unwrap();
        let original = thread_affinity(&handle).unwrap();
        let (tx, _rx) = mpsc::sync_channel(8);
        let apply = |generation| WorkerCommand::ApplyThreadAffinity {
            identity,
            generation,
            preset: AffinityPreset::SingleCore,
        };
        assert!(handle_worker_command(apply(1), &mut state, &tx));
        assert!(state.thread_affinities.is_empty());
        assert_eq!(thread_affinity(&handle).unwrap(), original);
        assert!(
            matches!(state.critical_events.pop_front(), Some(WorkerEvent::StatusNotice(message)) if message.contains("Target changed"))
        );
        assert!(handle_worker_command(apply(2), &mut state, &tx));
        if let Some(token) = state.thread_affinities.get(&identity) {
            assert_eq!(thread_affinity(&handle).unwrap(), token.applied());
            assert!(handle_worker_command(
                WorkerCommand::RevertThreadAffinity {
                    identity,
                    generation: 2
                },
                &mut state,
                &tx
            ));
            assert_eq!(thread_affinity(&handle).unwrap(), original);
            assert!(state.thread_affinities.is_empty());
            assert!(handle_worker_command(apply(2), &mut state, &tx));
            assert!(state.thread_affinities.contains_key(&identity));
        } else {
            assert_eq!(thread_affinity(&handle).unwrap(), original);
            assert!(
                matches!(state.critical_events.back(), Some(WorkerEvent::StatusNotice(message)) if message.contains("affinity unchanged"))
            );
        }
        assert!(handle_worker_command(
            WorkerCommand::DetachTarget,
            &mut state,
            &tx
        ));
        assert!(state.thread_affinities.is_empty());
        assert_eq!(thread_affinity(&handle).unwrap(), original);
        assert!(state.sample_threads().rows.is_empty());
        stop_tx.send(()).unwrap();
        fixture.join().unwrap();
    }

    #[test]
    fn ifeo_confirmation_routes_through_app_and_invalidates_on_detach() {
        let mut app = make_test_app();
        app.active_tab = Tab::Tlb;
        let identity = tab_tlb::IfeoTarget {
            pid: 1234,
            exe_name: "fixture.exe".into(),
            generation: 1,
        };
        app.apply_worker_event(WorkerEvent::TargetChanged {
            target: TargetState::Attached {
                pid: identity.pid,
                name: identity.exe_name.clone(),
            },
            affinity_mask: None,
            ifeo_target: Some(identity.clone()),
        });
        app.apply_worker_event(WorkerEvent::IfeoLoaded {
            target: identity.clone(),
            result: Ok(tab_tlb::IfeoSnapshot {
                elevated: true,
                exe_identity: tab_tlb::ModuleIdentity {
                    path: "C:\\fixture.exe".into(),
                    base_address: 0x10000,
                    size_bytes: 4096,
                },
                master: Some(false),
                modules: Vec::new(),
            }),
        });
        assert!(app.handle_key(key(KeyCode::Char('U'))).is_empty());
        assert_eq!(app.open_modal, Some(ModalKind::IfeoConfirm));
        let rendered = render_lines(&app, 100, 24).join("\n");
        assert!(rendered.contains("HKLM IFEO: fixture.exe"));
        assert!(rendered.contains("UseLargePages = 1"));
        assert!(rendered.contains("[y/N]"));
        assert!(app.handle_key(key(KeyCode::Enter)).is_empty());
        assert_eq!(app.open_modal, None);

        app.handle_key(key(KeyCode::Char('U')));
        app.apply_worker_event(WorkerEvent::TargetChanged {
            target: TargetState::SystemWide,
            affinity_mask: None,
            ifeo_target: None,
        });
        assert_eq!(app.open_modal, None);
        assert!(app.ifeo.target().is_none());
        assert!(app.handle_key(key(KeyCode::Char('y'))).is_empty());
    }

    #[test]
    fn ifeo_events_survive_full_channel_and_reject_detached_request() {
        let mut state = make_test_worker();
        let (tx, rx) = mpsc::sync_channel(1);
        tx.try_send(WorkerEvent::StatusNotice("occupied".into()))
            .unwrap();
        state.publish_target_change(TargetState::SystemWide);
        let stale = tab_tlb::IfeoTarget {
            pid: 1234,
            exe_name: "fixture.exe".into(),
            generation: 1,
        };
        state.refresh_ifeo(stale.clone());
        assert!(state.flush_critical_events(&tx));
        assert_eq!(state.critical_events.len(), 2);
        assert!(matches!(
            rx.try_recv().unwrap(),
            WorkerEvent::StatusNotice(_)
        ));
        assert!(state.flush_critical_events(&tx));
        assert!(matches!(
            rx.try_recv().unwrap(),
            WorkerEvent::TargetChanged {
                target: TargetState::SystemWide,
                ifeo_target: None,
                ..
            }
        ));
        assert!(state.flush_critical_events(&tx));
        assert!(matches!(
            rx.try_recv().unwrap(),
            WorkerEvent::IfeoLoaded { target, result: Err(_) } if target == stale
        ));
        assert!(state.critical_events.is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn ifeo_identity_rejects_same_pid_and_name_from_prior_attachment() {
        let mut state = make_test_worker();
        let process = attach_target(&std::process::id().to_string())
            .expect("lookup own process")
            .expect("own process is running");
        state.retained_target = Some(RetainedTarget::from_attached(&process).unwrap());
        state.target_name = Some(process.name);
        state.target_generation = 2;
        let current = state.ifeo_target().unwrap();
        assert!(state.validate_ifeo_target(&current).is_ok());
        let stale = tab_tlb::IfeoTarget {
            generation: 1,
            ..current.clone()
        };
        assert!(state.validate_ifeo_target(&stale).is_err());
        state.retained_target = None;
        assert!(state.validate_ifeo_target(&current).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn ifeo_worker_reads_native_modules_for_own_process_without_writes() {
        let mut state = make_test_worker();
        let process = attach_target(&std::process::id().to_string())
            .expect("lookup own process")
            .expect("own process is running");
        state.retained_target = Some(RetainedTarget::from_attached(&process).unwrap());
        state.target_name = Some(process.name.clone());
        state.publish_target_change(TargetState::Attached {
            pid: process.pid,
            name: process.name,
        });
        let (tx, rx) = mpsc::sync_channel(2);
        assert!(state.flush_critical_events(&tx));
        let WorkerEvent::TargetChanged {
            ifeo_target: Some(target),
            ..
        } = rx.try_recv().unwrap()
        else {
            panic!("expected attached identity");
        };
        let WorkerEvent::IfeoLoaded {
            target: observed,
            result,
        } = rx.try_recv().unwrap()
        else {
            panic!("expected native IFEO read result");
        };
        assert_eq!(target, observed);
        let snapshot = result.expect("read own process's IFEO and modules");
        assert!(snapshot.exe_identity.path.is_absolute());
        assert!(snapshot
            .modules
            .iter()
            .any(|module| { module.name.eq_ignore_ascii_case("ntdll.dll") && module.protected }));
    }

    #[test]
    fn live_snapshot_wires_advisor_numeric_gain_windowed_dpc_irq_and_composed_flip() {
        let mut state = baseline_fixture_worker(1);
        state.enabled_packs = PresetId::Balanced.packs().to_vec();
        state.topology.logical_cpus = Some(2);
        state.topology.ccx_topology = Some(
            zen2top_platform::core::csv_parser::CcxTopology::from_cpu_ccx_pairs(&[(0, 0), (1, 0)]),
        );
        state.topology.cpu_to_physical_core = BTreeMap::from([(0, 0), (1, 0)]);

        let core_csv = "\
cpu,inst,aperf,mperf,dc_dem_l3,dc_dem_dram,l1_dc_miss,l2_dc_miss,l1_ic_miss,l2_ic_miss,branches,branch_miss,l1_dtlb_miss_l2_hit,l2_dtlb_miss,dc_cross_ccx,locks_serial\n\
0,1000000000,1860000000,2800000000,10000000,2000000,20000000,10000000,35000000,13000000,100000000,6000000,5000000,500000,0,100000\n\
1,1000000000,1860000000,2800000000,10000000,2000000,20000000,10000000,35000000,13000000,100000000,6000000,5000000,500000,0,100000\n";
        let l3_csv = "ccx,l3_access,l3_miss,l3_lat,l3_mtype\n0,1000000,100000,1000000,100000\n";

        let make_win32 = |dpc: f64, irq: f64| {
            let mut win32 = zen2top_platform::live::LiveWin32Result {
                avg_c0_override_pct: Some(75.0),
                ..Default::default()
            };
            win32.win32_etw.composed_flip_pct = Some(100.0);
            win32.win32_etw.cpu_topology = vec![
                DiagnosticCpu {
                    logical_cpu: 0,
                    physical_core: 0,
                    ccx: 0,
                    c0_pct: 75.0,
                    dpc_pct: Some(dpc),
                    irq_pct: Some(irq),
                },
                DiagnosticCpu {
                    logical_cpu: 1,
                    physical_core: 0,
                    ccx: 0,
                    c0_pct: 75.0,
                    dpc_pct: Some(0.0),
                    irq_pct: Some(0.0),
                },
            ];
            win32.win32_etw.available_metrics = vec!["cpu_topology".into()];
            win32
        };

        // Feed 10 samples to satisfy the Advisor evidence gate.
        // Tick 0 has a 64Hz quantized DPC+IRQ spike (3.125% + 3.125%), ticks 1..10 have 0.0%.
        let mut last_snap = LiveSnapshot::default();
        for idx in 0..10u64 {
            state.sample_count += 1;
            state.elapsed_sec += 1.0;
            let sample = PmuSample::new(
                (idx + 1) * 1000,
                Some(core_csv.into()),
                Some(l3_csv.into()),
                1,
                None,
            );
            state.observe_baseline_sample(&sample, None);
            let (dpc, irq) = if idx == 0 { (3.125, 3.125) } else { (0.0, 0.0) };
            last_snap = build_live_snapshot(&mut state, make_win32(dpc, irq), Some(sample), false);
        }

        assert!(
            last_snap.advisor.evidence_gate_passed,
            "gate: {}",
            last_snap.advisor.evidence_gate_reason
        );
        // Bug 3 + Bug 4: Balanced preset (partial CPI stack without ItlbFull) still produces numeric Amdahl EstGain.
        let icache = last_snap
            .advisor
            .findings
            .iter()
            .find(|f| f.rule_id == "pmu.icache_capacity_pressure")
            .expect("expected icache finding");
        assert!(
            matches!(
                &icache.est_gain,
                zen2top_platform::core::diagnostics::EstGain::Numeric { detail, .. }
                    if detail.contains("partial stack")
            ),
            "expected numeric EstGain with partial stack note, got {:?}",
            icache.est_gain
        );
        // Bug 5: Window-accumulated hot-core DPC+IRQ is non-zero even though the last 9 ticks were 0.0%.
        assert!(
            (last_snap.win32_etw.max_hot_core_dpc_irq_pct - 0.625).abs() < 1e-3,
            "got {}",
            last_snap.win32_etw.max_hot_core_dpc_irq_pct
        );
        let dpc_check = last_snap
            .advisor
            .verified_healthy
            .iter()
            .find(|h| h.rule_id == "win32.dpc_irq_collision")
            .expect("expected healthy DPC/IRQ check");
        assert!(
            dpc_check.observed_summary.contains("0.6%"),
            "got {}",
            dpc_check.observed_summary
        );
        // Bug 6a: Composed Flip wired into Advisor.
        assert!(
            last_snap
                .advisor
                .findings
                .iter()
                .any(|f| f.rule_id == "win32.composed_flip"),
            "expected win32.composed_flip finding"
        );

        // Applying WorkerEvent::Calibrated immediately updates data-cache / instruction-miss multipliers on Tab 1
        // even before a new PMU sample arrives.
        let mut app = App::new(AppInit {
            config: Zen2Config::default(),
            enabled_packs: PresetId::Balanced.packs().to_vec(),
            no_pmu: false,
            interval_ms: 1000,
            target: TargetState::SystemWide,
            logical_cpus: Some(2),
            active_baseline: None,
        });
        app.snapshot = last_snap;
        let mut new_cfg = Zen2Config::default();
        new_cfg.latencies.l3_hit = 41.2;
        new_cfg.calibrated = true;
        app.apply_worker_event(WorkerEvent::Calibrated {
            config: Box::new(new_cfg),
            summary: "Calibrated".into(),
        });
        let stack = &app.snapshot.core_metrics.cpi_stack;
        assert!((stack.l3_hit.latency_cyc - 41.2).abs() < 1e-9);
        assert!((stack.l2_ic_l3.latency_cyc - 41.2).abs() < 1e-9);
        assert!(
            (stack.l3_hit.cpi - (stack.l3_hit.mpki / 1000.0 * 41.2)).abs() < 1e-9,
            "L3 Hit CPI must strictly match lat.l3_hit"
        );
        assert!(
            (stack.l2_ic_l3.cpi - (stack.l2_ic_l3.mpki / 1000.0 * 41.2)).abs() < 1e-9,
            "L2 I-Cache -> L3 CPI must strictly match lat.l3_hit"
        );
    }

    #[test]
    fn live_pmu_pacing_tracks_arriving_samples_and_avoids_spurious_held_ticks() {
        let target = Duration::from_millis(256);
        // While live PMU is active, slight interval jitter (e.g. 320 ms vs 256 ms)
        // waits for the real hardware row instead of emitting a frozen pmu_held tick.
        assert!(!live_tick_due(
            true,
            false,
            Duration::from_millis(256),
            target,
            4
        ));
        assert!(!live_tick_due(
            true,
            false,
            Duration::from_millis(350),
            target,
            4
        ));
        // As soon as the PMU row arrives (with >= MIN_LIVE_OS_DELTA elapsed), emit immediately.
        assert!(live_tick_due(
            true,
            true,
            Duration::from_millis(20),
            target,
            4
        ));
        assert!(live_tick_due(true, true, Duration::ZERO, target, 0));
        assert!(!live_tick_due(
            true,
            true,
            Duration::from_millis(5),
            target,
            4
        ));
        // If PMU stalls past the grace window (max(2*target, 750ms)), OS heartbeat still fires.
        assert!(live_tick_due(
            true,
            false,
            Duration::from_millis(750),
            target,
            4
        ));
        // In OS-only / degraded mode, pacing follows the exact requested target interval.
        assert!(!live_tick_due(
            false,
            false,
            Duration::from_millis(255),
            target,
            4
        ));
        assert!(live_tick_due(
            false,
            false,
            Duration::from_millis(256),
            target,
            4
        ));
    }

    #[test]
    fn baseline_window_accumulates_variable_live_top_elapsed_durations() {
        let mut state = baseline_fixture_worker(1);
        state.interval_ms = 240;
        let mut s1 = baseline_fixture_sample(10_224, 1, true);
        s1.interval_ms = Some(224);
        let mut s2 = baseline_fixture_sample(10_558, 1, true);
        s2.interval_ms = Some(334);
        state.observe_baseline_sample(&s1, Some(3));
        state.observe_baseline_sample(&s2, Some(3));
        let snap = state.baseline_window.snapshot.as_ref().unwrap();
        assert_eq!(snap.sample_count, 2);
        assert!((snap.elapsed_sec - 0.558).abs() < 1e-9);
        assert_eq!(snap.counters.inst, 600);
    }

    #[test]
    fn smoothing_keybind_cycles_steps_and_loops_around_with_chrome_indicator() {
        let mut app = make_test_app();
        assert_eq!(app.smooth_samples, 1);

        for expected in [2u8, 5, 10, 15, 20, 1] {
            let cmds = app.handle_key(key(KeyCode::Char('w')));
            assert_eq!(app.smooth_samples, expected);
            assert_eq!(cmds, vec![WorkerCommand::SetSmoothing(expected)]);
            for width in [40, 80, 128] {
                let lines = render_lines(&app, width, 24);
                assert!(
                    lines[1].contains(&format!("sm {expected}x")),
                    "expected 'sm {expected}x' at width {width}: {}",
                    lines[1]
                );
            }
        }

        // Starting from a custom CLI value advances to the next configured step.
        app.smooth_samples = 7;
        let cmds = app.handle_key(key(KeyCode::Char('w')));
        assert_eq!(app.smooth_samples, 10);
        assert_eq!(cmds, vec![WorkerCommand::SetSmoothing(10)]);
    }

    #[test]
    fn worker_smoothing_uses_counter_weighted_window_without_double_counting_baselines() {
        let (tx, _rx) = mpsc::sync_channel::<WorkerEvent>(8);
        let mut state = baseline_fixture_worker(1);
        state.interval_ms = 250;
        state.config.base_mhz = 4000.0;
        state.smooth_samples = 2;

        // Sample 1: inst=1M, aperf=1M (IPC=1.0), dc_dem_dram=10k (10.0 MPKI)
        let s1 = PmuSample::new(
            10_250,
            Some(
                "cpu,inst,aperf,mperf,dc_dem_dram\n0,500000,500000,500000,5000\n1,500000,500000,500000,5000\n"
                    .into(),
            ),
            Some(
                "ccx,l3_access,l3_miss,l3_lat,l3_mtype\n0,100,50,100,40\n".into(),
            ),
            1,
            Some(250),
        );
        // Sample 2: inst=9M, aperf=3M (IPC=3.0), dc_dem_dram=0 (0.0 MPKI)
        let s2 = PmuSample::new(
            10_500,
            Some(
                "cpu,inst,aperf,mperf,dc_dem_dram\n0,4500000,1500000,1500000,0\n1,4500000,1500000,1500000,0\n"
                    .into(),
            ),
            Some(
                "ccx,l3_access,l3_miss,l3_lat,l3_mtype\n0,900,50,100,160\n".into(),
            ),
            1,
            Some(250),
        );

        let win32 = zen2top_platform::live::LiveWin32Result {
            affinity_mask: Some(0b11),
            ..Default::default()
        };

        state.observe_baseline_sample(&s1, win32.affinity_mask);
        let snap1 = build_live_snapshot(&mut state, win32.clone(), Some(s1), false);
        assert!((snap1.core_metrics.throughput.ipc - 1.0).abs() < 1e-9);
        assert!((snap1.l3_hit_pct.unwrap() - 50.0).abs() < 1e-9);

        state.observe_baseline_sample(&s2, win32.affinity_mask);
        let snap2 = build_live_snapshot(&mut state, win32.clone(), Some(s2), false);
        // 2-sample counter-weighted IPC = 10M / 4M = 2.5 (NOT unweighted mean 2.0)
        assert!((snap2.core_metrics.throughput.ipc - 2.5).abs() < 1e-9);
        // 2-sample counter-weighted L3 hit = 900 / 1000 = 90.0%
        assert!((snap2.l3_hit_pct.unwrap() - 90.0).abs() < 1e-9);
        assert!((snap2.l3_interval_sec - 0.5).abs() < 1e-9);
        // Baseline raw cumulative counters must hold exact sum of the 2 raw samples (no double counting).
        assert_eq!(snap2.raw_cumulative.inst, 10_000_000);
        assert_eq!(snap2.pmu_sample_count, 2);

        // Switching back to 1x immediately recomputes cached_pmu from only the newest buffered sample.
        handle_worker_command(WorkerCommand::SetSmoothing(1), &mut state, &tx);
        let cached = state.cached_pmu.as_ref().unwrap();
        assert!((cached.core_metrics.throughput.ipc - 3.0).abs() < 1e-9);
        assert!((cached.l3_hit_pct.unwrap() - (850.0 / 900.0 * 100.0)).abs() < 1e-9);

        // ResetWindow clears the smoothing buffer so stale samples cannot bleed across scopes.
        handle_worker_command(WorkerCommand::ResetWindow, &mut state, &tx);
        assert!(state.pmu_smooth_buf.is_empty());
    }

    #[test]
    fn va_map_refresh_retries_incomplete_scans_and_throttles_interactive() {
        let t0 = Instant::now();
        let interval = Duration::from_millis(144);
        for headless in [true, false] {
            assert!(should_refresh_va_map(headless, None, interval, t0));
            assert!(!should_refresh_va_map(
                headless,
                Some((t0, false)),
                interval,
                t0 + Duration::from_secs(2)
            ));
            assert!(should_refresh_va_map(
                headless,
                Some((t0, false)),
                interval,
                t0 + TUI_VA_REFRESH_INTERVAL
            ));
        }
        assert!(!should_refresh_va_map(
            true,
            Some((t0, true)),
            interval,
            t0 + Duration::from_secs(60)
        ));
        assert!(!should_refresh_va_map(
            false,
            Some((t0, true)),
            interval,
            t0 + Duration::from_secs(14)
        ));
        assert!(should_refresh_va_map(
            false,
            Some((t0, true)),
            interval,
            t0 + TUI_VA_REFRESH_INTERVAL
        ));
    }

    #[test]
    fn allocator_report_refreshes_budget_and_expires_cached_inspection() {
        use zen2top_platform::allocator::{AllocatorKind, AllocatorObservation};

        let mut state = make_test_worker();
        let win32_obs = |ws_mib: f64, avail_phys_pct: f64, has_crt_malloc: bool| {
            zen2top_platform::live::LiveWin32Result {
                allocator_obs: Some(AllocatorObservation {
                    ws_mib,
                    peak_ws_mib: ws_mib,
                    avail_phys_pct,
                    total_ram_gib: 32.0,
                    has_crt_malloc,
                    has_lock_memory_privilege: true,
                    ..Default::default()
                }),
                ..Default::default()
            }
        };

        let first = build_live_snapshot(&mut state, win32_obs(512.0, 50.0, true), None, false);
        assert_eq!(
            first
                .allocator_report
                .unwrap()
                .rminject_eligibility
                .recommended_huge_gib,
            1
        );
        let at = state.cached_allocator_report.as_ref().unwrap().1;
        let second = build_live_snapshot(&mut state, win32_obs(2048.0, 30.0, true), None, false);
        let eligibility = second.allocator_report.unwrap().rminject_eligibility;
        assert_eq!(eligibility.recommended_huge_gib, 3);
        assert_eq!(eligibility.avail_phys_pct, 30.0);
        assert_eq!(state.cached_allocator_report.as_ref().unwrap().1, at);
        let low_ram = build_live_snapshot(&mut state, win32_obs(2048.0, 10.0, true), None, false);
        assert_eq!(
            low_ram
                .allocator_report
                .unwrap()
                .rminject_eligibility
                .recommended_huge_gib,
            0
        );

        state.cached_allocator_report.as_mut().unwrap().1 = at - ALLOCATOR_REFRESH_INTERVAL;
        let expired = build_live_snapshot(&mut state, win32_obs(512.0, 50.0, false), None, false);
        assert_eq!(
            expired.allocator_report.unwrap().kind,
            AllocatorKind::UnknownFallback
        );
        state.reset_window();
        assert!(state.cached_allocator_report.is_none());
        let _ = build_live_snapshot(&mut state, win32_obs(512.0, 50.0, true), None, false);
        state.publish_target_change(TargetState::SystemWide);
        assert!(state.cached_allocator_report.is_none());

        state.headless_rtss = true;
        let headless = build_live_snapshot(&mut state, win32_obs(512.0, 50.0, true), None, false);
        assert!(headless.allocator_report.is_none());
        assert!(state.cached_allocator_report.is_none());
    }

    #[test]
    fn single_parse_pmu_sample_feeds_baseline_and_snapshot_identically() {
        let mut state = make_test_worker();
        state.no_pmu = false;
        state.baseline_not_before_ms = 0;
        state.topology.ccx_topology = Some(
            zen2top_platform::core::csv_parser::CcxTopology::from_cpu_ccx_pairs(&[(0, 0), (1, 0)]),
        );
        state.enabled_packs = vec![MetricPack::DcDemand];
        state.interval_ms = 250;
        state.config.base_mhz = 4000.0;

        let sample = PmuSample::new(
            10_250,
            Some(
                "cpu,inst,aperf,mperf,dc_dem_l3,dc_dem_dram\n0,500000,250000,250000,1000,500\n1,500000,250000,250000,1000,500\n"
                    .into(),
            ),
            Some(
                "ccx,l3_access,l3_miss,l3_lat,l3_mtype\n0,100,20,100,40\n".into(),
            ),
            1,
            Some(250),
        );
        let win32 = zen2top_platform::live::LiveWin32Result {
            affinity_mask: Some(0b11),
            ..Default::default()
        };

        let parsed = parse_worker_pmu(&state, &mut sample.clone(), win32.affinity_mask);
        assert!(parsed.is_ok());
        state.observe_baseline_parsed(&sample, win32.affinity_mask, &parsed);
        let snap = build_live_snapshot_parsed(&mut state, win32, parsed.ok(), false);

        assert_eq!(snap.pmu_sample_count, 1);
        assert_eq!(snap.raw_cumulative.inst, 1_000_000);
        assert!((snap.core_metrics.throughput.ipc - 2.0).abs() < 1e-9);
        assert!((snap.l3_hit_pct.unwrap() - 80.0).abs() < 1e-9);
    }

    #[test]
    fn scoped_baseline_uses_single_parse_and_excludes_partial_ccx_uncore() {
        let mut state = baseline_fixture_worker(1);
        state.core_scope = CoreScopeFilter::LogicalCpu(0);
        let sample = baseline_fixture_sample(1000, 1, true);
        let parsed = parse_worker_pmu(&state, &mut sample.clone(), Some(3));
        state.observe_baseline_parsed(&sample, Some(3), &parsed);
        let counters = &state.baseline_window.snapshot.as_ref().unwrap().counters;
        assert_eq!(counters.cpu_ids, BTreeSet::from([0]));
        assert_eq!(counters.inst, 100);
        assert!(!counters.has("l3_access"));

        state.core_scope = CoreScopeFilter::Ccx(0);
        state.reset_baseline_window("core scope filter changed");
        state.baseline_not_before_ms = 0;
        state.observe_baseline_parsed(&sample, Some(3), &parsed);
        let counters = &state.baseline_window.snapshot.as_ref().unwrap().counters;
        assert_eq!(counters.cpu_ids, BTreeSet::from([0, 1]));
        assert_eq!(counters.inst, 300);
        assert_eq!(counters.l3_access, 100);
    }

    #[test]
    fn worker_core_scope_filters_metrics_and_l3_ccx_while_preserving_ccx_strip() {
        let (tx, _rx) = mpsc::sync_channel::<WorkerEvent>(8);
        let mut state = baseline_fixture_worker(1);
        state.config.base_mhz = 4000.0;
        state.topology.ccx_topology = Some(
            zen2top_platform::core::csv_parser::CcxTopology::from_cpu_ccx_pairs(&[
                (0, 0),
                (1, 0),
                (2, 1),
                (3, 1),
            ]),
        );
        state.topology.smt_pairs = vec![(0, 1), (2, 3)];

        // CPU 0: IPC 2.0 (2M/1M), DRAM 10k (5 MPKI)  | CCX0 L3 hit = 90%
        // CPU 1: IPC 1.0 (1M/1M), DRAM 0   (0 MPKI)  | CCX0 L3 hit = 90%
        // CPU 2: IPC 0.5 (500k/1M), DRAM 20k (40 MPKI)| CCX1 L3 hit = 50%
        // CPU 3: IPC 1.5 (1.5M/1M), DRAM 0 (0 MPKI)  | CCX1 L3 hit = 50%
        let sample = PmuSample::new(
            20_000,
            Some(
                "cpu,inst,aperf,mperf,dc_dem_dram\n\
                 0,2000000,1000000,1000000,10000\n\
                 1,1000000,1000000,1000000,0\n\
                 2,500000,1000000,1000000,20000\n\
                 3,1500000,1000000,1000000,0\n"
                    .into(),
            ),
            Some(
                "ccx,l3_access,l3_miss,l3_lat,l3_mtype\n\
                 0,1000,100,100,100\n\
                 1,1000,500,100,100\n"
                    .into(),
            ),
            1,
            Some(1000),
        );
        let win32 = zen2top_platform::live::LiveWin32Result::default();
        let all_snap = build_live_snapshot(&mut state, win32, Some(sample), false);
        // Combined 4-CPU IPC = 5M / 4M = 1.25; combined L3 hit = 1400 / 2000 = 70%.
        assert!((all_snap.core_metrics.throughput.ipc - 1.25).abs() < 1e-9);
        assert!((all_snap.l3_hit_pct.unwrap() - 70.0).abs() < 1e-9);
        assert_eq!(all_snap.smt_pairs.len(), 2);
        assert_eq!(all_snap.ccx_summary.len(), 2);

        // Lock to Logical CPU 2 (on CCX1): IPC = 0.5, L3 hit = CCX1 50%, strip keeps all cores!
        handle_worker_command(
            WorkerCommand::SetCoreScope(CoreScopeFilter::LogicalCpu(2)),
            &mut state,
            &tx,
        );
        let c2 = state.cached_pmu.as_ref().unwrap();
        assert!((c2.core_metrics.throughput.ipc - 0.5).abs() < 1e-9);
        assert!((c2.l3_hit_pct.unwrap() - 50.0).abs() < 1e-9);
        assert_eq!(c2.smt_pairs.len(), 2);
        assert_eq!(c2.ccx_summary.len(), 2);

        // Lock to Physical Core P0 (CPU 0 + CPU 1 on CCX0): IPC = 3M/2M = 1.5, L3 hit = CCX0 90%.
        handle_worker_command(
            WorkerCommand::SetCoreScope(CoreScopeFilter::PhysicalCore {
                core_index: 0,
                cpu_a: 0,
                cpu_b: 1,
            }),
            &mut state,
            &tx,
        );
        let p0 = state.cached_pmu.as_ref().unwrap();
        assert!((p0.core_metrics.throughput.ipc - 1.5).abs() < 1e-9);
        assert!((p0.l3_hit_pct.unwrap() - 90.0).abs() < 1e-9);

        // Clear back to All restores 4-CPU IPC = 1.25 and combined L3 hit = 70%.
        handle_worker_command(
            WorkerCommand::SetCoreScope(CoreScopeFilter::All),
            &mut state,
            &tx,
        );
        let back = state.cached_pmu.as_ref().unwrap();
        assert!((back.core_metrics.throughput.ipc - 1.25).abs() < 1e-9);
        assert!((back.l3_hit_pct.unwrap() - 70.0).abs() < 1e-9);
    }

    #[test]
    fn ccx_strip_mouse_clicks_and_keyboard_shortcuts_control_core_scope() {
        use zen2top_platform::core::metrics::SmtPairState;

        let mut app = make_test_app();
        app.no_pmu = false;
        app.snapshot.ccx_summary = vec![
            CcxSummary {
                ccx_id: 0,
                cpu_count: 2,
                ipc: Some(1.30),
                ..CcxSummary::default()
            },
            CcxSummary {
                ccx_id: 1,
                cpu_count: 2,
                ipc: Some(0.90),
                ..CcxSummary::default()
            },
        ];
        app.snapshot.smt_pairs = vec![
            SmtPair {
                core_index: 0,
                cpu_a: 0,
                cpu_b: 1,
                ipc_a: Some(1.40),
                ipc_b: Some(0.80),
                c0_a: Some(88.0),
                c0_b: Some(25.0),
                state: SmtPairState::BothActive,
            },
            SmtPair {
                core_index: 1,
                cpu_a: 2,
                cpu_b: 3,
                ipc_a: Some(0.95),
                ipc_b: Some(0.0),
                c0_a: Some(60.0),
                c0_b: Some(1.0),
                state: SmtPairState::SingleThread,
            },
        ];

        // Open CCX strip with 'c' and verify explicit C00..C03 labels appear matching Threads tab.
        app.handle_key(key(KeyCode::Char('c')));
        assert!(app.ccx_open);
        let area = ratatui::layout::Rect::new(0, 0, 140, 28);
        let lines = render_lines(&app, area.width, area.height);
        let joined = lines.join("\n");
        for token in ["C00", "C01", "C02", "C03", "P0", "P1"] {
            assert!(
                joined.contains(token),
                "missing {token} in CCX strip:\n{joined}"
            );
        }

        // Click directly on "C02" in the CCX1 row -> locks LogicalCpu(2) and shows [C02] in top bar.
        let ccx1_row_y = lines.iter().position(|l| l.contains("C02")).unwrap() as u16;
        let c02_col = lines[usize::from(ccx1_row_y)]
            .find("C02")
            .map(|b| lines[usize::from(ccx1_row_y)][..b].chars().count())
            .unwrap() as u16;
        let click = |col: u16, row: u16| crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: col,
            row,
            modifiers: crossterm::event::KeyModifiers::NONE,
        };
        let cmds = app.handle_mouse(click(c02_col, ccx1_row_y), area);
        assert_eq!(
            cmds,
            vec![WorkerCommand::SetCoreScope(CoreScopeFilter::LogicalCpu(2))]
        );
        assert_eq!(app.core_scope, CoreScopeFilter::LogicalCpu(2));
        let locked_lines = render_lines(&app, area.width, area.height);
        assert!(locked_lines[0].contains("[C02]"), "{}", locked_lines[0]);
        assert!(locked_lines[2].contains("[ALL]"), "{}", locked_lines[2]);

        // Clicking [ALL] in the strip header resets back to All CPUs.
        let all_col = locked_lines[2]
            .find("[ALL]")
            .map(|b| locked_lines[2][..b].chars().count() + 1)
            .unwrap() as u16;
        let cmds = app.handle_mouse(click(all_col, 2), area);
        assert_eq!(
            cmds,
            vec![WorkerCommand::SetCoreScope(CoreScopeFilter::All)]
        );
        assert_eq!(app.core_scope, CoreScopeFilter::All);

        // Keyboard shortcuts: ']' cycles P0 -> P1, '}' cycles C00, 'C' cycles CCX0, '0' clears.
        assert_eq!(
            app.handle_key(key(KeyCode::Char(']'))),
            vec![WorkerCommand::SetCoreScope(CoreScopeFilter::PhysicalCore {
                core_index: 0,
                cpu_a: 0,
                cpu_b: 1,
            })]
        );
        assert_eq!(
            app.handle_key(key(KeyCode::Char('}'))),
            vec![WorkerCommand::SetCoreScope(CoreScopeFilter::LogicalCpu(0))]
        );
        assert_eq!(
            app.handle_key(key(KeyCode::Right)),
            vec![WorkerCommand::SetCoreScope(CoreScopeFilter::LogicalCpu(1))]
        );
        assert_eq!(
            app.handle_key(key(KeyCode::Char('C'))),
            vec![WorkerCommand::SetCoreScope(CoreScopeFilter::Ccx(0))]
        );
        assert_eq!(
            app.handle_key(key(KeyCode::Char('0'))),
            vec![WorkerCommand::SetCoreScope(CoreScopeFilter::All)]
        );
    }
}
