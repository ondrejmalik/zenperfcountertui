//! Unit & integration tests for Issue #96 (`G-21`): live zero-PMC ETW
//! `SampledProfile` / `CSwitch` / `ReadyThread` / `StackWalk` profiler.

use std::{
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    thread,
    time::Duration,
};

use zen2top_platform::{
    etw::{
        is_kernel_va, next_profiler_session_name, parse_cswitch, parse_image_load,
        parse_ready_thread, parse_sampled_profile, parse_stack_walk, parse_thread_lifecycle,
        EtwProfiler, EtwProfilerConfig, EtwProfilerEngine, EtwProfilerStatus, EtwShared,
        EtwStartError, RawEventHeader, SessionControlOps, GUID_IMAGE_LOAD, GUID_PERFINFO,
        GUID_STACKWALK, GUID_THREAD, OPCODE_CSWITCH, OPCODE_IMAGE_LOAD, OPCODE_READY_THREAD,
        OPCODE_SAMPLED_PROFILE, OPCODE_STACKWALK, OPCODE_THREAD_DC_START, OPCODE_THREAD_END,
    },
    headless::{run_no_pmu_capture_with_symbols, CaptureRequest},
    symbols::{ModuleSymbols, RuntimeFunction, SymbolRange, SymbolTier, TieredSymbolResolver},
};

const QPC_FREQ: f64 = 10_000_000.0; // 10 MHz -> 10,000 ticks == 1.0 ms

fn make_sampled_profile_payload_64(ip: u64, tid: u32, count: u32) -> Vec<u8> {
    let mut buf = Vec::with_capacity(16);
    buf.extend_from_slice(&ip.to_le_bytes());
    buf.extend_from_slice(&tid.to_le_bytes());
    buf.extend_from_slice(&count.to_le_bytes());
    buf
}

fn make_cswitch_payload(new_tid: u32, old_tid: u32, wait_reason: u8, old_state: u8) -> Vec<u8> {
    let mut buf = vec![0u8; 24];
    buf[0..4].copy_from_slice(&new_tid.to_le_bytes());
    buf[4..8].copy_from_slice(&old_tid.to_le_bytes());
    buf[12] = wait_reason;
    buf[14] = old_state;
    buf
}

fn make_ready_thread_payload(readied_tid: u32) -> Vec<u8> {
    let mut buf = vec![0u8; 8];
    buf[0..4].copy_from_slice(&readied_tid.to_le_bytes());
    buf
}

fn make_stack_walk_payload_64(event_ts: u64, pid: u32, tid: u32, frames: &[u64]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(16 + frames.len() * 8);
    buf.extend_from_slice(&event_ts.to_le_bytes());
    buf.extend_from_slice(&pid.to_le_bytes());
    buf.extend_from_slice(&tid.to_le_bytes());
    for &va in frames {
        buf.extend_from_slice(&va.to_le_bytes());
    }
    buf
}

fn make_thread_lifecycle_payload(pid: u32, tid: u32) -> Vec<u8> {
    let mut buf = Vec::with_capacity(8);
    buf.extend_from_slice(&pid.to_le_bytes());
    buf.extend_from_slice(&tid.to_le_bytes());
    buf
}

fn make_image_load_payload_64(base: u64, size: u64, pid: u32, path: &str) -> Vec<u8> {
    // 64-bit MOF Image_Load: base(8) + size(8) + pid(4) + checksum(4) + ts(4) + r0(4)
    // + default_base(8) + r1..4(16) = 56 bytes header + UTF-16 NUL path.
    let mut buf = vec![0u8; 56];
    buf[0..8].copy_from_slice(&base.to_le_bytes());
    buf[8..16].copy_from_slice(&size.to_le_bytes());
    buf[16..20].copy_from_slice(&pid.to_le_bytes());
    for unit in path.encode_utf16().chain(std::iter::once(0)) {
        buf.extend_from_slice(&unit.to_le_bytes());
    }
    buf
}

fn hdr(
    provider_id: zen2top_platform::etw::EtwGuid,
    opcode: u8,
    pid: u32,
    tid: u32,
    ts: i64,
) -> RawEventHeader {
    RawEventHeader {
        provider_id,
        opcode,
        process_id: pid,
        thread_id: tid,
        timestamp: ts,
        pointer_size: 8,
    }
}

fn sample_resolver() -> TieredSymbolResolver {
    let mut resolver = TieredSymbolResolver::new();
    resolver.register_module(ModuleSymbols {
        name: "game.exe".into(),
        base_addr: 0x0000_7FF6_1000_0000,
        size_bytes: 0x0010_0000,
        pdb_loaded: true,
        pdb_symbols: vec![
            SymbolRange {
                rva_start: 0x1000,
                rva_end: 0x1100,
                name: "main_loop".into(),
                ..Default::default()
            },
            SymbolRange {
                rva_start: 0x2000,
                rva_end: 0x2200,
                name: "hot_physics".into(),
                ..Default::default()
            },
            SymbolRange {
                rva_start: 0x3000,
                rva_end: 0x3100,
                name: "wait_mutex".into(),
                ..Default::default()
            },
            SymbolRange {
                rva_start: 0x4000,
                rva_end: 0x4100,
                name: "unlock_worker".into(),
                ..Default::default()
            },
        ],
        exports: Vec::new(),
        pdata: vec![RuntimeFunction {
            begin_address: 0x5000,
            end_address: 0x5080,
        }],
    });
    resolver
}

#[test]
fn mof_binary_parsers_decode_valid_payloads_and_reject_truncation() {
    let sp = make_sampled_profile_payload_64(0x7FF6_1000_2010, 400, 1);
    let parsed_sp = parse_sampled_profile(&sp, 8).unwrap();
    assert_eq!(parsed_sp.instruction_pointer, 0x7FF6_1000_2010);
    assert_eq!(parsed_sp.thread_id, 400);
    assert!(parse_sampled_profile(&sp[..6], 8).is_none());

    let cs = make_cswitch_payload(401, 400, 29, 5);
    let parsed_cs = parse_cswitch(&cs).unwrap();
    assert_eq!(parsed_cs.new_thread_id, 401);
    assert_eq!(parsed_cs.old_thread_id, 400);
    assert_eq!(parsed_cs.old_thread_wait_reason, 29);
    assert_eq!(parsed_cs.old_thread_state, 5);
    assert!(parse_cswitch(&cs[..10]).is_none());

    let rt = make_ready_thread_payload(400);
    assert_eq!(parse_ready_thread(&rt).unwrap().readied_thread_id, 400);
    assert!(parse_ready_thread(&[1, 2]).is_none());

    let sw = make_stack_walk_payload_64(12345, 99, 400, &[0x1000, 0x2000, 0x3000, 0x4000]);
    let parsed_sw = parse_stack_walk(&sw, 8, 2).unwrap();
    assert_eq!(parsed_sw.event_timestamp, 12345);
    assert_eq!(parsed_sw.stack_process, 99);
    assert_eq!(parsed_sw.stack_thread, 400);
    assert_eq!(parsed_sw.frames, vec![0x1000, 0x2000]); // capped at max_depth=2
    assert!(parse_stack_walk(&sw[..12], 8, 16).is_none());

    let tl = make_thread_lifecycle_payload(99, 400);
    let parsed_tl = parse_thread_lifecycle(&tl).unwrap();
    assert_eq!((parsed_tl.process_id, parsed_tl.thread_id), (99, 400));

    let img = make_image_load_payload_64(
        0x7FF7_0000_0000,
        0x20000,
        99,
        r"\Device\HarddiskVolume3\Games\worker.dll",
    );
    let parsed_img = parse_image_load(&img, 8).unwrap();
    assert_eq!(parsed_img.name, "worker.dll");
    assert_eq!(parsed_img.base_addr, 0x7FF7_0000_0000);
    assert_eq!(parsed_img.size_bytes, 0x20000);
    assert_eq!(parsed_img.process_id, 99);
}

#[test]
fn on_cpu_sampled_profile_correlates_normal_out_of_order_and_missing_stacks() {
    let target_pid = 4242;
    let target_tid = 100;
    let base = 0x0000_7FF6_1000_0000u64;
    let mut engine = EtwProfilerEngine::new(EtwProfilerConfig::for_pid(target_pid), QPC_FREQ);

    // Seed target thread via Thread DCStart (SampledProfile header PID is often u32::MAX in DPC).
    engine.ingest_raw_record(
        &hdr(GUID_THREAD, OPCODE_THREAD_DC_START, 0, 0, 1_000),
        &make_thread_lifecycle_payload(target_pid, target_tid),
    );

    // Sample 1: normal order (SampledProfile -> StackWalk), IP inside hot_physics [0x2000..0x2200)
    engine.ingest_raw_record(
        &hdr(
            GUID_PERFINFO,
            OPCODE_SAMPLED_PROFILE,
            u32::MAX,
            target_tid,
            10_000,
        ),
        &make_sampled_profile_payload_64(base + 0x2018, target_tid, 1),
    );
    engine.ingest_raw_record(
        &hdr(
            GUID_STACKWALK,
            OPCODE_STACKWALK,
            target_pid,
            target_tid,
            10_001,
        ),
        &make_stack_walk_payload_64(
            10_000,
            target_pid,
            target_tid,
            &[base + 0x2018, base + 0x1020],
        ),
    );

    // Sample 2: out-of-order (StackWalk arrives before SampledProfile), different offset in hot_physics!
    engine.ingest_raw_record(
        &hdr(
            GUID_STACKWALK,
            OPCODE_STACKWALK,
            target_pid,
            target_tid,
            20_000,
        ),
        &make_stack_walk_payload_64(
            20_000,
            target_pid,
            target_tid,
            &[base + 0x2090, base + 0x1040],
        ),
    );
    engine.ingest_raw_record(
        &hdr(
            GUID_PERFINFO,
            OPCODE_SAMPLED_PROFILE,
            u32::MAX,
            target_tid,
            20_000,
        ),
        &make_sampled_profile_payload_64(base + 0x2090, target_tid, 1),
    );

    // Sample 3: missing StackWalk -> flushed as single-frame [.pdata fn_0x5000]
    engine.ingest_raw_record(
        &hdr(
            GUID_PERFINFO,
            OPCODE_SAMPLED_PROFILE,
            u32::MAX,
            target_tid,
            30_000,
        ),
        &make_sampled_profile_payload_64(base + 0x5010, target_tid, 1),
    );

    let resolver = sample_resolver();
    let snap = engine.snapshot(&resolver, EtwProfilerStatus::Running, 0, true, true);
    assert_eq!(snap.on_cpu_samples, 3);
    assert_eq!(snap.stack_walks_matched, 2);
    assert_eq!(snap.on_cpu_flat.len(), 2);

    // Both offsets 0x2018 and 0x2090 merged into single PDB function `hot_physics` (2/3 = 66.67%).
    assert_eq!(snap.on_cpu_flat[0].name, "hot_physics");
    assert_eq!(snap.on_cpu_flat[0].tier, SymbolTier::Pdb);
    assert_eq!(snap.on_cpu_flat[0].samples, 2);
    assert!((snap.on_cpu_flat[0].self_pct - 66.666_666).abs() < 0.01);

    // Unstacked sample resolved via .pdata tier.
    assert_eq!(snap.on_cpu_flat[1].name, "game.exe!fn_0x5000");
    assert_eq!(snap.on_cpu_flat[1].tier, SymbolTier::Pdata);
    assert_eq!(snap.on_cpu_flat[1].samples, 1);

    // Top-down call tree groups main_loop -> hot_physics!
    let main_node = snap
        .on_cpu_tree
        .iter()
        .find(|n| n.name == "main_loop")
        .expect("main_loop root");
    assert_eq!(main_node.total_value, 2.0);
    assert_eq!(main_node.children.len(), 1);
    assert_eq!(main_node.children[0].name, "hot_physics");
    assert_eq!(main_node.children[0].self_value, 2.0);
}

#[test]
fn off_cpu_cswitch_attributes_exact_wait_duration_user_leaf_and_dominant_waker() {
    let target_pid = 777;
    let waiter_tid = 200;
    let waker_a_tid = 201;
    let waker_b_tid = 202;
    let base = 0x0000_7FF6_1000_0000u64;
    let kernel_va = 0xFFFF_F800_1234_5678u64;
    assert!(is_kernel_va(kernel_va));

    let mut engine = EtwProfilerEngine::new(EtwProfilerConfig::for_pid(target_pid), QPC_FREQ);
    engine.register_thread(target_pid, waiter_tid);
    engine.register_thread(target_pid, waker_a_tid);
    engine.register_thread(target_pid, waker_b_tid);

    // Wait #1: 25.0 ms (250,000 ticks at 10 MHz), woken by waker_a (unlock_worker)
    engine.ingest_raw_record(
        &hdr(GUID_THREAD, OPCODE_CSWITCH, 0, 0, 1_000_000),
        &make_cswitch_payload(999, waiter_tid, 29, 5),
    );
    // Stack has kernel frame on top + user frames underneath
    engine.ingest_raw_record(
        &hdr(
            GUID_STACKWALK,
            OPCODE_STACKWALK,
            target_pid,
            waiter_tid,
            1_000_001,
        ),
        &make_stack_walk_payload_64(
            1_000_000,
            target_pid,
            waiter_tid,
            &[kernel_va, base + 0x3010, base + 0x1010],
        ),
    );
    engine.ingest_raw_record(
        &hdr(
            GUID_THREAD,
            OPCODE_READY_THREAD,
            target_pid,
            waker_a_tid,
            1_240_000,
        ),
        &make_ready_thread_payload(waiter_tid),
    );
    engine.ingest_raw_record(
        &hdr(
            GUID_STACKWALK,
            OPCODE_STACKWALK,
            target_pid,
            waker_a_tid,
            1_240_001,
        ),
        &make_stack_walk_payload_64(1_240_000, target_pid, waker_a_tid, &[base + 0x4010]),
    );
    engine.ingest_raw_record(
        &hdr(GUID_THREAD, OPCODE_CSWITCH, 0, 0, 1_250_000),
        &make_cswitch_payload(waiter_tid, 999, 0, 1),
    );

    // Wait #2: 5.0 ms (50,000 ticks), woken by waker_b (no stack -> TID label)
    engine.ingest_raw_record(
        &hdr(GUID_THREAD, OPCODE_CSWITCH, 0, 0, 2_000_000),
        &make_cswitch_payload(999, waiter_tid, 29, 5),
    );
    engine.ingest_raw_record(
        &hdr(
            GUID_STACKWALK,
            OPCODE_STACKWALK,
            target_pid,
            waiter_tid,
            2_000_001,
        ),
        &make_stack_walk_payload_64(
            2_000_000,
            target_pid,
            waiter_tid,
            &[kernel_va, base + 0x3020, base + 0x1010],
        ),
    );
    engine.ingest_raw_record(
        &hdr(
            GUID_THREAD,
            OPCODE_READY_THREAD,
            target_pid,
            waker_b_tid,
            2_045_000,
        ),
        &make_ready_thread_payload(waiter_tid),
    );
    engine.ingest_raw_record(
        &hdr(GUID_THREAD, OPCODE_CSWITCH, 0, 0, 2_050_000),
        &make_cswitch_payload(waiter_tid, 999, 0, 1),
    );

    // Wait #3: 10.0 ms with NO StackWalk -> Wait:WrMutex fallback
    engine.ingest_raw_record(
        &hdr(GUID_THREAD, OPCODE_CSWITCH, 0, 0, 3_000_000),
        &make_cswitch_payload(999, waiter_tid, 29, 5),
    );
    engine.ingest_raw_record(
        &hdr(GUID_THREAD, OPCODE_CSWITCH, 0, 0, 3_100_000),
        &make_cswitch_payload(waiter_tid, 999, 0, 1),
    );

    let resolver = sample_resolver();
    let snap = engine.snapshot(&resolver, EtwProfilerStatus::Running, 0, true, true);
    assert_eq!(snap.off_cpu_events, 3);
    assert!((snap.off_cpu_total_ms - 40.0).abs() < 1e-6);
    assert_eq!(snap.off_cpu_flat.len(), 2);

    // Flat Off-CPU skipped kernel_va and attributed 30.0 ms to user function `wait_mutex`!
    assert_eq!(snap.off_cpu_flat[0].name, "wait_mutex");
    assert!((snap.off_cpu_flat[0].blocked_ms - 30.0).abs() < 1e-6);
    assert_eq!(snap.off_cpu_flat[0].wakes, 2);
    assert_eq!(
        snap.off_cpu_flat[0].top_waker.as_deref(),
        Some("unlock_worker (TID 201)")
    );

    // Unstacked CSwitch fell back cleanly to Wait:WrMutex (10.0 ms)
    assert_eq!(snap.off_cpu_flat[1].name, "Wait:WrMutex");
    assert!((snap.off_cpu_flat[1].blocked_ms - 10.0).abs() < 1e-6);
}

#[test]
fn strict_pid_filtering_excludes_other_processes_and_exited_threads() {
    let target_pid = 1000;
    let other_pid = 2000;
    let base = 0x0000_7FF6_1000_0000u64;
    let mut engine = EtwProfilerEngine::new(EtwProfilerConfig::for_pid(target_pid), QPC_FREQ);

    engine.register_thread(target_pid, 10);
    engine.register_thread(other_pid, 20);

    // Target sample (must be recorded)
    engine.ingest_raw_record(
        &hdr(GUID_PERFINFO, OPCODE_SAMPLED_PROFILE, u32::MAX, 10, 1000),
        &make_sampled_profile_payload_64(base + 0x2004, 10, 1),
    );
    // Other PID sample (must be rejected)
    engine.ingest_raw_record(
        &hdr(GUID_PERFINFO, OPCODE_SAMPLED_PROFILE, other_pid, 20, 1000),
        &make_sampled_profile_payload_64(base + 0x1004, 20, 1),
    );
    // Other PID CSwitch (must be rejected)
    engine.ingest_raw_record(
        &hdr(GUID_THREAD, OPCODE_CSWITCH, 0, 0, 2000),
        &make_cswitch_payload(99, 20, 29, 5),
    );
    engine.ingest_raw_record(
        &hdr(GUID_THREAD, OPCODE_CSWITCH, 0, 0, 50_000),
        &make_cswitch_payload(20, 99, 0, 1),
    );
    // Target thread exits -> subsequent samples for that recycled TID are ignored
    engine.ingest_raw_record(
        &hdr(GUID_THREAD, OPCODE_THREAD_END, target_pid, 10, 60_000),
        &make_thread_lifecycle_payload(target_pid, 10),
    );
    engine.ingest_raw_record(
        &hdr(GUID_PERFINFO, OPCODE_SAMPLED_PROFILE, u32::MAX, 10, 70_000),
        &make_sampled_profile_payload_64(base + 0x1004, 10, 1),
    );

    let resolver = sample_resolver();
    let snap = engine.snapshot(&resolver, EtwProfilerStatus::Running, 0, true, true);
    assert_eq!(snap.on_cpu_samples, 1);
    assert_eq!(snap.off_cpu_events, 0);
    assert_eq!(snap.on_cpu_flat.len(), 1);
    assert_eq!(snap.on_cpu_flat[0].name, "hot_physics");
}

#[test]
fn bounded_call_tree_and_pending_maps_enforce_memory_caps() {
    let mut cfg = EtwProfilerConfig::for_pid(500);
    cfg.max_nodes = 20;
    cfg.max_pending_events = 8;
    cfg.max_stack_depth = 6;
    let mut engine = EtwProfilerEngine::new(cfg, QPC_FREQ);
    engine.register_thread(500, 50);

    // Feed 150 distinct deep stacks -> must never exceed max_nodes!
    for i in 0..150u64 {
        let ts = (i + 1) * 1000;
        let frames: Vec<u64> = (0..12).map(|d| 0x1000_0000 + i * 0x100 + d * 4).collect();
        engine.ingest_raw_record(
            &hdr(GUID_PERFINFO, OPCODE_SAMPLED_PROFILE, 500, 50, ts as i64),
            &make_sampled_profile_payload_64(frames[0], 50, 1),
        );
        engine.ingest_raw_record(
            &hdr(GUID_STACKWALK, OPCODE_STACKWALK, 500, 50, (ts + 1) as i64),
            &make_stack_walk_payload_64(ts, 500, 50, &frames),
        );
    }

    let resolver = TieredSymbolResolver::new();
    let snap = engine.snapshot(&resolver, EtwProfilerStatus::Running, 0, true, true);
    assert_eq!(snap.on_cpu_samples, 150);
    assert!(snap.node_cap_hit);
    assert!(
        snap.node_count <= 20,
        "node_count={} exceeded cap 20",
        snap.node_count
    );
    assert!(snap.on_cpu_flat.len() <= 20);
}

#[test]
fn image_load_events_resolve_through_symbol_resolver_sidecar() {
    let target_pid = 888;
    let dyn_base = 0x0000_7FF9_5000_0000u64;
    let mut engine = EtwProfilerEngine::new(EtwProfilerConfig::for_pid(target_pid), QPC_FREQ);
    engine.register_thread(target_pid, 88);

    // Dynamic DLL load observed via ETW ImageLoad (module not pre-registered in resolver!)
    engine.ingest_raw_record(
        &hdr(GUID_IMAGE_LOAD, OPCODE_IMAGE_LOAD, target_pid, 88, 100),
        &make_image_load_payload_64(dyn_base, 0x10000, target_pid, r"C:\Bin\plugin.dll"),
    );
    engine.ingest_raw_record(
        &hdr(GUID_PERFINFO, OPCODE_SAMPLED_PROFILE, target_pid, 88, 200),
        &make_sampled_profile_payload_64(dyn_base + 0x1234, 88, 1),
    );

    let mut resolver = TieredSymbolResolver::new();
    resolver
        .load_sidecar_json(
            r#"[{"module":"plugin.dll","rva_start":"0x1200","rva_end":"0x1300","name":"plugin_tick"}]"#,
        )
        .unwrap();

    let snap = engine.snapshot(&resolver, EtwProfilerStatus::Running, 0, true, true);
    assert_eq!(snap.on_cpu_flat.len(), 1);
    assert_eq!(snap.on_cpu_flat[0].module, "plugin.dll");
    assert_eq!(snap.on_cpu_flat[0].name, "plugin_tick");
    assert_eq!(snap.on_cpu_flat[0].tier, SymbolTier::SidecarMap);
}

struct MockEtwOps {
    start_error: Option<EtwStartError>,
    open_error: Option<EtwStartError>,
    starts: AtomicUsize,
    stops: AtomicUsize,
    opens: AtomicUsize,
    closes: AtomicUsize,
    closed_flag: AtomicBool,
    started_names: Mutex<Vec<String>>,
}

impl MockEtwOps {
    fn ok() -> Arc<Self> {
        Arc::new(Self {
            start_error: None,
            open_error: None,
            starts: AtomicUsize::new(0),
            stops: AtomicUsize::new(0),
            opens: AtomicUsize::new(0),
            closes: AtomicUsize::new(0),
            closed_flag: AtomicBool::new(false),
            started_names: Mutex::new(Vec::new()),
        })
    }

    fn with_start_error(err: EtwStartError) -> Arc<Self> {
        Arc::new(Self {
            start_error: Some(err),
            open_error: None,
            starts: AtomicUsize::new(0),
            stops: AtomicUsize::new(0),
            opens: AtomicUsize::new(0),
            closes: AtomicUsize::new(0),
            closed_flag: AtomicBool::new(false),
            started_names: Mutex::new(Vec::new()),
        })
    }

    fn with_open_error(err: EtwStartError) -> Arc<Self> {
        Arc::new(Self {
            start_error: None,
            open_error: Some(err),
            starts: AtomicUsize::new(0),
            stops: AtomicUsize::new(0),
            opens: AtomicUsize::new(0),
            closes: AtomicUsize::new(0),
            closed_flag: AtomicBool::new(false),
            started_names: Mutex::new(Vec::new()),
        })
    }
}

impl SessionControlOps for MockEtwOps {
    fn qpc_frequency(&self) -> f64 {
        QPC_FREQ
    }

    fn start_session(&self, session_name: &str) -> Result<u64, EtwStartError> {
        self.starts.fetch_add(1, Ordering::SeqCst);
        self.started_names
            .lock()
            .unwrap()
            .push(session_name.to_owned());
        if let Some(err) = &self.start_error {
            return Err(err.clone());
        }
        Ok(0xBEEF)
    }

    fn enable_stack_walk(&self, _session_handle: u64) -> Result<(), u32> {
        Ok(())
    }

    fn stop_session(&self, _session_handle: u64, _session_name: &str) {
        self.stops.fetch_add(1, Ordering::SeqCst);
    }

    fn open_consumer(
        &self,
        _session_name: &str,
        _shared: &Arc<EtwShared>,
    ) -> Result<u64, EtwStartError> {
        self.opens.fetch_add(1, Ordering::SeqCst);
        if let Some(err) = &self.open_error {
            return Err(err.clone());
        }
        Ok(0xCAFE)
    }

    fn process_trace(&self, _consumer_handle: u64) {
        while !self.closed_flag.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn close_consumer(&self, _consumer_handle: u64) {
        self.closes.fetch_add(1, Ordering::SeqCst);
        self.closed_flag.store(true, Ordering::SeqCst);
    }
}

#[test]
fn raii_teardown_cleans_up_on_stop_drop_open_error_and_panic_unwind() {
    // 1. Session name never collides with PresentEtwMonitor or NT Kernel Logger.
    let n1 = next_profiler_session_name();
    let n2 = next_profiler_session_name();
    assert_ne!(n1, n2);
    assert!(n1.starts_with("zen2top-etw-prof-"));
    assert!(!n1.contains("zen2top-present-"));
    assert_ne!(n1, "NT Kernel Logger");

    // 2. Explicit stop() stops session and closes consumer exactly once (even after Drop).
    let ops = MockEtwOps::ok();
    {
        let mut prof =
            EtwProfiler::start_with_ops(EtwProfilerConfig::for_pid(1234), Arc::clone(&ops), |_| {});
        assert!(prof.status().is_running());
        assert!(prof
            .session_name()
            .unwrap()
            .starts_with("zen2top-etw-prof-"));
        prof.stop();
        assert_eq!(*prof.status(), EtwProfilerStatus::Idle);
    }
    assert_eq!(ops.starts.load(Ordering::SeqCst), 1);
    assert_eq!(ops.stops.load(Ordering::SeqCst), 1);
    assert_eq!(ops.opens.load(Ordering::SeqCst), 1);
    assert_eq!(ops.closes.load(Ordering::SeqCst), 1);

    // 3. Mid-start OpenTraceW error MUST still stop the started ETW session (AG-09).
    let open_fail_ops = MockEtwOps::with_open_error(EtwStartError::ConsumerOpenFailed { code: 87 });
    let mut failed = EtwProfiler::start_with_ops(
        EtwProfilerConfig::for_pid(1234),
        Arc::clone(&open_fail_ops),
        |_| {},
    );
    assert!(failed.status().degraded_reason().is_some());
    assert_eq!(open_fail_ops.starts.load(Ordering::SeqCst), 1);
    assert_eq!(open_fail_ops.stops.load(Ordering::SeqCst), 1);
    let snap = failed.snapshot(&TieredSymbolResolver::new());
    assert_eq!(snap.on_cpu_samples, 0);
    assert!(snap.on_cpu_flat.is_empty());

    // 4. Panic unwind MUST still run Drop and stop the live ETW session + close consumer.
    let panic_ops = MockEtwOps::ok();
    let res = catch_unwind(AssertUnwindSafe(|| {
        let _prof = EtwProfiler::start_with_ops(
            EtwProfilerConfig::for_pid(1234),
            Arc::clone(&panic_ops),
            |_| {},
        );
        panic!("simulated caller panic");
    }));
    assert!(res.is_err());
    assert_eq!(panic_ops.stops.load(Ordering::SeqCst), 1);
    assert_eq!(panic_ops.closes.load(Ordering::SeqCst), 1);
}

#[test]
fn graceful_degradation_and_headless_report_never_fake_samples() {
    for err in [
        EtwStartError::AccessDenied,
        EtwStartError::SessionConflict {
            session_name: "zen2top-etw-prof-1-1".into(),
        },
        EtwStartError::SystemResourcesExhausted,
    ] {
        let ops = MockEtwOps::with_start_error(err);
        let mut prof =
            EtwProfiler::start_with_ops(EtwProfilerConfig::for_pid(555), Arc::clone(&ops), |_| {});
        let snap = prof.snapshot(&TieredSymbolResolver::new());
        assert!(snap.status.degraded_reason().is_some());
        assert_eq!(snap.on_cpu_samples, 0);
        assert!(snap.on_cpu_flat.is_empty());
        assert!(snap.off_cpu_flat.is_empty());

        let mut req = CaptureRequest {
            no_pmu: true,
            include_profiler: true,
            ..Default::default()
        };
        req.apply_profiler_snapshot(&snap);
        let (_, report) = run_no_pmu_capture_with_symbols(&req, None).unwrap();
        assert!(report.profiler.is_none());
        assert!(report
            .meta
            .profiler_status
            .as_deref()
            .is_some_and(|s| s.starts_with("degraded:")));
    }

    // Invalid PID 0 degrades cleanly without calling StartTraceW.
    let ops = MockEtwOps::ok();
    let prof = EtwProfiler::start_with_ops(EtwProfilerConfig::for_pid(0), Arc::clone(&ops), |_| {});
    assert!(prof.status().degraded_reason().is_some());
    assert_eq!(ops.starts.load(Ordering::SeqCst), 0);

    // Populated live ETW snapshot wires cleanly into headless report & Advisor enrichment.
    let mut engine = EtwProfilerEngine::new(EtwProfilerConfig::for_pid(42), QPC_FREQ);
    engine.register_thread(42, 7);
    let base = 0x0000_7FF6_1000_0000u64;
    engine.ingest_raw_record(
        &hdr(GUID_PERFINFO, OPCODE_SAMPLED_PROFILE, 42, 7, 1000),
        &make_sampled_profile_payload_64(base + 0x2010, 7, 1),
    );
    let resolver = sample_resolver();
    let snap = engine.snapshot(&resolver, EtwProfilerStatus::Running, 0, true, true);
    let mut req = CaptureRequest {
        no_pmu: true,
        include_profiler: true,
        ..Default::default()
    };
    req.apply_profiler_snapshot(&snap);
    let (_, report) = run_no_pmu_capture_with_symbols(&req, Some(&resolver)).unwrap();
    assert_eq!(report.meta.profiler_status.as_deref(), Some("measured"));
    let prof_summary = report.profiler.expect("measured profiler summary");
    assert_eq!(prof_summary.on_cpu_top[0].name, "hot_physics");
}

#[test]
fn partial_on_cpu_busy_preserves_off_cpu_stacks_and_reports_honest_status() {
    struct BusyProfileOps {
        inner: Arc<MockEtwOps>,
    }

    impl SessionControlOps for BusyProfileOps {
        fn qpc_frequency(&self) -> f64 {
            self.inner.qpc_frequency()
        }

        fn start_session(&self, session_name: &str) -> Result<u64, EtwStartError> {
            self.inner.start_session(session_name)
        }

        fn enable_sampled_profile(&self, _session_handle: u64) -> Result<(), String> {
            Err("On-CPU SampledProfile unavailable (ERROR_BUSY)".into())
        }

        fn enable_stack_walk(&self, session_handle: u64) -> Result<(), u32> {
            self.inner.enable_stack_walk(session_handle)
        }

        fn stop_session(&self, session_handle: u64, session_name: &str) {
            self.inner.stop_session(session_handle, session_name);
        }

        fn open_consumer(
            &self,
            session_name: &str,
            shared: &Arc<EtwShared>,
        ) -> Result<u64, EtwStartError> {
            self.inner.open_consumer(session_name, shared)
        }

        fn process_trace(&self, consumer_handle: u64) {
            self.inner.process_trace(consumer_handle);
        }

        fn close_consumer(&self, consumer_handle: u64) {
            self.inner.close_consumer(consumer_handle);
        }
    }

    let ops = Arc::new(BusyProfileOps {
        inner: MockEtwOps::ok(),
    });
    let mut prof =
        EtwProfiler::start_with_ops(EtwProfilerConfig::for_pid(42), Arc::clone(&ops), |_| {});
    assert_eq!(*prof.status(), EtwProfilerStatus::Running);
    prof.stop();
    let empty_snap = prof.snapshot(&TieredSymbolResolver::new());
    assert!(empty_snap
        .on_cpu_degraded_reason
        .as_deref()
        .is_some_and(|r| r.contains("ERROR_BUSY")));

    // Zero captured samples + on_cpu_degraded_reason -> degraded status, no fabricated summary.
    let mut empty_req = CaptureRequest {
        no_pmu: true,
        include_profiler: true,
        ..Default::default()
    };
    empty_req.apply_profiler_snapshot(&empty_snap);
    let (_, empty_report) = run_no_pmu_capture_with_symbols(&empty_req, None).unwrap();
    assert!(empty_report.profiler.is_none());
    assert!(empty_report
        .meta
        .profiler_status
        .as_deref()
        .is_some_and(|s| s.starts_with("degraded:") && s.contains("ERROR_BUSY")));

    // Off-CPU samples captured + on_cpu_degraded_reason -> measured_partial status with real Off-CPU data.
    let mut engine = EtwProfilerEngine::new(EtwProfilerConfig::for_pid(42), QPC_FREQ);
    engine.register_thread(42, 100);
    let base = 0x0000_7FF6_1000_0000u64;
    let t0 = 10_000_000i64;
    let t1 = t0 + 150_000; // 15 ms blocked
    engine.ingest_raw_record(
        &hdr(GUID_THREAD, OPCODE_CSWITCH, 0, 0, t0),
        &make_cswitch_payload(200, 100, 15, 0),
    );
    engine.ingest_raw_record(
        &hdr(GUID_STACKWALK, OPCODE_STACKWALK, 42, 100, t0 + 5),
        &make_stack_walk_payload_64(t0 as u64, 42, 100, &[base + 0x3010, base + 0x1010]),
    );
    engine.ingest_raw_record(
        &hdr(GUID_THREAD, OPCODE_CSWITCH, 0, 0, t1),
        &make_cswitch_payload(100, 200, 0, 0),
    );
    let resolver = sample_resolver();
    let mut partial_snap = engine.snapshot(&resolver, EtwProfilerStatus::Running, 0, true, true);
    partial_snap.on_cpu_degraded_reason = empty_snap.on_cpu_degraded_reason.clone();
    let mut partial_req = CaptureRequest {
        no_pmu: true,
        include_profiler: true,
        ..Default::default()
    };
    partial_req.apply_profiler_snapshot(&partial_snap);
    let (_, partial_report) =
        run_no_pmu_capture_with_symbols(&partial_req, Some(&resolver)).unwrap();
    assert!(partial_report
        .meta
        .profiler_status
        .as_deref()
        .is_some_and(|s| s.starts_with("measured_partial:") && s.contains("ERROR_BUSY")));
    let summary = partial_report.profiler.expect("real Off-CPU summary");
    assert!(summary.on_cpu_top.is_empty());
    assert_eq!(summary.off_cpu_top[0].name, "wait_mutex");
}

#[test]
fn off_cpu_cswitch_matches_windows_switch_in_stackwalk_and_ignores_sentinel_waker_tid() {
    let mut engine = EtwProfilerEngine::new(EtwProfilerConfig::for_pid(42), QPC_FREQ);
    engine.register_thread(42, 100);
    let base = 0x0000_7FF6_1000_0000u64;
    let t_out = 20_000_000i64;
    let t_ready = t_out + 100_000;
    let t_in = t_out + 200_000; // 20 ms blocked

    // 1. Switch out (no StackWalk emitted at T_out, matching real Windows kernel ETW).
    engine.ingest_raw_record(
        &hdr(GUID_THREAD, OPCODE_CSWITCH, 0, 0, t_out),
        &make_cswitch_payload(200, 100, 15, 0),
    );
    // 2. Kernel/DPC ReadyThread with sentinel ThreadId = u32::MAX (0xFFFFFFFF).
    engine.ingest_raw_record(
        &hdr(
            GUID_THREAD,
            OPCODE_READY_THREAD,
            u32::MAX,
            u32::MAX,
            t_ready,
        ),
        &make_ready_thread_payload(100),
    );
    // 3. Switch back in at T_in, immediately followed by split Windows kernel + user StackWalk events.
    engine.ingest_raw_record(
        &hdr(GUID_THREAD, OPCODE_CSWITCH, 0, 0, t_in),
        &make_cswitch_payload(100, 200, 0, 0),
    );
    engine.ingest_raw_record(
        &hdr(GUID_STACKWALK, OPCODE_STACKWALK, 42, 100, t_in + 5),
        &make_stack_walk_payload_64(t_in as u64, 42, 100, &[0xFFFF_F800_1234_0000]),
    );
    engine.ingest_raw_record(
        &hdr(GUID_STACKWALK, OPCODE_STACKWALK, 42, 100, t_in + 12),
        &make_stack_walk_payload_64(t_in as u64, 42, 100, &[base + 0x3010, base + 0x1010]),
    );

    let resolver = sample_resolver();
    let snap = engine.snapshot(&resolver, EtwProfilerStatus::Running, 0, true, true);
    assert_eq!(snap.off_cpu_events, 1);
    assert_eq!(snap.stack_walks_matched, 1);
    assert_eq!(snap.off_cpu_flat[0].name, "wait_mutex");
    assert_eq!(
        snap.off_cpu_flat[0].top_waker, None,
        "u32::MAX sentinel TID must never render as 'TID 4294967295'"
    );
}
