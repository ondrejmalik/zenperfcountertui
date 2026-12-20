use zen2top_platform::symbols::{
    load_pe_file_symbols, parse_pe_file_symbols, parse_pe_mapped_symbols, parse_sidecar_json,
    ExportSymbol, ModuleSymbols, PdbLoadStatus, RuntimeFunction, SymbolLoadOptions, SymbolRange,
    SymbolResolver, SymbolTier, TieredSymbolResolver,
};

fn setup_test_resolver() -> TieredSymbolResolver {
    let mut resolver = TieredSymbolResolver::new();
    resolver.register_module(ModuleSymbols {
        name: "client.dll".to_string(),
        base_addr: 0x7FFA_1200_0000,
        size_bytes: 64 * 1024 * 1024,
        pdb_loaded: true,
        pdb_symbols: vec![SymbolRange {
            rva_start: 0x1000,
            rva_end: 0x1200,
            name: "pdb_hot_fn".to_string(),
            signature: None,
            file: Some("src/hot.cpp".to_string()),
            line: Some(42),
        }],
        exports: vec![
            ExportSymbol {
                rva_start: 0x1000,
                rva_end: 0x1200,
                name: "export_shadowed_by_pdb".to_string(),
                ordinal: Some(1),
            },
            ExportSymbol {
                rva_start: 0x2000,
                rva_end: 0x2300,
                name: "ExportedApiFn".to_string(),
                ordinal: Some(12),
            },
        ],
        pdata: vec![
            // Deliberately unsorted to verify register_module sorts `.pdata` before binary search.
            RuntimeFunction {
                begin_address: 0x14_A200,
                end_address: 0x14_A480,
            },
            RuntimeFunction {
                begin_address: 0x3000,
                end_address: 0x3400,
            },
            RuntimeFunction {
                begin_address: 0x1000,
                end_address: 0x1200,
            },
            RuntimeFunction {
                begin_address: 0x2000,
                end_address: 0x2300,
            },
        ],
    });
    resolver
        .load_sidecar_json(
            r#"[
              {"module": "client.dll", "rva_start": "0x2000", "rva_end": "0x2300", "name": "sidecar_shadowed_by_export"},
              {"module": "client.dll", "rva_start": "0x3000", "rva_end": "0x3400", "name": "crate::sidecar_fn"}
            ]"#,
        )
        .expect("sidecar JSON should parse");
    resolver
}

#[test]
fn symbol_resolver_enforces_four_tier_precedence() {
    let resolver = setup_test_resolver();

    let t1 = resolver.resolve("client.dll", 0x1040);
    assert_eq!(t1.tier, SymbolTier::Pdb);
    assert_eq!(t1.name, "pdb_hot_fn");
    assert_eq!(t1.file_line.as_deref(), Some("src/hot.cpp:42"));

    let t2 = resolver.resolve("CLIENT.DLL", 0x2080);
    assert_eq!(t2.tier, SymbolTier::PeExport);
    assert_eq!(t2.name, "ExportedApiFn");
    assert_eq!(t2.module, "client.dll");

    let t3 = resolver.resolve("client.dll", 0x3120);
    assert_eq!(t3.tier, SymbolTier::SidecarMap);
    assert_eq!(t3.name, "crate::sidecar_fn");

    let t4 = resolver.resolve("client.dll", 0x14_A280);
    assert_eq!(t4.tier, SymbolTier::Pdata);
    assert_eq!(t4.name, "client.dll!fn_0x14A200");
}

#[test]
fn symbol_resolver_enforces_half_open_boundaries_and_va_lookup() {
    let resolver = setup_test_resolver();

    let before_start = resolver.resolve("client.dll", 0x14_A1FF);
    assert_eq!(before_start.tier, SymbolTier::Raw);
    assert_eq!(before_start.name, "client.dll!0x14A1FF");

    let at_start = resolver.resolve("client.dll", 0x14_A200);
    let at_last_byte = resolver.resolve("client.dll", 0x14_A47F);
    assert_eq!(at_start.tier, SymbolTier::Pdata);
    assert_eq!(at_last_byte.tier, SymbolTier::Pdata);
    assert_eq!(at_start.name, "client.dll!fn_0x14A200");
    assert_eq!(at_start.key, at_last_byte.key);
    assert_eq!(at_start.fn_start_rva, 0x14_A200);
    assert_eq!(at_start.fn_end_rva, 0x14_A480);

    let at_exclusive_end = resolver.resolve("client.dll", 0x14_A480);
    assert_eq!(at_exclusive_end.tier, SymbolTier::Raw);
    assert_eq!(at_exclusive_end.name, "client.dll!0x14A480");

    // Virtual address lookup resolves into the matching loaded module range.
    let va_hit = resolver.resolve_va(0x7FFA_1200_0000 + 0x14_A240);
    assert_eq!(va_hit.tier, SymbolTier::Pdata);
    assert_eq!(va_hit.name, "client.dll!fn_0x14A200");
    assert_eq!(va_hit.va, 0x7FFA_1200_0000 + 0x14_A240);

    let va_outside = resolver.resolve_va(0x7FFA_1200_0000 + 64 * 1024 * 1024);
    assert_eq!(va_outside.tier, SymbolTier::Raw);
    assert_eq!(va_outside.module, "unknown");
}

#[test]
fn sidecar_zen2sym_json_parser_supports_hex_decimal_and_unload() {
    let parsed = parse_sidecar_json(
        r#"[
          {"module": "app.exe", "rva_start": "0x1000", "rva_end": "0x1200", "name": "hex_fn"},
          {"module": "app.exe", "rvaStart": 8192, "rvaEnd": 8704, "name": "dec_fn"},
          {"module": "app.exe", "rva_start": "0x3000", "rva_end": "0x3000", "name": "empty_ignored"}
        ]"#,
    )
    .expect("valid sidecar JSON should parse");
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].rva_start, 0x1000);
    assert_eq!(parsed[1].rva_start, 8192);

    assert!(parse_sidecar_json(r#"{"not":"an array"}"#).is_err());
    assert!(parse_sidecar_json(
        r#"[{"module":"app.exe","rva_start":"0xZZ","rva_end":"0x10","name":"bad"}]"#
    )
    .is_err());

    let mut resolver = TieredSymbolResolver::new();
    resolver.register_module(ModuleSymbols {
        name: "app.exe".to_string(),
        base_addr: 0x7FF6_0000_0000,
        size_bytes: 1024 * 1024,
        pdata: vec![RuntimeFunction {
            begin_address: 0x1000,
            end_address: 0x1200,
        }],
        ..ModuleSymbols::default()
    });
    assert_eq!(resolver.resolve("app.exe", 0x1050).tier, SymbolTier::Pdata);
    let count = resolver
        .load_sidecar_json(
            r#"[{"module":"app.exe","rva_start":"0x1000","rva_end":"0x1200","name":"crate::hot"}]"#,
        )
        .expect("sidecar loads");
    assert_eq!(count, 1);
    assert_eq!(
        resolver.resolve("app.exe", 0x1050).tier,
        SymbolTier::SidecarMap
    );

    resolver.unload_module("app.exe");
    // Unloaded module loses its base/pdata, though sidecar name remains indexed if queried directly.
    assert_eq!(resolver.resolve_va(0x7FF6_0000_1050).tier, SymbolTier::Raw);
}

#[test]
fn symbol_lookup_preserves_enclosing_ranges_and_distinguishes_same_names() {
    let mut resolver = TieredSymbolResolver::new();
    let range = |start, end, name: &str| SymbolRange {
        rva_start: start,
        rva_end: end,
        name: name.into(),
        ..Default::default()
    };
    resolver.register_module(ModuleSymbols {
        name: "x.dll".into(),
        pdb_loaded: true,
        pdb_symbols: vec![
            SymbolRange {
                file: Some("x.cpp".into()),
                line: Some(42),
                ..range(0x100, 0x300, "outer")
            },
            range(0x130, 0x138, "middle"),
            range(0x140, 0x150, "inner"),
            SymbolRange {
                file: Some("x.cpp".into()),
                ..range(0x400, 0x500, "dup")
            },
            range(0x600, 0x700, "dup"),
        ],
        ..Default::default()
    });
    assert_eq!(
        resolver.resolve("x.dll", 0x120).file_line.as_deref(),
        Some("x.cpp:42")
    );
    assert_eq!(resolver.resolve("x.dll", 0x145).name, "inner");
    assert_eq!(resolver.resolve("x.dll", 0x160).name, "outer");
    assert_eq!(resolver.resolve("x.dll", 0x300).tier, SymbolTier::Raw);
    let first = resolver.resolve("x.dll", 0x420);
    assert_eq!(first.file_line, None);
    assert_eq!(first.key, resolver.resolve("X.DLL", 0x490).key);
    assert_ne!(first.key, resolver.resolve("x.dll", 0x620).key);
}

/// Builds a minimal valid x64 PE32+ image in either on-disk file layout (distinct raw offsets)
/// or mapped memory layout (offset == RVA), with:
/// - `.text`  @ RVA 0x1000 (code)
/// - `.rdata` @ RVA 0x2000 (IMAGE_EXPORT_DIRECTORY: 2 named exports + 1 forwarded export)
/// - `.pdata` @ RVA 0x3000 (RUNTIME_FUNCTION entries for ExportedWithPdata and a stripped private fn)
fn build_synthetic_x64_pe(mapped: bool) -> Vec<u8> {
    let (text_off, rdata_off, pdata_off, total_len) = if mapped {
        (0x1000usize, 0x2000usize, 0x3000usize, 0x4000usize)
    } else {
        (0x0200usize, 0x0400usize, 0x0600usize, 0x0800usize)
    };
    let mut img = vec![0u8; total_len];
    let put_u16 =
        |b: &mut [u8], off: usize, v: u16| b[off..off + 2].copy_from_slice(&v.to_le_bytes());
    let put_u32 =
        |b: &mut [u8], off: usize, v: u32| b[off..off + 4].copy_from_slice(&v.to_le_bytes());

    // DOS header
    img[0..2].copy_from_slice(b"MZ");
    let pe_off = 0x80usize;
    put_u32(&mut img, 0x3c, pe_off as u32);

    // PE signature + COFF header
    img[pe_off..pe_off + 4].copy_from_slice(b"PE\0\0");
    put_u16(&mut img, pe_off + 4, 0x8664); // AMD64
    put_u16(&mut img, pe_off + 6, 3); // 3 sections
    let opt_size = 240u16;
    put_u16(&mut img, pe_off + 20, opt_size);
    put_u16(&mut img, pe_off + 22, 0x2022); // DLL + EXECUTABLE

    // Optional header (PE32+)
    let opt_off = pe_off + 24;
    put_u16(&mut img, opt_off, 0x020b); // PE32+
    put_u32(&mut img, opt_off + 56, 0x4000); // SizeOfImage
    put_u32(&mut img, opt_off + 60, 0x0200); // SizeOfHeaders
    put_u32(&mut img, opt_off + 108, 16); // NumberOfRvaAndSizes

    // Data Directory 0: Export Table @ RVA 0x2000, size 0x180
    put_u32(&mut img, opt_off + 112, 0x2000);
    put_u32(&mut img, opt_off + 116, 0x0180);
    // Data Directory 3: Exception Table (.pdata) @ RVA 0x3000, size 24 (2 entries)
    put_u32(&mut img, opt_off + 112 + 3 * 8, 0x3000);
    put_u32(&mut img, opt_off + 112 + 3 * 8 + 4, 24);

    // Section headers
    let sec_off = opt_off + opt_size as usize;
    let sections: [(&[u8; 8], u32, u32, u32, u32); 3] = [
        (b".text\0\0\0", 0x1000, 0x1000, 0x0200, text_off as u32),
        (b".rdata\0\0", 0x1000, 0x2000, 0x0200, rdata_off as u32),
        (b".pdata\0\0", 0x1000, 0x3000, 0x0200, pdata_off as u32),
    ];
    for (idx, (name, v_size, v_addr, raw_size, raw_ptr)) in sections.into_iter().enumerate() {
        let s = sec_off + idx * 40;
        img[s..s + 8].copy_from_slice(name);
        put_u32(&mut img, s + 8, v_size);
        put_u32(&mut img, s + 12, v_addr);
        put_u32(&mut img, s + 16, raw_size);
        put_u32(&mut img, s + 20, raw_ptr);
    }

    // Export directory inside .rdata (RVA 0x2000):
    // 3 functions:
    //   [0] ExportedWithPdata @ RVA 0x1100 (covered by .pdata [0x1100..0x11C0))
    //   [1] ForwardedApi      @ RVA 0x20D0 (inside export dir -> forwarded string)
    //   [2] ExportedLeafFn    @ RVA 0x1200 (no .pdata entry; next .pdata begins @ 0x1280)
    put_u32(&mut img, rdata_off + 16, 1); // OrdinalBase = 1
    put_u32(&mut img, rdata_off + 20, 3); // NumberOfFunctions = 3
    put_u32(&mut img, rdata_off + 24, 3); // NumberOfNames = 3
    put_u32(&mut img, rdata_off + 28, 0x2040); // AddressOfFunctions
    put_u32(&mut img, rdata_off + 32, 0x2050); // AddressOfNames
    put_u32(&mut img, rdata_off + 36, 0x2060); // AddressOfNameOrdinals

    // AddressOfFunctions @ +0x40
    put_u32(&mut img, rdata_off + 0x40, 0x1100);
    put_u32(&mut img, rdata_off + 0x44, 0x20D0); // forwarded!
    put_u32(&mut img, rdata_off + 0x48, 0x1200);

    // AddressOfNames @ +0x50
    put_u32(&mut img, rdata_off + 0x50, 0x2080);
    put_u32(&mut img, rdata_off + 0x54, 0x20A0);
    put_u32(&mut img, rdata_off + 0x58, 0x20B8);

    // AddressOfNameOrdinals @ +0x60
    put_u16(&mut img, rdata_off + 0x60, 0);
    put_u16(&mut img, rdata_off + 0x62, 1);
    put_u16(&mut img, rdata_off + 0x64, 2);

    // Export name strings + forwarder string
    let write_cstr = |b: &mut [u8], off: usize, s: &[u8]| {
        b[off..off + s.len()].copy_from_slice(s);
        b[off + s.len()] = 0;
    };
    write_cstr(&mut img, rdata_off + 0x80, b"ExportedWithPdata");
    write_cstr(&mut img, rdata_off + 0xA0, b"ForwardedApi");
    write_cstr(&mut img, rdata_off + 0xB8, b"ExportedLeafFn");
    write_cstr(&mut img, rdata_off + 0xD0, b"NTDLL.RtlAllocateHeap");

    // .pdata RUNTIME_FUNCTION entries (12 bytes each):
    // [0] [0x1100..0x11C0) (matches ExportedWithPdata)
    // [1] [0x1280..0x1340) (stripped private function, not exported)
    put_u32(&mut img, pdata_off, 0x1100);
    put_u32(&mut img, pdata_off + 4, 0x11C0);
    put_u32(&mut img, pdata_off + 8, 0x2100);

    put_u32(&mut img, pdata_off + 12, 0x1280);
    put_u32(&mut img, pdata_off + 16, 0x1340);
    put_u32(&mut img, pdata_off + 20, 0x2120);

    img
}

#[test]
fn synthetic_x64_pe_parses_exports_pdata_and_skips_forwarders_in_file_and_mapped_layouts() {
    for (mapped, pe_bytes) in [
        (false, build_synthetic_x64_pe(false)),
        (true, build_synthetic_x64_pe(true)),
    ] {
        let parsed = if mapped {
            parse_pe_mapped_symbols(&pe_bytes).expect("mapped PE should parse")
        } else {
            parse_pe_file_symbols(&pe_bytes).expect("file PE should parse")
        };
        assert_eq!(parsed.image_size, 0x4000);
        assert_eq!(parsed.pdata.len(), 2);
        assert_eq!(
            parsed.pdata[0],
            RuntimeFunction {
                begin_address: 0x1100,
                end_address: 0x11C0
            }
        );
        assert_eq!(
            parsed.pdata[1],
            RuntimeFunction {
                begin_address: 0x1280,
                end_address: 0x1340
            }
        );

        // ForwardedApi must be skipped; only the 2 real local exports remain.
        assert_eq!(parsed.exports.len(), 2);
        assert_eq!(parsed.exports[0].name, "ExportedWithPdata");
        assert_eq!(parsed.exports[0].rva_start, 0x1100);
        assert_eq!(parsed.exports[0].rva_end, 0x11C0);
        assert_eq!(parsed.exports[0].ordinal, Some(1));

        // Leaf export without .pdata is bounded by the next .pdata begin_address (0x1280),
        // so it never swallows the stripped private function at [0x1280..0x1340).
        assert_eq!(parsed.exports[1].name, "ExportedLeafFn");
        assert_eq!(parsed.exports[1].rva_start, 0x1200);
        assert_eq!(parsed.exports[1].rva_end, 0x1280);
        assert_eq!(parsed.exports[1].ordinal, Some(3));

        let mut resolver = TieredSymbolResolver::new();
        resolver.register_module(ModuleSymbols {
            name: "synth.dll".into(),
            base_addr: 0x7FF9_0000_0000,
            size_bytes: u64::from(parsed.image_size),
            pdb_loaded: false,
            pdb_symbols: Vec::new(),
            exports: parsed.exports,
            pdata: parsed.pdata,
        });
        assert_eq!(
            resolver.resolve("synth.dll", 0x1140).tier,
            SymbolTier::PeExport
        );
        assert_eq!(
            resolver.resolve("synth.dll", 0x1140).name,
            "ExportedWithPdata"
        );
        assert_eq!(resolver.resolve("synth.dll", 0x1220).name, "ExportedLeafFn");
        // Private stripped function falls cleanly to Tier 4 (.pdata).
        let stripped = resolver.resolve("synth.dll", 0x12A0);
        assert_eq!(stripped.tier, SymbolTier::Pdata);
        assert_eq!(stripped.name, "synth.dll!fn_0x1280");
        // Uncovered gap falls cleanly to Raw.
        let raw = resolver.resolve("synth.dll", 0x11E0);
        assert_eq!(raw.tier, SymbolTier::Raw);
        assert_eq!(raw.name, "synth.dll!0x11E0");
    }

    // Malformed / truncated / non-x64 inputs degrade cleanly with Err, never panic.
    assert!(parse_pe_file_symbols(&[]).is_err());
    assert!(parse_pe_file_symbols(b"NOT_A_PE").is_err());
    let mut bad_machine = build_synthetic_x64_pe(false);
    bad_machine[0x84..0x86].copy_from_slice(&0x014cu16.to_le_bytes()); // x86 instead of x64
    assert!(parse_pe_file_symbols(&bad_machine).is_err());
}

#[test]
fn load_module_from_path_auto_loads_adjacent_sidecar_and_preserves_precedence() {
    let dir = std::env::temp_dir().join(format!(
        "zen2top-sym-fixture-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).expect("create temp fixture dir");
    let dll_path = dir.join("fixture.dll");
    let sidecar_path = dir.join("fixture.dll.zen2sym.json");
    std::fs::write(&dll_path, build_synthetic_x64_pe(false)).expect("write synthetic PE");
    std::fs::write(
        &sidecar_path,
        r#"[
            {"module":"fixture.dll","rva_start":"0x1100","rva_end":"0x11C0","name":"sidecar_shadowed_by_export"},
            {"module":"fixture.dll","rva_start":"0x1280","rva_end":"0x1340","name":"fixture::private_worker"}
        ]"#,
    )
    .expect("write sidecar JSON");

    let mut resolver = TieredSymbolResolver::new();
    let opts = SymbolLoadOptions {
        enable_pdb: false,
        auto_load_sidecars: true,
        ..Default::default()
    };
    let report =
        resolver.load_module_from_path("fixture.dll", &dll_path, 0x7FF8_2000_0000, 0, &opts);
    assert_eq!(report.pdb_status, PdbLoadStatus::Disabled);
    assert_eq!(report.export_count, 2);
    assert_eq!(report.pdata_count, 2);
    assert_eq!(report.sidecar_count, 2);

    // Tier 2 PE Export beats Tier 3 Sidecar.
    let exp = resolver.resolve_va(0x7FF8_2000_0000 + 0x1120);
    assert_eq!(exp.tier, SymbolTier::PeExport);
    assert_eq!(exp.name, "ExportedWithPdata");

    // Tier 3 Sidecar beats Tier 4 .pdata.
    let sc = resolver.resolve_va(0x7FF8_2000_0000 + 0x1290);
    assert_eq!(sc.tier, SymbolTier::SidecarMap);
    assert_eq!(sc.name, "fixture::private_worker");

    // Missing file still registers module metadata and degrades to Raw without panicking.
    let missing_report = resolver.load_module_from_path(
        "missing.dll",
        &dir.join("does_not_exist.dll"),
        0x7FF8_3000_0000,
        0x2000,
        &SymbolLoadOptions::default(),
    );
    assert_eq!(missing_report.export_count, 0);
    assert_eq!(missing_report.pdata_count, 0);
    assert_eq!(
        resolver.resolve_va(0x7FF8_3000_0000 + 0x55).name,
        "missing.dll!0x55"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(windows)]
#[inline(never)]
extern "C" fn zen2top_symbol_resolver_live_probe() -> u64 {
    std::hint::black_box(0x5A45_4E32_u64)
}

#[cfg(windows)]
#[test]
fn live_windows_module_enumeration_and_pe_parsing_work_on_real_system_dlls() {
    use zen2top_platform::win32::{
        modules::{
            enumerate_modules_from_handle, enumerate_process_modules_graceful,
            ModuleEnumerationStatus,
        },
        process::{open_process, ProcessAccess, ProcessOpen},
    };

    let pid = std::process::id();
    let snap = enumerate_process_modules_graceful(pid);
    assert_eq!(snap.status, ModuleEnumerationStatus::Enumerated);
    assert!(!snap.modules.is_empty());

    let ntdll = snap
        .modules
        .iter()
        .find(|m| m.image_name().eq_ignore_ascii_case("ntdll.dll"))
        .expect("ntdll.dll must be loaded in current process");
    let kernel32 = snap
        .modules
        .iter()
        .find(|m| m.image_name().eq_ignore_ascii_case("kernel32.dll"))
        .expect("kernel32.dll must be loaded in current process");

    // Handle-based enumeration also succeeds with RAII SafeHandle.
    if let ProcessOpen::Opened(handle) =
        open_process(pid, ProcessAccess::ReadMemory).expect("open current process")
    {
        let by_handle = enumerate_modules_from_handle(&handle).expect("enumerate from handle");
        assert!(by_handle
            .iter()
            .any(|m| m.image_name().eq_ignore_ascii_case("ntdll.dll")));
        assert!(by_handle
            .iter()
            .any(|m| m.image_name().eq_ignore_ascii_case("kernel32.dll")));
    } else {
        panic!("expected current process handle to open");
    }

    // Real PE export & .pdata parsing against real Windows system DLLs.
    let ntdll_pe = load_pe_file_symbols(&ntdll.path).expect("parse real ntdll.dll");
    assert!(ntdll_pe.exports.len() > 100);
    assert!(ntdll_pe.pdata.len() > 100);
    assert!(ntdll_pe
        .exports
        .iter()
        .any(|e| e.name == "NtQuerySystemInformation" && e.rva_end > e.rva_start));

    let k32_pe = load_pe_file_symbols(&kernel32.path).expect("parse real kernel32.dll");
    assert!(k32_pe.exports.len() > 100);
    assert!(k32_pe.pdata.len() > 100);
    assert!(k32_pe
        .exports
        .iter()
        .any(|e| e.name == "GetCurrentProcessId" && e.rva_end > e.rva_start));

    // Graceful degradation on invalid/nonexistent PIDs (never panic).
    let zero_snap = enumerate_process_modules_graceful(0);
    assert_eq!(zero_snap.status, ModuleEnumerationStatus::ProcessNotFound);
    assert!(zero_snap.modules.is_empty());

    let missing_snap = enumerate_process_modules_graceful(u32::MAX - 3);
    assert_ne!(missing_snap.status, ModuleEnumerationStatus::Enumerated);
    assert!(missing_snap.modules.is_empty());

    // System PID 4 (typically ERROR_ACCESS_DENIED) must never panic.
    let _sys_snap = enumerate_process_modules_graceful(4);
}

#[cfg(windows)]
#[test]
fn live_four_tier_resolution_pdb_export_sidecar_pdata_and_stack_on_current_process() {
    use zen2top_platform::headless::{run_no_pmu_capture, CaptureRequest, RawProfilerSample};

    // Keep probe function alive so linker retains its PDB entry.
    assert_eq!(zen2top_symbol_resolver_live_probe(), 0x5A45_4E32_u64);
    let probe_va = zen2top_symbol_resolver_live_probe as *const () as usize as u64;

    let (mut resolver, report) =
        TieredSymbolResolver::from_pid(std::process::id(), &SymbolLoadOptions::default());
    assert!(!report.access_denied);
    assert!(!report.process_not_found);
    assert!(report.modules_loaded > 0);
    assert!(report.export_modules > 0);
    assert!(report.pdata_modules > 0);
    assert!(resolver.has_module("ntdll.dll"));
    assert!(resolver.has_module("kernel32.dll"));

    // Tier 1: Current test binary has a local MSVC PDB right next to the .exe.
    let exe_name = std::env::current_exe()
        .unwrap()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let exe_report = report
        .modules
        .iter()
        .find(|m| m.name.eq_ignore_ascii_case(&exe_name));
    let probe_resolved = resolver.resolve_va(probe_va);
    assert_eq!(
        probe_resolved.tier,
        SymbolTier::Pdb,
        "expected Tier 1 PDB for local test binary probe, exe_report={exe_report:?}, got: {probe_resolved:?}"
    );
    assert!(
        probe_resolved
            .name
            .contains("zen2top_symbol_resolver_live_probe"),
        "unexpected PDB name: {}",
        probe_resolved.name
    );
    assert!(
        probe_resolved
            .file_line
            .as_deref()
            .is_some_and(|fl| fl.contains("symbols_tests.rs:")),
        "expected file:line from PDB, got: {:?}",
        probe_resolved.file_line
    );

    // Tier 2: Real Windows DLL without local PDB resolves via PE Export (never masquerading as PDB).
    let k32_entry = report
        .modules
        .iter()
        .find(|m| m.name.eq_ignore_ascii_case("kernel32.dll"))
        .expect("kernel32 report present");
    let k32_path = zen2top_platform::win32::modules::enumerate_modules(std::process::id())
        .unwrap()
        .into_iter()
        .find(|m| m.image_name().eq_ignore_ascii_case("kernel32.dll"))
        .unwrap()
        .path;
    let k32_pe = load_pe_file_symbols(&k32_path).unwrap();
    let k32_export = k32_pe
        .exports
        .iter()
        .find(|e| e.name == "GetCurrentProcessId")
        .expect("GetCurrentProcessId export in kernel32.dll");
    let k32_va = k32_entry.base_addr + u64::from(k32_export.rva_start);
    let k32_resolved = resolver.resolve_va(k32_va);
    assert_eq!(k32_resolved.tier, SymbolTier::PeExport);
    assert_eq!(k32_resolved.name, "GetCurrentProcessId");

    // Tier 4 -> Tier 3 precedence on a real stripped .pdata function inside ntdll.dll.
    let ntdll_mod = zen2top_platform::win32::modules::enumerate_modules(std::process::id())
        .unwrap()
        .into_iter()
        .find(|m| m.image_name().eq_ignore_ascii_case("ntdll.dll"))
        .unwrap();
    let ntdll_pe = load_pe_file_symbols(&ntdll_mod.path).unwrap();
    let pdata_only = ntdll_pe
        .pdata
        .iter()
        .find(|pf| resolver.resolve("ntdll.dll", pf.begin_address).tier == SymbolTier::Pdata)
        .expect("ntdll.dll should contain non-exported .pdata functions");

    let pdata_va = ntdll_mod.base_address as u64 + u64::from(pdata_only.begin_address);
    let before_sidecar = resolver.resolve_va(pdata_va);
    assert_eq!(before_sidecar.tier, SymbolTier::Pdata);
    assert!(before_sidecar.name.starts_with("ntdll.dll!fn_0x"));

    // Resolve a multi-frame live stack covering PDB + Export + .pdata + Unknown VA.
    let stack = resolver.resolve_stack(&[probe_va, k32_va, pdata_va, 0xDEAD_BEEF]);
    assert_eq!(stack.len(), 4);
    assert_eq!(stack[0].tier, SymbolTier::Pdb);
    assert_eq!(stack[1].tier, SymbolTier::PeExport);
    assert_eq!(stack[2].tier, SymbolTier::Pdata);
    assert_eq!(stack[3].tier, SymbolTier::Raw);
    assert_eq!(stack[3].module, "unknown");

    // Load a sidecar entry over the stripped .pdata function -> upgrades to Tier 3 SidecarMap,
    // while sidecar entries over GetCurrentProcessId and our live PDB probe stay shadowed by
    // Tier 2 PeExport and Tier 1 Pdb respectively.
    let sidecar_json = format!(
        r#"[
            {{"module":"ntdll.dll","rva_start":{},"rva_end":{},"name":"ntdll_sidecar_named"}},
            {{"module":"kernel32.dll","rva_start":{},"rva_end":{},"name":"should_be_shadowed_by_export"}},
            {{"module":"{}","rva_start":{},"rva_end":{},"name":"should_be_shadowed_by_pdb"}}
        ]"#,
        pdata_only.begin_address,
        pdata_only.end_address,
        k32_export.rva_start,
        k32_export.rva_end,
        probe_resolved.module,
        probe_resolved.fn_start_rva,
        probe_resolved.fn_end_rva
    );
    resolver.load_sidecar_json(&sidecar_json).unwrap();
    let after_sidecar = resolver.resolve_va(pdata_va);
    assert_eq!(after_sidecar.tier, SymbolTier::SidecarMap);
    assert_eq!(after_sidecar.name, "ntdll_sidecar_named");
    assert_eq!(resolver.resolve_va(k32_va).tier, SymbolTier::PeExport);
    assert_eq!(resolver.resolve_va(k32_va).name, "GetCurrentProcessId");
    assert_eq!(resolver.resolve_va(probe_va).tier, SymbolTier::Pdb);
    assert!(resolver
        .resolve_va(probe_va)
        .name
        .contains("zen2top_symbol_resolver_live_probe"));

    // Verify dynamic register_image_load (used by ETW IMAGE_LOAD events) loads real PE exports.
    let mut dynamic_resolver = TieredSymbolResolver::new();
    let dyn_report = dynamic_resolver.register_image_load(
        "kernel32.dll",
        &k32_path,
        0x7FFA_8000_0000,
        0,
        &SymbolLoadOptions {
            enable_pdb: false,
            ..Default::default()
        },
    );
    assert_eq!(dyn_report.pdb_status, PdbLoadStatus::Disabled);
    assert!(dyn_report.export_count > 100);
    assert_eq!(
        dynamic_resolver
            .resolve_va(0x7FFA_8000_0000 + u64::from(k32_export.rva_start))
            .name,
        "GetCurrentProcessId"
    );

    // Verify graceful degradation when populating an invalid PID.
    let (_, bad_report) = TieredSymbolResolver::from_pid(0, &SymbolLoadOptions::default());
    assert!(bad_report.process_not_found);
    assert_eq!(bad_report.modules_loaded, 0);

    // Verify headless capture automatically populates live symbols for target_pid when
    // include_profiler is true and no explicit SymbolResolver is passed.
    let req = CaptureRequest {
        no_pmu: true,
        include_profiler: true,
        target_pid: Some(std::process::id()),
        profiler_samples: vec![RawProfilerSample {
            module: "kernel32.dll".into(),
            rva: k32_export.rva_start,
            weight: 10,
            blocked_ms: None,
            waker: None,
        }],
        ..Default::default()
    };
    let (_, headless_report) = run_no_pmu_capture(&req).expect("headless capture should succeed");
    let prof = headless_report
        .profiler
        .expect("profiler summary should be populated");
    assert_eq!(prof.on_cpu_top.len(), 1);
    assert_eq!(prof.on_cpu_top[0].name, "GetCurrentProcessId");
    assert_eq!(prof.on_cpu_top[0].tier, SymbolTier::PeExport);
}

#[cfg(windows)]
#[test]
fn concurrent_pdb_loading_serializes_dbghelp_and_cleans_up_cleanly() {
    let exe_path = std::env::current_exe().expect("current exe path");
    let exe_name = exe_path.file_name().unwrap().to_string_lossy().into_owned();
    let probe_va = zen2top_symbol_resolver_live_probe as *const () as usize as u64;
    let exe_base = zen2top_platform::win32::modules::enumerate_modules(std::process::id())
        .unwrap()
        .into_iter()
        .find(|m| m.image_name().eq_ignore_ascii_case(&exe_name))
        .expect("current exe module")
        .base_address as u64;

    let handles: Vec<_> = (0..4)
        .map(|_| {
            let exe_path = exe_path.clone();
            let exe_name = exe_name.clone();
            std::thread::spawn(move || {
                let opts = SymbolLoadOptions {
                    enable_pdb: true,
                    load_pdb_lines: false,
                    auto_load_sidecars: false,
                    ..Default::default()
                };
                for _ in 0..2 {
                    let mut resolver = TieredSymbolResolver::new();
                    let report =
                        resolver.load_module_from_path(&exe_name, &exe_path, exe_base, 0, &opts);
                    assert!(matches!(report.pdb_status, PdbLoadStatus::Loaded { .. }));
                    let hit = resolver.resolve_va(probe_va);
                    assert_eq!(hit.tier, SymbolTier::Pdb);
                    assert!(hit.name.contains("zen2top_symbol_resolver_live_probe"));
                }
            })
        })
        .collect();
    for handle in handles {
        handle
            .join()
            .expect("concurrent dbghelp thread should not panic");
    }
}
