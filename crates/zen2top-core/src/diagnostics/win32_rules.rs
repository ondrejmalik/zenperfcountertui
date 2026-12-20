use crate::packs::MetricPack;

use super::{
    ActionScope, Confidence, DiagnosticInput, EstGain, Finding, HealthyCheck, RuleSignals, Severity,
};

struct Meta {
    id: &'static str,
    category: &'static str,
    primary: bool,
    scope: ActionScope,
    confidence: Confidence,
    tab: u8,
    gain_label: &'static str,
    gain_detail: &'static str,
    cascade: &'static str,
    action: &'static str,
}

const GPU: Meta = Meta {
    id: "win32.gpu_bound",
    category: "GPU Saturation",
    primary: true,
    scope: ActionScope::OsTui,
    confidence: Confidence::High,
    tab: 1,
    gain_label: "FPS gated by GPU",
    gain_detail:
        "GPU saturation with measured CPU headroom suggests GPU throughput may limit frame rate.",
    cascade: "Measure CPU and GPU frame timing after reducing GPU load.",
    action:
        "Lower render resolution, enable upscaling (DLSS/FSR), or reduce shader/shadow quality.",
};

const DPC_IRQ: Meta = Meta {
    id: "win32.dpc_irq_collision",
    category: "Interrupts & DPC",
    primary: false,
    scope: ActionScope::OsTui,
    confidence: Confidence::High,
    tab: 7,
    gain_label: "1% lows / jitter",
    gain_detail: "Eliminating driver interrupts on hot workload cores cuts micro-stutter.",
    cascade: "DPC and IRQ work competes for execution time on the same active logical CPU; measure frame timing before attributing jitter.",
    action: "Move NIC/GPU/audio MSI-X affinity off hot workload cores or pin the workload away from CPU0.",
};

const NOISY_NEIGHBOR: Meta = Meta {
    id: "win32.noisy_neighbor",
    category: "Background Contention",
    primary: false,
    scope: ActionScope::OsTui,
    confidence: Confidence::High,
    tab: 7,
    gain_label: "L3 + A/B stability",
    gain_detail: "Stops background cache thrashing and scheduling interference.",
    cascade: "Background CPU consumers can compete for scheduling and shared caches.",
    action: "",
};

const QOS: Meta = Meta {
    id: "win32.priority_ecoqos",
    category: "Scheduling & QoS",
    primary: false,
    scope: ActionScope::OsTui,
    confidence: Confidence::High,
    tab: 7,
    gain_label: "Boost / quantum",
    gain_detail: "Restores normal scheduler priority and CPU boost residency.",
    cascade: "EcoQoS or low scheduling priority may affect boost behavior and CPU allocation; measured impact is unknown.",
    action: "Disable Efficiency Mode (EcoQoS) and set process priority to Normal or Above Normal.",
};

const HARD_FAULTS: Meta = Meta {
    id: "win32.hard_page_faults",
    category: "Memory Pressure",
    primary: false,
    scope: ActionScope::OsHw,
    confidence: Confidence::High,
    tab: 5,
    gain_label: "Eliminates I/O hitch",
    gain_detail: "Avoids millisecond-scale disk-backed page-in stalls.",
    cascade:
        "Disk-backed page-ins can delay faulting threads; frame impact requires aligned events.",
    action: "Close memory-heavy background apps or add physical RAM to stop pagefile paging.",
};

const SCHEDULER: Meta = Meta {
    id: "win32.ctx_sw_lock_storm",
    category: "Scheduler & Locks",
    primary: false,
    scope: ActionScope::CodeOs,
    confidence: Confidence::Med,
    tab: 7,
    gain_label: "-sys% / tail latency",
    gain_detail: "Reducing lock contention cuts kernel overhead and wake-up jitter.",
    cascade: "Inflates kernel CPU% and pollutes private L1/L2 caches on every reschedule.",
    action: "Reduce oversubscribed worker threads, shard contended mutexes, or use lock-free/reader-writer primitives.",
};

const COMPOSED_FLIP: Meta = Meta {
    id: "win32.composed_flip",
    category: "Display Presentation",
    primary: false,
    scope: ActionScope::OsTui,
    confidence: Confidence::High,
    tab: 7,
    gain_label: "-DWM latency",
    gain_detail: "Switching to Independent Flip removes an extra DWM compositor frame.",
    cascade: "Composition can change latency and pacing; measured frame timing is needed to quantify impact.",
    action: "Use DXGI flip-model borderless or exclusive fullscreen, enable Optimizations for Windowed Games, and disable conflicting overlays.",
};

const JIT: Meta = Meta {
    id: "win32.jit_4k_itlb_residual",
    category: "JIT / iTLB",
    primary: false,
    scope: ActionScope::CodeOs,
    confidence: Confidence::High,
    tab: 4,
    gain_label: "Avoids futile IFEO",
    gain_detail: "Large-page PE backing and 4K JIT regions coexist with iTLB misses; attribution needs profiling.",
    cascade: "4K JIT regions can increase translation pressure if frequently executed.",
    action: "Enable large-page JIT code-cache support in the runtime/VM rather than adding more static IFEO DLL entries.",
};

const DISK: Meta = Meta {
    id: "win32.disk_io_stall",
    category: "Storage I/O",
    primary: false,
    scope: ActionScope::OsHw,
    confidence: Confidence::High,
    tab: 5,
    gain_label: "Isolates I/O hitch",
    gain_detail: "Page-in waits may be storage-related; align events to verify.",
    cascade: "Page-in waits may delay a thread; window totals cannot identify the affected thread or frame.",
    action: "Move assets/pagefile to a fast NVMe SSD, warm shader/asset caches, and pause background disk scanners.",
};

const FRAME_SPIKES: Meta = Meta {
    id: "win32.frametime_spike_correlator",
    category: "Frame Pacing",
    primary: false,
    scope: ActionScope::OsTui,
    confidence: Confidence::Med,
    tab: 7,
    gain_label: "1% / 0.1% lows",
    gain_detail: "Align frame timestamps with telemetry events to investigate the cause.",
    cascade: "Even brief spikes ruin perceived smoothness despite high average FPS.",
    action: "Inspect timestamp-aligned frame and OS events before assigning a cause.",
};

impl Meta {
    fn finding(&self, severity: Severity, title: impl Into<String>, evidence: String) -> Finding {
        Finding {
            rule_id: self.id.into(),
            category: self.category.into(),
            is_primary_anchor: self.primary,
            severity,
            scope: self.scope,
            confidence: self.confidence,
            title: title.into(),
            key_metric: evidence.clone(),
            why: evidence.clone(),
            est_gain: EstGain::Qualitative {
                label: self.gain_label.into(),
                detail: self.gain_detail.into(),
            },
            action: self.action.into(),
            cascade: self.cascade.into(),
            jump_tab: self.tab,
            observed_metrics: vec![("Window observation".into(), evidence)],
            ..Finding::default()
        }
    }

    fn healthy(&self, label: &str, evidence: String) -> HealthyCheck {
        HealthyCheck {
            rule_id: self.id.into(),
            label: label.into(),
            observed_summary: evidence,
        }
    }
}

fn measured(input: &DiagnosticInput, name: &str, value: f64, suffix: &str) -> String {
    if input.has_metric(name) {
        format!("{value:.1}{suffix}")
    } else {
        "unavailable".into()
    }
}

/// Evaluate observed Win32/ETW evidence; unavailable observations cannot prove health.
pub fn evaluate_win32_rules(
    input: &DiagnosticInput,
    findings: &mut Vec<Finding>,
    healthy: &mut Vec<HealthyCheck>,
    signals: &mut RuleSignals,
) {
    evaluate_gpu_interrupts(input, findings, healthy, signals);
    evaluate_scheduling(input, findings, healthy);
    evaluate_memory_storage(input, findings, healthy);
    evaluate_presentation(input, findings, healthy);
}

fn evaluate_gpu_interrupts(
    input: &DiagnosticInput,
    findings: &mut Vec<Finding>,
    healthy: &mut Vec<HealthyCheck>,
    signals: &mut RuleSignals,
) {
    if let (Some(gpu), Some(hot)) = (
        input.gpu_3d_pct.filter(|p| super::valid_pct(*p)),
        input.hottest_cpu_c0(),
    ) {
        let evidence = format!("GPU 3D {gpu:.1}% | Hottest CPU C0 {hot:.1}%");
        if gpu >= 97.0 && hot < 75.0 {
            signals.gpu_bound = true;
            let mut finding = GPU.finding(
                Severity::Hi,
                "GPU-Bound Workload (CPU Headroom Available)",
                evidence,
            );
            finding.impact = gpu;
            findings.push(finding);
        } else if gpu < 97.0 {
            healthy.push(GPU.healthy("GPU <97%", evidence));
        }
    }

    if !input.complete_topology() {
        return;
    }
    let hot: Vec<_> = input
        .cpu_topology
        .iter()
        .filter(|cpu| cpu.c0_pct >= 60.0)
        .collect();
    let worst = hot
        .iter()
        .filter_map(|cpu| {
            let (dpc, irq) = cpu.valid_interrupts()?;
            Some((*cpu, dpc, irq, dpc + irq))
        })
        .max_by(|a, b| a.3.total_cmp(&b.3));
    if let Some((cpu, dpc, irq, total)) = worst.filter(|(_, _, _, total)| *total >= 5.0) {
        let id = cpu.logical_cpu;
        let c0 = cpu.c0_pct;
        let severity = if total >= 8.0 {
            Severity::Hi
        } else {
            Severity::Md
        };
        let mut finding = DPC_IRQ.finding(
            severity,
            format!("DPC/IRQ Collision on Active Core CPU{id}"),
            format!("CPU{id}: C0 {c0:.1}%, DPC+IRQ {total:.1}% (DPC {dpc:.1}%, IRQ {irq:.1}%)"),
        );
        finding.impact = total * 5.0;
        findings.push(finding);
    } else if !hot.is_empty() && hot.iter().all(|cpu| cpu.valid_interrupts().is_some()) {
        let peak = worst.map_or(0.0, |(_, _, _, total)| total);
        healthy.push(DPC_IRQ.healthy("DPC/IRQ <5%", format!("Peak hot-core DPC+IRQ {peak:.1}%")));
    }
}

fn executable_basename(name: &str) -> &str {
    name.trim()
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or_default()
        .trim()
}

fn possibly_same_executable(target: &str, candidate: &str) -> bool {
    let target = executable_basename(target);
    let candidate = executable_basename(candidate);
    // The pure Advisor has no OS file identity API. Use a conservative
    // basename/case comparison, including Unicode, for unresolved targets.
    !target.is_empty()
        && (target.eq_ignore_ascii_case(candidate)
            || target
                .chars()
                .flat_map(char::to_uppercase)
                .eq(candidate.chars().flat_map(char::to_uppercase)))
}

fn evaluate_scheduling(
    input: &DiagnosticInput,
    findings: &mut Vec<Finding>,
    healthy: &mut Vec<HealthyCheck>,
) {
    let logical = if input.has_metric("logical_cpus") && input.config.logical_cpus > 0 {
        Some(input.config.logical_cpus as f64)
    } else if input.complete_topology() && input.cpu_topology.len() == input.config.logical_cpus {
        Some(input.cpu_topology.len() as f64)
    } else {
        None
    };
    if input.has_metric("noisy_neighbors") {
        // A name-only target cannot distinguish its process from another
        // instance of the same executable. Only a known PID resolves that
        // ambiguity; never suggest pausing a potentially matching target.
        let ambiguous_target = |name: &str| {
            input.target_pid.is_none()
                && input
                    .target_name
                    .as_deref()
                    .is_some_and(|target| possibly_same_executable(target, name))
        };
        let has_ambiguous_candidate = input.noisy_neighbors.iter().any(|(name, pid, _)| {
            *pid != 0
                && !name.trim().eq_ignore_ascii_case("System Idle Process")
                && ambiguous_target(name)
        });
        let top = input
            .noisy_neighbors
            .iter()
            .filter(|(name, pid, pct)| {
                *pid != 0
                    && !name.trim().is_empty()
                    && !name.trim().eq_ignore_ascii_case("System Idle Process")
                    && input.target_pid != Some(*pid)
                    && !ambiguous_target(name)
                    && super::valid_pct(*pct)
            })
            .max_by(|a, b| a.2.total_cmp(&b.2));
        if let Some((name, pid, pct)) =
            top.filter(|(_, _, p)| *p >= 5.0 || logical.is_some_and(|count| *p * count >= 50.0))
        {
            let severity = if *pct >= 15.0 {
                Severity::Hi
            } else {
                Severity::Md
            };
            let mut finding = NOISY_NEIGHBOR.finding(
                severity,
                format!("Noisy Background Process: {name} (PID {pid})"),
                match logical {
                    Some(count) => format!(
                        "{name} (PID {pid}): {pct:.1}% system CPU (~{:.0}% of one logical CPU)",
                        pct * count
                    ),
                    None => format!(
                        "{name} (PID {pid}): {pct:.1}% system CPU; logical CPU count unavailable"
                    ),
                },
            );
            finding.action = format!("Inspect competing process {name} (PID {pid}); pause or adjust its priority if appropriate.");
            finding.impact = *pct * 3.0;
            findings.push(finding);
        } else if (top.is_none() || logical.is_some())
            && !has_ambiguous_candidate
            && input.noisy_neighbors.iter().all(|(name, pid, pct)| {
                (*pid == 0 || !name.trim().is_empty()) && super::valid_pct(*pct)
            })
        {
            healthy.push(NOISY_NEIGHBOR.healthy(
                "No noisy neighbor",
                format!(
                    "Top background process {:.1}% sys CPU",
                    top.map_or(0.0, |(_, _, p)| *p)
                ),
            ));
        }
    }
    let priority = input.priority_class.trim().to_ascii_uppercase();
    let priority_known = input.has_metric("priority_class");
    let low = priority_known
        && matches!(
            priority.as_str(),
            "BELOW_NORMAL"
                | "BELOW NORMAL"
                | "BELOW_NORMAL_PRIORITY_CLASS"
                | "IDLE"
                | "IDLE_PRIORITY_CLASS"
        );
    let normal = priority_known
        && matches!(
            priority.as_str(),
            "NORMAL"
                | "NORMAL_PRIORITY_CLASS"
                | "ABOVE_NORMAL"
                | "ABOVE NORMAL"
                | "ABOVE_NORMAL_PRIORITY_CLASS"
                | "HIGH"
                | "HIGH_PRIORITY_CLASS"
                | "REALTIME"
                | "REALTIME_PRIORITY_CLASS"
        );
    let eco = input.ecoqos_active == Some(true);
    let evidence = format!(
        "Priority: {}; EcoQoS: {}",
        if priority_known && !priority.is_empty() {
            priority.as_str()
        } else {
            "unavailable"
        },
        match input.ecoqos_active {
            Some(true) => "on",
            Some(false) => "off",
            None => "unavailable",
        }
    );
    if low || eco {
        let mut finding = QOS.finding(
            Severity::Hi,
            "Target Low Priority or EcoQoS Active",
            evidence,
        );
        finding.impact = 60.0;
        findings.push(finding);
    } else if normal && input.ecoqos_active == Some(false) {
        healthy.push(QOS.healthy("No low priority; EcoQoS off", evidence));
    }
    if input.has_metrics(&["ctx_sw_per_sec", "sync_wait_pct"]) {
        let (switches, sync) = (input.ctx_sw_per_sec, input.sync_wait_pct);
        let physical_cores = if input.complete_topology() {
            let mut cores: Vec<(u32, u32)> = input
                .cpu_topology
                .iter()
                .map(|c| (c.ccx, c.physical_core))
                .collect();
            cores.sort_unstable();
            cores.dedup();
            cores.len()
        } else if let Some(n) = logical {
            ((n as usize) / 2).max(1)
        } else {
            6
        };
        let scaled_threshold = (physical_cores as f64 * 4_000.0).max(20_000.0);
        let evidence = format!("{switches:.0} ctx/s | Sync wait {sync:.1}%");
        if (switches >= 50_000.0 && sync >= 40.0) || (switches >= scaled_threshold && sync >= 75.0)
        {
            let mut finding = SCHEDULER.finding(
                Severity::Md,
                "High Context Switches and Synchronization Waits",
                evidence,
            );
            finding.impact = sync;
            findings.push(finding);
        } else {
            healthy.push(SCHEDULER.healthy("Scheduler & Locks", evidence));
        }
    }
}

fn evaluate_memory_storage(
    input: &DiagnosticInput,
    findings: &mut Vec<Finding>,
    healthy: &mut Vec<HealthyCheck>,
) {
    let fault_known = input.has_metric("hard_page_faults_per_sec");
    let ram_known = input.has_metric("avail_phys_pct");
    let (faults, ram) = (input.hard_page_faults_per_sec, input.avail_phys_pct);
    let evidence = format!(
        "{} hard faults/s | {} available RAM | {} commit",
        measured(input, "hard_page_faults_per_sec", faults, ""),
        measured(input, "avail_phys_pct", ram, "%"),
        measured(input, "commit_pct", input.commit_pct, "%")
    );
    if (fault_known && faults >= 20.0) || (ram_known && ram < 5.0) {
        let mut finding = HARD_FAULTS.finding(
            Severity::Hi,
            "Hard Page Faults / Critical Physical RAM Pressure",
            evidence,
        );
        finding.impact = if fault_known { faults.max(50.0) } else { 50.0 };
        if input.has_metric("target_huge_mib") && input.target_huge_mib > 0.0 {
            finding.action.push_str(&format!(" Target has {:.0} MiB of locked huge pages; check their contribution to memory pressure.", input.target_huge_mib));
        }
        findings.push(finding);
    } else if fault_known && ram_known {
        healthy.push(HARD_FAULTS.healthy("Hard faults <20/s", evidence));
    }

    if input.has_metrics(&["disk_read_mb_s", "disk_read_iops"]) {
        let (mb, iops) = (input.disk_read_mb_s, input.disk_read_iops);
        let evidence = format!("{mb:.1} MB/s | {iops:.0} IOPS");
        let wait_reason = input
            .has_metric("top_wait_reason")
            .then_some(input.top_wait_reason.trim());
        let page_in_wait = wait_reason.is_some_and(|w| {
            w.eq_ignore_ascii_case("WrPageIn") || w.eq_ignore_ascii_case("PageIn")
        });
        let io_wait = wait_reason.is_some_and(|w| {
            w.eq_ignore_ascii_case("WrQueue")
                || w.eq_ignore_ascii_case("WrResource")
                || w.eq_ignore_ascii_case("Executive")
                || w.eq_ignore_ascii_case("WrExecutive")
                || w.eq_ignore_ascii_case("UserRequest")
                || w.eq_ignore_ascii_case("WrUserRequest")
        });
        if (mb >= 50.0 || iops >= 1000.0) && page_in_wait {
            let mut finding =
                DISK.finding(Severity::Md, "Disk reads alongside page-in waits", evidence);
            finding.why.push_str(
                "; page-in wait reported in window, timing and target attribution unknown.",
            );
            finding.confidence = Confidence::Med;
            finding.impact = (mb * 0.4).max(iops / 100.0);
            findings.push(finding);
        } else if (mb >= 50.0 || iops >= 1000.0) && io_wait {
            let reason = wait_reason.unwrap_or("I/O");
            let full_evidence = format!("{evidence} | Top wait {reason}");
            let mut finding = DISK.finding(
                Severity::Md,
                "High disk reads alongside I/O queue waits",
                full_evidence,
            );
            finding.why.push_str(
                "; unbuffered or queued storage reads reported alongside blocking waits in window.",
            );
            finding.confidence = Confidence::Med;
            finding.impact = (mb * 0.4).max(iops / 100.0);
            findings.push(finding);
        } else if mb < 50.0 && iops < 1000.0 {
            healthy.push(DISK.healthy("Low disk read activity", evidence));
        }
    }
}

fn evaluate_presentation(
    input: &DiagnosticInput,
    findings: &mut Vec<Finding>,
    healthy: &mut Vec<HealthyCheck>,
) {
    if let Some(pct) = input.composed_flip_pct.filter(|p| super::valid_pct(*p)) {
        let evidence = format!("Composed Flip {pct:.1}%");
        if pct >= 80.0 {
            let mut finding =
                COMPOSED_FLIP.finding(Severity::Md, "DWM Composed Flip Active", evidence);
            finding.impact = pct * 0.4;
            findings.push(finding);
        } else if pct == 0.0 {
            healthy.push(COMPOSED_FLIP.healthy("No composed flip observed", evidence));
        }
    }
    if input.has_pack(MetricPack::ItlbFull)
        && input.has_metrics(&["l2_itlb_mpki", "image_large_2m_pct", "jit_exec_4k_mib"])
    {
        let (itlb, images, jit) = (
            input.l2_itlb_mpki,
            input.image_large_2m_pct,
            input.jit_exec_4k_mib,
        );
        let evidence =
            format!("L2 iTLB {itlb:.2} MPKI | Images 2M {images:.0}% | JIT 4K {jit:.1} MiB");
        if itlb >= 0.35 && images >= 75.0 && jit >= 8.0 {
            let mut finding = JIT.finding(
                Severity::Md,
                "Residual L2 iTLB Misses alongside 4K JIT Executable Memory",
                evidence,
            );
            finding.confidence = Confidence::Med;
            finding.impact = itlb * 20.0;
            findings.push(finding);
        } else if itlb < 0.35 {
            healthy.push(JIT.healthy("Low L2 iTLB miss rate", evidence));
        }
    }
    if input.has_metric("frametime_spikes") {
        let spikes = input.frametime_spikes;
        if spikes >= 5 {
            let mut finding = FRAME_SPIKES.finding(Severity::Info, format!("Frametime Spikes Detected ({spikes})"),
                format!("{spikes} frametime spikes observed; no aligned event buckets establish a cause."));
            finding.confidence = Confidence::Low;
            findings.push(finding);
        } else {
            healthy
                .push(FRAME_SPIKES.healthy("Frame Pacing", format!("{spikes} frametime spikes")));
        }
    }
}
