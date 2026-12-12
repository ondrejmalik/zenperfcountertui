//! Empirical allocator classification, read-only inspection, and `rminject` eligibility.

use serde::{Deserialize, Serialize};
use std::io;

pub mod generic;
pub mod tier0;

#[cfg(windows)]
pub use generic::LiveAllocatorInspector;

/// A bounded reader of target memory; successful reads must fill the entire buffer.
pub(crate) trait MemoryReader {
    fn read_exact_at(&self, address: usize, output: &mut [u8]) -> io::Result<()>;
}

/// Raw CodeView RSDS identity bytes and age, as stored in the PE debug record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeViewIdentity {
    pub guid: [u8; 16],
    pub age: u32,
}

/// Identity of a mapped PE image, read from that image rather than its path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageIdentity {
    pub machine: u16,
    pub timestamp: u32,
    pub image_size: u32,
    pub codeview: Option<CodeViewIdentity>,
}

#[derive(Debug, Clone)]
pub(crate) struct PeSection {
    pub rva: u32,
    pub size: u32,
    pub characteristics: u32,
}

#[derive(Debug, Clone)]
pub(crate) struct MappedImage {
    pub base: usize,
    pub identity: ImageIdentity,
    pub sections: Vec<PeSection>,
}

impl MappedImage {
    pub(crate) fn checked_address(&self, rva: u32, len: usize) -> io::Result<usize> {
        let rva = rva as usize;
        let end = rva
            .checked_add(len)
            .filter(|&end| len != 0 && end <= self.identity.image_size as usize)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "PE range outside image"))?;
        self.base
            .checked_add(end)
            .and_then(|_| self.base.checked_add(rva))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "PE address overflow"))
    }

    pub(crate) fn section_for_range(&self, rva: u32, len: usize) -> Option<&PeSection> {
        self.checked_address(rva, len).ok()?;
        let end = (rva as usize).checked_add(len)?;
        let mut found = None;
        for section in &self.sections {
            let start = section.rva as usize;
            let section_end = start.checked_add(section.size as usize)?;
            if (rva as usize) < section_end && end > start {
                if found.is_some() || rva < section.rva || end > section_end {
                    return None;
                }
                found = Some(section);
            }
        }
        found
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AllocatorKind {
    Mimalloc,
    Jemalloc,
    Tbbmalloc,
    Rpmalloc,
    Tcmalloc,
    StandardCrtHeapAlloc,
    DirectVirtualAlloc,
    ManagedJitRuntime,
    #[default]
    UnknownFallback,
}

impl AllocatorKind {
    pub const fn generic_label(self) -> &'static str {
        match self {
            Self::Mimalloc => "mimalloc",
            Self::Jemalloc => "jemalloc",
            Self::Tbbmalloc => "tbbmalloc",
            Self::Rpmalloc => "rpmalloc",
            Self::Tcmalloc => "tcmalloc",
            Self::StandardCrtHeapAlloc => "Standard CRT / Win32 HeapAlloc",
            Self::DirectVirtualAlloc => "Direct VirtualAlloc / Custom Private RW",
            Self::ManagedJitRuntime => "Managed / JIT Runtime",
            Self::UnknownFallback => "Unknown (Layer 1 OS Fallback)",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum RminjectState {
    Eligible,
    AlreadyMimalloc,
    #[default]
    CustomAllocator,
    GcVirtualAlloc,
    BlockedGuardrail,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum RminjectMode {
    Large,
    #[default]
    Standard,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ObservedModule {
    pub name: String,
    pub exports: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AllocatorObservation {
    pub modules: Vec<ObservedModule>,
    /// Verified PE allocation imports; a loaded CRT module alone does not establish these.
    pub has_crt_malloc: bool,
    pub has_heap_alloc: bool,
    pub has_virtual_alloc: bool,
    pub private_rw_reserved_mib: f64,
    pub private_rw_huge_2mib_mib: f64,
    pub private_rw_large_reservations: usize,
    pub ws_mib: f64,
    pub peak_ws_mib: f64,
    pub protected_process: bool,
    pub has_lock_memory_privilege: bool,
    pub avail_phys_pct: f64,
    pub total_ram_gib: f64,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RminjectEligibility {
    pub state: RminjectState,
    pub can_relaunch: bool,
    pub linkage_label: String,
    pub reason: String,
    pub recommended_mode: RminjectMode,
    pub recommended_huge_gib: u32,
    pub priv_present: bool,
    pub avail_phys_pct: f64,
    pub max_safe_gib: u32,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AllocatorReport {
    pub kind: AllocatorKind,
    pub label: String,
    pub detection_method: String,
    pub matched_module: Option<String>,
    pub rminject_eligibility: RminjectEligibility,
    /// Present only when a live inspection was requested. Existing Layer 1 JSON is unchanged.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub live: Option<LiveInspection>,
}

/// Availability of live evidence; successful classification is not proof of internal metrics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LiveInspectionStatus {
    Complete,
    Partial,
    AccessDenied,
    TargetUnavailable,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LiveInspection {
    pub status: LiveInspectionStatus,
    pub reason: Option<String>,
    pub tier0: Option<tier0::Tier0Inspection>,
}

pub trait AllocatorInspector: Send + Sync {
    fn inspect(&self, obs: &AllocatorObservation) -> anyhow::Result<AllocatorReport>;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Layer1AllocatorInspector;
impl AllocatorInspector for Layer1AllocatorInspector {
    fn inspect(&self, o: &AllocatorObservation) -> anyhow::Result<AllocatorReport> {
        Ok(classify_layer1(o))
    }
}

fn normalized_basename(s: &str) -> String {
    let f = s.trim().rsplit(['\\', '/']).next().unwrap_or("");
    f.trim().to_ascii_lowercase()
}

fn find_module(mods: &[ObservedModule], exact: &str, pfx: &str) -> Option<String> {
    let hit = |m: &&ObservedModule| {
        let b = normalized_basename(&m.name);
        exact.split(',').any(|x| x == b) || (b.starts_with(pfx) && b.ends_with(".dll"))
    };
    mods.iter().find(hit).map(|m| m.name.clone())
}

fn match_known(m: &ObservedModule) -> Option<(AllocatorKind, &'static str)> {
    use AllocatorKind::*;
    let b = normalized_basename(&m.name);
    let signatures: &[(AllocatorKind, &[&str], &[&str])] = &[
        (
            Mimalloc,
            &["mimalloc", "miheap"],
            &[
                "mi_malloc",
                "mi_version",
                "_mi_stats_main",
                "mi_arena_count",
            ],
        ),
        (Jemalloc, &["jemalloc"], &["je_malloc", "je_mallctl"]),
        (Tbbmalloc, &["tbbmalloc"], &["scalable_malloc"]),
        (
            Rpmalloc,
            &["rpmalloc"],
            &["rpmalloc_initialize", "rpmalloc"],
        ),
        (Tcmalloc, &["tcmalloc"], &["tc_malloc"]),
    ];
    if b.ends_with(".dll") {
        if let Some(&(k, _, _)) = signatures
            .iter()
            .find(|(_, p, _)| p.iter().any(|prefix| b.starts_with(prefix)))
        {
            return Some((k, "Known allocator DLL"));
        }
    }
    let has = |s: &str| m.exports.iter().any(|x| x.eq_ignore_ascii_case(s));
    signatures
        .iter()
        .find(|(_, _, e)| e.iter().any(|export| has(export)))
        .map(|&(k, _, _)| (k, "Allocator PE export signature"))
}

type Hit = (AllocatorKind, Option<String>, &'static str, Option<String>);

fn detect_kind(o: &AllocatorObservation) -> Hit {
    use AllocatorKind::*;
    for m in &o.modules {
        if let Some((k, me)) = match_known(m) {
            let lbl = format!("{} ({})", k.generic_label(), m.name);
            return (k, Some(lbl), me, Some(m.name.clone()));
        }
    }
    let rt = "coreclr.dll,clrjit.dll,clr.dll,mscorwks.dll,jvm.dll,mono.dll";
    if let Some(m) = find_module(&o.modules, rt, "mono-") {
        return (ManagedJitRuntime, None, "Managed runtime module", Some(m));
    }
    let crt = find_module(&o.modules, "ucrtbase.dll,ucrtbased.dll,msvcrt.dll", "msvcr");
    let hc = o.has_crt_malloc || o.has_heap_alloc;
    let profile = o.private_rw_large_reservations >= 2
        && o.private_rw_reserved_mib.is_finite()
        && o.private_rw_reserved_mib >= 64.0;
    let big = profile && o.private_rw_reserved_mib >= 128.0;
    let va = o.has_virtual_alloc && profile && (!hc || (!o.has_crt_malloc && big));
    let (da, sc, uf) = (DirectVirtualAlloc, StandardCrtHeapAlloc, UnknownFallback);
    match (va, hc, profile, crt) {
        (true, _, _, _) => (da, None, "PE IAT VirtualAlloc + Private RW profile", None),
        (_, true, _, c) if o.has_virtual_alloc && !o.has_crt_malloc => (
            uf,
            None,
            "Mixed PE IAT HeapAlloc and VirtualAlloc; allocator unverified",
            c,
        ),
        (_, true, _, c) => (sc, None, "PE IAT CRT / HeapAlloc", c),
        (_, _, true, _) => (da, None, "Private RW reservation profile", None),
        (_, _, _, _) if o.has_virtual_alloc => (
            uf,
            None,
            "PE IAT VirtualAlloc without verified Private RW profile",
            None,
        ),
        (_, _, _, Some(m)) => (
            uf,
            None,
            "Loaded CRT module without verified allocation imports",
            Some(m),
        ),
        _ => (uf, None, "Layer 1 fallback (no CRT/allocator signal)", None),
    }
}

/// Classifies target allocator and `rminject` eligibility strictly from observed OS/PE telemetry.
pub fn classify_layer1(obs: &AllocatorObservation) -> AllocatorReport {
    classify_hit(obs, detect_kind(obs))
}

/// Classify a mimalloc module after independent signature verification.
#[cfg(windows)]
pub(crate) fn classify_verified_mimalloc(
    obs: &AllocatorObservation,
    name: &str,
    method: &'static str,
) -> AllocatorReport {
    classify_hit(
        obs,
        (
            AllocatorKind::Mimalloc,
            Some(format!("mimalloc ({name})")),
            method,
            Some(name.to_owned()),
        ),
    )
}

fn classify_hit(obs: &AllocatorObservation, hit: Hit) -> AllocatorReport {
    use {AllocatorKind::*, RminjectState::*};
    let (kind, detected_label, detection_method, matched_module) = hit;
    let label = detected_label.unwrap_or_else(|| kind.generic_label().into());
    let m_mim = format!("Target already loads {label}; tune native Mimalloc/IFEO.");
    let m_cus = format!("Skipped: target uses {label} rather than CRT/HeapAlloc.");
    let m_blk = "Protected process: PE import injection blocked.".into();
    let m_gc = "Managed / JIT runtime manages heaps directly via VirtualAlloc.".into();
    let (state, can_relaunch, reason) = match (obs.protected_process, kind) {
        (true, _) => (BlockedGuardrail, false, m_blk),
        (false, Mimalloc) => (AlreadyMimalloc, false, m_mim),
        (false, ManagedJitRuntime) => (GcVirtualAlloc, false, m_gc),
        (false, StandardCrtHeapAlloc) => (Eligible, true, String::new()),
        (false, DirectVirtualAlloc) => (
            CustomAllocator,
            false,
            format!("Skipped: {detection_method}; relaunch eligibility unverified."),
        ),
        // Keep the historical JSON v1 noneligible bucket for unknown allocators.
        (false, UnknownFallback) => (
            CustomAllocator,
            false,
            if obs.has_virtual_alloc {
                format!("Skipped: {detection_method}.")
            } else {
                "Skipped: no verified CRT/HeapAlloc imports.".into()
            },
        ),
        (false, _) => (CustomAllocator, false, m_cus),
    };
    let eligibility = eligibility_for_observation(obs, state, can_relaunch, &label, reason);
    AllocatorReport {
        kind,
        label,
        detection_method: detection_method.into(),
        matched_module,
        rminject_eligibility: eligibility,
        live: None,
    }
}

/// Recalculate cheap, changing budget inputs without repeating PE or Tier0 inspection.
fn eligibility_for_observation(
    obs: &AllocatorObservation,
    state: RminjectState,
    can_relaunch: bool,
    label: &str,
    reason: String,
) -> RminjectEligibility {
    use RminjectMode::*;
    let ram_observed = obs.total_ram_gib.is_finite()
        && obs.total_ram_gib > 0.0
        && (0.0..=100.0).contains(&obs.avail_phys_pct);
    let available_ram_pct = if ram_observed {
        obs.avail_phys_pct
    } else {
        0.0
    };
    let has_lock_memory_privilege = obs.has_lock_memory_privilege;
    let max_safe_gib = if ram_observed {
        (obs.total_ram_gib * (available_ram_pct * 0.0045)).floor() as u32
    } else {
        0
    };
    let w1 = "SeLockMemoryPrivilege missing (--large locked out)";
    let w2 = format!("Available RAM < 20% ({available_ram_pct:.1}% free; --large locked out)");
    let warnings: Vec<_> = [
        (!has_lock_memory_privilege).then(|| w1.into()),
        (ram_observed && available_ram_pct < 20.0).then_some(w2),
        (!ram_observed).then(|| "RAM availability unverified (--large locked out)".into()),
        (ram_observed && available_ram_pct >= 20.0 && max_safe_gib == 0)
            .then(|| "Safe RAM budget below 1 GiB (--large locked out)".into()),
    ]
    .into_iter()
    .flatten()
    .collect();
    let observed_ws = [obs.peak_ws_mib, obs.ws_mib]
        .into_iter()
        .filter(|ws| ws.is_finite() && *ws > 0.0)
        .fold(0.0_f64, f64::max);
    let estimated_gib = ((observed_ws * 1.25) / 1024.0).ceil() as u32;
    let can_huge = can_relaunch
        && has_lock_memory_privilege
        && ram_observed
        && available_ram_pct >= 20.0
        && max_safe_gib > 0
        && estimated_gib > 0;
    let recommended_huge_gib = if can_huge {
        estimated_gib.min(max_safe_gib)
    } else {
        0
    };
    let recommended_mode = if recommended_huge_gib > 0 {
        Large
    } else {
        Standard
    };
    RminjectEligibility {
        state,
        can_relaunch,
        linkage_label: label.to_owned(),
        reason,
        recommended_mode,
        recommended_huge_gib,
        priv_present: has_lock_memory_privilege,
        avail_phys_pct: available_ram_pct,
        max_safe_gib,
        warnings,
    }
}

impl AllocatorReport {
    /// Refresh budget evidence from the current interval. Cached classification
    /// cannot grant eligibility that the last full inspection did not establish.
    pub fn refresh_eligibility(&mut self, obs: &AllocatorObservation) {
        let previous = &self.rminject_eligibility;
        let (state, can_relaunch, reason) = if obs.protected_process {
            (
                RminjectState::BlockedGuardrail,
                false,
                "Protected process: PE import injection blocked.".into(),
            )
        } else {
            (
                previous.state,
                previous.can_relaunch,
                previous.reason.clone(),
            )
        };
        self.rminject_eligibility =
            eligibility_for_observation(obs, state, can_relaunch, &self.label, reason);
    }
}

#[cfg(test)]
mod live_contract_tests {
    use super::*;

    #[test]
    fn image_ranges_reject_overflow_cross_section_and_ambiguity() {
        let mut image = MappedImage {
            base: 0x10000,
            identity: ImageIdentity {
                machine: 0x8664,
                timestamp: 1,
                image_size: 0x3000,
                codeview: None,
            },
            sections: vec![PeSection {
                rva: 0x1000,
                size: 0x1000,
                characteristics: 0x6000_0000,
            }],
        };
        assert_eq!(image.checked_address(0x1000, 0x1000).unwrap(), 0x11000);
        assert!(image.checked_address(0x3000, 1).is_err());
        assert!(image.checked_address(1, usize::MAX).is_err());
        assert!(image.checked_address(1, 0).is_err());
        assert_eq!(
            image
                .section_for_range(0x1000, 0x1000)
                .unwrap()
                .characteristics,
            0x6000_0000
        );
        assert!(image.section_for_range(0x1fff, 2).is_none());
        image.sections.push(PeSection {
            rva: 0x1f00,
            size: 0x200,
            characteristics: 0xc000_0000,
        });
        assert!(image.section_for_range(0x1e00, 0x200).is_none());
        image.base = usize::MAX - 0x1000;
        assert!(image.checked_address(0x1000, 1).is_err());
    }

    #[test]
    fn legacy_allocator_report_serializes_without_live_fields() {
        let report = classify_layer1(&AllocatorObservation::default());
        let json = serde_json::to_value(&report).unwrap();
        assert!(json.get("live").is_none());
        assert_eq!(
            serde_json::from_value::<AllocatorReport>(json).unwrap(),
            report
        );
    }
}
