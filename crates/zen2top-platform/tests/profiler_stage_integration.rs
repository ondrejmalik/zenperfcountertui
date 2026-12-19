//! Cross-module integration tests verifying `v0.4-etw-profiler-hil` (#95, #96, #97, #98)
//! wired together as a single cohesive profiler stage.

use std::path::Path;
use std::process::Command;

use zen2top_platform::{
    core::HEADLESS_SCHEMA_VERSION,
    etw::{
        EtwGuid, EtwProfilerConfig, EtwProfilerEngine, EtwProfilerStatus, ObservedModule,
        RawEventHeader, GUID_IMAGE_LOAD, GUID_PERFINFO, GUID_STACKWALK, GUID_THREAD,
        OPCODE_CSWITCH, OPCODE_IMAGE_LOAD, OPCODE_READY_THREAD, OPCODE_SAMPLED_PROFILE,
        OPCODE_STACKWALK,
    },
    headless::{run_no_pmu_capture_with_symbols, CaptureRequest, PresentEtwSummary},
    live::{
        build_target_symbol_resolver, sync_observed_modules_into_resolver, DiscoveredTopology,
        LiveWin32Sampler,
    },
    pmu::{
        uprof_burst::{
            build_report_args, classify_cli_failure, extract_burst_degradation,
            parse_uprof_cli_report, BurstDegradationReason,
        },
        BurstKind,
    },
    symbols::{ModuleSymbols, SymbolLoadOptions, SymbolResolver, SymbolTier, TieredSymbolResolver},
};

fn hdr(provider_id: EtwGuid, opcode: u8, pid: u32, tid: u32, ts: i64) -> RawEventHeader {
    RawEventHeader {
        provider_id,
        opcode,
        process_id: pid,
        thread_id: tid,
        timestamp: ts,
        pointer_size: 8,
    }
}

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

fn make_image_load_payload_64(base: u64, size: u64, pid: u32, path: &str) -> Vec<u8> {
    let mut buf = vec![0u8; 56];
    buf[0..8].copy_from_slice(&base.to_le_bytes());
    buf[8..16].copy_from_slice(&size.to_le_bytes());
    buf[16..20].copy_from_slice(&pid.to_le_bytes());
    for unit in path.encode_utf16().chain(std::iter::once(0)) {
        buf.extend_from_slice(&unit.to_le_bytes());
    }
    buf
}

#[cfg(windows)]
fn live_current_exe_address_and_module() -> (u64, String, String, u64, u64) {
    let pid = std::process::id();
    let modules = zen2top_platform::win32::modules::enumerate_modules(pid)
        .expect("current process modules must be enumerable");
    let exe_mod = modules
        .first()
        .expect("current process must have at least one module");
    let name = exe_mod.image_name();
    let path = exe_mod.path.display().to_string();
    let base = exe_mod.base_address as u64;
    let size = u64::from(exe_mod.size_bytes);
    let fn_addr = live_current_exe_address_and_module as *const () as usize as u64;
    (fn_addr, name, path, base, size)
}

#[test]
fn live_tiered_symbol_resolver_resolves_etw_profiler_stacks_and_dynamic_image_loads() {
    #[cfg(windows)]
    {
        let pid = std::process::id();
        let (fn_addr, exe_name, exe_path, exe_base, exe_size) =
            live_current_exe_address_and_module();

        // 1. Live 4-tier resolver populated directly from PID (#97 -> #96 seam).
        let live_resolver = build_target_symbol_resolver(pid);
        assert!(
            live_resolver.module_count() > 0,
            "build_target_symbol_resolver must populate live process modules"
        );
        let direct = live_resolver.resolve_va(fn_addr);
        assert!(
            direct.tier != SymbolTier::Raw,
            "live 4-tier resolver should resolve current test binary above Raw, got {direct:?}"
        );

        // 2. Feed ETW ImageLoad + SampledProfile + StackWalk + CSwitch/ReadyThread into
        //    EtwProfilerEngine, then sync dynamically observed modules into a fresh resolver.
        let mut engine = EtwProfilerEngine::new(EtwProfilerConfig::for_pid(pid), 10_000_000.0);
        engine.register_thread(pid, 101);
        engine.register_thread(pid, 202);
        engine.ingest_raw_record(
            &hdr(GUID_IMAGE_LOAD, OPCODE_IMAGE_LOAD, pid, 101, 500_000),
            &make_image_load_payload_64(exe_base, exe_size, pid, &exe_path),
        );

        let mut dynamic_resolver = TieredSymbolResolver::new();
        let observed: Vec<ObservedModule> = engine.observed_modules().to_vec();
        let added = sync_observed_modules_into_resolver(
            &observed,
            &mut dynamic_resolver,
            &SymbolLoadOptions::default(),
        );
        assert_eq!(added, 1);
        // Re-syncing the same module at the same base address is an idempotent no-op.
        let added_again = sync_observed_modules_into_resolver(
            &observed,
            &mut dynamic_resolver,
            &SymbolLoadOptions::default(),
        );
        assert_eq!(added_again, 0);

        engine.ingest_raw_record(
            &hdr(GUID_PERFINFO, OPCODE_SAMPLED_PROFILE, pid, 101, 1_000_000),
            &make_sampled_profile_payload_64(fn_addr, 101, 1),
        );
        engine.ingest_raw_record(
            &hdr(GUID_STACKWALK, OPCODE_STACKWALK, pid, 101, 1_000_001),
            &make_stack_walk_payload_64(1_000_000, pid, 101, &[fn_addr]),
        );
        engine.ingest_raw_record(
            &hdr(GUID_THREAD, OPCODE_CSWITCH, pid, 202, 2_000_000),
            &make_cswitch_payload(202, 101, 0, 5),
        );
        engine.ingest_raw_record(
            &hdr(GUID_STACKWALK, OPCODE_STACKWALK, pid, 101, 2_000_001),
            &make_stack_walk_payload_64(2_000_000, pid, 101, &[fn_addr]),
        );
        engine.ingest_raw_record(
            &hdr(GUID_THREAD, OPCODE_READY_THREAD, pid, 202, 2_500_000),
            &make_ready_thread_payload(101),
        );
        engine.ingest_raw_record(
            &hdr(GUID_THREAD, OPCODE_CSWITCH, pid, 101, 2_600_000),
            &make_cswitch_payload(101, 202, 0, 1),
        );

        let snap = engine.snapshot(&dynamic_resolver, EtwProfilerStatus::Running, 0, true, true);
        assert_eq!(snap.on_cpu_samples, 1);
        assert_eq!(snap.off_cpu_events, 1);
        assert!((snap.off_cpu_total_ms - 60.0).abs() < 0.01);
        assert_eq!(snap.on_cpu_flat.len(), 1);
        assert_ne!(snap.on_cpu_flat[0].tier, SymbolTier::Raw);
        assert!(
            snap.on_cpu_flat[0].module.eq_ignore_ascii_case(&exe_name),
            "expected {exe_name}, got {}",
            snap.on_cpu_flat[0].module
        );
        assert_eq!(snap.off_cpu_flat.len(), 1);
        assert!(snap.off_cpu_flat[0]
            .top_waker
            .as_deref()
            .is_some_and(|w| w.contains("TID 202")));
    }
}

#[test]
fn resolve_va_max_end_early_exit_handles_disjoint_and_overlapping_module_gaps() {
    let mut resolver = TieredSymbolResolver::new();
    resolver.register_module(ModuleSymbols {
        name: "alpha.dll".into(),
        base_addr: 0x1000_0000,
        size_bytes: 0x1_0000,
        ..Default::default()
    });
    resolver.register_module(ModuleSymbols {
        name: "beta.dll".into(),
        base_addr: 0x2000_0000,
        size_bytes: 0x2_0000,
        ..Default::default()
    });
    resolver.register_module(ModuleSymbols {
        name: "gamma.dll".into(),
        base_addr: 0x4000_0000,
        size_bytes: 0x1_0000,
        ..Default::default()
    });

    assert_eq!(resolver.resolve_va(0x1000_0100).module, "alpha.dll");
    assert_eq!(resolver.resolve_va(0x2001_FFFF).module, "beta.dll");
    assert_eq!(resolver.resolve_va(0x4000_0000).module, "gamma.dll");

    // Unmapped gaps before, between, and after modules must exit cleanly as unknown.
    for gap_va in [
        0x0FFF_FFFF,
        0x1001_0000,
        0x1FFF_FFFF,
        0x3500_0000,
        0x5000_0000,
    ] {
        let sym = resolver.resolve_va(gap_va);
        assert_eq!(sym.module, "unknown", "gap VA 0x{gap_va:X} misresolved");
        assert_eq!(sym.tier, SymbolTier::Raw);
    }
}

#[test]
fn unified_headless_report_combines_present_etw_etw_profiler_and_schema_v1() {
    let mut sampler = LiveWin32Sampler::new(DiscoveredTopology::default());
    sampler.set_latest_dram_lat_ns(Some(138.5));
    sampler.set_latest_dram_lat_ns(Some(f64::NAN)); // invalid value cleanly ignored/cleared

    let mut resolver = TieredSymbolResolver::new();
    resolver.register_module(ModuleSymbols {
        name: "app.exe".into(),
        base_addr: 0x7FF6_0000_0000,
        size_bytes: 0x40000,
        ..Default::default()
    });
    resolver
        .load_sidecar_json(
            r#"[{"module":"app.exe","rva_start":4096,"rva_end":8192,"name":"sim::tick_world"}]"#,
        )
        .unwrap();

    let mut engine = EtwProfilerEngine::new(EtwProfilerConfig::for_pid(4242), 10_000_000.0);
    engine.register_thread(4242, 7);
    let ip = 0x7FF6_0000_1020;
    engine.ingest_raw_record(
        &hdr(GUID_PERFINFO, OPCODE_SAMPLED_PROFILE, 4242, 7, 1_000),
        &make_sampled_profile_payload_64(ip, 7, 1),
    );
    engine.ingest_raw_record(
        &hdr(GUID_STACKWALK, OPCODE_STACKWALK, 4242, 7, 1_001),
        &make_stack_walk_payload_64(1_000, 4242, 7, &[ip]),
    );
    let profiler_snap = engine.snapshot(&resolver, EtwProfilerStatus::Running, 0, true, true);

    let mut req = CaptureRequest {
        no_pmu: true,
        duration_sec: 10,
        target_pid: Some(4242),
        target_name: Some("app.exe".into()),
        include_profiler: true,
        win32_sample_count: 10,
        win32_window_ms: Some((0, 10_000)),
        avg_c0_override_pct: Some(50.0),
        ..Default::default()
    };
    req.win32_etw.present_etw = PresentEtwSummary {
        fps: 120.0,
        frametime_avg_ms: 8.33,
        frametime_p50_ms: 8.1,
        frametime_p95_ms: 10.2,
        frametime_p99_ms: 14.5,
        frametime_p999_ms: 28.4,
        fps_1pct_low: 68.9,
        fps_01pct_low: 35.2,
        flip_mode: "Hardware: Independent Flip".into(),
        composed_flip_pct: Some(0.0),
        spike_correlations: vec![(3, 28.4, "DRAM lat 138.5ns".into())],
        degraded_reason: None,
    };
    req.apply_profiler_snapshot(&profiler_snap);

    let (_code, report) = run_no_pmu_capture_with_symbols(&req, Some(&resolver)).unwrap();
    assert_eq!(report.meta.schema_version, HEADLESS_SCHEMA_VERSION);
    assert_eq!(report.meta.profiler_status.as_deref(), Some("measured"));
    let profiler = report.profiler.as_ref().expect("profiler summary present");
    assert_eq!(profiler.on_cpu_top[0].name, "sim::tick_world");
    assert_eq!(profiler.on_cpu_top[0].tier, SymbolTier::SidecarMap);
    assert_eq!(report.win32_etw.present_etw.frametime_p99_ms, 14.5);
    assert_eq!(report.win32_etw.present_etw.spike_correlations.len(), 1);

    // JSON round-trip preserves schema_version: 1 cleanly.
    let json = serde_json::to_string(&report).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed["meta"]["schema_version"], 1);
    assert_eq!(
        parsed["profiler"]["on_cpu_top"][0]["name"],
        "sim::tick_world"
    );
}

#[test]
fn uprof_6_0_hardware_polish_args_module_bang_symbol_and_target_exited() {
    // 1. Report args omit redundant --show-percentage while keeping --show-sample-count.
    let args = build_report_args(
        Path::new("sess"),
        Path::new("out.csv"),
        Path::new("logs"),
        Some(1234),
        64,
    );
    let arg_strs: Vec<String> = args
        .iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    assert!(
        !arg_strs.iter().any(|a| a == "--show-percentage"),
        "uProf 6.0 warns when --show-percentage is paired with --show-sample-count: {arg_strs:?}"
    );
    assert!(arg_strs.iter().any(|a| a == "--show-sample-count"));

    // 2. uProf 6.0 HOTTEST FUNCTIONS without a separate Module column (`module!symbol`).
    let csv_uprof_6 = "\
HOTTEST FUNCTIONS
FUNCTION,IBS_ALL_OPS (samples),DC_MISS,LOCAL_DRAM_FILL,AVG_LOAD_LATENCY
C:\\Program Files\\Game\\sim.exe!physics::chase_pointers,600,400,250,210.5
ntoskrnl.exe!KiIdleLoop,400,10,0,12.0
bare_symbol_without_bang,100,5,0,10.0
";
    let report =
        parse_uprof_cli_report(csv_uprof_6, BurstKind::IbsOp, Some(1234), 5, 5, 5.0).unwrap();
    assert_eq!(report.total_samples, 1100);
    assert_eq!(report.hot_functions.len(), 3);
    assert_eq!(report.hot_functions[0].module, "sim.exe");
    assert_eq!(report.hot_functions[0].function, "physics::chase_pointers");
    assert!((report.hot_functions[0].metrics.sample_pct - (600.0 / 1100.0 * 100.0)).abs() < 0.05);
    assert_eq!(report.hot_functions[1].module, "ntoskrnl.exe");
    assert_eq!(report.hot_functions[1].function, "KiIdleLoop");
    assert_eq!(report.hot_functions[2].module, "<unknown>");
    assert_eq!(report.hot_functions[2].function, "bare_symbol_without_bang");

    // 3. uProf 6.0 process-exit messages map cleanly to TargetExited.
    #[cfg(windows)]
    let exit_status = Command::new("cmd")
        .args(["/C", "exit", "1"])
        .status()
        .expect("spawn cmd exit 1");
    #[cfg(not(windows))]
    let exit_status = Command::new("sh")
        .args(["-c", "exit 1"])
        .status()
        .expect("spawn sh exit 1");

    for msg in [
        "Error: Could not profile the given process (PID 9999).",
        "Error: Target process 9999 is not alive.",
    ] {
        let err = classify_cli_failure("collect", exit_status, msg);
        assert!(
            matches!(
                extract_burst_degradation(&err),
                Some(BurstDegradationReason::TargetExited(_))
            ),
            "expected TargetExited for {msg:?}, got {err:#}"
        );
    }
}
