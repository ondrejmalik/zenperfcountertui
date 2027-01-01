//! Native dashboard. Only the foreground GPUI task mutates App. The bridge
//! sleeps on the worker channel, even while the window is minimized.
mod analysis;
mod dialogs;
mod scene;
mod views;
use super::{
    app::{self, App, CoreScopeFilter, ModalKind, Tab, TargetState, WorkerCommand},
    chrome::{self, Theme as T},
    modals, pipeline_bars, tab_advisor, tab_cache, tab_memory, tab_overview, tab_pipeline,
    tab_profiler, tab_tlb,
};
use clap::Parser;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use gpui::{
    canvas, div, prelude::*, px, size, Bounds, MouseButton, Window, WindowBounds, WindowOptions,
};
use ratatui::{layout::Rect, style::Color};
use scene::*;
use std::{cell::RefCell, rc::Rc, sync::mpsc::Sender};
use zen2top_platform::core::{
    metrics::{SmtPairState, StallGearLock, SMT_IDLE_C0_PCT},
    packs::MetricPack,
};

/// Exercise the real pixel layout and GPUI paths on a headless Windows runner.
/// No window, graphics device, user input, or live PMU session is needed.
#[cfg(any(test, all(windows, zen2top_pgo_training)))]
pub(super) fn train_frame(app: &mut App, frame: usize) {
    use std::hint::black_box;
    let (w, h) = match frame % 4 {
        0 => (960., 600.),
        1 => (1920., 1080.),
        _ => (1440., 900.),
    };
    let prev_ccx = app.ccx_open;
    app.ccx_open = frame % 4 == 1;
    let mut scene = Scene::new(w, h, 1., 7.8);
    scene.layout(app);
    for step in 1..=4 {
        let hover = scene.hover(w * step as f32 / 5., h * 0.22);
        black_box(scene.copy_text(hover));
    }
    black_box(scene);
    app.ccx_open = prev_ccx;
}

fn apply_window_defaults(cli: &mut crate::Cli) {
    if cli.preset.is_none() && cli.packs.is_none() && cli.config.is_none() {
        cli.preset = Some(
            zen2top_platform::core::packs::PresetId::KitchenSink
                .slug()
                .to_owned(),
        );
    }
}

/// Launch the interactive front end with the same sampling options as zen2top.
pub fn run_window(application: gpui::Application) -> anyhow::Result<()> {
    let mut cli = crate::Cli::try_parse()?;
    apply_window_defaults(&mut cli);
    anyhow::ensure!(
        !cli.headless
            && !cli.calibrate
            && !cli.unlock_pmc
            && !cli.print_presets
            && cli.rtss_export_sources.is_none()
            && cli.json_report.is_none()
            && !cli.rtss
            && !cli.traffic_monitor
            && cli.save_baseline.is_none()
            && !cli.include_profiler
            && cli.symbols.is_none()
            && cli.duration.is_none(),
        "Use zen2top.exe for non-interactive commands and overlay publishing."
    );
    #[cfg(windows)]
    let _ = zen2top_platform::win32::threads::lower_current_process_priority();
    let (state, rx, mut worker) = super::start_session(&cli)?;
    let commands = worker.commands.clone();
    let (tx, events) = async_channel::bounded(super::WORKER_CHANNEL_BOUND);
    let cancel = events.clone();
    let bridge = std::thread::Builder::new()
        .name("window-events".into())
        .spawn(move || {
            while let Ok(event) = rx.recv() {
                if tx.send_blocking(event).is_err() {
                    break;
                }
            }
        })?;
    let result = Rc::new(RefCell::new(Ok(())));
    let failure = result.clone();
    application.run(move |cx| {
        let mut desired = size(px(1440.), px(900.));
        if let Some(display) = cx.primary_display() {
            let available = display.visible_bounds().size;
            desired.width = desired.width.min(available.width);
            desired.height = desired.height.min(available.height - px(40.));
        }
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, desired, cx))),
            window_min_size: Some(size(
                px(960.).min(desired.width),
                px(600.).min(desired.height),
            )),
            ..Default::default()
        };
        cx.on_window_closed(|cx, _| cx.quit()).detach();
        let opened = cx.open_window(options, move |win, cx| {
            win.set_window_title("zen2top");
            cx.new(|cx| {
                let names = win.text_system().all_font_names();
                let family = [
                    "JetBrains Mono",
                    "Cascadia Mono",
                    "Consolas",
                    "DejaVu Sans Mono",
                ]
                .into_iter()
                .find(|f| names.iter().any(|name| name.eq_ignore_ascii_case(f)))
                .unwrap_or("Consolas");
                let focus = cx.focus_handle();
                win.focus(&focus, cx);
                cx.observe_window_visibility(win, |view: &mut Dashboard, visibility, _, cx| {
                    view.visible = visibility.is_visible();
                    view.drag = None;
                    view.scene = None;
                    if view.visible {
                        cx.notify()
                    }
                })
                .detach();
                cx.spawn(async move |view, cx| {
                    while let Ok(first) = events.recv().await {
                        if view
                            .update(cx, |dashboard: &mut Dashboard, cx| {
                                dashboard.apply_events(first, &events);
                                dashboard.app.expire_stale_status();
                                dashboard.invalidate(cx);
                            })
                            .is_err()
                        {
                            return;
                        }
                    }
                    let _ = view.update(cx, |dashboard, cx| {
                        dashboard.app.status_message =
                            Some("Telemetry worker stopped. Close the window to exit.".into());
                        dashboard.invalidate(cx);
                    });
                })
                .detach();
                Dashboard {
                    app: state,
                    commands,
                    focus,
                    family,
                    visible: win.is_visible(),
                    zoom: 1.,
                    scene: None,
                    hover: None,
                    drag: None,
                    scroll_delta: 0.,
                    first_row: 0,
                    toast_timer: None,
                }
            })
        });
        cx.spawn(async move |cx| {
            if let Err(e) = opened.await {
                *failure.borrow_mut() = Err(e);
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
    });
    cancel.close();
    worker.stop()?;
    anyhow::ensure!(bridge.join().is_ok(), "window event bridge panicked");
    result.replace(Ok(()))
}

struct Dashboard {
    app: App,
    commands: Sender<WorkerCommand>,
    focus: gpui::FocusHandle,
    family: &'static str,
    visible: bool,
    zoom: f32,
    scene: Option<Rc<Scene>>,
    hover: Option<(usize, usize)>,
    drag: Option<(Box2, usize)>,
    scroll_delta: f32,
    first_row: usize,
    toast_timer: Option<gpui::Task<()>>,
}

fn translate(k: &gpui::Keystroke) -> Option<KeyEvent> {
    let mut mods = KeyModifiers::empty();
    if k.modifiers.shift {
        mods |= KeyModifiers::SHIFT
    }
    if k.modifiers.control {
        mods |= KeyModifiers::CONTROL
    }
    if k.modifiers.alt {
        mods |= KeyModifiers::ALT
    }
    let code = match k.key.as_str() {
        "tab" if k.modifiers.shift => KeyCode::BackTab,
        "tab" => KeyCode::Tab,
        "escape" => KeyCode::Esc,
        "enter" => KeyCode::Enter,
        "space" => KeyCode::Char(' '),
        "up" => KeyCode::Up,
        "down" => KeyCode::Down,
        "left" => KeyCode::Left,
        "right" => KeyCode::Right,
        "backspace" => KeyCode::Backspace,
        "delete" => KeyCode::Delete,
        "home" => KeyCode::Home,
        "end" => KeyCode::End,
        "pageup" => KeyCode::PageUp,
        "pagedown" => KeyCode::PageDown,
        _ => {
            let mut chars = k.key_char.as_deref().unwrap_or(&k.key).chars();
            let ch = chars.next()?;
            if chars.next().is_some() || ch.is_control() {
                return None;
            }
            KeyCode::Char(if k.modifiers.shift && k.key_char.is_none() {
                match ch {
                    '/' => '?',
                    '[' => '{',
                    ']' => '}',
                    _ => ch.to_ascii_uppercase(),
                }
            } else {
                ch
            })
        }
    };
    Some(KeyEvent::new(code, mods))
}

impl Dashboard {
    fn apply_events(
        &mut self,
        first: app::WorkerEvent,
        events: &async_channel::Receiver<app::WorkerEvent>,
    ) {
        let a = &mut self.app;
        let active = a.open_modal.is_none();
        let rule = if active && a.active_tab == Tab::Advisor {
            tab_advisor::selection(a).map(|i| a.snapshot.advisor.findings[i].rule_id.clone())
        } else {
            None
        };
        #[cfg(windows)]
        let thread = if active && a.active_tab == Tab::Threads {
            super::tab_threads::sorted_rows(a)
                .get(a.selected_row)
                .map(|r| r.identity)
        } else {
            None
        };
        a.apply_worker_event(first);
        for _ in 1..super::WORKER_CHANNEL_BOUND {
            let Ok(event) = events.try_recv() else { break };
            a.apply_worker_event(event);
        }
        if let Some(id) = rule {
            a.selected_row = a
                .snapshot
                .advisor
                .findings
                .iter()
                .position(|f| f.rule_id == id)
                .unwrap_or(0);
        }
        #[cfg(windows)]
        if let Some(id) = thread {
            a.selected_row = super::tab_threads::sorted_rows(a)
                .iter()
                .position(|r| r.identity == id)
                .unwrap_or(0);
        }
    }

    fn invalidate(&mut self, cx: &mut gpui::Context<Self>) {
        self.scene = None;
        self.hover = None;
        if self.visible {
            cx.notify()
        }
    }
    fn input(&mut self, event: KeyEvent, win: &mut Window, cx: &mut gpui::Context<Self>) {
        let app = &mut self.app;
        let reviewed = self
            .scene
            .as_ref()
            .and_then(|scene| scene.reviewed_area(win.is_visible(), scene.fits(win)));
        if let Some(area) = reviewed {
            modals::note_eviction_rendered(area, app);
        }
        if needs_review(app, event.code) && reviewed.is_none() {
            self.invalidate(cx);
            return;
        }
        let previous = (app.active_tab, app.open_modal, app.overview_detail);
        for cmd in app.handle_key(event) {
            let _ = self.commands.send(cmd);
        }
        if previous != (app.active_tab, app.open_modal, app.overview_detail) {
            self.first_row = 0;
            self.drag = None;
        }
        if app.should_quit {
            win.remove_window();
            return;
        }
        if app.status_message_at.is_some() {
            self.toast_timer = Some(cx.spawn(async |view, cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(3510))
                    .await;
                let _ = view.update(cx, |v, cx| {
                    if v.app.expire_stale_status() {
                        v.invalidate(cx)
                    }
                });
            }));
        }
        self.invalidate(cx);
    }
    fn key_down(&mut self, e: &gpui::KeyDownEvent, win: &mut Window, cx: &mut gpui::Context<Self>) {
        let k = &e.keystroke;
        if k.modifiers.control {
            match k.key.as_str() {
                "=" | "+" => self.zoom += 0.1,
                "-" => self.zoom -= 0.1,
                "0" => self.zoom = 1.,
                "c" => {
                    if let Some(s) = &self.scene {
                        let text = s.copy_text(self.hover);
                        if !text.is_empty() {
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                        }
                    }
                    return;
                }
                _ => return,
            }
            self.zoom = self.zoom.clamp(0.8, 2.);
            self.app.reset_eviction_review();
            self.invalidate(cx);
            return;
        }
        if k.modifiers.alt || k.modifiers.platform {
            return;
        }
        if let Some(event) = translate(k) {
            if e.is_held && matches!(event.code, KeyCode::Enter | KeyCode::Char('y' | 'Y' | ' ')) {
                return;
            }
            self.input(event, win, cx)
        }
    }
    fn dispatch(
        &mut self,
        action: Action,
        double: bool,
        win: &mut Window,
        cx: &mut gpui::Context<Self>,
    ) {
        let enter = match action {
            Action::Key(code) => {
                if code != KeyCode::Char('/') && matches!(code, KeyCode::Char(_)) {
                    self.app.process_filter_active = false;
                    self.app.profiler_ui.filter_active = false;
                }
                self.input(KeyEvent::new(code, KeyModifiers::empty()), win, cx);
                return;
            }
            Action::Metric(m) => {
                self.app.overview_selected = Some(m);
                double
            }
            Action::Pipeline(i) => {
                self.app.pipeline_selected = i;
                double
            }
            Action::Select(i) => {
                let same = self.app.selected_row == i;
                self.app.selected_row = i;
                double && same
            }
            Action::Module(i) => {
                self.app.ifeo.select_index(i);
                double
            }
            Action::Process(pid, t) => {
                if self.app.process_selected != Some((pid, t)) {
                    self.app.process_selected = Some((pid, t));
                    false
                } else {
                    double
                }
            }
            Action::Interval(i) => {
                self.app.interval_selection = i;
                double
            }
            Action::Pack(i) => {
                self.app.selected_row = i;
                double
            }
            Action::Etw(i) => {
                self.app.profiler_ui.focus = tab_profiler::ProfilerFocus::Etw;
                self.app.profiler_ui.selected_row = i;
                double
            }
            Action::Ibs(i) => {
                self.app.profiler_ui.focus = tab_profiler::ProfilerFocus::Ibs;
                self.app.ibs_burst.selected_row = i;
                false
            }
            Action::Scope(scope) => {
                let _ = self.commands.send(self.app.toggle_core_scope(scope));
                false
            }
            Action::Scroll(i) => {
                self.scroll_to(i);
                false
            }
            Action::Pause => {
                self.app.paused = !self.app.paused;
                let _ = self
                    .commands
                    .send(WorkerCommand::SetPaused(self.app.paused));
                false
            }
            Action::Copy => {
                if let Some((i, _)) = self.hover {
                    if let Some(h) = self.scene.as_ref().and_then(|s| s.hits.get(i)) {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(h.hint.clone()));
                    }
                }
                false
            }
        };
        if enter {
            self.input(
                KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()),
                win,
                cx,
            )
        } else {
            self.invalidate(cx)
        }
    }
    fn scroll_to(&mut self, i: usize) {
        let a = &mut self.app;
        match a.open_modal {
            Some(ModalKind::ProcessPicker) => {
                a.process_selected = modals::filtered_processes(a).get(i).map(|p| p.identity())
            }
            Some(ModalKind::Help) => a.help_scroll = i,
            Some(ModalKind::PackPicker) => a.selected_row = i,
            Some(ModalKind::IntervalPicker) => a.interval_selection = i,
            Some(_) => {}
            None => match a.active_tab {
                Tab::Overview => {
                    a.overview_selected = tab_overview::metric_names(a).get(i).copied()
                }
                Tab::Tlb => a.ifeo.select_index(i),
                Tab::Profiler
                    if tab_profiler::effective_focus(a) == tab_profiler::ProfilerFocus::Ibs =>
                {
                    a.ibs_burst.selected_row = i
                }
                Tab::Profiler => a.profiler_ui.selected_row = i,
                _ => a.selected_row = i,
            },
        }
    }
    fn pointer(
        &mut self,
        p: gpui::Point<gpui::Pixels>,
        down: Option<usize>,
        win: &mut Window,
        cx: &mut gpui::Context<Self>,
    ) {
        let Some(s) = &self.scene else { return };
        let (x, y) = (f32::from(p.x) / s.z, f32::from(p.y) / s.z);
        if down.is_some() && (!s.fits(win) || !win.is_visible()) {
            return;
        }
        if down.is_some() {
            self.drag = s.scroll.filter(|(r, _)| r.contains(x, y));
        }
        if let Some((rect, count)) = self.drag {
            let i = (((y - rect.1) / rect.3).clamp(0., 1.) * count.saturating_sub(1) as f32).round()
                as usize;
            self.dispatch(Action::Scroll(i), false, win, cx);
            return;
        }
        let hover = s.hover(x, y);
        if self.hover != hover {
            self.hover = hover;
            cx.notify()
        }
        if let Some(n) = down {
            if let Some(h) = s.hits.iter().rev().find(|h| h.rect.contains(x, y)) {
                self.dispatch(h.action, n == 2, win, cx)
            }
        }
    }
}
fn needs_review(app: &App, code: KeyCode) -> bool {
    if app.open_modal.is_none()
        && app.active_tab == Tab::Memory
        && !app.target.is_attached()
        && code == KeyCode::Enter
    {
        return true;
    }
    matches!(
        (app.open_modal, code),
        (
            Some(ModalKind::ProcessPicker | ModalKind::PmcContention),
            KeyCode::Enter
        ) | (
            Some(ModalKind::Affinity | ModalKind::IfeoConfirm),
            KeyCode::Char('y' | 'Y')
        )
    )
}
impl Scene {
    fn fits(&self, win: &Window) -> bool {
        let size = win.viewport_size();
        self.dpi == win.scale_factor()
            && (self.w * self.z - f32::from(size.width)).abs() < 0.1
            && (self.h * self.z - f32::from(size.height)).abs() < 0.1
    }
}
impl Render for Dashboard {
    fn render(&mut self, win: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
        let viewport = win.viewport_size();
        if !win.is_visible() || viewport.width < px(445.) || viewport.height < px(262.) {
            self.scene = None;
            self.hover = None;
            self.drag = None;
            return div().size_full().bg(rgb(T::BG)).track_focus(&self.focus);
        }
        if !self.scene.as_ref().is_some_and(|s| s.fits(win)) {
            let size = win.viewport_size();
            let z = self
                .zoom
                .min(f32::from(size.width) / 890.)
                .min(f32::from(size.height) / 525.)
                .max(0.5);
            let cw = f32::from(shape("0".into(), T::FG, false, self.family, z, win).width) / z;
            let mut s = Scene::new(f32::from(size.width) / z, f32::from(size.height) / z, z, cw);
            s.dpi = win.scale_factor();
            s.first_row = self.first_row;
            s.layout(&mut self.app);
            self.first_row = s.first_row;
            let p = win.mouse_position();
            self.hover = s.hover(f32::from(p.x) / z, f32::from(p.y) / z);
            self.scene = Some(Rc::new(s));
        }
        let s = self.scene.as_ref().unwrap().clone();
        let hover = self.hover;
        let family = self.family;
        div()
            .size_full()
            .bg(rgb(T::BG))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|v, e: &gpui::MouseDownEvent, w, c| {
                    v.pointer(e.position, Some(e.click_count), w, c)
                }),
            )
            .on_mouse_up(MouseButton::Left, cx.listener(|v, _, _, _| v.drag = None))
            .on_mouse_move(cx.listener(|v, e: &gpui::MouseMoveEvent, w, c| {
                if e.pressed_button.is_none() {
                    v.drag = None
                }
                v.pointer(e.position, None, w, c)
            }))
            .on_mouse_exit(cx.listener(|v, _, _, c| {
                v.hover = None;
                v.drag = None;
                c.notify()
            }))
            .on_scroll(cx.listener(|v, e: &gpui::ScrollEvent, w, c| {
                v.scroll_delta += f32::from(e.delta.pixel_delta(px(20.)).y);
                let n = (v.scroll_delta / 20.).trunc().clamp(-8., 8.) as i32;
                v.scroll_delta %= 20.;
                for _ in 0..n.abs() {
                    v.input(
                        KeyEvent::new(
                            if n < 0 { KeyCode::Down } else { KeyCode::Up },
                            KeyModifiers::empty(),
                        ),
                        w,
                        c,
                    )
                }
            }))
            .child(
                canvas(
                    |_, _, _| (),
                    move |_, _, win, cx| s.paint(family, hover, win, cx),
                )
                .size_full(),
            )
    }
}
