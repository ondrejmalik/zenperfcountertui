//! PMC hardware contention reporting, critical OS process protection, and safe eviction flows.

use serde::{Deserialize, Serialize};

use crate::core::HeadlessExitCode;

const MAX_ETW_SESSION_NAME_UTF16_UNITS: usize = 1024;

#[cfg(windows)]
const CSTR_EQUAL: i32 = 2;
#[cfg(windows)]
const CSTR_LESS_THAN: i32 = 1;
#[cfg(windows)]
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
pub const CRITICAL_OS_PROCESSES: [&str; 7] = [
    "system",
    "smss.exe",
    "csrss.exe",
    "wininit.exe",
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
    if first.is_empty() || second.is_empty() {
        return Some(first.is_empty() && second.is_empty());
    }

    let first: Vec<_> = first.encode_utf16().collect();
    let second: Vec<_> = second.encode_utf16().collect();
    let first_len = i32::try_from(first.len()).ok()?;
    let second_len = i32::try_from(second.len()).ok()?;
    let result =
        // SAFETY: Both slices contain the stated number of readable UTF-16 code units.
        unsafe { CompareStringOrdinal(first.as_ptr(), first_len, second.as_ptr(), second_len, 1) };
    match result {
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

fn session_names_same_or_ambiguous(first: &str, second: &str) -> bool {
    windows_session_names_equal_ignore_case(first, second) != Some(false)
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
                                    .is_some_and(|(a, b)| session_names_same_or_ambiguous(a, b))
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
            .any(|occ| self.occupant_is_eligible(occ))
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
    if headless {
        return Ok(EvictionDecision::HeadlessExitContention);
    }

    let decision = state.resolve_interactive();
    if decision != EvictionDecision::ConfirmedEvict {
        return Ok(decision);
    }

    for occupant in &state.report.occupants {
        // Do not trust the report's flag or the prompt decision at this boundary.
        if state.occupant_is_eligible(occupant) {
            executor.evict_occupant(occupant)?;
        }
    }

    Ok(EvictionDecision::ConfirmedEvict)
}
