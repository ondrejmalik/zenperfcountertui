//! Exercise the real pixel layout and GPUI path builder without a GPU or PMU.
use super::*;
use app::{AppInit, LiveSnapshot, ProcessEntry, WorkerEvent};
use zen2top_platform::core::packs::PresetId;

fn fixture() -> App {
    let mut a = App::new(AppInit {
        config: Default::default(),
        enabled_packs: PresetId::KitchenSink.packs().to_vec(),
        no_pmu: false,
        interval_ms: 500,
        target: TargetState::Attached {
            pid: 42,
            name: "workload.exe".into(),
        },
        logical_cpus: Some(12),
        active_baseline: None,
    });
    for i in 1..=64 {
        let mut s = LiveSnapshot {
            sample_count: i,
            eff_ghz: Some(3.9),
            ..Default::default()
        };
        let m = &mut s.core_metrics;
        m.throughput.ipc = 1.5 + (i as f64 * 0.1).sin();
        m.throughput.ipc_valid = i != 33;
        m.pipeline_stalls.frontend_pct = Some(12. + (i % 7) as f64);
        a.apply_worker_event(WorkerEvent::Snapshot(Box::new(s)));
    }
    a
}

#[test]
fn replay_navigation_and_hit_testing_at_multiple_sizes() {
    let mut a = fixture();
    for (width, height, z) in [(890., 525., 0.8), (1440., 900., 1.), (1920., 1080., 1.5)] {
        for tab in Tab::ALL {
            let code = KeyCode::Char((b'0' + tab.number()) as char);
            a.handle_key(KeyEvent::new(code, KeyModifiers::empty()));
            assert_eq!(a.active_tab, tab);
            let mut s = Scene::new(width, height, z, 7.8);
            s.layout(&mut a);
            for t in Tab::ALL {
                let action = key((b'0' + t.number()) as char);
                let r = s.hits.iter().find(|h| h.action == action).unwrap().rect;
                let (i, _) = s.hover(r.0 + 1., r.1 + 1.).unwrap();
                assert_eq!(s.hits[i].action, action);
                assert!(r.0 + r.2 <= width);
            }
            assert!(s.hits.iter().all(|h| h.rect.2 > 0. && h.rect.3 > 0.));
            if tab == Tab::Overview {
                assert_eq!(s.plots.len(), 2);
                assert_eq!(s.plots[0].lines[0].1[32], None);
                assert!(s.shapes.iter().any(|d| matches!(d, Draw::Trace(..))));
            }
        }
    }
}

#[test]
fn missing_samples_do_not_connect_and_hover_snaps_to_real_observations() {
    let mut history = RingBuffer::new(8);
    for v in [0., f64::NAN, 1.23456789] {
        history.push(v);
    }
    let plot = |b: &RingBuffer| {
        let mut s = Scene::new(1200., 700., 1., 7.);
        s.plot(
            Box2(0., 0., 600., 300.),
            "IPC",
            &[Series("IPC", Some(b), T::GREEN)],
            None,
            1.,
        );
        s
    };
    let s = plot(&history);
    assert!(!s.shapes.iter().any(|d| matches!(d, Draw::Trace(..))));
    let p = &s.plots[0];
    assert_eq!(p.sample(-1.), 0);
    assert_eq!(p.sample(700.), 2);
    assert_eq!(s.hover(p.rect.0 + p.rect.2 / 2., 50.), Some((0, 1)));
    assert_eq!(p.lines[0].1, vec![Some(0.), None, Some(1.23456789)]);
    assert!(s.copy_text(Some((0, 1))).ends_with("gap"));
    assert!(s.copy_text(Some((0, 2))).ends_with("1.23457"));
    history.push(2.);
    assert!(plot(&history)
        .shapes
        .iter()
        .any(|d| matches!(d, Draw::Trace(..))));
}

#[test]
fn picker_virtualizes_rows_and_requires_visible_identity() {
    let mut a = fixture();
    a.open_modal = Some(ModalKind::ProcessPicker);
    modals::update_processes(
        &mut a,
        (1..=10000)
            .map(|pid| ProcessEntry {
                pid,
                name: format!("process{pid}.exe"),
                exe_path: Some("x".repeat(256)),
                creation_time_100ns: Some(pid as u64),
                cpu_basis_points: Some(pid),
                working_set_bytes: None,
            })
            .collect(),
    );
    a.process_selected = Some((4444, Some(4444)));
    let mut s = Scene::new(1280., 720., 1., 7.8);
    s.layout(&mut a);
    assert!(s.reviewed_area(true, true).is_none());
    s.painted.set(true);
    assert!(s.reviewed_area(true, true).is_some());
    assert!(s.reviewed_area(false, true).is_none());
    assert!(s.reviewed_area(true, false).is_none());
    assert!(needs_review(&a, KeyCode::Enter));
    assert!(s
        .hits
        .iter()
        .any(|h| h.action == Action::Process(4444, Some(4444))));
    assert!(s.hits.len() < 40);
    assert_eq!(s.scroll.unwrap().1, 10000);
    a.process_selected = Some((4444, Some(999)));
    let mut s = Scene::new(1280., 720., 1., 7.8);
    s.layout(&mut a);
    assert!(s.review.is_none());
}

#[test]
fn modal_isolates_input_and_no_pmu_has_no_stale_plots() {
    let mut a = fixture();
    for modal in [
        ModalKind::Help,
        ModalKind::Baseline,
        ModalKind::PackPicker,
        ModalKind::IntervalPicker,
        ModalKind::PmcContention,
        ModalKind::IfeoConfirm,
    ] {
        a.open_modal = Some(modal);
        let mut s = Scene::new(1280., 720., 1., 7.8);
        s.layout(&mut a);
        assert!(s.plots.is_empty());
        assert!(!s.painted.get());
        assert!(!s.hits.iter().any(|h| h.action == key('q')));
        assert!(s.hits.iter().any(|h| h.action == Action::Key(KeyCode::Esc)));
    }
    a.open_modal = None;
    a.no_pmu = true;
    let mut s = Scene::new(1280., 720., 1., 7.8);
    s.layout(&mut a);
    assert!(s.plots.is_empty());
}

#[test]
fn selection_stays_put_until_it_crosses_viewport_edge() {
    let mut s = Scene::new(1280., 720., 1., 7.8);
    assert_eq!(s.range(30., 200., 20000, 8), 0..10);
    assert_eq!(s.range(30., 200., 20000, 10), 1..11);
    assert_eq!(s.range(30., 200., 20000, 5), 1..11);
    assert_eq!(s.range(30., 200., 20000, 19999), 19990..20000);
}

#[test]
fn shared_terminal_fixture_preserves_metric_and_history_selection() {
    let mut a = crate::ui::tests::populated_dashboard().0;
    let mut s = Scene::new(1440., 900., 1., 7.8);
    s.layout(&mut a);
    assert_eq!(s.plots[0].count, a.history.ipc.len());
    let tip = s.copy_text(Some((s.hits.len(), 0)));
    assert!(tip.contains("Sample 1 /"));
    assert!(s
        .hits
        .iter()
        .any(|h| h.action == Action::Metric("DRAM Demand")));
    a.active_tab = Tab::UPipe;
    a.pipeline_selected = tab_pipeline::BE_ID;
    a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
    let mut detail = Scene::new(1440., 900., 1., 7.8);
    detail.layout(&mut a);
    assert_eq!(detail.plots.len(), 1);
    assert_eq!(detail.plots[0].lines.len(), 2);
    assert!(detail.plots[0].rect.2 > 1300.);
    a.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::empty()));
    assert_eq!(a.overview_detail, None);
}

#[test]
fn keyboard_preserves_case_and_modal_shortcuts() {
    for (name, expected) in [
        ("tab", KeyCode::Tab),
        ("shift-tab", KeyCode::BackTab),
        ("shift-m", KeyCode::Char('M')),
        ("shift-/", KeyCode::Char('?')),
        ("shift-[", KeyCode::Char('{')),
        ("space", KeyCode::Char(' ')),
        ("escape", KeyCode::Esc),
        ("pageup", KeyCode::PageUp),
        ("pagedown", KeyCode::PageDown),
    ] {
        let k = gpui::Keystroke::parse(name).unwrap();
        assert_eq!(translate(&k).unwrap().code, expected, "{name}");
    }
    let mut a = fixture();
    for modal in [ModalKind::Affinity, ModalKind::IfeoConfirm] {
        a.open_modal = Some(modal);
        assert!(needs_review(&a, KeyCode::Char('y')));
        assert!(needs_review(&a, KeyCode::Char('Y')));
        assert!(!needs_review(&a, KeyCode::Esc));
    }
    a.open_modal = Some(ModalKind::PmcContention);
    assert!(needs_review(&a, KeyCode::Enter));
    assert!(!needs_review(&a, KeyCode::Char('n')));
}

#[test]
fn held_worker_ticks_do_not_duplicate_history_or_create_fake_values() {
    let mut a = fixture();
    let previous = a.history.ipc.len();
    let mut held = a.snapshot.clone();
    held.pmu_held = true;
    a.apply_worker_event(WorkerEvent::Snapshot(Box::new(held)));
    let mut scene = Scene::new(1440., 900., 1., 7.8);
    scene.layout(&mut a);
    assert_eq!(scene.plots[0].count, previous);
    assert_eq!(value(None), "N/A");
    assert_eq!(value(Some(f64::INFINITY)), "N/A");
    assert_eq!(value(Some(0.)), "0.00");
}

/// CPU-only replay. Excludes GPU submission, native text shaping and the live sampler.
#[test]
#[ignore = "manual timing, run with --ignored --nocapture"]
fn measure_dashboard_layout() {
    use std::{hint::black_box, time::Instant};
    let (mut a, _) = crate::ui::tests::populated_dashboard();
    for tab in [Tab::Overview, Tab::UPipe, Tab::Cache] {
        a.active_tab = tab;
        let mut times = Vec::with_capacity(256);
        for i in 0..272 {
            let start = Instant::now();
            let mut s = Scene::new(1920., 1080., 1., 7.8);
            s.layout(black_box(&mut a));
            black_box(s);
            if i >= 16 {
                times.push(start.elapsed());
            }
        }
        times.sort_unstable();
        println!(
            "{}  1920x1080 layout and paths   median {:?}   p95 {:?}",
            tab.label(),
            times[128],
            times[243]
        );
    }
}

#[test]
fn training_layout_keeps_all_tabs_and_telemetry_intact() {
    let (mut app, _) = crate::ui::tests::populated_dashboard();
    let count = app.history.ipc.len();
    for tab in Tab::ALL {
        app.active_tab = tab;
        for i in 0..4 {
            train_frame(&mut app, i);
        }
        assert_eq!(app.active_tab, tab);
        assert_eq!(app.history.ipc.len(), count);
        assert!(!app.should_quit);
    }
}

#[test]
fn ccx_strip_matches_tui_scope_controls_across_sizes() {
    use zen2top_platform::core::metrics::{CcxSummary, SmtPair, SmtPairState};
    let (mut a, _) = crate::ui::tests::populated_dashboard();
    a.ccx_open = true;
    a.snapshot.ccx_summary = vec![
        CcxSummary {
            ccx_id: 0,
            cpu_count: 6,
            ipc: Some(1.42),
            eff_ghz: Some(4.15),
            l3_hit_pct: Some(91.4),
            l3_lat_cyc: Some(198.0),
            l3_lat_ns: Some(48.0),
            dram_mpki: Some(1.85),
            c0_pct: Some(74.0),
        },
        CcxSummary {
            ccx_id: 1,
            cpu_count: 6,
            ipc: Some(0.62),
            eff_ghz: Some(3.85),
            l3_hit_pct: Some(78.2),
            l3_lat_cyc: Some(285.0),
            l3_lat_ns: Some(74.0),
            dram_mpki: Some(4.12),
            c0_pct: Some(35.0),
        },
    ];
    a.snapshot.smt_pairs = (0..6)
        .map(|i| SmtPair {
            core_index: i,
            cpu_a: i * 2,
            cpu_b: i * 2 + 1,
            ipc_a: Some(1.3 + i as f64 * 0.1),
            ipc_b: if i % 2 == 0 { Some(0.95) } else { None },
            c0_a: Some(68.0),
            c0_b: Some(if i % 2 == 0 { 42.0 } else { 1.0 }),
            state: if i % 2 == 0 {
                SmtPairState::BothActive
            } else {
                SmtPairState::SingleThread
            },
        })
        .collect();
    a.core_scope = CoreScopeFilter::Ccx(0);

    for (w, h, z) in [
        (890., 525., 0.8),
        (960., 600., 1.),
        (1440., 900., 1.),
        (1920., 1080., 1.25),
    ] {
        let mut s = Scene::new(w, h, z, 7.8);
        s.layout(&mut a);
        assert!(s.hits.iter().all(|hit| {
            hit.rect.2 > 0.
                && hit.rect.3 > 0.
                && hit.rect.0 >= 0.
                && hit.rect.1 >= 0.
                && hit.rect.0 + hit.rect.2 <= w + 0.5
                && hit.rect.1 + hit.rect.3 <= h + 0.5
        }));
        assert!(s
            .hits
            .iter()
            .any(|h| h.action == Action::Scope(CoreScopeFilter::All)));
        assert!(s
            .hits
            .iter()
            .any(|h| h.action == Action::Scope(CoreScopeFilter::Ccx(0))));
        assert!(s
            .hits
            .iter()
            .any(|h| h.action == Action::Scope(CoreScopeFilter::Ccx(1))));
        assert!(s.hits.iter().any(|h| matches!(
            h.action,
            Action::Scope(CoreScopeFilter::PhysicalCore { .. })
        )));
        assert!(s
            .hits
            .iter()
            .any(|h| h.action == Action::Scope(CoreScopeFilter::LogicalCpu(0))));
    }
}

#[test]
fn dispatch_panels_render_opposing_stalls_slots_and_backend_queues() {
    let (mut a, _) = crate::ui::tests::populated_dashboard();
    let m = &mut a.snapshot.core_metrics;
    m.pipeline_stalls.frontend_pct = Some(28.0);
    m.pipeline_stalls.backend_lower_pct = Some(41.0);
    m.pipeline_stalls.backend_upper_pct = Some(56.0);
    m.pipeline_stalls.flush_slots_pct = Some(6.5);
    m.pipeline_stalls.undispatched_slots_pct = Some(58.5);
    m.retiring.valid = true;
    m.retiring.exact = true;
    m.retiring.pct = 35.0;
    m.backend_queues6.retire_pct = Some(48.0);
    m.backend_queues6.alu_pct = Some(24.0);
    m.backend_queues6.fp_sched_pct = Some(14.0);
    m.backend_queues6.load_queue_pct = Some(32.0);
    m.backend_queues6.store_queue_pct = Some(8.0);
    m.backend_queues6.prf_pct = Some(5.0);

    for (w, h) in [(1440., 900.), (1920., 1080.)] {
        let mut s = Scene::new(w, h, 1., 7.8);
        s.layout(&mut a);
        assert!(s.shapes.iter().any(|d| matches!(d, Draw::Hatch(..))));
        for metric in [
            "Frontend queue empty",
            "Backend token stalls (lower)",
            "Backend token stalls (upper)",
            "Retiring",
            "Flushed slots",
            "Undispatched slots",
            "Retire / ROB stall",
            "Integer / AGU scheduler stall",
            "FP scheduler stall",
            "Load queue stall",
            "Store queue stall",
            "Integer physical register stall",
        ] {
            assert!(
                s.hits.iter().any(|h| h.action == Action::Metric(metric)),
                "missing hit target for {metric} at {w}x{h}"
            );
        }
        assert!(s.hits.iter().all(|hit| {
            hit.rect.2 > 0.
                && hit.rect.3 > 0.
                && hit.rect.0 + hit.rect.2 <= w + 0.5
                && hit.rect.1 + hit.rect.3 <= h + 0.5
        }));
    }
}

#[test]
fn window_defaults_select_kitchen_sink_unless_overridden() {
    let mut cli = crate::Cli::try_parse_from(["zen2top-window"]).unwrap();
    apply_window_defaults(&mut cli);
    assert_eq!(cli.preset.as_deref(), Some("kitchen-sink"));

    let mut explicit_preset =
        crate::Cli::try_parse_from(["zen2top-window", "--preset", "balanced"]).unwrap();
    apply_window_defaults(&mut explicit_preset);
    assert_eq!(explicit_preset.preset.as_deref(), Some("balanced"));

    let mut explicit_packs =
        crate::Cli::try_parse_from(["zen2top-window", "--packs", "Branches"]).unwrap();
    apply_window_defaults(&mut explicit_packs);
    assert_eq!(explicit_packs.preset, None);

    let mut explicit_config =
        crate::Cli::try_parse_from(["zen2top-window", "--config", "custom.toml"]).unwrap();
    apply_window_defaults(&mut explicit_config);
    assert_eq!(explicit_config.preset, None);
}

#[test]
fn dispatch_stalls_and_upipe_use_shaded_band_not_two_be_lines() {
    let (mut a, _) = crate::ui::tests::populated_dashboard();
    for i in 0..24 {
        a.history.push_overview(&[
            ("Frontend queue empty", Some(22.0 + (i % 5) as f64)),
            ("Backend token stalls (lower)", Some(15.0 + (i % 4) as f64)),
            ("Backend token stalls (upper)", Some(28.0 + (i % 6) as f64)),
        ]);
    }

    // Overview: FE line + BE lower line + shaded FillPath band (no orange upper trace).
    let mut ov = Scene::new(1440., 900., 1., 7.8);
    ov.layout(&mut a);
    assert!(
        ov.shapes.iter().any(|d| matches!(d, Draw::FillPath(..))),
        "expected shaded FillPath band on Overview FE/BE plot"
    );
    assert!(
        !ov.shapes
            .iter()
            .any(|d| matches!(d, Draw::Trace(_, c) if *c == T::ORANGE)),
        "Overview must not stroke BE upper as a separate orange line"
    );

    // uPipe BE detail: shaded FillPath band, no orange trace, preserves 2 vectors for hover.
    a.active_tab = Tab::UPipe;
    a.pipeline_selected = tab_pipeline::BE_ID;
    a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
    let mut detail = Scene::new(1440., 900., 1., 7.8);
    detail.layout(&mut a);
    assert_eq!(detail.plots.len(), 1);
    assert_eq!(detail.plots[0].lines.len(), 2);
    assert!(
        detail
            .shapes
            .iter()
            .any(|d| matches!(d, Draw::FillPath(..))),
        "expected shaded FillPath band on uPipe BE detail plot"
    );
    assert!(
        !detail
            .shapes
            .iter()
            .any(|d| matches!(d, Draw::Trace(_, c) if *c == T::ORANGE)),
        "uPipe BE detail must not stroke BE upper as a separate orange line"
    );
}

#[test]
fn cache_tab_renders_three_column_hardware_flow_cards_and_hatched_hwpf() {
    let (mut a, _) = crate::ui::tests::populated_dashboard();
    a.active_tab = Tab::Cache;
    a.snapshot.core_counters.l2_pf_l3 = 180.0;
    a.snapshot.core_counters.l2_pf_dram = 60.0;
    a.snapshot.core_counters.dc_hwpf_l3 = 140.0;
    a.snapshot.core_counters.dc_hwpf_dram = 50.0;

    for (w, h, z) in [(890., 525., 0.8), (1440., 900., 1.), (1920., 1080., 1.25)] {
        let mut s = Scene::new(w, h, z, 7.8);
        s.layout(&mut a);
        let quad_count = s
            .shapes
            .iter()
            .filter(|d| matches!(d, Draw::BoxQuad { .. }))
            .count();
        assert!(
            quad_count >= 5,
            "expected Cache 3-column flow cards and plot wells at {w}x{h}, got {quad_count}"
        );
        assert!(
            s.shapes.iter().any(|d| matches!(d, Draw::Hatch(..))),
            "expected hatched HWPF bars on Cache tab at {w}x{h}"
        );
        assert_eq!(
            s.plots.len(),
            2,
            "expected DRAM MPKI and L3 latency plots on Cache tab at {w}x{h}"
        );
        assert!(s.hits.iter().all(|hit| {
            hit.rect.2 > 0.
                && hit.rect.3 > 0.
                && hit.rect.0 >= 0.
                && hit.rect.1 >= 0.
                && hit.rect.0 + hit.rect.2 <= w + 0.5
                && hit.rect.1 + hit.rect.3 <= h + 0.5
        }));
    }
}
