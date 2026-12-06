use zen2top_platform::pmu::contention::{
    apply_confirmed_eviction, classify_occupant, EvictionDecision, EvictionExecutor,
    EvictionPromptState, PmcContentionReport, PmcOccupant, PmcOccupantKind,
};

#[derive(Default)]
struct RecordingExecutor(Vec<PmcOccupant>);

impl EvictionExecutor for RecordingExecutor {
    fn evict_occupant(&mut self, occupant: &PmcOccupant) -> anyhow::Result<()> {
        self.0.push(occupant.clone());
        Ok(())
    }
}

fn process(pid: Option<u32>, name: &str, path: Option<&str>) -> PmcOccupant {
    classify_occupant(
        PmcOccupantKind::CompetingProcess,
        name,
        pid,
        path.map(str::to_owned),
        None,
    )
}

fn session(name: Option<&str>) -> PmcOccupant {
    classify_occupant(
        PmcOccupantKind::EtwPmcSession,
        "ETW session",
        None,
        None,
        name.map(str::to_owned),
    )
}

fn hardware_reset(name: &str) -> PmcOccupant {
    classify_occupant(
        PmcOccupantKind::HardwarePmcReset,
        name,
        None,
        Some(r"C:\Program Files\AMD\AMDuProf\bin\AMDuProfPcm.exe".to_owned()),
        None,
    )
}

fn unknown() -> PmcOccupant {
    classify_occupant(
        PmcOccupantKind::UnknownProtectedHolder,
        "Unknown / Protected PMC holder",
        None,
        None,
        None,
    )
}

fn forged(mut occupant: PmcOccupant) -> PmcOccupant {
    assert!(!occupant.evictable, "{occupant:?}");
    assert!(occupant.refusal_reason.is_some(), "{occupant:?}");
    occupant.evictable = true;
    occupant.refusal_reason = None;
    occupant
}

fn prompt(detected: bool, occupants: Vec<PmcOccupant>) -> EvictionPromptState {
    EvictionPromptState::new(PmcContentionReport {
        detected,
        occupants,
        summary: "PMC busy".into(),
        remediation: "Review contention".into(),
    })
}

fn assert_refused(mut state: EvictionPromptState, expected: EvictionDecision) {
    state.set_confirm(true);
    assert!(state.evictable_occupants().is_empty());
    assert_eq!(
        state.refused_occupants().len(),
        state.report().occupants.len()
    );
    assert_eq!(state.resolve_interactive(), expected);
    let mut executor = RecordingExecutor::default();
    assert_eq!(
        apply_confirmed_eviction(&state, false, &mut executor).unwrap(),
        expected
    );
    assert!(executor.0.is_empty());
}

fn assert_sessions_execute(occupants: Vec<PmcOccupant>) {
    let mut state = prompt(true, occupants.clone());
    state.set_confirm(true);
    assert_eq!(
        state.evictable_occupants(),
        occupants.iter().collect::<Vec<_>>()
    );
    let mut executor = RecordingExecutor::default();
    assert_eq!(
        apply_confirmed_eviction(&state, false, &mut executor).unwrap(),
        EvictionDecision::ConfirmedEvict
    );
    assert_eq!(executor.0, occupants);
}

#[test]
fn malformed_and_unknown_occupants_are_refused_even_with_forged_flags() {
    for occupant in [
        unknown(),
        process(None, "profiler.exe", None),
        process(Some(0), "profiler.exe", None),
        process(Some(23), "", None),
        process(Some(23), "   ", None),
        process(Some(23), "profiler.exe\0hidden", None),
        process(Some(23), "profiler.exe", Some("")),
        process(Some(23), "profiler.exe", Some(r"C:\Profiler\")),
        process(Some(23), "profiler.exe", Some(r"C:\Profiler\other.exe")),
        process(Some(23), "svchost.exe.", None),
        session(None),
        session(Some("")),
        session(Some("  ")),
        session(Some("SHS-test\0other")),
        hardware_reset(""),
        hardware_reset("   "),
        hardware_reset("AMD\0reset"),
    ] {
        assert_refused(
            prompt(true, vec![forged(occupant)]),
            EvictionDecision::RefusedUnsafeOccupant,
        );
    }
}

#[test]
fn etw_session_name_limit_counts_utf16_code_units() {
    let ascii_limit = "S".repeat(1024);
    assert_sessions_execute(vec![session(Some(&ascii_limit))]);

    let ascii_over_limit = "S".repeat(1025);
    assert_refused(
        prompt(true, vec![forged(session(Some(&ascii_over_limit)))]),
        EvictionDecision::RefusedUnsafeOccupant,
    );

    let supplementary_limit = "😀".repeat(512);
    assert_eq!(supplementary_limit.encode_utf16().count(), 1024);
    assert_sessions_execute(vec![session(Some(&supplementary_limit))]);

    let supplementary_over_limit = format!("{supplementary_limit}S");
    assert_eq!(supplementary_over_limit.encode_utf16().count(), 1025);
    assert_refused(
        prompt(true, vec![forged(session(Some(&supplementary_over_limit)))]),
        EvictionDecision::RefusedUnsafeOccupant,
    );
}

#[test]
fn unicode_case_insensitive_session_duplicates_are_refused() {
    let upper = session(Some("Trace-É"));
    let lower = session(Some("Trace-é"));
    assert!(upper.evictable && lower.evictable);
    assert_refused(
        prompt(true, vec![upper, lower]),
        EvictionDecision::RefusedUnsafeOccupant,
    );
}

#[test]
fn distinct_ascii_session_names_remain_valid() {
    assert_sessions_execute(vec![session(Some("SHS-alpha")), session(Some("SHS-beta"))]);
}

#[test]
fn a_single_unicode_session_name_remains_valid() {
    assert_sessions_execute(vec![session(Some("Trace-É"))]);
}

#[cfg(windows)]
#[test]
fn distinct_unicode_session_names_remain_valid_under_windows_comparison() {
    assert_sessions_execute(vec![session(Some("Trace-É")), session(Some("Trace-Ω"))]);
}

#[cfg(not(windows))]
#[test]
fn distinct_unicode_session_names_fail_closed_without_windows_comparison() {
    assert_refused(
        prompt(
            true,
            vec![session(Some("Trace-É")), session(Some("Trace-Ω"))],
        ),
        EvictionDecision::RefusedUnsafeOccupant,
    );
}

#[test]
fn critical_name_or_path_blocks_all_targets_even_when_forged() {
    for critical in [
        process(Some(23), "CSRSS.EXE", None),
        process(Some(23), "svchost.exe ", None),
        process(Some(23), "profiler.exe", Some(r"C:\Windows\lsass.exe")),
        process(Some(23), "WINLOGON.EXE", None),
        process(
            Some(23),
            "winlogon.exe",
            Some(r"C:\Windows\System32\winlogon.exe"),
        ),
        process(
            Some(23),
            "WINLOGON.EXE",
            Some("/Windows/System32/WINLOGON.EXE"),
        ),
    ] {
        let mut state = prompt(true, vec![session(Some("SHS-valid")), forged(critical)]);
        state.set_confirm(true);
        assert_eq!(
            state.resolve_interactive(),
            EvictionDecision::RefusedCriticalProcess
        );
        let mut executor = RecordingExecutor::default();
        assert_eq!(
            apply_confirmed_eviction(&state, false, &mut executor).unwrap(),
            EvictionDecision::RefusedCriticalProcess
        );
        assert!(executor.0.is_empty());
    }
}

#[test]
fn confirmed_serialized_winlogon_path_blocks_all_evictions() {
    let safe_session = session(Some("SHS-valid"));
    assert!(safe_session.evictable);
    let occupant = forged(process(
        Some(23),
        "profiler.exe",
        Some(r"C:\Windows\System32\winlogon.exe"),
    ));
    let state = prompt(true, vec![safe_session, occupant]);
    let mut restored: EvictionPromptState =
        serde_json::from_str(&serde_json::to_string(&state).unwrap()).unwrap();
    assert_eq!(restored.report(), state.report());

    restored.set_confirm(true);
    let mut executor = RecordingExecutor::default();
    assert_eq!(
        apply_confirmed_eviction(&restored, false, &mut executor).unwrap(),
        EvictionDecision::RefusedCriticalProcess
    );
    assert!(executor.0.is_empty());
}

#[test]
fn winlogon_name_and_full_path_are_classified_as_critical_for_valid_pid() {
    for occupant in [
        process(Some(23), "WINLOGON.EXE", None),
        process(
            Some(23),
            "winlogon.exe",
            Some(r"C:\Windows\System32\winlogon.exe"),
        ),
        process(
            Some(23),
            "WINLOGON.EXE",
            Some("/Windows/System32/WINLOGON.EXE"),
        ),
    ] {
        assert_eq!(occupant.kind, PmcOccupantKind::CompetingProcess);
        assert_eq!(occupant.pid, Some(23));
        assert!(!occupant.evictable);
        assert_eq!(
            occupant.refusal_reason.as_deref(),
            Some("Refused: critical OS process cannot be evicted.")
        );
    }

    for lookalike in [
        process(
            Some(24),
            "notwinlogon.exe",
            Some(r"C:\Windows\System32\notwinlogon.exe"),
        ),
        process(
            Some(25),
            "winlogon.exe.bak",
            Some("/Windows/System32/winlogon.exe.bak"),
        ),
    ] {
        assert!(lookalike.evictable, "{lookalike:?}");
        assert_eq!(lookalike.refusal_reason, None);
    }
}

#[test]
fn undetected_contention_never_authorizes_eviction() {
    assert_refused(
        prompt(
            false,
            vec![
                process(Some(23), "profiler.exe", None),
                session(Some("SHS-test")),
            ],
        ),
        EvictionDecision::RefusedUnsafeOccupant,
    );
}

#[test]
fn duplicate_or_conflicting_actionable_identities_are_refused() {
    let mut opaque = forged(unknown());
    opaque.pid = Some(23);
    for occupants in [
        vec![process(Some(23), "profiler.exe", None), opaque],
        vec![
            process(Some(23), "profiler.exe", None),
            process(Some(23), "other.exe", None),
        ],
        vec![session(Some("SHS-test")), session(Some("shs-TEST"))],
    ] {
        assert_refused(
            prompt(true, occupants),
            EvictionDecision::RefusedUnsafeOccupant,
        );
    }
}

#[test]
fn explicit_refusal_metadata_cannot_be_overridden_by_other_valid_fields() {
    let mut denied = process(Some(23), "profiler.exe", None);
    denied.evictable = false;
    let mut contradictory = session(Some("SHS-test"));
    contradictory.refusal_reason = Some("Access denied".into());
    assert_refused(
        prompt(true, vec![denied, contradictory]),
        EvictionDecision::RefusedUnsafeOccupant,
    );
}

#[test]
fn confirmed_mixed_report_executes_only_exact_safe_targets() {
    let process = process(
        Some(23),
        "Profiler.exe",
        Some(r"C:\Program Files\profiler.exe"),
    );
    let valid_session = session(Some("SHS-test"));
    assert!(process.evictable && valid_session.evictable);
    let mut state = prompt(
        true,
        vec![
            forged(unknown()),
            process.clone(),
            forged(session(None)),
            valid_session.clone(),
        ],
    );
    let mut executor = RecordingExecutor::default();
    assert_eq!(
        apply_confirmed_eviction(&state, false, &mut executor).unwrap(),
        EvictionDecision::Declined
    );
    assert!(executor.0.is_empty());
    state.set_confirm(true);
    assert_eq!(state.evictable_occupants(), vec![&process, &valid_session]);
    assert_eq!(state.refused_occupants().len(), 2);
    assert_eq!(
        apply_confirmed_eviction(&state, true, &mut executor).unwrap(),
        EvictionDecision::HeadlessExitContention
    );
    assert!(executor.0.is_empty());
    assert_eq!(
        apply_confirmed_eviction(&state, false, &mut executor).unwrap(),
        EvictionDecision::ConfirmedEvict
    );
    assert_eq!(executor.0, vec![process, valid_session]);
}

#[test]
fn serialized_prompt_cannot_bypass_explicit_confirmation() {
    let mut state = prompt(true, vec![process(Some(23), "profiler.exe", None)]);
    state.set_confirm(true);
    let restored: EvictionPromptState =
        serde_json::from_str(&serde_json::to_string(&state).unwrap()).unwrap();
    assert_eq!(restored.report(), state.report());
    assert!(restored.is_default_no());
    let mut executor = RecordingExecutor::default();
    assert_eq!(
        apply_confirmed_eviction(&restored, false, &mut executor).unwrap(),
        EvictionDecision::Declined
    );
    assert!(executor.0.is_empty());
}

#[test]
fn hardware_pmc_reset_target_respects_default_no_headless_and_critical_refusal() {
    let reset = hardware_reset("AMD Zen 2 Core (6/6) + L3 (4/4) Hardware PMCs");
    assert!(reset.evictable);
    assert_eq!(reset.refusal_reason, None);

    let mut state = prompt(true, vec![reset.clone()]);
    let mut executor = RecordingExecutor::default();
    assert_eq!(
        apply_confirmed_eviction(&state, false, &mut executor).unwrap(),
        EvictionDecision::Declined
    );
    state.set_confirm(true);
    assert_eq!(
        apply_confirmed_eviction(&state, true, &mut executor).unwrap(),
        EvictionDecision::HeadlessExitContention
    );
    assert!(executor.0.is_empty());
    assert_eq!(
        apply_confirmed_eviction(&state, false, &mut executor).unwrap(),
        EvictionDecision::ConfirmedEvict
    );
    assert_eq!(executor.0, vec![reset.clone()]);

    // Duplicate reset targets fail closed.
    assert_refused(
        prompt(true, vec![reset.clone(), reset.clone()]),
        EvictionDecision::RefusedUnsafeOccupant,
    );

    // Presence of a critical OS process still refuses the whole prompt.
    let mut critical_state = prompt(true, vec![reset, process(Some(4), "lsass.exe", None)]);
    critical_state.set_confirm(true);
    assert_eq!(
        critical_state.resolve_interactive(),
        EvictionDecision::RefusedCriticalProcess
    );
}
