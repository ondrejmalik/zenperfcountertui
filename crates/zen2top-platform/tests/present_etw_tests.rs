#![cfg(windows)]

use std::{
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Condvar, Mutex,
    },
    time::Duration,
};

use zen2top_platform::{
    core::{config::Zen2Config, diagnostics::DiagnosticCpu, packs::MetricPack},
    headless::{run_no_pmu_capture, CaptureRequest, PresentEtwSummary, Win32EtwSummary},
    win32::present_etw::{
        classify_flip_model, is_session_active, parse_present_event, qpc_ticks_to_ms,
        FlipClassification, ParsedPresentEvent, PresentEtwError, PresentEtwMonitor,
        PresentEventSink, PresentProvider, PresentSessionDriver, PresentTracker,
        SpikeTelemetrySample, DXGI_PRESENT_START_ID, DXGI_PRESENT_TEST_FLAG,
        DXGKRNL_PRESENT_HISTORY_DETAILED_ID, DXGKRNL_PRESENT_HISTORY_START_ID,
        DXGKRNL_PRESENT_INFO_ID, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS,
        ERROR_NO_SYSTEM_RESOURCES, ERROR_SUCCESS,
    },
};

const QPC_FREQ: f64 = 10_000_000.0; // 10 MHz standard Windows QPC
const TICKS_PER_MS: i64 = 10_000;

fn dxgi_payload(swapchain: u64, flags: u32) -> [u8; 12] {
    let mut buf = [0u8; 12];
    buf[0..8].copy_from_slice(&swapchain.to_le_bytes());
    buf[8..12].copy_from_slice(&flags.to_le_bytes());
    buf
}

fn dxgkrnl_history_payload(adapter: u64, token: u64, model: u32) -> [u8; 20] {
    let mut buf = [0u8; 20];
    buf[0..8].copy_from_slice(&adapter.to_le_bytes());
    buf[8..16].copy_from_slice(&token.to_le_bytes());
    buf[16..20].copy_from_slice(&model.to_le_bytes());
    buf
}

#[test]
fn parses_dxgi_and_dxgkrnl_events_and_filters_test_presents() {
    let normal = dxgi_payload(0x1234, 0);
    assert_eq!(
        parse_present_event(PresentProvider::Dxgi, DXGI_PRESENT_START_ID, 1000, &normal),
        Some(ParsedPresentEvent::DxgiPresent {
            timestamp_qpc: 1000
        })
    );

    // DXGI_PRESENT_TEST must be ignored so probing calls do not distort frametime.
    let test_flag = dxgi_payload(0x1234, DXGI_PRESENT_TEST_FLAG);
    assert_eq!(
        parse_present_event(
            PresentProvider::Dxgi,
            DXGI_PRESENT_START_ID,
            2000,
            &test_flag
        ),
        None
    );
    let combined_test_flag = dxgi_payload(0x1234, DXGI_PRESENT_TEST_FLAG | 0x0200);
    assert_eq!(
        parse_present_event(
            PresentProvider::Dxgi,
            DXGI_PRESENT_START_ID,
            2000,
            &combined_test_flag
        ),
        None
    );

    // Truncated DXGI payload must not panic.
    assert_eq!(
        parse_present_event(PresentProvider::Dxgi, DXGI_PRESENT_START_ID, 3000, &[0; 4]),
        Some(ParsedPresentEvent::DxgiPresent {
            timestamp_qpc: 3000
        })
    );

    // DxgKrnl PresentHistory_Start (171) & PresentHistoryDetailed_Start (215).
    let hw_flip = dxgkrnl_history_payload(1, 2, 8);
    assert_eq!(
        parse_present_event(
            PresentProvider::DxgKrnl,
            DXGKRNL_PRESENT_HISTORY_START_ID,
            4000,
            &hw_flip
        ),
        Some(ParsedPresentEvent::DxgKrnlPresentHistory {
            timestamp_qpc: 4000,
            flip_model: Some(8),
        })
    );
    let composed_flip = dxgkrnl_history_payload(1, 2, 2);
    assert_eq!(
        parse_present_event(
            PresentProvider::DxgKrnl,
            DXGKRNL_PRESENT_HISTORY_DETAILED_ID,
            5000,
            &composed_flip
        ),
        Some(ParsedPresentEvent::DxgKrnlPresentHistory {
            timestamp_qpc: 5000,
            flip_model: Some(2),
        })
    );

    // Truncated DxgKrnl history payload yields `flip_model: None` without panicking.
    assert_eq!(
        parse_present_event(
            PresentProvider::DxgKrnl,
            DXGKRNL_PRESENT_HISTORY_START_ID,
            6000,
            &[0; 12]
        ),
        Some(ParsedPresentEvent::DxgKrnlPresentHistory {
            timestamp_qpc: 6000,
            flip_model: None,
        })
    );

    // DxgKrnl Present_Info (184) fallback and unrelated IDs.
    assert_eq!(
        parse_present_event(PresentProvider::DxgKrnl, DXGKRNL_PRESENT_INFO_ID, 7000, &[]),
        Some(ParsedPresentEvent::DxgKrnlPresentInfo {
            timestamp_qpc: 7000
        })
    );
    assert_eq!(
        parse_present_event(PresentProvider::Dxgi, 999, 8000, &normal),
        None
    );
    assert_eq!(
        parse_present_event(PresentProvider::DxgKrnl, 999, 8000, &hw_flip),
        None
    );
}

#[test]
fn classifies_all_known_flip_models() {
    assert_eq!(
        classify_flip_model(1),
        Some(FlipClassification {
            label: "Composed: Copy with CPU GDI",
            composed: true,
        })
    );
    assert_eq!(
        classify_flip_model(2),
        Some(FlipClassification {
            label: "Composed: Flip",
            composed: true,
        })
    );
    assert_eq!(
        classify_flip_model(3),
        Some(FlipClassification {
            label: "Composed: Copy with GPU GDI",
            composed: true,
        })
    );
    assert_eq!(
        classify_flip_model(4),
        Some(FlipClassification {
            label: "Composed: Copy with GPU GDI",
            composed: true,
        })
    );
    assert_eq!(
        classify_flip_model(6),
        Some(FlipClassification {
            label: "Composed: Copy with CPU GDI",
            composed: true,
        })
    );
    assert_eq!(
        classify_flip_model(7),
        Some(FlipClassification {
            label: "Hardware: Independent Flip",
            composed: false,
        })
    );
    assert_eq!(
        classify_flip_model(8),
        Some(FlipClassification {
            label: "Hardware: Independent Flip",
            composed: false,
        })
    );
    assert_eq!(classify_flip_model(0), None);
    assert_eq!(classify_flip_model(99), None);
}

#[test]
fn computes_exact_frametime_percentiles_and_dxgi_priority() {
    let mut tracker = PresentTracker::new(QPC_FREQ);

    // First emit 101 DXGI timestamps producing 100 intervals: 1.0 ms .. 100.0 ms.
    let mut ts_ms = 1_000i64;
    tracker.record_event(ParsedPresentEvent::DxgiPresent {
        timestamp_qpc: ts_ms * TICKS_PER_MS,
    });
    for dt in 1..=100i64 {
        ts_ms += dt;
        tracker.record_event(ParsedPresentEvent::DxgiPresent {
            timestamp_qpc: ts_ms * TICKS_PER_MS,
        });
        // Simultaneous DxgKrnl history event must update flip mode without double-counting frames.
        tracker.record_event(ParsedPresentEvent::DxgKrnlPresentHistory {
            timestamp_qpc: (ts_ms * TICKS_PER_MS) + 500,
            flip_model: Some(8),
        });
    }

    assert_eq!(tracker.frame_count(), 100);
    let summary = tracker.snapshot().expect("100 frames should summarize");
    assert!((summary.frametime_avg_ms - 50.5).abs() < 1e-6);
    assert!((summary.fps - (1000.0 / 50.5)).abs() < 1e-4);
    assert!((summary.frametime_p50_ms - 50.5).abs() < 1e-6);
    assert!((summary.frametime_p95_ms - 95.05).abs() < 1e-6);
    assert!((summary.frametime_p99_ms - 99.01).abs() < 1e-6);
    assert!((summary.frametime_p999_ms - 99.901).abs() < 1e-6);
    assert!((summary.fps_1pct_low - (1000.0 / summary.frametime_p99_ms)).abs() < 1e-4);
    assert!((summary.fps_01pct_low - (1000.0 / summary.frametime_p999_ms)).abs() < 1e-4);
    assert_eq!(summary.flip_mode, "Hardware: Independent Flip");
    assert_eq!(summary.composed_flip_pct, Some(0.0));
    assert_eq!(summary.degraded_reason, None);
}

#[test]
fn dxgkrnl_fallback_tracks_frames_and_rejects_stale_windows() {
    let mut tracker = PresentTracker::new(QPC_FREQ);
    let mut ts_ms = 5_000i64;
    for _ in 0..10 {
        tracker.record_event(ParsedPresentEvent::DxgKrnlPresentHistory {
            timestamp_qpc: ts_ms * TICKS_PER_MS,
            flip_model: Some(2),
        });
        ts_ms += 16;
    }

    let last_ms = (ts_ms - 16) as u64;
    let fresh = tracker
        .snapshot_at(last_ms + 1_000, 3_000)
        .expect("recent frames within 3s should be fresh");
    assert!((fresh.frametime_avg_ms - 16.0).abs() < 1e-6);
    assert_eq!(fresh.flip_mode, "Composed: Flip");
    assert_eq!(fresh.composed_flip_pct, Some(100.0));

    // Stale > 3s must return None (never fake stale FPS).
    assert!(tracker.snapshot_at(last_ms + 3_001, 3_000).is_none());
}

#[test]
fn spike_correlator_matches_1s_window_and_rejects_out_of_window_events() {
    let mut tracker = PresentTracker::new(QPC_FREQ);

    // 15 steady 60 FPS frames (~16ms) from t=4000ms..4240ms, then steady up to t=5350ms.
    let mut ts_ms = 4_000i64;
    tracker.record_event(ParsedPresentEvent::DxgiPresent {
        timestamp_qpc: ts_ms * TICKS_PER_MS,
    });
    while ts_ms < 5_350 {
        ts_ms += 16;
        tracker.record_event(ParsedPresentEvent::DxgiPresent {
            timestamp_qpc: ts_ms * TICKS_PER_MS,
        });
    }
    // Inject a 45ms frame spike finishing at t=5395ms (bucket 5s).
    ts_ms += 45;
    let spike_ts_ms = ts_ms as u64;
    tracker.record_event(ParsedPresentEvent::DxgiPresent {
        timestamp_qpc: ts_ms * TICKS_PER_MS,
    });

    // Without any telemetry buckets, correlator must honestly report no aligned telemetry.
    let no_telem = tracker.snapshot().unwrap();
    assert_eq!(no_telem.spike_correlations.len(), 1);
    assert_eq!(no_telem.spike_correlations[0].0, spike_ts_ms / 1_000);
    assert!((no_telem.spike_correlations[0].1 - 45.0).abs() < 0.01);
    assert!(
        no_telem.spike_correlations[0]
            .2
            .contains("no aligned telemetry"),
        "unexpected label: {}",
        no_telem.spike_correlations[0].2
    );

    // Add OUT-OF-WINDOW telemetry spikes: one 3s in the past, one 2s in the future!
    let mut past_bucket = SpikeTelemetrySample::from_interval(2_000, 1_000);
    past_bucket.max_hot_core_dpc_irq_pct = Some(18.5);
    past_bucket.hard_page_faults_per_sec = Some(80.0);
    tracker.record_telemetry_sample(past_bucket);

    let mut future_bucket = SpikeTelemetrySample::from_interval(8_000, 1_000);
    future_bucket.disk_read_mb_s = Some(320.0);
    future_bucket.gpu_3d_pct = Some(99.0);
    tracker.record_telemetry_sample(future_bucket);

    // Still must NOT correlate with past or future buckets!
    let still_unaligned = tracker.snapshot().unwrap();
    assert!(
        still_unaligned.spike_correlations[0]
            .2
            .contains("no aligned telemetry"),
        "out-of-window buckets leaked into correlation: {}",
        still_unaligned.spike_correlations[0].2
    );

    // Add a CLEAN in-window bucket covering [5000, 6000].
    let mut clean_bucket = SpikeTelemetrySample::from_interval(6_000, 1_000);
    clean_bucket.max_hot_core_dpc_irq_pct = Some(0.4);
    clean_bucket.gpu_3d_pct = Some(42.0);
    clean_bucket.hard_page_faults_per_sec = Some(0.0);
    tracker.record_telemetry_sample(clean_bucket);

    let clean_snap = tracker.snapshot().unwrap();
    assert!(
        clean_snap.spike_correlations[0]
            .2
            .contains("uncorrelated (1s window clean)"),
        "clean 1s window should not fabricate a cause: {}",
        clean_snap.spike_correlations[0].2
    );

    // Now add an IN-WINDOW anomaly (sub-second sample inside [spike - 1000, spike]).
    let mut causal_sample = SpikeTelemetrySample::from_interval(spike_ts_ms - 100, 250);
    causal_sample.max_hot_core_dpc_irq_pct = Some(11.4);
    causal_sample.hard_page_faults_per_sec = Some(35.0);
    causal_sample.dram_lat_ns = Some(128.0);
    causal_sample.ctx_sw_per_sec = Some(62_000.0);
    causal_sample.sync_wait_pct = Some(55.0);
    causal_sample.disk_read_mb_s = Some(120.0);
    causal_sample.soft_page_faults_per_sec = Some(3_400.0);
    causal_sample.gpu_3d_pct = Some(f64::NAN); // Non-finite must be safely ignored.
    tracker.record_telemetry_sample(causal_sample);

    let correlated = tracker.snapshot().unwrap();
    let reason = &correlated.spike_correlations[0].2;
    for expected in [
        "DPC/IRQ 11.4%",
        "HardPF 35/s",
        "DRAM lat 128ns",
        "CtxSw 62k/s + SyncWait 55%",
        "Disk R/W 120/0 MB/s",
        "SoftPF 3400/s",
    ] {
        assert!(
            reason.contains(expected),
            "missing '{expected}' in '{reason}'"
        );
    }
    assert!(!reason.contains("GPU 3D"));
}

#[test]
fn spike_correlator_enforces_exact_1000ms_point_window_boundaries() {
    let build_with_point = |point_ts_ms: u64| -> String {
        let mut tracker = PresentTracker::new(QPC_FREQ);
        let mut ts_ms = 9_000i64;
        tracker.record_event(ParsedPresentEvent::DxgiPresent {
            timestamp_qpc: ts_ms * TICKS_PER_MS,
        });
        for _ in 0..10 {
            ts_ms += 16;
            tracker.record_event(ParsedPresentEvent::DxgiPresent {
                timestamp_qpc: ts_ms * TICKS_PER_MS,
            });
        }
        // Spike finishes at `spike_ts_ms`.
        ts_ms += 40;
        tracker.record_event(ParsedPresentEvent::DxgiPresent {
            timestamp_qpc: ts_ms * TICKS_PER_MS,
        });
        let mut pt = SpikeTelemetrySample::at_point(point_ts_ms);
        pt.max_hot_core_dpc_irq_pct = Some(14.0);
        tracker.record_telemetry_sample(pt);
        tracker.snapshot().unwrap().spike_correlations[0].2.clone()
    };

    // Spike finishes at 9000 + 160 + 40 = 9200 ms.
    let spike_end = 9_200u64;
    // Exactly 1000ms before spike -> in window.
    assert!(build_with_point(spike_end - 1_000).contains("DPC/IRQ 14.0%"));
    // Exactly at spike timestamp -> in window.
    assert!(build_with_point(spike_end).contains("DPC/IRQ 14.0%"));
    // 1001ms before spike -> OUT of 1s window!
    assert!(!build_with_point(spike_end - 1_001).contains("DPC/IRQ"));
    // 1ms AFTER spike -> future event, OUT of causal window!
    assert!(!build_with_point(spike_end + 1).contains("DPC/IRQ"));
}

#[test]
fn steady_30fps_does_not_false_trigger_spikes_and_rings_stay_bounded() {
    let mut tracker = PresentTracker::new(QPC_FREQ);
    let mut ts_ms = 1_000i64;
    tracker.record_event(ParsedPresentEvent::DxgiPresent {
        timestamp_qpc: ts_ms * TICKS_PER_MS,
    });
    // First 8 frames at 16ms to establish normal baseline, then test steady 30fps separately.
    let mut steady30 = PresentTracker::new(QPC_FREQ);
    steady30.record_event(ParsedPresentEvent::DxgiPresent {
        timestamp_qpc: ts_ms * TICKS_PER_MS,
    });
    for _ in 0..40 {
        ts_ms += 33;
        steady30.record_event(ParsedPresentEvent::DxgiPresent {
            timestamp_qpc: ts_ms * TICKS_PER_MS,
        });
    }
    // After the initial 8-frame warmup window settles at 33ms, subsequent 33ms frames are steady;
    // inject a real 70ms hitch and confirm it IS detected.
    let before_hitch = steady30.spike_count();
    ts_ms += 33;
    steady30.record_event(ParsedPresentEvent::DxgiPresent {
        timestamp_qpc: ts_ms * TICKS_PER_MS,
    });
    assert_eq!(
        steady30.spike_count(),
        before_hitch,
        "steady 30fps frame must not be classified as a spike"
    );
    ts_ms += 70;
    steady30.record_event(ParsedPresentEvent::DxgiPresent {
        timestamp_qpc: ts_ms * TICKS_PER_MS,
    });
    assert_eq!(steady30.spike_count(), before_hitch + 1);

    // Bounded ring test: push 2000 frames with periodic spikes and 100 telemetry buckets.
    let mut ts = 10_000i64;
    for i in 0..2_000 {
        ts += if i % 40 == 39 { 45 } else { 10 };
        tracker.record_event(ParsedPresentEvent::DxgiPresent {
            timestamp_qpc: ts * TICKS_PER_MS,
        });
    }
    for i in 0..100u64 {
        tracker.record_telemetry_sample(SpikeTelemetrySample::from_interval(1_000 + i * 100, 100));
    }
    assert_eq!(tracker.frame_count(), 1024);
    assert!(tracker.spike_count() <= 32);
    assert_eq!(tracker.telemetry_bucket_count(), 64);
    assert_eq!(qpc_ticks_to_ms(25 * TICKS_PER_MS, QPC_FREQ), 25);
}

#[test]
fn spike_correlation_is_invariant_to_async_arrival_order_and_supports_present_info_fallback() {
    let run_order = |telemetry_first: bool| -> PresentEtwSummary {
        let mut tracker = PresentTracker::new(QPC_FREQ);
        let mut sample = SpikeTelemetrySample::from_interval(6_000, 1_000);
        sample.max_hot_core_dpc_irq_pct = Some(10.5);
        if telemetry_first {
            tracker.record_telemetry_sample(sample.clone());
        }
        let mut ts_ms = 5_000i64;
        tracker.record_event(ParsedPresentEvent::DxgKrnlPresentInfo {
            timestamp_qpc: ts_ms * TICKS_PER_MS,
        });
        for _ in 0..10 {
            ts_ms += 16;
            tracker.record_event(ParsedPresentEvent::DxgKrnlPresentInfo {
                timestamp_qpc: ts_ms * TICKS_PER_MS,
            });
        }
        ts_ms += 44;
        tracker.record_event(ParsedPresentEvent::DxgKrnlPresentInfo {
            timestamp_qpc: ts_ms * TICKS_PER_MS,
        });
        if !telemetry_first {
            tracker.record_telemetry_sample(sample);
        }
        tracker
            .snapshot()
            .expect("Present_Info fallback should summarize")
    };

    let before = run_order(true);
    let after = run_order(false);
    assert_eq!(before, after);
    assert_eq!(before.flip_mode, "DxgKrnl Present");
    assert_eq!(before.spike_correlations.len(), 1);
    assert!(before.spike_correlations[0].2.contains("DPC/IRQ 10.5%"));
}

type SyntheticRawEvent = (u32, PresentProvider, u16, i64, Vec<u8>);

struct MockDriverState {
    start_results: Mutex<Vec<Result<u64, u32>>>,
    enable_dxgi_result: Mutex<Result<(), u32>>,
    enable_dxgkrnl_result: Mutex<Result<(), u32>>,
    open_result: Mutex<Result<u64, u32>>,
    start_calls: AtomicUsize,
    stop_calls: AtomicUsize,
    open_calls: AtomicUsize,
    close_calls: AtomicUsize,
    process_entered: AtomicBool,
    process_exited: AtomicBool,
    closed: (Mutex<bool>, Condvar),
    sink: Mutex<Option<PresentEventSink>>,
    synthetic_events: Mutex<Vec<SyntheticRawEvent>>,
}

struct MockPresentDriver {
    state: Arc<MockDriverState>,
}

impl MockPresentDriver {
    fn new() -> (Arc<Self>, Arc<MockDriverState>) {
        let state = Arc::new(MockDriverState {
            start_results: Mutex::new(vec![Ok(101)]),
            enable_dxgi_result: Mutex::new(Ok(())),
            enable_dxgkrnl_result: Mutex::new(Ok(())),
            open_result: Mutex::new(Ok(202)),
            start_calls: AtomicUsize::new(0),
            stop_calls: AtomicUsize::new(0),
            open_calls: AtomicUsize::new(0),
            close_calls: AtomicUsize::new(0),
            process_entered: AtomicBool::new(false),
            process_exited: AtomicBool::new(false),
            closed: (Mutex::new(false), Condvar::new()),
            sink: Mutex::new(None),
            synthetic_events: Mutex::new(Vec::new()),
        });
        (
            Arc::new(Self {
                state: Arc::clone(&state),
            }),
            state,
        )
    }
}

impl PresentSessionDriver for MockPresentDriver {
    fn start_trace(&self, _session_name: &str) -> Result<u64, u32> {
        self.state.start_calls.fetch_add(1, Ordering::SeqCst);
        let mut results = self.state.start_results.lock().unwrap();
        if results.len() > 1 {
            results.remove(0)
        } else {
            results.first().copied().unwrap_or(Ok(101))
        }
    }

    fn enable_provider(&self, _session_handle: u64, provider: PresentProvider) -> Result<(), u32> {
        match provider {
            PresentProvider::Dxgi => *self.state.enable_dxgi_result.lock().unwrap(),
            PresentProvider::DxgKrnl => *self.state.enable_dxgkrnl_result.lock().unwrap(),
        }
    }

    fn open_consumer(&self, _session_name: &str, sink: &PresentEventSink) -> Result<u64, u32> {
        self.state.open_calls.fetch_add(1, Ordering::SeqCst);
        *self.state.sink.lock().unwrap() = Some(sink.clone());
        *self.state.open_result.lock().unwrap()
    }

    fn process_consumer(&self, _consumer_handle: u64) -> u32 {
        self.state.process_entered.store(true, Ordering::SeqCst);
        let sink = self.state.sink.lock().unwrap().clone();
        if let Some(sink) = sink {
            let events = self.state.synthetic_events.lock().unwrap().clone();
            // Wait briefly for target PID to be configured if synthetic events are queued.
            if !events.is_empty() {
                for _ in 0..200 {
                    if sink.target_pid() != 0 || sink.is_stopped() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
                for (pid, provider, event_id, ts, data) in events {
                    sink.push_raw_event(pid, provider, event_id, ts, &data);
                }
            }
        }
        let (lock, cvar) = &self.state.closed;
        let mut closed = lock.lock().unwrap();
        while !*closed {
            let (guard, _) = cvar
                .wait_timeout(closed, Duration::from_millis(50))
                .unwrap();
            closed = guard;
        }
        self.state.process_exited.store(true, Ordering::SeqCst);
        ERROR_SUCCESS
    }

    fn close_consumer(&self, _consumer_handle: u64) -> u32 {
        self.state.close_calls.fetch_add(1, Ordering::SeqCst);
        let (lock, cvar) = &self.state.closed;
        *lock.lock().unwrap() = true;
        cvar.notify_all();
        ERROR_SUCCESS
    }

    fn stop_trace(&self, _session_handle: u64, _session_name: &str) -> u32 {
        self.state.stop_calls.fetch_add(1, Ordering::SeqCst);
        ERROR_SUCCESS
    }
}

#[test]
fn end_to_end_synthetic_workload_correlates_spikes_and_tears_down_raii() {
    let (driver, state) = MockPresentDriver::new();
    let target_pid = 4242u32;
    let noise_pid = 9999u32;

    // Build a synthetic 60 FPS stream with one 48ms spike at t=10_400ms + noise PID events.
    let mut events = Vec::new();
    let mut ts_ms = 10_000i64;
    for i in 0..25 {
        let dt = if i == 20 { 48 } else { 16 };
        ts_ms += dt;
        // Target DXGI Present_Start
        events.push((
            target_pid,
            PresentProvider::Dxgi,
            DXGI_PRESENT_START_ID,
            ts_ms * TICKS_PER_MS,
            dxgi_payload(0xABCD, 0).to_vec(),
        ));
        // Target DXGI_PRESENT_TEST (must be filtered out)
        events.push((
            target_pid,
            PresentProvider::Dxgi,
            DXGI_PRESENT_START_ID,
            (ts_ms + 1) * TICKS_PER_MS,
            dxgi_payload(0xABCD, DXGI_PRESENT_TEST_FLAG).to_vec(),
        ));
        // Target DxgKrnl PresentHistory with Hardware Independent Flip (8)
        events.push((
            target_pid,
            PresentProvider::DxgKrnl,
            DXGKRNL_PRESENT_HISTORY_START_ID,
            ts_ms * TICKS_PER_MS + 200,
            dxgkrnl_history_payload(1, i as u64, 8).to_vec(),
        ));
        // Noise process huge spike + Composed Flip (must be completely ignored by PID filter)
        events.push((
            noise_pid,
            PresentProvider::Dxgi,
            DXGI_PRESENT_START_ID,
            (ts_ms + 500) * TICKS_PER_MS,
            dxgi_payload(0xDEAD, 0).to_vec(),
        ));
        events.push((
            noise_pid,
            PresentProvider::DxgKrnl,
            DXGKRNL_PRESENT_HISTORY_START_ID,
            (ts_ms + 500) * TICKS_PER_MS,
            dxgkrnl_history_payload(2, i as u64, 2).to_vec(),
        ));
    }
    *state.synthetic_events.lock().unwrap() = events;

    {
        let monitor =
            PresentEtwMonitor::start_with_driver("test-present-e2e".into(), QPC_FREQ, driver)
                .expect("mock monitor should start");
        assert!(monitor.dxgkrnl_enabled());
        assert_eq!(monitor.session_name(), "test-present-e2e");
        monitor.set_target_pid(Some(target_pid));

        // Feed an in-window telemetry spike at [10_000, 11_000] and an out-of-window spike at [2_000, 3_000].
        let mut out_of_window = SpikeTelemetrySample::from_interval(3_000, 1_000);
        out_of_window.disk_read_mb_s = Some(400.0);
        monitor.record_telemetry_sample(out_of_window);

        let mut in_window = SpikeTelemetrySample::from_interval(11_000, 1_000);
        in_window.max_hot_core_dpc_irq_pct = Some(9.6);
        in_window.gpu_3d_pct = Some(98.5);
        monitor.record_telemetry_sample(in_window);

        // Wait until the consumer thread has delivered the synthetic events.
        let mut snap = None;
        for _ in 0..100 {
            if let Some(s) = monitor.snapshot(Some(target_pid)) {
                if !s.spike_correlations.is_empty() {
                    snap = Some(s);
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let snap = snap.expect("synthetic workload should produce a live snapshot with spike");
        assert!(
            snap.fps > 50.0 && snap.fps < 70.0,
            "unexpected fps {}",
            snap.fps
        );
        assert!(snap.frametime_p50_ms > 15.0 && snap.frametime_p50_ms < 17.0);
        assert!(snap.frametime_p99_ms >= 35.0);
        assert_eq!(snap.flip_mode, "Hardware: Independent Flip");
        assert_eq!(snap.composed_flip_pct, Some(0.0));
        assert_eq!(snap.spike_correlations.len(), 1);
        let (_, spike_ms, reason) = &snap.spike_correlations[0];
        assert!((*spike_ms - 48.0).abs() < 0.01);
        assert!(reason.contains("DPC/IRQ 9.6%"), "missing DPC: {reason}");
        assert!(reason.contains("GPU 3D 98%"), "missing GPU: {reason}");
        assert!(
            !reason.contains("Disk"),
            "out-of-window Disk leaked: {reason}"
        );

        // Switching target PID must reset state immediately without leaking old PID frames.
        assert!(monitor.snapshot(Some(7777)).is_none());
    }

    // After Drop: session stopped, consumer closed, consumer thread exited cleanly.
    assert_eq!(state.start_calls.load(Ordering::SeqCst), 1);
    assert_eq!(state.stop_calls.load(Ordering::SeqCst), 1);
    assert_eq!(state.close_calls.load(Ordering::SeqCst), 1);
    assert!(state.process_entered.load(Ordering::SeqCst));
    assert!(state.process_exited.load(Ordering::SeqCst));
}

#[test]
fn graceful_degradation_and_raii_cleanup_on_all_error_paths() {
    // 1. ERROR_ACCESS_DENIED on StartTraceW.
    let (driver, state) = MockPresentDriver::new();
    *state.start_results.lock().unwrap() = vec![Err(ERROR_ACCESS_DENIED)];
    let err = PresentEtwMonitor::start_with_driver("denied".into(), QPC_FREQ, driver)
        .err()
        .expect("should fail");
    assert_eq!(err, PresentEtwError::AccessDenied);
    assert!(err.to_string().contains("access denied"));
    assert_eq!(state.stop_calls.load(Ordering::SeqCst), 0);

    // 2. ERROR_NO_SYSTEM_RESOURCES (64-session ETW cap).
    let (driver, state) = MockPresentDriver::new();
    *state.start_results.lock().unwrap() = vec![Err(ERROR_NO_SYSTEM_RESOURCES)];
    let err = PresentEtwMonitor::start_with_driver("limit".into(), QPC_FREQ, driver)
        .err()
        .expect("should fail");
    assert_eq!(err, PresentEtwError::SessionLimitReached);

    // 3. ERROR_ALREADY_EXISTS recovers cleanly via single stop + retry.
    let (driver, state) = MockPresentDriver::new();
    *state.start_results.lock().unwrap() = vec![Err(ERROR_ALREADY_EXISTS), Ok(555)];
    {
        let mut mon = PresentEtwMonitor::start_with_driver("stale".into(), QPC_FREQ, driver)
            .expect("retry after stale stop should succeed");
        assert_eq!(state.start_calls.load(Ordering::SeqCst), 2);
        assert_eq!(state.stop_calls.load(Ordering::SeqCst), 1);
        // Explicit stop() followed by Drop must be idempotent (only one teardown stop/close).
        mon.stop();
        assert_eq!(state.stop_calls.load(Ordering::SeqCst), 2);
        assert_eq!(state.close_calls.load(Ordering::SeqCst), 1);
    }
    assert_eq!(state.stop_calls.load(Ordering::SeqCst), 2);
    assert_eq!(state.close_calls.load(Ordering::SeqCst), 1);

    // 4. DXGI provider enable failure MUST roll back the started session (zero leak).
    let (driver, state) = MockPresentDriver::new();
    *state.enable_dxgi_result.lock().unwrap() = Err(ERROR_ACCESS_DENIED);
    let err = PresentEtwMonitor::start_with_driver("dxgi-fail".into(), QPC_FREQ, driver)
        .err()
        .expect("DXGI failure must abort start");
    assert_eq!(
        err,
        PresentEtwError::ProviderEnableFailed {
            provider: PresentProvider::Dxgi,
            code: ERROR_ACCESS_DENIED,
        }
    );
    assert_eq!(state.stop_calls.load(Ordering::SeqCst), 1);
    assert_eq!(state.open_calls.load(Ordering::SeqCst), 0);

    // 5. DxgKrnl provider enable failure is non-fatal (graceful degradation).
    let (driver, state) = MockPresentDriver::new();
    *state.enable_dxgkrnl_result.lock().unwrap() = Err(ERROR_ACCESS_DENIED);
    {
        let mon = PresentEtwMonitor::start_with_driver("dxgkrnl-degraded".into(), QPC_FREQ, driver)
            .expect("DXGI alone should still start cleanly");
        assert!(!mon.dxgkrnl_enabled());
    }
    assert_eq!(state.stop_calls.load(Ordering::SeqCst), 1);
    assert_eq!(state.close_calls.load(Ordering::SeqCst), 1);

    // 6. OpenTraceW failure MUST roll back the started session (zero leak).
    let (driver, state) = MockPresentDriver::new();
    *state.open_result.lock().unwrap() = Err(ERROR_ACCESS_DENIED);
    let err = PresentEtwMonitor::start_with_driver("open-fail".into(), QPC_FREQ, driver)
        .err()
        .expect("OpenTrace failure must abort start");
    assert_eq!(err, PresentEtwError::OpenTraceFailed(ERROR_ACCESS_DENIED));
    assert_eq!(state.stop_calls.load(Ordering::SeqCst), 1);
    assert_eq!(state.close_calls.load(Ordering::SeqCst), 0);

    // 7. Panic unwinding while holding monitor still executes RAII teardown.
    let (driver, state) = MockPresentDriver::new();
    let res = catch_unwind(AssertUnwindSafe(|| {
        let _mon = PresentEtwMonitor::start_with_driver("panic-raii".into(), QPC_FREQ, driver)
            .expect("should start");
        panic!("simulated consumer panic");
    }));
    assert!(res.is_err());
    assert_eq!(state.stop_calls.load(Ordering::SeqCst), 1);
    assert_eq!(state.close_calls.load(Ordering::SeqCst), 1);
    assert!(state.process_exited.load(Ordering::SeqCst));
}

#[test]
fn live_windows_etw_session_tears_down_cleanly_or_degrades_gracefully() {
    match PresentEtwMonitor::start_checked() {
        Ok(mon) => {
            let session_name = mon.session_name().to_string();
            assert_eq!(
                is_session_active(&session_name),
                Some(true),
                "started ETW session should be active in Windows kernel"
            );
            drop(mon);
            assert_eq!(
                is_session_active(&session_name),
                Some(false),
                "dropped ETW session must be stopped with zero leak"
            );
        }
        Err(PresentEtwError::AccessDenied | PresentEtwError::SessionLimitReached) => {
            // Non-admin or exhausted ETW session slots: graceful degradation verified.
        }
        Err(other) => panic!("unexpected PresentEtwMonitor startup error: {other}"),
    }
}

#[test]
fn headless_report_round_trips_percentiles_and_preserves_legacy_serde_defaults() {
    // Legacy schema_version 1 JSON lacking newer percentile/status fields must deserialize cleanly.
    let legacy_json = r#"{
        "fps": 120.0,
        "frametime_avg_ms": 8.33,
        "frametime_p99_ms": 11.2,
        "frametime_p999_ms": 18.5,
        "flip_mode": "Hardware: Independent Flip",
        "composed_flip_pct": 0.0,
        "spike_correlations": [[5, 31.4, "DPC/IRQ 8.2%"]]
    }"#;
    let decoded: PresentEtwSummary = serde_json::from_str(legacy_json).unwrap();
    assert_eq!(decoded.fps, 120.0);
    assert_eq!(decoded.frametime_p50_ms, 0.0);
    assert_eq!(decoded.frametime_p95_ms, 0.0);
    assert_eq!(decoded.fps_1pct_low, 0.0);
    assert_eq!(decoded.degraded_reason, None);

    // End-to-end headless capture wiring propagates composed_flip_pct & spike_correlations.
    let mut win32 = Win32EtwSummary {
        available_metrics: vec![
            "cpu_topology".into(),
            "fps".into(),
            "frametime_avg_ms".into(),
            "frametime_spikes".into(),
            "flip_mode".into(),
        ],
        logical_cpus: Some(1),
        cpu_topology: vec![DiagnosticCpu {
            logical_cpu: 0,
            physical_core: 0,
            ccx: 0,
            c0_pct: 50.0,
            dpc_pct: Some(1.0),
            irq_pct: Some(0.5),
        }],
        present_etw: PresentEtwSummary {
            fps: 60.0,
            frametime_avg_ms: 16.6,
            frametime_p50_ms: 16.5,
            frametime_p95_ms: 17.8,
            frametime_p99_ms: 21.0,
            frametime_p999_ms: 42.0,
            fps_1pct_low: 47.6,
            fps_01pct_low: 23.8,
            flip_mode: "Composed: Flip".into(),
            composed_flip_pct: Some(92.0),
            spike_correlations: (1..=6)
                .map(|sec| (sec, 42.0, "DPC/IRQ 9.1%".into()))
                .collect(),
            degraded_reason: None,
        },
        ..Default::default()
    };
    // Leave top-level `composed_flip_pct` unset to verify fallback to `present_etw.composed_flip_pct`.
    win32.composed_flip_pct = None;

    let req = CaptureRequest {
        config: Zen2Config::default(),
        preset: "balanced".into(),
        packs: Some(vec![MetricPack::DcDemand]),
        interval_ms: Some(1000),
        duration_sec: 12,
        no_pmu: true,
        win32_etw: win32,
        win32_sample_count: 10,
        win32_window_ms: Some((0, 10_000)),
        ..Default::default()
    };

    let (exit_code, report) = run_no_pmu_capture(&req).expect("headless capture should succeed");
    assert_eq!(exit_code as i32, 0);
    assert!(report.advisor.evidence_gate_passed);
    assert!(
        report
            .advisor
            .findings
            .iter()
            .any(|f| f.rule_id == "win32.composed_flip"),
        "expected composed flip finding from present_etw.composed_flip_pct"
    );
    assert!(
        report
            .advisor
            .findings
            .iter()
            .any(|f| f.rule_id == "win32.frametime_spike_correlator"),
        "expected frametime spike finding from 6 correlated spikes"
    );
    assert_eq!(report.win32_etw.present_etw.frametime_p50_ms, 16.5);
    assert_eq!(report.win32_etw.present_etw.frametime_p95_ms, 17.8);
}
