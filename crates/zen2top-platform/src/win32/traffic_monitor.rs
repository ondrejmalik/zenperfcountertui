//! Shared-memory telemetry publisher for the TrafficMonitor taskbar plugin.
use anyhow::{bail, Context, Result};
use std::{
    ffi::c_void,
    os::windows::io::AsRawHandle,
    ptr::{self, NonNull},
    sync::atomic::{fence, Ordering},
};

use super::handle::SafeHandle;

pub const MAPPING_NAME: &str = "Local\\zen2top-traffic-monitor-v1";
const MUTEX_NAME: &str = "Local\\zen2top-traffic-monitor-mutex-v1";

pub const SHM_MAGIC: u32 = 0x5A32_544D; // "Z2TM"
pub const SHM_VERSION: u32 = 2;
// Keep the v2 mapping intact for installed plugins. The independent extension
// has its own mapping so an old reader cannot pin an undersized mapping.
const PIPELINE_MAPPING_SUFFIX: &str = "-pipeline";
pub const PIPELINE_SHM_VERSION: u32 = 3;
// Separate mapping keeps a running v3 reader from pinning an undersized view.
const SLOTS_MAPPING_SUFFIX: &str = "-pipeline-slots";
pub const SLOTS_SHM_VERSION: u32 = 4;

pub const FLAG_ACTIVE: u32 = 1 << 0;
pub const FLAG_PMU_HELD: u32 = 1 << 1;
pub const FLAG_PARTIAL_MODEL: u32 = 1 << 2;

const PAGE_READWRITE: u32 = 0x04;
const FILE_MAP_WRITE: u32 = 0x0002;
const INVALID_HANDLE_VALUE: Handle = -1isize as Handle;
const ERROR_ALREADY_EXISTS: u32 = 183;
const SDDL_REVISION_1: u32 = 1;
const SDDL_READ_AUTHENTICATED: &str = "D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;OW)(A;;GR;;;AU)";

type Handle = *mut c_void;

#[repr(C)]
struct SecurityAttributes {
    length: u32,
    security_descriptor: *mut c_void,
    inherit_handle: i32,
}

/// Fixed-layout shared-memory payload read by `zen2topTrafficMonitor.dll`.
/// Unavailable readings are encoded as `f64::NAN`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SharedTelemetry {
    pub magic: u32,
    pub version: u32,
    pub seq: u32,
    pub flags: u32,
    pub pid: u32,
    pub interval_ms: u32,
    pub heartbeat_ms: u64,
    pub ipc: f64,
    pub cpi: f64,
    pub eff_ghz: f64,
    pub retiring_pct: f64,
    pub opcache_hit_pct: f64,
    pub l1d_hit_pct: f64,
    pub l2d_hit_pct: f64,
    pub l2i_hit_pct: f64,
    pub l3_hit_pct: f64,
    pub l3_lat_ns: f64,
    pub dram_mpki: f64,
    pub branch_miss_mpki: f64,
    pub modeled_cpi: f64,
    pub cpi_br: f64,
    pub cpi_itlb: f64,
    pub cpi_dtlb: f64,
    pub cpi_l2i: f64,
    pub cpi_l2im: f64,
    pub cpi_l2d: f64,
    pub cpi_l3d: f64,
    pub cpi_dram: f64,
    pub host_cpu_busy_pct: f64,
    pub host_gpu_3d_pct: f64,
    pub observed_fps: f64,
    pub stall_gear_ceiling: f64,
    pub fetch_ghost_cpi: f64,
    pub data_ghost_cpi: f64,
}

impl SharedTelemetry {
    pub fn unavailable(pid: u32, interval_ms: u32, heartbeat_ms: u64, active: bool) -> Self {
        Self {
            magic: SHM_MAGIC,
            version: SHM_VERSION,
            seq: 0,
            flags: if active { FLAG_ACTIVE } else { 0 },
            pid,
            interval_ms,
            heartbeat_ms,
            ipc: f64::NAN,
            cpi: f64::NAN,
            eff_ghz: f64::NAN,
            retiring_pct: f64::NAN,
            opcache_hit_pct: f64::NAN,
            l1d_hit_pct: f64::NAN,
            l2d_hit_pct: f64::NAN,
            l2i_hit_pct: f64::NAN,
            l3_hit_pct: f64::NAN,
            l3_lat_ns: f64::NAN,
            dram_mpki: f64::NAN,
            branch_miss_mpki: f64::NAN,
            modeled_cpi: f64::NAN,
            cpi_br: f64::NAN,
            cpi_itlb: f64::NAN,
            cpi_dtlb: f64::NAN,
            cpi_l2i: f64::NAN,
            cpi_l2im: f64::NAN,
            cpi_l2d: f64::NAN,
            cpi_l3d: f64::NAN,
            cpi_dram: f64::NAN,
            host_cpu_busy_pct: f64::NAN,
            host_gpu_3d_pct: f64::NAN,
            observed_fps: f64::NAN,
            stall_gear_ceiling: f64::NAN,
            fetch_ghost_cpi: f64::NAN,
            data_ghost_cpi: f64::NAN,
        }
    }

    pub fn from_values(
        values: &[(&str, Option<f64>)],
        pid: u32,
        interval_ms: u32,
        heartbeat_ms: u64,
    ) -> Self {
        let mut out = Self::unavailable(pid, interval_ms, heartbeat_ms, true);
        let mut retiring_exact = None;
        let mut retiring_estimated = None;
        let mut pmu_held = false;

        for &(name, raw) in values {
            let value = raw.filter(|v| v.is_finite() && *v >= 0.0);
            match name {
                "PMU_IPC" => out.ipc = value.unwrap_or(f64::NAN),
                "PMU_CPI" => out.cpi = value.unwrap_or(f64::NAN),
                "PMU_effective_GHz" => out.eff_ghz = value.unwrap_or(f64::NAN),
                "PMU_retiring_exact_pct" => retiring_exact = value,
                "PMU_retiring_estimated_pct" => retiring_estimated = value,
                "PMU_opcache_hit_pct" => out.opcache_hit_pct = value.unwrap_or(f64::NAN),
                "PMU_L1D_hit_pct" => out.l1d_hit_pct = value.unwrap_or(f64::NAN),
                "PMU_L2D_hit_pct" => out.l2d_hit_pct = value.unwrap_or(f64::NAN),
                "PMU_L2I_hit_pct" => out.l2i_hit_pct = value.unwrap_or(f64::NAN),
                "PMU_L3_hit_pct" => out.l3_hit_pct = value.unwrap_or(f64::NAN),
                "PMU_L3_latency_ns" => out.l3_lat_ns = value.unwrap_or(f64::NAN),
                "PMU_DRAM_demand_MPKI" => out.dram_mpki = value.unwrap_or(f64::NAN),
                "PMU_branch_miss_MPKI" => out.branch_miss_mpki = value.unwrap_or(f64::NAN),
                "PMU_modeled_CPI" => out.modeled_cpi = value.unwrap_or(f64::NAN),
                "PMU_branch_miss_modeled_CPI" => out.cpi_br = value.unwrap_or(f64::NAN),
                "PMU_L2_iTLB_walk_modeled_CPI" => out.cpi_itlb = value.unwrap_or(f64::NAN),
                "PMU_L2_dTLB_walk_modeled_CPI" => out.cpi_dtlb = value.unwrap_or(f64::NAN),
                "PMU_L2I_exclusive_modeled_CPI" => out.cpi_l2i = value.unwrap_or(f64::NAN),
                "PMU_L2I_to_L3_modeled_CPI" => out.cpi_l2im = value.unwrap_or(f64::NAN),
                "PMU_L2D_exclusive_modeled_CPI" => out.cpi_l2d = value.unwrap_or(f64::NAN),
                "PMU_L3_hit_demand_modeled_CPI" => out.cpi_l3d = value.unwrap_or(f64::NAN),
                "PMU_DRAM_demand_modeled_CPI" => out.cpi_dram = value.unwrap_or(f64::NAN),
                "Host_CPU_busy_pct" => out.host_cpu_busy_pct = value.unwrap_or(f64::NAN),
                "Host_GPU_3D_pct" => out.host_gpu_3d_pct = value.unwrap_or(f64::NAN),
                "Observed_FPS" => out.observed_fps = value.unwrap_or(f64::NAN),
                "PMU_stall_gear_ceiling_CPI" => out.stall_gear_ceiling = value.unwrap_or(f64::NAN),
                "PMU_fetch_ghost_CPI" => out.fetch_ghost_cpi = value.unwrap_or(f64::NAN),
                "PMU_data_ghost_CPI" => out.data_ghost_cpi = value.unwrap_or(f64::NAN),
                "PMU_held" => pmu_held = value.is_some_and(|v| v >= 0.5),
                _ => {}
            }
        }

        out.retiring_pct = retiring_exact.or(retiring_estimated).unwrap_or(f64::NAN);
        if pmu_held {
            out.flags |= FLAG_PMU_HELD;
        }
        let tiers = [
            out.cpi_br,
            out.cpi_itlb,
            out.cpi_dtlb,
            out.cpi_l2i,
            out.cpi_l2im,
            out.cpi_l2d,
            out.cpi_l3d,
            out.cpi_dram,
        ];
        let known_tiers = tiers.iter().filter(|v| v.is_finite()).count();
        if known_tiers > 0 && known_tiers < tiers.len() {
            out.flags |= FLAG_PARTIAL_MODEL;
        }
        out
    }
}

/// Versioned pipeline-pressure extension; percentages are independent, not
/// additive shares of execution slots. Missing values are NaN.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct PipelineTelemetry {
    pub magic: u32,
    pub version: u32,
    pub seq: u32,
    pub flags: u32,
    pub pid: u32,
    pub interval_ms: u32,
    pub heartbeat_ms: u64,
    pub frontend_pct: f64,
    /// Lower bound on observed backend resource stalls; not complete BE.
    pub backend_lower_pct: f64,
    /// Upper bound on the observed AE/AF union only; not complete BE.
    pub backend_upper_pct: f64,
    pub speculation_pct: f64,
}

impl PipelineTelemetry {
    fn unavailable(pid: u32, interval_ms: u32, heartbeat_ms: u64, active: bool) -> Self {
        Self {
            magic: SHM_MAGIC,
            version: PIPELINE_SHM_VERSION,
            seq: 0,
            flags: if active { FLAG_ACTIVE } else { 0 },
            pid,
            interval_ms,
            heartbeat_ms,
            frontend_pct: f64::NAN,
            backend_lower_pct: f64::NAN,
            backend_upper_pct: f64::NAN,
            speculation_pct: f64::NAN,
        }
    }

    pub fn from_values(values: &[(&str, Option<f64>)], legacy: &SharedTelemetry) -> Self {
        let mut out = Self::unavailable(
            legacy.pid,
            legacy.interval_ms,
            legacy.heartbeat_ms,
            legacy.flags & FLAG_ACTIVE != 0,
        );
        out.flags |= legacy.flags & FLAG_PMU_HELD;
        // A held sample is not a fresh observation. The legacy graph retains
        // its existing behavior, while the pipeline graph marks it stale.
        if out.flags & FLAG_PMU_HELD != 0 {
            return out;
        }
        for &(name, raw) in values {
            let value = raw
                .filter(|v| (0.0..=100.0).contains(v))
                .unwrap_or(f64::NAN);
            match name {
                "PMU_pipeline_frontend_stall_pct" => out.frontend_pct = value,
                "PMU_pipeline_backend_stall_lower_bound_pct" => out.backend_lower_pct = value,
                "PMU_pipeline_backend_stall_upper_bound_pct" => out.backend_upper_pct = value,
                "PMU_pipeline_speculation_ops_pct" => out.speculation_pct = value,
                _ => {}
            }
        }
        if !out.backend_lower_pct.is_finite() || out.backend_upper_pct < out.backend_lower_pct {
            out.backend_upper_pct = f64::NAN;
        }
        out
    }
}

/// v4 extension. Pressure is independent of the slot budget. NaN encodes
/// unavailable readings, including stale observations and unavailable queues.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SlotTelemetry {
    pub pressure: PipelineTelemetry,
    pub retiring_slots_pct: f64,
    pub flush_slots_pct: f64,
    pub undispatched_slots_pct: f64,
    // ROB, ALU, FP, LQ, SQ, PRF, integer miscellaneous.
    pub queue_pct: [f64; 7],
}

impl SlotTelemetry {
    fn from_values(values: &[(&str, Option<f64>)], mut pressure: PipelineTelemetry) -> Self {
        pressure.version = SLOTS_SHM_VERSION;
        let mut out = Self {
            pressure,
            retiring_slots_pct: f64::NAN,
            flush_slots_pct: f64::NAN,
            undispatched_slots_pct: f64::NAN,
            queue_pct: [f64::NAN; 7],
        };
        if pressure.flags & FLAG_PMU_HELD != 0 {
            return out;
        }
        for &(name, raw) in values {
            let value = raw
                .filter(|v| (0.0..=100.0).contains(v))
                .unwrap_or(f64::NAN);
            match name {
                "PMU_retiring_exact_pct" => out.retiring_slots_pct = value,
                "PMU_pipeline_flush_slots_pct" => out.flush_slots_pct = value,
                "PMU_pipeline_undispatched_slots_pct" => out.undispatched_slots_pct = value,
                "PMU_queue_rob_pressure_pct" => out.queue_pct[0] = value,
                "PMU_queue_int_sched_pressure_pct" => out.queue_pct[1] = value,
                "PMU_queue_fp_sched_pressure_pct" => out.queue_pct[2] = value,
                "PMU_queue_load_pressure_pct" => out.queue_pct[3] = value,
                "PMU_queue_store_pressure_pct" => out.queue_pct[4] = value,
                "PMU_queue_prf_pressure_pct" => out.queue_pct[5] = value,
                "PMU_queue_int_misc_pressure_pct" => out.queue_pct[6] = value,
                _ => {}
            }
        }
        out
    }
}

// SAFETY: Signatures match Windows SDK kernel32 APIs.
#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateMutexW(attributes: *const c_void, initial_owner: i32, name: *const u16) -> Handle;
    fn CreateFileMappingW(
        file: Handle,
        attributes: *const SecurityAttributes,
        protect: u32,
        max_size_high: u32,
        max_size_low: u32,
        name: *const u16,
    ) -> Handle;
    fn MapViewOfFile(
        mapping: Handle,
        desired_access: u32,
        file_offset_high: u32,
        file_offset_low: u32,
        bytes_to_map: usize,
    ) -> *mut c_void;
    fn UnmapViewOfFile(base_address: *const c_void) -> i32;
    fn GetLastError() -> u32;
    fn GetTickCount64() -> u64;
    fn LocalFree(mem: *mut c_void) -> *mut c_void;
}

// SAFETY: Signature matches Windows SDK advapi32 ConvertStringSecurityDescriptorToSecurityDescriptorW.
#[link(name = "advapi32")]
unsafe extern "system" {
    fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
        string_security_descriptor: *const u16,
        string_sd_revision: u32,
        security_descriptor: *mut *mut c_void,
        security_descriptor_size: *mut u32,
    ) -> i32;
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

struct OwnedSecurityDescriptor(*mut c_void);

impl OwnedSecurityDescriptor {
    fn read_authenticated() -> Result<Self> {
        let sddl = wide(SDDL_READ_AUTHENTICATED);
        let mut sd = ptr::null_mut();
        // SAFETY: Valid NUL-terminated UTF-16 SDDL and writable output pointer.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                ptr::null_mut(),
            )
        };
        if ok == 0 || sd.is_null() {
            return Err(std::io::Error::last_os_error())
                .context("build TrafficMonitor shared-memory security descriptor");
        }
        Ok(Self(sd))
    }
}

impl Drop for OwnedSecurityDescriptor {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW and owned here.
            let _ = unsafe { LocalFree(self.0) };
        }
    }
}

fn exclusive_guard(mutex_name: &str) -> Result<SafeHandle> {
    let name = wide(mutex_name);
    // SAFETY: Default security attributes and valid NUL-terminated UTF-16 mutex name.
    let raw = unsafe { CreateMutexW(ptr::null(), 0, name.as_ptr()) };
    // SAFETY: GetLastError reads the calling thread's last error.
    let error = unsafe { GetLastError() };
    // SAFETY: Non-null CreateMutexW result is owned and closeable.
    let guard = unsafe { SafeHandle::from_raw_owned(raw) }
        .ok_or_else(|| std::io::Error::from_raw_os_error(error as i32))?;
    if error == ERROR_ALREADY_EXISTS {
        bail!("another zen2top TrafficMonitor publisher is already running");
    }
    Ok(guard)
}

struct MappedTelemetry<T> {
    _mapping: SafeHandle,
    view: NonNull<T>,
}

impl<T> MappedTelemetry<T> {
    fn create(mapping_name: &str) -> Result<Self> {
        let sd = OwnedSecurityDescriptor::read_authenticated()?;
        let sa = SecurityAttributes {
            length: std::mem::size_of::<SecurityAttributes>() as u32,
            security_descriptor: sd.0,
            inherit_handle: 0,
        };
        let wide_name = wide(mapping_name);
        let size = std::mem::size_of::<T>() as u32;
        // SAFETY: Valid security attributes, pagefile-backed mapping, and NUL-terminated name.
        let raw_mapping = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                &sa,
                PAGE_READWRITE,
                0,
                size,
                wide_name.as_ptr(),
            )
        };
        // SAFETY: Non-null handle returned by CreateFileMappingW is uniquely owned here.
        let mapping = unsafe { SafeHandle::from_raw_owned(raw_mapping) }
            .ok_or_else(std::io::Error::last_os_error)
            .context("create TrafficMonitor shared-memory mapping")?;
        // SAFETY: Mapping handle is live and the requested view size is checked by Windows.
        let raw_view = unsafe {
            MapViewOfFile(
                mapping.as_raw_handle(),
                FILE_MAP_WRITE,
                0,
                0,
                std::mem::size_of::<T>(),
            )
        };
        let view = NonNull::new(raw_view.cast::<T>())
            .ok_or_else(std::io::Error::last_os_error)
            .context("map TrafficMonitor shared-memory view")?;
        Ok(Self {
            _mapping: mapping,
            view,
        })
    }
}

impl<T> Drop for MappedTelemetry<T> {
    fn drop(&mut self) {
        // SAFETY: View was created by MapViewOfFile and is unmapped exactly once on drop.
        let _ = unsafe { UnmapViewOfFile(self.view.as_ptr().cast()) };
    }
}

/// Exclusive shared-memory publisher consumed by the TrafficMonitor plugin DLL.
pub struct Publisher {
    // Drop the guard last, after both views have been unmapped.
    legacy: MappedTelemetry<SharedTelemetry>,
    pipeline: MappedTelemetry<PipelineTelemetry>,
    slots: MappedTelemetry<SlotTelemetry>,
    _guard: SafeHandle,
    seq: u32,
    pid: u32,
    interval_ms: u32,
}

impl Publisher {
    pub fn new(interval_ms: u32) -> Result<Self> {
        Self::with_names(MAPPING_NAME, MUTEX_NAME, interval_ms)
    }

    fn with_names(mapping_name: &str, mutex_name: &str, interval_ms: u32) -> Result<Self> {
        let guard = exclusive_guard(mutex_name)?;
        let legacy = MappedTelemetry::create(mapping_name)?;
        let pipeline =
            MappedTelemetry::create(&format!("{mapping_name}{PIPELINE_MAPPING_SUFFIX}"))?;
        let slots = MappedTelemetry::create(&format!("{mapping_name}{SLOTS_MAPPING_SUFFIX}"))?;
        let mut publisher = Self {
            legacy,
            pipeline,
            slots,
            _guard: guard,
            seq: 0,
            pid: std::process::id(),
            interval_ms,
        };
        let initial =
            SharedTelemetry::unavailable(publisher.pid, publisher.interval_ms, tick_ms(), true);
        publisher.write_payload(initial, &[]);
        Ok(publisher)
    }

    pub fn publish(&mut self, values: &[(&str, Option<f64>)], interval_ms: u32) -> Result<()> {
        self.interval_ms = interval_ms;
        let payload = SharedTelemetry::from_values(values, self.pid, interval_ms, tick_ms());
        self.write_payload(payload, values);
        Ok(())
    }

    fn write_payload(&mut self, mut payload: SharedTelemetry, values: &[(&str, Option<f64>)]) {
        let mut pipeline = PipelineTelemetry::from_values(values, &payload);
        let mut slots = SlotTelemetry::from_values(values, pipeline);
        let odd_seq = self.seq.wrapping_add(1) | 1;
        let even_seq = odd_seq.wrapping_add(1);
        let ptr = self.legacy.view.as_ptr();
        let pipeline_ptr = self.pipeline.view.as_ptr();
        let slots_ptr = self.slots.view.as_ptr();
        // SAFETY: Mapped view is owned for writing by this exclusive publisher; write seq odd first.
        unsafe {
            ptr::write_volatile(ptr::addr_of_mut!((*ptr).seq), odd_seq);
            ptr::write_volatile(ptr::addr_of_mut!((*pipeline_ptr).seq), odd_seq);
            ptr::write_volatile(ptr::addr_of_mut!((*slots_ptr).pressure.seq), odd_seq);
        }
        fence(Ordering::Release);
        payload.seq = odd_seq;
        pipeline.seq = odd_seq;
        slots.pressure.seq = odd_seq;
        // SAFETY: All views cover their respective structs and are page-aligned.
        unsafe {
            ptr::write_volatile(ptr, payload);
            ptr::write_volatile(pipeline_ptr, pipeline);
            ptr::write_volatile(slots_ptr, slots);
        }
        fence(Ordering::Release);
        // SAFETY: Publish completed snapshot by advancing seq to the next even number.
        unsafe {
            ptr::write_volatile(ptr::addr_of_mut!((*ptr).seq), even_seq);
            ptr::write_volatile(ptr::addr_of_mut!((*pipeline_ptr).seq), even_seq);
            ptr::write_volatile(ptr::addr_of_mut!((*slots_ptr).pressure.seq), even_seq);
        }
        self.seq = even_seq;
    }
}

impl Drop for Publisher {
    fn drop(&mut self) {
        let inactive = SharedTelemetry::unavailable(self.pid, self.interval_ms, tick_ms(), false);
        self.write_payload(inactive, &[]);
    }
}

fn tick_ms() -> u64 {
    // SAFETY: GetTickCount64 has no preconditions.
    unsafe { GetTickCount64() }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE_MAP_READ: u32 = 0x0004;

    // SAFETY: Signature matches Windows SDK kernel32 OpenFileMappingW.
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenFileMappingW(desired_access: u32, inherit_handle: i32, name: *const u16) -> Handle;
    }

    fn read_shared<T: Copy>(mapping_name: &str) -> Option<T> {
        let name = wide(mapping_name);
        // SAFETY: Valid NUL-terminated UTF-16 mapping name.
        let raw = unsafe { OpenFileMappingW(FILE_MAP_READ, 0, name.as_ptr()) };
        // SAFETY: Non-null handle is owned and closed on drop.
        let handle = unsafe { SafeHandle::from_raw_owned(raw) }?;
        // SAFETY: Handle is live; Windows checks the requested view size.
        let raw_view = unsafe {
            MapViewOfFile(
                handle.as_raw_handle(),
                FILE_MAP_READ,
                0,
                0,
                std::mem::size_of::<T>(),
            )
        };
        if raw_view.is_null() {
            return None;
        }
        // SAFETY: Test callers read only the matching repr(C) telemetry type.
        let snapshot = unsafe { ptr::read_volatile(raw_view.cast::<T>()) };
        // SAFETY: Unmap the temporary read-only view.
        let _ = unsafe { UnmapViewOfFile(raw_view) };
        Some(snapshot)
    }

    #[test]
    fn shared_telemetry_layout_matches_cpp_abi() {
        assert_eq!(std::mem::size_of::<SharedTelemetry>(), 248);
        assert_eq!(std::mem::offset_of!(SharedTelemetry, seq), 8);
        assert_eq!(std::mem::offset_of!(SharedTelemetry, heartbeat_ms), 24);
        assert_eq!(std::mem::offset_of!(SharedTelemetry, ipc), 32);
        assert_eq!(std::mem::offset_of!(SharedTelemetry, cpi_br), 136);
        assert_eq!(std::mem::offset_of!(SharedTelemetry, observed_fps), 216);
        assert_eq!(
            std::mem::offset_of!(SharedTelemetry, stall_gear_ceiling),
            224
        );
        assert_eq!(std::mem::offset_of!(SharedTelemetry, fetch_ghost_cpi), 232);
        assert_eq!(std::mem::offset_of!(SharedTelemetry, data_ghost_cpi), 240);
        assert_eq!(std::mem::size_of::<PipelineTelemetry>(), 64);
        assert_eq!(std::mem::offset_of!(PipelineTelemetry, seq), 8);
        assert_eq!(std::mem::offset_of!(PipelineTelemetry, heartbeat_ms), 24);
        assert_eq!(std::mem::offset_of!(PipelineTelemetry, frontend_pct), 32);
        assert_eq!(
            std::mem::offset_of!(PipelineTelemetry, backend_lower_pct),
            40
        );
        assert_eq!(
            std::mem::offset_of!(PipelineTelemetry, backend_upper_pct),
            48
        );
        assert_eq!(std::mem::offset_of!(PipelineTelemetry, speculation_pct), 56);
        assert_eq!(std::mem::size_of::<SlotTelemetry>(), 144);
        assert_eq!(std::mem::offset_of!(SlotTelemetry, pressure), 0);
        assert_eq!(std::mem::offset_of!(SlotTelemetry, retiring_slots_pct), 64);
        assert_eq!(std::mem::offset_of!(SlotTelemetry, flush_slots_pct), 72);
        assert_eq!(
            std::mem::offset_of!(SlotTelemetry, undispatched_slots_pct),
            80
        );
        assert_eq!(std::mem::offset_of!(SlotTelemetry, queue_pct), 88);
    }

    #[test]
    fn slot_extension_preserves_exact_retirement_and_missing_or_held_values() {
        let values = [
            ("PMU_retiring_exact_pct", Some(40.0)),
            ("PMU_retiring_estimated_pct", Some(45.0)),
            ("PMU_pipeline_flush_slots_pct", Some(0.0)),
            ("PMU_pipeline_undispatched_slots_pct", Some(60.0)),
            ("PMU_pipeline_speculation_ops_pct", Some(17.0)),
            ("PMU_queue_rob_pressure_pct", Some(30.0)),
            ("PMU_queue_int_misc_pressure_pct", Some(101.0)),
        ];
        let legacy = SharedTelemetry::from_values(&values, 123, 250, 9999);
        let pressure = PipelineTelemetry::from_values(&values, &legacy);
        let slots = SlotTelemetry::from_values(&values, pressure);
        assert_eq!(slots.pressure.version, SLOTS_SHM_VERSION);
        assert_eq!(pressure.version, PIPELINE_SHM_VERSION);
        assert_eq!(slots.pressure.speculation_pct, 17.0);
        assert_eq!(slots.retiring_slots_pct, 40.0);
        assert_eq!(slots.flush_slots_pct, 0.0);
        assert_eq!(slots.undispatched_slots_pct, 60.0);
        assert_eq!(slots.queue_pct[0], 30.0);
        assert!(slots.queue_pct[1..].iter().all(|v| v.is_nan()));
        let estimated = SlotTelemetry::from_values(&values[1..2], pressure);
        assert!(estimated.retiring_slots_pct.is_nan());
        assert!(estimated.flush_slots_pct.is_nan());
        let held = SharedTelemetry::from_values(&[("PMU_held", Some(1.0))], 123, 250, 9999);
        let held_slots =
            SlotTelemetry::from_values(&values, PipelineTelemetry::from_values(&values, &held));
        assert!(held_slots.retiring_slots_pct.is_nan());
        assert!(held_slots.flush_slots_pct.is_nan());
        assert!(held_slots.undispatched_slots_pct.is_nan());
        assert!(held_slots.queue_pct.iter().all(|v| v.is_nan()));
    }

    #[test]
    fn pipeline_metrics_are_independent_and_missing_or_held_are_not_zero() {
        let values = [
            ("PMU_pipeline_frontend_stall_pct", Some(80.0)),
            ("PMU_pipeline_backend_stall_lower_bound_pct", Some(75.0)),
            ("PMU_pipeline_backend_stall_upper_bound_pct", Some(90.0)),
            ("PMU_pipeline_speculation_ops_pct", Some(0.0)),
        ];
        let legacy = SharedTelemetry::from_values(&values, 123, 250, 9999);
        let pipeline = PipelineTelemetry::from_values(&values, &legacy);
        assert_eq!(pipeline.version, PIPELINE_SHM_VERSION);
        assert_eq!(pipeline.frontend_pct, 80.0);
        assert_eq!(pipeline.backend_lower_pct, 75.0);
        assert_eq!(pipeline.backend_upper_pct, 90.0);
        assert_eq!(pipeline.speculation_pct, 0.0);
        assert_eq!(pipeline.pid, legacy.pid);
        assert_eq!(pipeline.heartbeat_ms, legacy.heartbeat_ms);

        let invalid = [
            ("PMU_pipeline_frontend_stall_pct", Some(101.0)),
            ("PMU_pipeline_backend_stall_lower_bound_pct", Some(60.0)),
            ("PMU_pipeline_backend_stall_upper_bound_pct", Some(50.0)),
            ("PMU_pipeline_speculation_ops_pct", Some(f64::NAN)),
        ];
        let pipeline = PipelineTelemetry::from_values(&invalid, &legacy);
        assert!(pipeline.frontend_pct.is_nan());
        assert_eq!(pipeline.backend_lower_pct, 60.0);
        assert!(pipeline.backend_upper_pct.is_nan());
        assert!(pipeline.speculation_pct.is_nan());
        let pipeline = PipelineTelemetry::from_values(&[], &legacy);
        assert!(pipeline.frontend_pct.is_nan());
        assert!(pipeline.backend_lower_pct.is_nan());
        assert!(pipeline.backend_upper_pct.is_nan());
        assert!(pipeline.speculation_pct.is_nan());
        let held = SharedTelemetry::from_values(&[("PMU_held", Some(1.0))], 123, 250, 9999);
        let pipeline = PipelineTelemetry::from_values(&values, &held);
        assert_ne!(pipeline.flags & FLAG_PMU_HELD, 0);
        assert!(pipeline.frontend_pct.is_nan());
        assert!(pipeline.backend_lower_pct.is_nan());
        assert!(pipeline.backend_upper_pct.is_nan());
        assert!(pipeline.speculation_pct.is_nan());
    }

    #[test]
    fn from_values_maps_metrics_flags_and_rejects_invalid() {
        let t = SharedTelemetry::from_values(
            &[
                ("PMU_IPC", Some(2.45)),
                ("PMU_CPI", Some(0.41)),
                ("PMU_L3_hit_pct", Some(94.2)),
                ("PMU_retiring_estimated_pct", Some(38.0)),
                ("PMU_retiring_exact_pct", Some(42.5)),
                ("PMU_branch_miss_modeled_CPI", Some(0.10)),
                ("PMU_DRAM_demand_modeled_CPI", Some(0.25)),
                ("PMU_effective_GHz", Some(f64::NAN)),
                ("PMU_L3_latency_ns", Some(-5.0)),
                ("PMU_held", Some(1.0)),
            ],
            1234,
            250,
            9999,
        );
        assert_eq!(t.magic, SHM_MAGIC);
        assert_eq!(t.version, SHM_VERSION);
        assert_eq!(t.pid, 1234);
        assert_eq!(t.interval_ms, 250);
        assert_eq!(t.heartbeat_ms, 9999);
        assert_eq!(t.flags, FLAG_ACTIVE | FLAG_PMU_HELD | FLAG_PARTIAL_MODEL);
        assert_eq!(t.ipc, 2.45);
        assert_eq!(t.cpi, 0.41);
        assert_eq!(t.l3_hit_pct, 94.2);
        assert_eq!(t.retiring_pct, 42.5);
        assert_eq!(t.cpi_br, 0.10);
        assert_eq!(t.cpi_dram, 0.25);
        assert!(t.eff_ghz.is_nan());
        assert!(t.l3_lat_ns.is_nan());
    }

    #[test]
    fn publisher_roundtrip_enforces_exclusivity_and_clears_on_drop() {
        let pid = std::process::id();
        let mapping = format!("Local\\zen2top-tm-test-map-{pid}");
        let mutex = format!("Local\\zen2top-tm-test-mtx-{pid}");

        let mut pub1 = Publisher::with_names(&mapping, &mutex, 250).unwrap();
        assert!(Publisher::with_names(&mapping, &mutex, 250).is_err());

        let initial = read_shared::<SharedTelemetry>(&mapping).expect("mapping should be readable");
        assert_eq!(initial.magic, SHM_MAGIC);
        assert_eq!(initial.version, SHM_VERSION);
        assert_eq!(initial.seq % 2, 0);
        assert_ne!(initial.flags & FLAG_ACTIVE, 0);
        assert!(initial.ipc.is_nan());
        let pipeline_mapping = format!("{mapping}{PIPELINE_MAPPING_SUFFIX}");
        let initial_pipeline = read_shared::<PipelineTelemetry>(&pipeline_mapping).unwrap();
        let slots_mapping = format!("{mapping}{SLOTS_MAPPING_SUFFIX}");
        let initial_slots = read_shared::<SlotTelemetry>(&slots_mapping).unwrap();
        assert_eq!(initial_slots.pressure.version, SLOTS_SHM_VERSION);
        assert_eq!(initial_slots.pressure.seq, initial.seq);
        assert!(initial_slots.retiring_slots_pct.is_nan());
        assert_eq!(initial_pipeline.version, PIPELINE_SHM_VERSION);
        assert_eq!(initial_pipeline.seq, initial.seq);
        assert!(initial_pipeline.frontend_pct.is_nan());

        pub1.publish(
            &[
                ("PMU_IPC", Some(1.85)),
                ("PMU_L3_hit_pct", Some(91.5)),
                ("PMU_DRAM_demand_modeled_CPI", Some(0.32)),
                ("PMU_pipeline_frontend_stall_pct", Some(80.0)),
                ("PMU_pipeline_backend_stall_lower_bound_pct", Some(75.0)),
                ("PMU_pipeline_backend_stall_upper_bound_pct", Some(95.0)),
                ("PMU_retiring_exact_pct", Some(32.0)),
                ("PMU_pipeline_flush_slots_pct", Some(8.0)),
                ("PMU_pipeline_undispatched_slots_pct", Some(60.0)),
            ],
            300,
        )
        .unwrap();

        let live =
            read_shared::<SharedTelemetry>(&mapping).expect("updated mapping should be readable");
        assert_eq!(live.seq % 2, 0);
        assert!(live.seq > initial.seq);
        assert_eq!(live.interval_ms, 300);
        assert_eq!(live.ipc, 1.85);
        assert_eq!(live.l3_hit_pct, 91.5);
        assert_eq!(live.cpi_dram, 0.32);
        let pipeline_live = read_shared::<PipelineTelemetry>(&pipeline_mapping).unwrap();
        assert_eq!(pipeline_live.seq, live.seq);
        assert_eq!(pipeline_live.heartbeat_ms, live.heartbeat_ms);
        assert_eq!(pipeline_live.frontend_pct, 80.0);
        assert_eq!(pipeline_live.backend_lower_pct, 75.0);
        assert_eq!(pipeline_live.backend_upper_pct, 95.0);
        assert!(pipeline_live.speculation_pct.is_nan());
        let slots_live = read_shared::<SlotTelemetry>(&slots_mapping).unwrap();
        assert_eq!(slots_live.pressure.seq, live.seq);
        assert_eq!(slots_live.pressure.heartbeat_ms, live.heartbeat_ms);
        assert_eq!(slots_live.retiring_slots_pct, 32.0);
        assert_eq!(slots_live.flush_slots_pct, 8.0);
        assert_eq!(slots_live.undispatched_slots_pct, 60.0);

        // Hold an extra reader handle open across drop so we can observe the inactive marker.
        let wide_name = wide(&mapping);
        // SAFETY: Valid NUL-terminated UTF-16 mapping name.
        let keep_raw = unsafe { OpenFileMappingW(FILE_MAP_READ, 0, wide_name.as_ptr()) };
        // SAFETY: Handle is owned and closed on drop.
        let _keep = unsafe { SafeHandle::from_raw_owned(keep_raw) }.unwrap();
        let pipeline_wide = wide(&pipeline_mapping);
        let pipeline_keep_raw =
            // SAFETY: Valid NUL-terminated UTF-16 mapping name.
            unsafe { OpenFileMappingW(FILE_MAP_READ, 0, pipeline_wide.as_ptr()) };
        // SAFETY: Handle is owned and closed on drop.
        let _pipeline_keep = unsafe { SafeHandle::from_raw_owned(pipeline_keep_raw) }.unwrap();
        let slots_wide = wide(&slots_mapping);
        // SAFETY: Valid NUL-terminated mapping name.
        let slots_keep_raw = unsafe { OpenFileMappingW(FILE_MAP_READ, 0, slots_wide.as_ptr()) };
        // SAFETY: Handle is owned and closed on drop.
        let _slots_keep = unsafe { SafeHandle::from_raw_owned(slots_keep_raw) }.unwrap();

        drop(pub1);

        let closed = read_shared::<SharedTelemetry>(&mapping)
            .expect("mapping held open should show inactive state");
        assert_eq!(closed.seq % 2, 0);
        assert_eq!(closed.flags & FLAG_ACTIVE, 0);
        assert!(closed.ipc.is_nan());
        let closed_pipeline = read_shared::<PipelineTelemetry>(&pipeline_mapping).unwrap();
        assert_eq!(closed_pipeline.seq, closed.seq);
        assert_eq!(closed_pipeline.flags & FLAG_ACTIVE, 0);
        assert!(closed_pipeline.frontend_pct.is_nan());
        let closed_slots = read_shared::<SlotTelemetry>(&slots_mapping).unwrap();
        assert_eq!(closed_slots.pressure.seq, closed.seq);
        assert_eq!(closed_slots.pressure.flags & FLAG_ACTIVE, 0);
        assert!(closed_slots.retiring_slots_pct.is_nan());
    }
}
