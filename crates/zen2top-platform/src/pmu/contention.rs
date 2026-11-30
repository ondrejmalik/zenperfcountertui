//! PMC hardware contention reporting, critical OS process protection, and safe eviction flows.

use serde::{Deserialize, Serialize};

use crate::core::HeadlessExitCode;

const MAX_ETW_SESSION_NAME_UTF16_UNITS: usize = 1024;

#[cfg(any(windows, test))]
const CSTR_EQUAL: i32 = 2;
#[cfg(any(windows, test))]
const CSTR_LESS_THAN: i32 = 1;
#[cfg(any(windows, test))]
const CSTR_GREATER_THAN: i32 = 3;

#[cfg(windows)]
// SAFETY: This declaration matches the Windows kernel32 CompareStringOrdinal ABI.
#[link(name = "kernel32")]
unsafe extern "system" {
    fn CompareStringOrdinal(
        first: *const u16,
        first_len: i32,
        second: *const u16,
        second_len: i32,
        ignore_case: i32,
    ) -> i32;
}

/// Classification of an entity currently holding PMC hardware counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PmcOccupantKind {
    EtwPmcSession,
    CompetingProcess,
    UnknownProtectedHolder,
}

/// Metadata describing a single PMC occupant and whether it may be evicted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PmcOccupant {
    pub kind: PmcOccupantKind,
    pub name: String,
    pub pid: Option<u32>,
    pub path: Option<String>,
    pub session_name: Option<String>,
    pub evictable: bool,
    pub refusal_reason: Option<String>,
}

/// Structured contention report surfaced to interactive UI or headless JSON output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PmcContentionReport {
    pub detected: bool,
    pub occupants: Vec<PmcOccupant>,
    pub summary: String,
    pub remediation: String,
}

/// Critical Windows OS processes that must never be terminated or evicted.
pub const CRITICAL_OS_PROCESSES: [&str; 8] = [
    "system",
    "smss.exe",
    "csrss.exe",
    "wininit.exe",
    "winlogon.exe",
    "services.exe",
    "lsass.exe",
    "svchost.exe",
];

/// Returns `true` if `name_or_path` refers to a critical OS process.
///
/// Strips Windows (`\`) and POSIX (`/`) directory prefixes, trims whitespace,
/// and compares ASCII case-insensitively against [`CRITICAL_OS_PROCESSES`].
pub fn is_critical_os_process(name_or_path: &str) -> bool {
    let trimmed = name_or_path.trim();
    if trimmed.is_empty() {
        return false;
    }
    let basename = trimmed.rsplit(['\\', '/']).next().unwrap_or(trimmed).trim();
    CRITICAL_OS_PROCESSES
        .iter()
        .any(|critical| basename.eq_ignore_ascii_case(critical))
}

fn occupant_is_critical_os_process(occupant: &PmcOccupant) -> bool {
    occupant.kind == PmcOccupantKind::CompetingProcess
        && (is_critical_os_process(&occupant.name)
            || occupant.path.as_deref().is_some_and(is_critical_os_process))
}

fn valid_identity(value: &str) -> bool {
    !value.trim().is_empty() && !value.contains('\0')
}

fn valid_session_identity(value: &str) -> bool {
    valid_identity(value)
        && value
            .encode_utf16()
            .take(MAX_ETW_SESSION_NAME_UTF16_UNITS + 1)
            .count()
            <= MAX_ETW_SESSION_NAME_UTF16_UNITS
}

#[cfg(windows)]
/// Uses Windows ordinal case-insensitive comparison; `None` means comparison failed.
fn windows_session_names_equal_ignore_case(first: &str, second: &str) -> Option<bool> {
    compare_session_names_ordinal(first, second, |first, first_len, second, second_len| {
        // SAFETY: Both slices contain the stated number of readable UTF-16 code units.
        unsafe { CompareStringOrdinal(first.as_ptr(), first_len, second.as_ptr(), second_len, 1) }
    })
}

// Keep raw API-result mapping separate so failure and out-of-domain results can be
// injected through the private per-call eviction seam in deterministic unit tests.
#[cfg(any(windows, test))]
fn compare_session_names_ordinal(
    first: &str,
    second: &str,
    compare: impl FnOnce(&[u16], i32, &[u16], i32) -> i32,
) -> Option<bool> {
    if first.is_empty() || second.is_empty() {
        return Some(first.is_empty() && second.is_empty());
    }

    let first: Vec<_> = first.encode_utf16().collect();
    let second: Vec<_> = second.encode_utf16().collect();
    let first_len = i32::try_from(first.len()).ok()?;
    let second_len = i32::try_from(second.len()).ok()?;
    match compare(&first, first_len, &second, second_len) {
        0 => None,
        CSTR_EQUAL => Some(true),
        CSTR_LESS_THAN | CSTR_GREATER_THAN => Some(false),
        _ => None,
    }
}

#[cfg(not(windows))]
/// ASCII comparisons are exact; non-ASCII equivalence is unknown without Windows.
fn windows_session_names_equal_ignore_case(first: &str, second: &str) -> Option<bool> {
    if first.is_ascii() && second.is_ascii() {
        Some(first.eq_ignore_ascii_case(second))
    } else {
        // The pure seam cannot establish Windows Unicode case equivalence off Windows.
        None
    }
}

fn session_names_same_or_ambiguous(
    first: &str,
    second: &str,
    compare: &mut impl FnMut(&str, &str) -> Option<bool>,
) -> bool {
    compare(first, second) != Some(false)
}

fn executable_basename(value: &str) -> Option<&str> {
    let basename = value.rsplit(['\\', '/']).next()?;
    (valid_identity(value)
        && valid_identity(basename)
        && !basename.ends_with(['.', ' '])
        && !basename.contains(['<', '>', ':', '"', '|', '?', '*'])
        && !basename.chars().any(char::is_control))
    .then_some(basename)
}

/// Validate the identity itself, not the caller's advisory evictable flag.
fn identity_refusal(occupant: &PmcOccupant) -> Option<&'static str> {
    match occupant.kind {
        PmcOccupantKind::UnknownProtectedHolder => {
            Some("Refused: unknown or protected PMC holder cannot be safely evicted.")
        }
        PmcOccupantKind::CompetingProcess => {
            if occupant_is_critical_os_process(occupant) {
                return Some("Refused: critical OS process cannot be evicted.");
            }
            let name = executable_basename(&occupant.name);
            if !occupant.pid.is_some_and(|pid| pid != 0)
                || name.is_none()
                || occupant.path.as_deref().is_some_and(|path| {
                    !executable_basename(path)
                        .zip(name)
                        .is_some_and(|(basename, name)| basename.eq_ignore_ascii_case(name))
                })
            {
                return Some("Refused: missing or inconsistent process identity.");
            }
            None
        }
        PmcOccupantKind::EtwPmcSession => {
            if !occupant
                .session_name
                .as_deref()
                .is_some_and(valid_session_identity)
            {
                return Some("Refused: missing or invalid ETW session identity.");
            }
            None
        }
    }
}

/// Builds a [`PmcOccupant`] with safety classification applied.
pub fn classify_occupant(
    kind: PmcOccupantKind,
    name: &str,
    pid: Option<u32>,
    path: Option<String>,
    session_name: Option<String>,
) -> PmcOccupant {
    let mut occupant = PmcOccupant {
        kind,
        name: name.to_string(),
        pid,
        path,
        session_name,
        evictable: false,
        refusal_reason: None,
    };
    occupant.refusal_reason = identity_refusal(&occupant).map(str::to_owned);
    occupant.evictable = occupant.refusal_reason.is_none();
    occupant
}

/// Outcome of resolving a PMC eviction prompt or headless contention check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EvictionDecision {
    PendingConfirmation,
    ConfirmedEvict,
    Declined,
    RefusedCriticalProcess,
    RefusedUnsafeOccupant,
    HeadlessExitContention,
}

/// Safe Default-No confirmation state machine for interactive and headless PMC contention.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvictionPromptState {
    report: PmcContentionReport,
    // Persisted or externally supplied reports cannot authorize eviction.
    #[serde(skip_deserializing)]
    selected_confirm: bool,
}

impl EvictionPromptState {
    /// Creates a new prompt state defaulting to **No** (`selected_confirm = false`).
    pub fn new(report: PmcContentionReport) -> Self {
        Self {
            report,
            selected_confirm: false,
        }
    }

    /// Returns the underlying contention report.
    pub fn report(&self) -> &PmcContentionReport {
        &self.report
    }

    /// Returns `true` while the prompt remains in its safe Default-No state.
    pub fn is_default_no(&self) -> bool {
        !self.selected_confirm
    }

    /// Returns the current confirmation selection.
    pub fn selected_confirm(&self) -> bool {
        self.selected_confirm
    }

    /// Toggles the confirmation choice between No and Yes.
    pub fn toggle_choice(&mut self) {
        self.selected_confirm = !self.selected_confirm;
    }

    /// Explicitly sets the confirmation choice.
    pub fn set_confirm(&mut self, confirm: bool) {
        self.selected_confirm = confirm;
    }

    fn occupant_is_eligible(&self, occupant: &PmcOccupant) -> bool {
        let mut compare = windows_session_names_equal_ignore_case;
        self.occupant_is_eligible_with(occupant, &mut compare)
    }

    fn occupant_is_eligible_with(
        &self,
        occupant: &PmcOccupant,
        compare: &mut impl FnMut(&str, &str) -> Option<bool>,
    ) -> bool {
        self.report.detected
            && occupant.evictable
            && occupant.refusal_reason.is_none()
            && identity_refusal(occupant).is_none()
            && !self.report.occupants.iter().any(|other| {
                !std::ptr::eq(occupant, other)
                    && match occupant.kind {
                        PmcOccupantKind::CompetingProcess => {
                            other.kind != PmcOccupantKind::EtwPmcSession
                                && occupant.pid == other.pid
                        }
                        PmcOccupantKind::EtwPmcSession => {
                            other.kind != PmcOccupantKind::CompetingProcess
                                && occupant
                                    .session_name
                                    .as_deref()
                                    .zip(other.session_name.as_deref())
                                    .is_some_and(|(a, b)| {
                                        session_names_same_or_ambiguous(a, b, compare)
                                    })
                        }
                        PmcOccupantKind::UnknownProtectedHolder => false,
                    }
            })
    }

    /// Returns all uniquely identified occupants that are eligible for eviction.
    pub fn evictable_occupants(&self) -> Vec<&PmcOccupant> {
        self.report
            .occupants
            .iter()
            .filter(|occ| self.occupant_is_eligible(occ))
            .collect()
    }

    /// Returns all occupants that are refused from eviction.
    pub fn refused_occupants(&self) -> Vec<&PmcOccupant> {
        self.report
            .occupants
            .iter()
            .filter(|occ| !self.occupant_is_eligible(occ))
            .collect()
    }

    /// Resolves an interactive eviction prompt.
    ///
    /// Returns [`EvictionDecision::Declined`] unless `selected_confirm` is `true`.
    /// Even when confirmed, refuses undetected contention, any critical OS process,
    /// or reports without an eligible target.
    pub fn resolve_interactive(&self) -> EvictionDecision {
        let mut compare = windows_session_names_equal_ignore_case;
        self.resolve_interactive_with(&mut compare)
    }

    fn resolve_interactive_with(
        &self,
        compare: &mut impl FnMut(&str, &str) -> Option<bool>,
    ) -> EvictionDecision {
        if !self.selected_confirm {
            return EvictionDecision::Declined;
        }

        let has_critical = self
            .report
            .occupants
            .iter()
            .any(occupant_is_critical_os_process);

        if has_critical {
            return EvictionDecision::RefusedCriticalProcess;
        }
        if !self
            .report
            .occupants
            .iter()
            .any(|occ| self.occupant_is_eligible_with(occ, compare))
        {
            return EvictionDecision::RefusedUnsafeOccupant;
        }

        EvictionDecision::ConfirmedEvict
    }

    /// Resolves contention in `--headless` mode without ever evicting any occupant.
    pub fn resolve_headless(&self) -> (HeadlessExitCode, PmcContentionReport) {
        (HeadlessExitCode::PmcContention, self.report.clone())
    }
}

/// Platform executor capable of evicting a single approved PMC occupant.
pub trait EvictionExecutor {
    fn evict_occupant(&mut self, occupant: &PmcOccupant) -> anyhow::Result<()>;
}

/// Applies eviction only when interactive mode is active, confirmed, and free of critical OS targets.
pub fn apply_confirmed_eviction<E: EvictionExecutor>(
    state: &EvictionPromptState,
    headless: bool,
    executor: &mut E,
) -> anyhow::Result<EvictionDecision> {
    let mut compare = windows_session_names_equal_ignore_case;
    apply_confirmed_eviction_with(state, headless, executor, &mut compare)
}

fn apply_confirmed_eviction_with<E, C>(
    state: &EvictionPromptState,
    headless: bool,
    executor: &mut E,
    compare: &mut C,
) -> anyhow::Result<EvictionDecision>
where
    E: EvictionExecutor,
    C: FnMut(&str, &str) -> Option<bool>,
{
    if headless {
        return Ok(EvictionDecision::HeadlessExitContention);
    }

    let decision = state.resolve_interactive_with(compare);
    if decision != EvictionDecision::ConfirmedEvict {
        return Ok(decision);
    }

    let mut evicted_any = false;
    for occupant in &state.report.occupants {
        // Do not trust the report's flag or the prompt decision at this boundary.
        if state.occupant_is_eligible_with(occupant, compare) {
            executor.evict_occupant(occupant)?;
            evicted_any = true;
        }
    }

    Ok(if evicted_any {
        EvictionDecision::ConfirmedEvict
    } else {
        EvictionDecision::RefusedUnsafeOccupant
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct RecordingExecutor(Vec<String>);

    impl EvictionExecutor for RecordingExecutor {
        fn evict_occupant(&mut self, occupant: &PmcOccupant) -> anyhow::Result<()> {
            self.0.push(
                occupant
                    .session_name
                    .clone()
                    .unwrap_or_else(|| occupant.name.clone()),
            );
            Ok(())
        }
    }

    fn session(name: &str) -> PmcOccupant {
        classify_occupant(
            PmcOccupantKind::EtwPmcSession,
            "ETW session",
            None,
            None,
            Some(name.to_owned()),
        )
    }

    fn forged_session(name: &str) -> PmcOccupant {
        PmcOccupant {
            kind: PmcOccupantKind::EtwPmcSession,
            name: "ETW session".to_owned(),
            pid: None,
            path: None,
            session_name: Some(name.to_owned()),
            evictable: true,
            refusal_reason: None,
        }
    }

    fn confirmed_sessions(first: &str, second: &str) -> EvictionPromptState {
        let mut state = EvictionPromptState::new(PmcContentionReport {
            detected: true,
            occupants: vec![session(first), session(second)],
            summary: "PMC busy".to_owned(),
            remediation: "Review contention".to_owned(),
        });
        state.set_confirm(true);
        state
    }

    #[test]
    fn ordinal_api_failure_and_unexpected_results_refuse_duplicate_sessions() {
        for raw_result in [0, 4] {
            let state = confirmed_sessions("Trace-É", "Trace-é");
            let mut compare = |first: &str, second: &str| {
                compare_session_names_ordinal(first, second, |_, _, _, _| raw_result)
            };
            let mut executor = RecordingExecutor::default();

            assert_eq!(
                apply_confirmed_eviction_with(&state, false, &mut executor, &mut compare).unwrap(),
                EvictionDecision::RefusedUnsafeOccupant,
                "raw CompareStringOrdinal result {raw_result} must fail closed"
            );
            assert!(executor.0.is_empty());
        }
    }

    #[test]
    fn final_revalidation_refuses_forged_serialized_occupants_when_they_become_ambiguous() {
        let state = EvictionPromptState::new(PmcContentionReport {
            detected: true,
            occupants: vec![forged_session("Trace-A"), forged_session("Trace-B")],
            summary: "PMC busy".to_owned(),
            remediation: "Review contention".to_owned(),
        });
        let serialized = serde_json::to_value(&state).unwrap();
        assert!(serialized["report"]["occupants"][0]["evictable"]
            .as_bool()
            .unwrap());
        assert!(serialized["report"]["occupants"][0]["refusal_reason"].is_null());
        let mut state: EvictionPromptState = serde_json::from_value(serialized).unwrap();
        state.set_confirm(true);
        let mut comparisons = 0;
        let mut compare = |_: &str, _: &str| {
            comparisons += 1;
            if comparisons == 1 {
                Some(false)
            } else {
                None
            }
        };
        let mut executor = RecordingExecutor::default();

        assert_eq!(
            apply_confirmed_eviction_with(&state, false, &mut executor, &mut compare).unwrap(),
            EvictionDecision::RefusedUnsafeOccupant
        );
        assert_eq!(comparisons, 3);
        assert!(executor.0.is_empty());
    }

    #[test]
    fn final_revalidation_executes_only_the_occupants_still_proven_distinct() {
        let state = confirmed_sessions("Trace-A", "Trace-B");
        let mut comparisons = 0;
        let mut compare = |_: &str, _: &str| {
            comparisons += 1;
            match comparisons {
                1 | 3 => Some(false),
                _ => None,
            }
        };
        let mut executor = RecordingExecutor::default();

        assert_eq!(
            apply_confirmed_eviction_with(&state, false, &mut executor, &mut compare).unwrap(),
            EvictionDecision::ConfirmedEvict
        );
        assert_eq!(comparisons, 3);
        assert_eq!(executor.0, vec!["Trace-B"]);
    }

    #[cfg(windows)]
    #[test]
    fn windows_ordinal_comparison_proves_unicode_case_insensitive_equality() {
        assert_eq!(
            windows_session_names_equal_ignore_case("Trace-É", "Trace-é"),
            Some(true)
        );
    }
}
