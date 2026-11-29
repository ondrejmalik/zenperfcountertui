use zen2top_platform::allocator::{
    classify_layer1, AllocatorInspector, AllocatorKind, AllocatorObservation,
    Layer1AllocatorInspector, ObservedModule, RminjectMode, RminjectState,
};

fn mod_only(name: &str) -> ObservedModule {
    ObservedModule {
        name: name.to_string(),
        exports: Vec::new(),
    }
}

#[test]
fn layer1_classifies_standard_crt_and_heapalloc_empirically() {
    let inspector = Layer1AllocatorInspector;
    let obs = AllocatorObservation {
        modules: vec![mod_only("ntdll.dll"), mod_only("ucrtbase.dll")],
        has_crt_malloc: true,
        has_heap_alloc: true,
        has_virtual_alloc: false,
        private_rw_reserved_mib: 64.0,
        private_rw_huge_2mib_mib: 0.0,
        private_rw_large_reservations: 0,
        ws_mib: 900.0,
        peak_ws_mib: 1820.0,
        protected_process: false,
        has_lock_memory_privilege: true,
        avail_phys_pct: 50.0,
        total_ram_gib: 32.0,
    };

    let report = inspector.inspect(&obs).expect("inspection should succeed");
    assert_eq!(report.kind, AllocatorKind::StandardCrtHeapAlloc);
    assert_eq!(report.label, "Standard CRT / Win32 HeapAlloc");
    assert_eq!(report.rminject_eligibility.state, RminjectState::Eligible);
    assert!(report.rminject_eligibility.can_relaunch);
    assert_eq!(
        report.rminject_eligibility.recommended_mode,
        RminjectMode::Large
    );
    assert_eq!(report.rminject_eligibility.recommended_huge_gib, 3);
    assert!(report.rminject_eligibility.warnings.is_empty());
}

#[test]
fn layer1_classifies_direct_virtualalloc_and_private_rw_profile() {
    let obs = AllocatorObservation {
        modules: vec![mod_only("kernel32.dll"), mod_only("ntdll.dll")],
        has_crt_malloc: false,
        has_heap_alloc: false,
        has_virtual_alloc: true,
        private_rw_reserved_mib: 2048.0,
        private_rw_huge_2mib_mib: 0.0,
        private_rw_large_reservations: 8,
        has_lock_memory_privilege: true,
        avail_phys_pct: 60.0,
        total_ram_gib: 32.0,
        ..AllocatorObservation::default()
    };

    let report = classify_layer1(&obs);
    assert_eq!(report.kind, AllocatorKind::DirectVirtualAlloc);
    assert_eq!(report.label, "Direct VirtualAlloc / Custom Private RW");
    assert_eq!(
        report.rminject_eligibility.state,
        RminjectState::CustomAllocator
    );
    assert!(!report.rminject_eligibility.can_relaunch);
    assert_eq!(report.rminject_eligibility.recommended_huge_gib, 0);
}

#[test]
fn layer1_classifies_managed_jit_and_unknown_fallback() {
    let dotnet = AllocatorObservation {
        modules: vec![mod_only("coreclr.dll"), mod_only("clrjit.dll")],
        has_crt_malloc: false,
        has_heap_alloc: true,
        has_virtual_alloc: true,
        ..AllocatorObservation::default()
    };
    let dotnet_report = classify_layer1(&dotnet);
    assert_eq!(dotnet_report.kind, AllocatorKind::ManagedJitRuntime);
    assert_eq!(dotnet_report.label, "Managed / JIT Runtime");
    assert_eq!(
        dotnet_report.rminject_eligibility.state,
        RminjectState::GcVirtualAlloc
    );
    assert!(!dotnet_report.rminject_eligibility.can_relaunch);

    let unknown = AllocatorObservation::default();
    let unknown_report = classify_layer1(&unknown);
    assert_eq!(unknown_report.kind, AllocatorKind::UnknownFallback);
    assert_eq!(unknown_report.label, "Unknown (Layer 1 OS Fallback)");
    assert!(!unknown_report.rminject_eligibility.can_relaunch);
}

#[test]
fn layer1_detects_all_five_known_allocator_dlls_and_exports_without_app_tables() {
    let cases = [
        (
            r"C:\app\mimalloc-override.dll",
            AllocatorKind::Mimalloc,
            RminjectState::AlreadyMimalloc,
        ),
        (
            "jemalloc.dll",
            AllocatorKind::Jemalloc,
            RminjectState::CustomAllocator,
        ),
        (
            "tbbmalloc_proxy.dll",
            AllocatorKind::Tbbmalloc,
            RminjectState::CustomAllocator,
        ),
        (
            "rpmalloc.dll",
            AllocatorKind::Rpmalloc,
            RminjectState::CustomAllocator,
        ),
        (
            "tcmalloc_minimal.dll",
            AllocatorKind::Tcmalloc,
            RminjectState::CustomAllocator,
        ),
    ];

    for (dll, expected_kind, expected_state) in cases {
        let obs = AllocatorObservation {
            modules: vec![mod_only(dll), mod_only("ucrtbase.dll")],
            ..AllocatorObservation::default()
        };
        let report = classify_layer1(&obs);
        assert_eq!(report.kind, expected_kind);
        assert!(report.label.contains(expected_kind.generic_label()));
        assert_eq!(report.rminject_eligibility.state, expected_state);
        assert!(!report.rminject_eligibility.can_relaunch);
    }

    // Export-only empirical detection on an arbitrarily named module (zero hardcoded DLL/app names).
    let export_obs = AllocatorObservation {
        modules: vec![ObservedModule {
            name: "engine_runtime.dll".to_string(),
            exports: vec!["_mi_stats_main".to_string(), "mi_arena_count".to_string()],
        }],
        ..AllocatorObservation::default()
    };
    let export_report = classify_layer1(&export_obs);
    assert_eq!(export_report.kind, AllocatorKind::Mimalloc);
    assert_eq!(
        export_report.rminject_eligibility.state,
        RminjectState::AlreadyMimalloc
    );
}

#[test]
fn rminject_guardrails_block_protected_and_lock_large_without_privilege_or_ram() {
    let base_crt = AllocatorObservation {
        modules: vec![mod_only("ucrtbase.dll")],
        has_crt_malloc: true,
        has_heap_alloc: true,
        has_virtual_alloc: false,
        ws_mib: 1500.0,
        peak_ws_mib: 2048.0,
        protected_process: false,
        has_lock_memory_privilege: false,
        avail_phys_pct: 15.0,
        total_ram_gib: 32.0,
        ..AllocatorObservation::default()
    };

    let low_priv = classify_layer1(&base_crt);
    assert_eq!(low_priv.rminject_eligibility.state, RminjectState::Eligible);
    assert!(low_priv.rminject_eligibility.can_relaunch);
    assert_eq!(
        low_priv.rminject_eligibility.recommended_mode,
        RminjectMode::Standard
    );
    assert_eq!(low_priv.rminject_eligibility.recommended_huge_gib, 0);
    assert_eq!(low_priv.rminject_eligibility.warnings.len(), 2);

    let mut protected = base_crt;
    protected.protected_process = true;
    protected.has_lock_memory_privilege = true;
    protected.avail_phys_pct = 60.0;
    let blocked = classify_layer1(&protected);
    assert_eq!(
        blocked.rminject_eligibility.state,
        RminjectState::BlockedGuardrail
    );
    assert!(!blocked.rminject_eligibility.can_relaunch);
    assert_eq!(blocked.rminject_eligibility.recommended_huge_gib, 0);
}

#[test]
fn loaded_crt_without_allocation_imports_is_not_eligible() {
    let report = classify_layer1(&AllocatorObservation {
        modules: vec![mod_only("ucrtbase.dll")],
        ..Default::default()
    });
    assert_eq!(report.kind, AllocatorKind::UnknownFallback);
    assert!(!report.rminject_eligibility.can_relaunch);
    assert_eq!(report.matched_module.as_deref(), Some("ucrtbase.dll"));
}

#[test]
fn large_page_recommendation_requires_observed_ram_budget_and_working_set() {
    let base = AllocatorObservation {
        has_crt_malloc: true,
        has_lock_memory_privilege: true,
        ws_mib: 1024.0,
        avail_phys_pct: 25.0,
        total_ram_gib: 4.0,
        ..Default::default()
    };
    for total_ram_gib in [0.0, 4.0, f64::NAN, f64::INFINITY] {
        let report = classify_layer1(&AllocatorObservation {
            total_ram_gib,
            ..base.clone()
        });
        let eligibility = report.rminject_eligibility;
        assert!(eligibility.can_relaunch);
        assert_eq!(eligibility.max_safe_gib, 0);
        assert_eq!(eligibility.recommended_huge_gib, 0);
        assert_eq!(eligibility.recommended_mode, RminjectMode::Standard);
        assert!(!eligibility.warnings.is_empty());
    }
    let report = classify_layer1(&AllocatorObservation {
        ws_mib: 0.0,
        total_ram_gib: 32.0,
        ..base
    });
    assert_eq!(report.rminject_eligibility.recommended_huge_gib, 0);
}

#[test]
fn virtualalloc_import_without_valid_profile_is_not_allocator_evidence() {
    for (count, mib) in [
        (0, 0.0),
        (1, 128.0),
        (2, 63.0),
        (2, f64::NAN),
        (2, f64::INFINITY),
        (2, -128.0),
    ] {
        let observation = AllocatorObservation {
            has_virtual_alloc: true,
            private_rw_large_reservations: count,
            private_rw_reserved_mib: mib,
            ..Default::default()
        };
        let report = classify_layer1(&observation);
        assert_eq!(report.kind, AllocatorKind::UnknownFallback);
        assert_eq!(
            report.detection_method,
            "PE IAT VirtualAlloc without verified Private RW profile"
        );
        assert!(!report.rminject_eligibility.can_relaunch);
        assert_eq!(report.rminject_eligibility.recommended_huge_gib, 0);
        assert!(report
            .rminject_eligibility
            .reason
            .contains("without verified"));
    }
}

#[test]
fn allocator_evidence_preserves_profile_and_import_distinctions() {
    let profile = AllocatorObservation {
        private_rw_large_reservations: 2,
        private_rw_reserved_mib: 64.0,
        ..Default::default()
    };
    for (has_virtual_alloc, expected_method) in [
        (false, "Private RW reservation profile"),
        (true, "PE IAT VirtualAlloc + Private RW profile"),
    ] {
        let report = classify_layer1(&AllocatorObservation {
            has_virtual_alloc,
            ..profile.clone()
        });
        assert_eq!(report.kind, AllocatorKind::DirectVirtualAlloc);
        assert_eq!(report.detection_method, expected_method);
        assert!(!report.rminject_eligibility.can_relaunch);
    }

    for mib in [0.0, 64.0, 127.0, 128.0, f64::INFINITY] {
        let mixed = AllocatorObservation {
            has_virtual_alloc: true,
            has_heap_alloc: true,
            private_rw_large_reservations: 2,
            private_rw_reserved_mib: mib,
            ..Default::default()
        };
        let report = classify_layer1(&mixed);
        let (kind, method) = if mib == 128.0 {
            (
                AllocatorKind::DirectVirtualAlloc,
                "PE IAT VirtualAlloc + Private RW profile",
            )
        } else {
            (
                AllocatorKind::UnknownFallback,
                "Mixed PE IAT HeapAlloc and VirtualAlloc; allocator unverified",
            )
        };
        assert_eq!(report.kind, kind);
        assert_eq!(report.detection_method, method);
        assert!(!report.rminject_eligibility.can_relaunch);
        assert_eq!(report.rminject_eligibility.recommended_huge_gib, 0);

        assert_eq!(
            report.rminject_eligibility.state,
            RminjectState::CustomAllocator
        );
        if kind == AllocatorKind::DirectVirtualAlloc {
            assert_eq!(
                report.rminject_eligibility.reason,
                "Skipped: PE IAT VirtualAlloc + Private RW profile; relaunch eligibility unverified."
            );
        }

        // Verified malloc retains precedence even with VirtualAlloc imports.
        let report = classify_layer1(&AllocatorObservation {
            has_crt_malloc: true,
            ..mixed.clone()
        });
        assert_eq!(report.kind, AllocatorKind::StandardCrtHeapAlloc);
        assert_eq!(report.detection_method, "PE IAT CRT / HeapAlloc");
        assert!(report.rminject_eligibility.can_relaunch);

        // HeapAlloc-only remains a verified standard import, regardless of profile.
        let report = classify_layer1(&AllocatorObservation {
            has_virtual_alloc: false,
            ..mixed
        });
        assert_eq!(report.kind, AllocatorKind::StandardCrtHeapAlloc);
        assert_eq!(report.detection_method, "PE IAT CRT / HeapAlloc");
        assert!(report.rminject_eligibility.can_relaunch);
    }
}
