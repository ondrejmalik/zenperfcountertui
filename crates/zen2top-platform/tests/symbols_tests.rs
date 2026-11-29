use zen2top_platform::symbols::{
    parse_sidecar_json, ExportSymbol, ModuleSymbols, RuntimeFunction, SymbolRange, SymbolResolver,
    SymbolTier, TieredSymbolResolver,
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
    let at_last_byte = resolver.resolve("CLIENT.DLL", 0x14_A47F);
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
    assert_eq!(va_hit.key, at_start.key);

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

#[test]
fn symbol_keys_distinguish_overlapping_same_start_ranges_without_changing_precedence() {
    let mut resolver = TieredSymbolResolver::new();
    let range = |start, end, name: &str| SymbolRange {
        rva_start: start,
        rva_end: end,
        name: name.into(),
        ..Default::default()
    };
    resolver.register_module(ModuleSymbols {
        name: "client.dll".into(),
        pdb_loaded: true,
        pdb_symbols: vec![
            SymbolRange {
                signature: Some("void pdb_fn()".into()),
                ..range(0x100, 0x120, "pdb_fn")
            },
            // Same-start entries retain the existing last-matching-range rule:
            // the later inner range wins only while its shorter span contains the RVA.
            range(0x300, 0x400, "pdb_overlap"),
            range(0x300, 0x350, "pdb_overlap"),
        ],
        exports: vec![ExportSymbol {
            rva_start: 0x100,
            rva_end: 0x200,
            name: "export_fn".into(),
            ordinal: Some(7),
        }],
        ..Default::default()
    });

    let pdb = resolver.resolve("client.dll", 0x110);
    let pdb_same_range = resolver.resolve("CLIENT.DLL", 0x115);
    let export = resolver.resolve("client.dll", 0x180);
    assert_eq!(pdb.tier, SymbolTier::Pdb);
    assert_eq!(pdb.name, "pdb_fn");
    assert_eq!(export.tier, SymbolTier::PeExport);
    assert_eq!(export.name, "export_fn");
    assert_eq!(pdb.fn_start_rva, export.fn_start_rva);
    assert_eq!(pdb.key, pdb_same_range.key);
    assert_ne!(pdb.key, export.key);

    let inner = resolver.resolve("client.dll", 0x320);
    let inner_same_range = resolver.resolve("CLIENT.DLL", 0x340);
    let outer = resolver.resolve("client.dll", 0x380);
    let outer_same_range = resolver.resolve("client.dll", 0x390);
    assert_eq!(inner.name, "pdb_overlap");
    assert_eq!(inner.fn_start_rva, 0x300);
    assert_eq!(inner.fn_end_rva, 0x350);
    assert_eq!(outer.name, "pdb_overlap");
    assert_eq!(outer.fn_start_rva, 0x300);
    assert_eq!(outer.fn_end_rva, 0x400);
    assert_eq!(inner.key, inner_same_range.key);
    assert_eq!(outer.key, outer_same_range.key);
    assert_ne!(inner.key, outer.key);
}

#[test]
fn symbol_keys_preserve_case_normalized_identity_for_unregistered_modules() {
    let mut resolver = TieredSymbolResolver::new();
    resolver
        .load_sidecar_json(
            r#"[
              {"module":"x.dll","rva_start":1,"rva_end":8,"name":"sidecar_wait"},
              {"module":"x.dll","rva_start":16,"rva_end":24,"name":"sidecar_custom","signature":"x.dll!custom"}
            ]"#,
        )
        .unwrap();

    assert_eq!(
        resolver.resolve("x.dll", 1).key,
        resolver.resolve("X.DLL", 7).key
    );
    assert_eq!(
        resolver.resolve("x.dll", 16).key,
        resolver.resolve("X.DLL", 23).key
    );
    assert_eq!(
        resolver.resolve("raw.dll", 0x20).key,
        resolver.resolve("RAW.DLL", 0x20).key
    );
}
