//! Stable RTSS/PerfLib source names. PMU counters cover sampled logical CPUs
//! (the target affinity mask when attached), not the target's instructions alone.
//! A held snapshot carries the last PMU observation; OS metrics remain independent.
//! Rates and percentages use the units in their names; absence is never a zero.

use std::fmt::Write as _;

use zen2top_platform::core::csv_parser::{checked_ratio, checked_raw_count, CounterId};
use zen2top_platform::win32::rtss::{
    KEEPALIVE_SOURCE_NAME, RTSS_CORRECTION_FORMULA, SINGLETON_OBJECT,
};

use super::app::LiveSnapshot;

pub(super) fn values(snapshot: &LiveSnapshot) -> Vec<(&'static str, Option<f64>)> {
    let core = &snapshot.core_metrics;
    let t = &core.throughput;
    let r = &core.retiring;
    let s = &core.cpi_stack;
    let c = &snapshot.core_counters;
    let os = &snapshot.win32_etw;
    let present = &os.present_etw;
    let has = |name: &str| os.available_metrics.iter().any(|key| key == name);
    let measured = |name: &str, value: f64| has(name).then_some(value);
    let count =
        |id, value| (c.has_counter(id) && checked_raw_count(value).is_ok()).then_some(value);
    let mpki = |id, value| {
        count(id, value)
            .zip(count(CounterId::Inst, c.inst))
            .and_then(|(events, inst)| checked_ratio(events * 1000.0, inst))
    };
    let opcache = count(CounterId::OcUops, c.oc_uops)
        .zip(count(CounterId::DecUops, c.dec_uops))
        .and_then(|(o, d)| checked_ratio(o * 100.0, o + d))
        .map(|v| v.clamp(0.0, 100.0));
    let hit_pct = |miss_id, miss_val, acc_id, acc_val| {
        count(miss_id, miss_val)
            .zip(count(acc_id, acc_val))
            .and_then(|(m, a)| checked_ratio(m * 100.0, a))
            .map(|m| (100.0 - m).clamp(0.0, 100.0))
    };
    // Both HWPF paths must be present; an absent path is not a measured zero.
    // This is a share of the counted demand and prefetch events, not bandwidth.
    let dram_demand_share = count(CounterId::DcDemDram, c.dc_dem_dram)
        .zip(count(CounterId::DcHwpfDram, c.dc_hwpf_dram))
        .zip(count(CounterId::L2PfDram, c.l2_pf_dram))
        .and_then(|((demand, dc_hwpf), l2_hwpf)| {
            checked_ratio(demand * 100.0, demand + dc_hwpf + l2_hwpf)
        });
    let appended_metrics = [
        (
            "PMU_L1D_hit_pct",
            hit_pct(
                CounterId::L1DcMiss,
                c.l1_dc_miss,
                CounterId::L1DcAccess,
                c.l1_dc_access,
            ),
        ),
        ("PMU_L1I_hit_pct", None),
        (
            "PMU_L2D_hit_pct",
            hit_pct(
                CounterId::L2DcMiss,
                c.l2_dc_miss,
                CounterId::L1DcMiss,
                c.l1_dc_miss,
            ),
        ),
        (
            "PMU_L2I_hit_pct",
            hit_pct(
                CounterId::L2IcMiss,
                c.l2_ic_miss,
                CounterId::L1IcMiss,
                c.l1_ic_miss,
            ),
        ),
        (
            "PMU_stall_gear_ceiling_CPI",
            snapshot
                .stall_dynamics
                .valid
                .then_some(snapshot.stall_dynamics.gear_ceiling_2),
        ),
        (
            "PMU_fetch_ghost_CPI",
            snapshot
                .stall_dynamics
                .valid
                .then_some(snapshot.stall_dynamics.fetch_ghost_cpi)
                .flatten(),
        ),
        (
            "PMU_data_ghost_CPI",
            snapshot
                .stall_dynamics
                .valid
                .then_some(snapshot.stall_dynamics.data_ghost_cpi)
                .flatten(),
        ),
        (
            "PMU_pipeline_frontend_stall_pct",
            core.pipeline_stalls.frontend_pct,
        ),
        (
            "PMU_pipeline_backend_stall_lower_bound_pct",
            core.pipeline_stalls.backend_lower_pct,
        ),
        (
            "PMU_pipeline_backend_stall_upper_bound_pct",
            core.pipeline_stalls.backend_upper_pct,
        ),
        (
            "PMU_pipeline_speculation_ops_pct",
            core.pipeline_stalls.speculation_ops_pct,
        ),
        (
            "PMU_queue_rob_pressure_pct",
            core.backend_queues6.retire_pct,
        ),
        (
            "PMU_queue_int_sched_pressure_pct",
            core.backend_queues6.alu_pct,
        ),
        (
            "PMU_queue_fp_sched_pressure_pct",
            core.backend_queues6.fp_sched_pct,
        ),
        (
            "PMU_queue_load_pressure_pct",
            core.backend_queues6.load_queue_pct,
        ),
        (
            "PMU_queue_store_pressure_pct",
            core.backend_queues6.store_queue_pct,
        ),
        ("PMU_queue_prf_pressure_pct", core.backend_queues6.prf_pct),
        ("PMU_DRAM_demand_share_pct", dram_demand_share),
        (
            "PMU_DRAM_HWPF_share_pct",
            dram_demand_share.map(|share| 100.0 - share),
        ),
        (
            "PMU_queue_int_misc_pressure_pct",
            core.backend_queues6.int_misc_pct,
        ),
        (
            "PMU_pipeline_flush_slots_pct",
            core.pipeline_stalls.flush_slots_pct,
        ),
        (
            "PMU_pipeline_undispatched_slots_pct",
            core.pipeline_stalls.undispatched_slots_pct,
        ),
    ];
    let usr = measured("cpu_usr_pct", os.cpu_usr_pct).and_then(observed);
    let sys = measured("cpu_sys_pct", os.cpu_sys_pct).and_then(observed);
    let frame_valid = has("fps") && present.fps.is_finite() && present.fps > 0.0;
    let positive = |v: f64| (v > 0.0).then_some(v);

    let mut result = vec![
        ("PMU_IPC", t.ipc_valid.then_some(t.ipc)),
        ("PMU_CPI", t.actual_cpi_valid.then_some(t.actual_cpi)),
        (
            "PMU_MInst_s",
            t.inst_per_sec_valid.then_some(t.inst_per_sec / 1e6),
        ),
        (
            "PMU_MCyc_s",
            t.cyc_per_sec_valid.then_some(t.cyc_per_sec / 1e6),
        ),
        ("PMU_effective_GHz", snapshot.eff_ghz),
        // May be the OS busy-time fallback, as in the live snapshot.
        ("Sampled_scope_active_pct", snapshot.avg_c0_pct),
        (
            "PMU_retiring_exact_pct",
            (r.valid && r.exact).then_some(r.pct),
        ),
        (
            "PMU_retiring_estimated_pct",
            (r.valid && !r.exact).then_some(r.pct),
        ),
        (
            "PMU_modeled_CPI",
            s.modeled_complete.then_some(s.modeled_cpi),
        ),
        (
            "PMU_hidden_OoO_MLP_CPI",
            (s.modeled_complete && s.actual_cpi_valid).then_some(s.hidden_ooo_mlp),
        ),
        ("PMU_L3_hit_pct", snapshot.l3_hit_pct),
        ("PMU_L3_latency_cycles", snapshot.l3_lat_cyc),
        ("PMU_L3_latency_ns", snapshot.l3_lat_ns),
        (
            "PMU_cross_CCX_fills_MPKI",
            mpki(CounterId::DcCrossCcx, c.dc_cross_ccx),
        ),
        (
            "PMU_serialized_locks_MPKI",
            mpki(CounterId::LocksSerial, c.locks_serial),
        ),
        (
            "PMU_STLF_interlocks_MPKI",
            mpki(CounterId::StlfInterlock, c.stlf_interlock),
        ),
        (
            "PMU_cache_line_splits_MPKI",
            mpki(CounterId::MisalAccess, c.misal_access),
        ),
        ("PMU_opcache_hit_pct", opcache),
        ("PMU_legacy_decode_pct", opcache.map(|v| 100.0 - v)),
        ("Host_CPU_user_pct", usr),
        ("Host_CPU_kernel_pct", sys),
        (
            "Host_CPU_busy_pct",
            usr.zip(sys).map(|(u, s)| (u + s).min(100.0)),
        ),
        ("Host_GPU_3D_pct", os.gpu_3d_pct),
        (
            "Host_RAM_free_pct",
            measured("free_ram_pct", os.free_ram_pct),
        ),
        ("Host_commit_pct", measured("commit_pct", os.commit_pct)),
        (
            // PDH Page Reads/sec measures read operations, not individual hard faults.
            "Host_page_reads_s",
            measured("hard_page_faults_per_sec", os.hard_page_faults_per_sec),
        ),
        (
            // Win32 PageFaultCount includes both hard and soft faults.
            "Target_page_faults_s",
            measured("soft_page_faults_per_sec", os.soft_page_faults_per_sec),
        ),
        (
            "Target_IO_read_MB_s",
            measured("disk_read_mb_s", os.disk_read_mb_s),
        ),
        (
            "Target_IO_write_MB_s",
            measured("disk_write_mb_s", os.disk_write_mb_s),
        ),
        (
            "Target_IO_read_ops_s",
            measured("disk_read_iops", os.disk_read_iops),
        ),
        (
            "Target_IO_write_ops_s",
            measured("disk_write_iops", os.disk_write_iops),
        ),
        (
            "Target_context_switches_s",
            measured("ctx_sw_per_sec", os.ctx_sw_per_sec),
        ),
        (
            "Target_sync_wait_pct",
            measured("sync_wait_pct", os.sync_wait_pct),
        ),
        ("Target_working_set_MiB", os.target_ws_mib),
        ("Target_private_working_set_MiB", os.target_private_ws_mib),
        ("Target_shared_working_set_MiB", os.target_shared_ws_mib),
        ("Target_huge_page_working_set_MiB", os.target_huge_mib),
        ("Target_commit_MiB", os.target_commit_mib),
        ("Target_peak_commit_MiB", os.target_peak_commit_mib),
        // Present ETW follows the selected process and is unavailable without one.
        ("Observed_FPS", frame_valid.then_some(present.fps)),
        (
            "Observed_frametime_avg_ms",
            positive(present.frametime_avg_ms).filter(|_| frame_valid && has("frametime_avg_ms")),
        ),
        (
            "Observed_frametime_p99_ms",
            positive(present.frametime_p99_ms).filter(|_| frame_valid),
        ),
        (
            "Observed_frametime_p999_ms",
            positive(present.frametime_p999_ms).filter(|_| frame_valid),
        ),
        ("Observed_composed_flip_pct", os.composed_flip_pct),
    ];
    // Each exclusive tier has its own validity flag, including valid zero events.
    for (mpki_name, cpi_name, tier) in [
        (
            "PMU_DRAM_demand_MPKI",
            "PMU_DRAM_demand_modeled_CPI",
            s.dram,
        ),
        (
            "PMU_L3_hit_demand_MPKI",
            "PMU_L3_hit_demand_modeled_CPI",
            s.l3_hit,
        ),
        (
            "PMU_L2D_exclusive_MPKI",
            "PMU_L2D_exclusive_modeled_CPI",
            s.l2_dc,
        ),
        (
            "PMU_L2I_exclusive_MPKI",
            "PMU_L2I_exclusive_modeled_CPI",
            s.l2_ic,
        ),
        (
            "PMU_L2I_to_L3_MPKI",
            "PMU_L2I_to_L3_modeled_CPI",
            s.l2_ic_l3,
        ),
        (
            "PMU_branch_miss_MPKI",
            "PMU_branch_miss_modeled_CPI",
            s.branch,
        ),
        (
            "PMU_L2_dTLB_walk_MPKI",
            "PMU_L2_dTLB_walk_modeled_CPI",
            s.l2_dtlb,
        ),
        (
            "PMU_L2_iTLB_walk_MPKI",
            "PMU_L2_iTLB_walk_modeled_CPI",
            s.l2_itlb,
        ),
    ] {
        result.push((mpki_name, tier.valid.then_some(tier.mpki)));
        result.push((cpi_name, tier.valid.then_some(tier.cpi)));
    }
    for (name, value) in &mut result {
        *value = value.and_then(observed);
        if snapshot.pmu_unavailable_reason.is_some() && name.starts_with("PMU_") {
            *value = None;
        }
    }
    let appended_metrics = appended_metrics.map(|(name, value)| {
        let value = if snapshot.pmu_unavailable_reason.is_some() {
            None
        } else {
            value.and_then(observed)
        };
        (name, value)
    });
    let has_pmu = result
        .iter()
        .chain(&appended_metrics)
        .any(|(name, value)| name.starts_with("PMU_") && value.is_some());
    result.push((
        "PMU_held",
        has_pmu.then_some(u8::from(snapshot.pmu_held) as f64),
    ));
    result.extend(appended_metrics);
    result
}

fn observed(value: f64) -> Option<f64> {
    (value.is_finite() && value >= 0.0).then_some(value)
}

/// Fixed counter paths do not depend on dynamic instance enumeration. A
/// continuously available system counter keeps RTSS's aggregate PDH query
/// successful even when zen2top is not running, so stale values are cleared.
pub(crate) fn source_layout() -> String {
    let metrics = values(&LiveSnapshot::default());
    let mut layout = format!("[General]\r\nSources={}\r\nLayers=0\r\n", metrics.len() + 1);
    for (index, (name, _)) in metrics.iter().enumerate() {
        write!(
            layout,
            "\r\n[Source{index}]\r\nProvider=PerfCounter\r\nName=zen2top {name}\r\n\
             Units={}\r\nFormat=%.3f\r\nFormula={RTSS_CORRECTION_FORMULA}\r\n\
             ObjectName={SINGLETON_OBJECT}\r\nCounterName={name}\r\nDynamic=1\r\n",
            source_units(name)
        )
        .expect("writing to a String cannot fail");
    }
    write!(
        layout,
        "\r\n[Source{}]\r\nProvider=PerfCounter\r\nName={KEEPALIVE_SOURCE_NAME}\r\n\
         ObjectName=Memory\r\nCounterName=Available Bytes\r\nDynamic=1\r\n",
        metrics.len()
    )
    .expect("writing to a String cannot fail");
    layout
}

fn source_units(name: &str) -> &'static str {
    // Match compound rate suffixes before the generic per-second suffix.
    for (suffix, unit) in [
        ("_MInst_s", "MInst/s"),
        ("_MCyc_s", "MCyc/s"),
        ("_MB_s", "MB/s"),
        ("_ops_s", "ops/s"),
        ("_pct", "%"),
        ("_GHz", "GHz"),
        ("_MiB", "MiB"),
        ("_cycles", "cycles"),
        ("_MPKI", "MPKI"),
        ("_IPC", "inst/cycle"),
        ("_CPI", "cycles/inst"),
        ("_FPS", "FPS"),
        ("_ms", "ms"),
        ("_ns", "ns"),
        ("_s", "1/s"),
        ("_held", ""),
    ] {
        if name.ends_with(suffix) {
            return unit;
        }
    }
    ""
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};

    fn metrics(snapshot: &LiveSnapshot) -> BTreeMap<&'static str, Option<f64>> {
        values(snapshot).into_iter().collect()
    }

    #[test]
    fn stable_names_and_default_snapshot_are_unavailable() {
        let v = values(&LiveSnapshot::default());
        let names: BTreeSet<_> = v.iter().map(|(name, _)| *name).collect();
        assert_eq!(names.len(), v.len());
        assert!(names
            .iter()
            .all(|n| n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')));
        assert!(v.iter().all(|(_, v)| v.is_none()));
    }

    #[test]
    fn singleton_layout_matches_fixed_catalog_and_has_pdh_keepalive() {
        use zen2top_platform::win32::rtss::SINGLETON_METRICS;
        let names: Vec<_> = values(&LiveSnapshot::default())
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        assert_eq!(names, SINGLETON_METRICS);
        let layout = source_layout();
        let mut sections = layout.trim_end().split("\r\n\r\n");
        assert_eq!(
            sections.next().unwrap(),
            format!("[General]\r\nSources={}\r\nLayers=0", names.len() + 1)
        );
        for (index, name) in names.iter().enumerate() {
            let mut lines = sections.next().unwrap().lines();
            assert_eq!(lines.next().unwrap(), format!("[Source{index}]"));
            let fields: BTreeMap<_, _> = lines.map(|line| line.split_once('=').unwrap()).collect();
            assert_eq!(fields["ObjectName"], SINGLETON_OBJECT);
            assert_eq!(fields["CounterName"], *name);
            assert_eq!(fields["Formula"], RTSS_CORRECTION_FORMULA);
            assert_eq!(fields["Dynamic"], "1");
            assert!(!fields.contains_key("InstanceName"));
            assert!(!fields.contains_key("InstanceIndex"));
        }
        let keepalive = sections.next().unwrap();
        assert!(keepalive.contains("Name=zen2top PDH keepalive\r\n"));
        assert!(keepalive.contains("ObjectName=Memory\r\nCounterName=Available Bytes\r\n"));
        assert!(sections.next().is_none());
    }

    #[test]
    fn source_layout_units_distinguish_rates_and_dimensionless_flags() {
        assert_eq!(source_units("PMU_MInst_s"), "MInst/s");
        assert_eq!(source_units("PMU_MCyc_s"), "MCyc/s");
        assert_eq!(source_units("Target_IO_read_MB_s"), "MB/s");
        assert_eq!(source_units("Target_IO_read_ops_s"), "ops/s");
        assert_eq!(source_units("Host_CPU_busy_pct"), "%");
        assert_eq!(source_units("PMU_DRAM_demand_modeled_CPI"), "cycles/inst");
        assert_eq!(source_units("PMU_L2_dTLB_walk_MPKI"), "MPKI");
        assert_eq!(source_units("PMU_held"), "");
        assert_eq!(source_units("Observed_frametime_p99_ms"), "ms");
        assert_eq!(source_units("Target_working_set_MiB"), "MiB");
    }

    #[test]
    fn held_pmu_values_and_independent_os_availability_preserve_measured_zero() {
        let mut snapshot = LiveSnapshot {
            pmu_held: true,
            ..Default::default()
        };
        snapshot.core_metrics.throughput.ipc = 2.5;
        snapshot.core_metrics.throughput.ipc_valid = true;
        snapshot.core_metrics.throughput.inst_per_sec = 2.5e9;
        snapshot.core_metrics.throughput.inst_per_sec_valid = true;
        snapshot.core_metrics.cpi_stack.branch.valid = true;
        snapshot
            .win32_etw
            .available_metrics
            .push("cpu_usr_pct".into());
        snapshot.win32_etw.cpu_sys_pct = 14.0; // Unavailable, despite a nonzero backing value.
        let v = metrics(&snapshot);
        assert_eq!(v["PMU_IPC"], Some(2.5));
        assert_eq!(v["PMU_held"], Some(1.0));
        assert_eq!(v["PMU_MInst_s"], Some(2500.0));
        assert_eq!(v["PMU_branch_miss_MPKI"], Some(0.0));
        assert_eq!(v["PMU_DRAM_demand_MPKI"], None);
        assert_eq!(v["Host_CPU_user_pct"], Some(0.0));
        assert_eq!(v["Host_CPU_kernel_pct"], None);
        assert_eq!(v["Host_CPU_busy_pct"], None);
        snapshot
            .win32_etw
            .available_metrics
            .push("cpu_sys_pct".into());
        assert_eq!(metrics(&snapshot)["Host_CPU_busy_pct"], Some(14.0));
        snapshot.pmu_unavailable_reason = Some("collection stopped".into());
        let v = metrics(&snapshot);
        assert_eq!(v["PMU_IPC"], None);
        assert_eq!(v["PMU_held"], None);
        assert_eq!(v["Host_CPU_busy_pct"], Some(14.0));
    }

    #[test]
    fn ratios_and_retiring_require_evidence_and_reject_invalid_values() {
        let mut snapshot = LiveSnapshot {
            eff_ghz: Some(f64::NAN),
            l3_lat_ns: Some(-1.0),
            ..Default::default()
        };
        snapshot.win32_etw.gpu_3d_pct = Some(f64::INFINITY);
        snapshot.core_metrics.retiring.pct = 40.0;
        snapshot.core_metrics.retiring.valid = true;
        let c = &mut snapshot.core_counters;
        c.inst = 1000.0;
        c.oc_uops = 30.0;
        c.dec_uops = 10.0;
        c.locks_serial = 2.0;
        c.present.insert_counter(CounterId::OcUops);
        c.present.insert_counter(CounterId::Inst);
        c.present.insert_counter(CounterId::LocksSerial);
        let v = metrics(&snapshot);
        assert_eq!(v["PMU_opcache_hit_pct"], None);
        assert_eq!(v["PMU_serialized_locks_MPKI"], Some(2.0));
        assert_eq!(v["PMU_retiring_exact_pct"], None);
        assert_eq!(v["PMU_retiring_estimated_pct"], Some(40.0));
        for key in [
            "PMU_effective_GHz",
            "PMU_L3_latency_ns",
            "Host_GPU_3D_pct",
            "PMU_modeled_CPI",
        ] {
            assert_eq!(v[key], None);
        }
        snapshot
            .core_counters
            .present
            .insert_counter(CounterId::DecUops);
        snapshot.core_counters.inst = 0.0;
        snapshot.core_metrics.retiring.exact = true;
        let v = metrics(&snapshot);
        assert_eq!(v["PMU_opcache_hit_pct"], Some(75.0));
        assert_eq!(v["PMU_legacy_decode_pct"], Some(25.0));
        assert_eq!(v["PMU_serialized_locks_MPKI"], None);
        assert_eq!(v["PMU_retiring_exact_pct"], Some(40.0));
        assert_eq!(v["PMU_retiring_estimated_pct"], None);
    }

    #[test]
    fn pipeline_exports_keep_independent_units_and_missing_evidence() {
        let mut snapshot = LiveSnapshot::default();
        snapshot.core_metrics.pipeline_stalls.frontend_pct = Some(0.0);
        snapshot.core_metrics.pipeline_stalls.backend_lower_pct = Some(32.0);
        snapshot.core_metrics.pipeline_stalls.speculation_ops_pct = Some(7.5);
        snapshot.core_metrics.pipeline_stalls.flush_slots_pct = Some(3.0);
        snapshot.core_metrics.pipeline_stalls.undispatched_slots_pct = Some(60.0);
        snapshot.core_metrics.backend_queues6.int_misc_pct = Some(19.0);
        snapshot.core_metrics.backend_queues6.load_queue_pct = Some(45.0);
        let v = metrics(&snapshot);
        assert_eq!(v["PMU_pipeline_frontend_stall_pct"], Some(0.0));
        assert_eq!(v["PMU_pipeline_backend_stall_lower_bound_pct"], Some(32.0));
        assert_eq!(v["PMU_pipeline_backend_stall_upper_bound_pct"], None);
        assert_eq!(v["PMU_pipeline_speculation_ops_pct"], Some(7.5));
        assert_eq!(v["PMU_pipeline_flush_slots_pct"], Some(3.0));
        assert_eq!(v["PMU_pipeline_undispatched_slots_pct"], Some(60.0));
        assert_eq!(v["PMU_queue_int_misc_pressure_pct"], Some(19.0));
        assert_eq!(v["PMU_queue_load_pressure_pct"], Some(45.0));
        assert_eq!(v["PMU_queue_rob_pressure_pct"], None);
        snapshot.core_metrics.backend_queues6.retire_pct = Some(21.25);
        assert_eq!(
            metrics(&snapshot)["PMU_queue_rob_pressure_pct"],
            Some(21.25)
        );
        assert_eq!(v["PMU_held"], Some(0.0));
        snapshot.pmu_unavailable_reason = Some("collection stopped".into());
        let v = metrics(&snapshot);
        assert_eq!(v["PMU_pipeline_frontend_stall_pct"], None);
        assert_eq!(v["PMU_pipeline_flush_slots_pct"], None);
        assert_eq!(v["PMU_pipeline_undispatched_slots_pct"], None);
        assert_eq!(v["PMU_queue_int_misc_pressure_pct"], None);
        assert_eq!(v["PMU_held"], None);
    }

    #[test]
    fn dram_share_requires_both_prefetch_counters_and_nonzero_total() {
        let mut snapshot = LiveSnapshot::default();
        let c = &mut snapshot.core_counters;
        c.dc_dem_dram = 30.0;
        c.dc_hwpf_dram = 40.0;
        c.l2_pf_dram = 30.0;
        c.present.insert_counter(CounterId::DcDemDram);
        c.present.insert_counter(CounterId::DcHwpfDram);
        assert_eq!(metrics(&snapshot)["PMU_DRAM_demand_share_pct"], None);
        snapshot
            .core_counters
            .present
            .insert_counter(CounterId::L2PfDram);
        let v = metrics(&snapshot);
        assert_eq!(v["PMU_DRAM_demand_share_pct"], Some(30.0));
        assert_eq!(v["PMU_DRAM_HWPF_share_pct"], Some(70.0));
        snapshot.core_counters.dc_dem_dram = 0.0;
        let v = metrics(&snapshot);
        assert_eq!(v["PMU_DRAM_demand_share_pct"], Some(0.0));
        assert_eq!(v["PMU_DRAM_HWPF_share_pct"], Some(100.0));
        snapshot.core_counters.dc_hwpf_dram = 0.0;
        snapshot.core_counters.l2_pf_dram = 0.0;
        assert_eq!(metrics(&snapshot)["PMU_DRAM_HWPF_share_pct"], None);
    }
}
