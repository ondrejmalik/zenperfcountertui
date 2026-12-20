//! Safe RAII Win32 helpers for synthetic hardware/OS benchmarks.
//!
//! All raw FFI blocks carry explicit `// SAFETY:` documentation and clean up
//! handles, executable buffers, temporary files, and helper processes on `Drop`.

use std::{
    ffi::c_void,
    fs, io,
    mem::size_of,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    ptr,
    sync::atomic::{AtomicU64, Ordering},
};

#[cfg(windows)]
const RELATION_PROCESSOR_CORE: u32 = 0;
#[cfg(windows)]
const RELATION_CACHE: u32 = 2;
#[cfg(windows)]
const ERROR_INSUFFICIENT_BUFFER: i32 = 122;
#[cfg(windows)]
const MEM_COMMIT: u32 = 0x1000;
#[cfg(windows)]
const MEM_RESERVE: u32 = 0x2000;
#[cfg(windows)]
const MEM_RELEASE: u32 = 0x8000;
#[cfg(windows)]
const PAGE_EXECUTE_READWRITE: u32 = 0x40;
#[cfg(windows)]
const IDLE_PRIORITY_CLASS: u32 = 0x0000_0040;
#[cfg(windows)]
const PROCESS_POWER_THROTTLING: u32 = 4;
#[cfg(windows)]
const PROCESS_POWER_THROTTLING_CURRENT_VERSION: u32 = 1;
#[cfg(windows)]
const PROCESS_POWER_THROTTLING_EXECUTION_SPEED: u32 = 0x1;
#[cfg(windows)]
const GENERIC_READ: u32 = 0x8000_0000;
#[cfg(windows)]
const GENERIC_WRITE: u32 = 0x4000_0000;
#[cfg(windows)]
const CREATE_ALWAYS: u32 = 2;
#[cfg(windows)]
const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;
#[cfg(windows)]
const FILE_FLAG_WRITE_THROUGH: u32 = 0x8000_0000;
#[cfg(windows)]
const FILE_BEGIN: u32 = 0;
#[cfg(windows)]
const INFINITE: u32 = 0xFFFF_FFFF;
#[cfg(windows)]
const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: u32 = 9;
#[cfg(windows)]
const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;

#[cfg(windows)]
#[repr(C)]
#[derive(Default)]
struct JobObjectBasicLimitInformation {
    per_process_user_time_limit: i64,
    per_job_user_time_limit: i64,
    limit_flags: u32,
    minimum_working_set_size: usize,
    maximum_working_set_size: usize,
    active_process_limit: u32,
    affinity: usize,
    priority_class: u32,
    scheduling_class: u32,
}

#[cfg(windows)]
#[repr(C)]
#[derive(Default)]
struct IoCounters {
    read_operation_count: u64,
    write_operation_count: u64,
    other_operation_count: u64,
    read_transfer_count: u64,
    write_transfer_count: u64,
    other_transfer_count: u64,
}

#[cfg(windows)]
#[repr(C)]
#[derive(Default)]
struct JobObjectExtendedLimitInformation {
    basic_limit_information: JobObjectBasicLimitInformation,
    io_info: IoCounters,
    process_memory_limit: usize,
    job_memory_limit: usize,
    peak_process_memory_used: usize,
    peak_job_memory_used: usize,
}

#[cfg(windows)]
#[repr(C)]
struct ProcessPowerThrottlingState {
    version: u32,
    control_mask: u32,
    state_mask: u32,
}

#[cfg(windows)]
// SAFETY: Declarations match the documented Windows x64 kernel32 ABI.
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> *mut c_void;
    fn GetCurrentThread() -> *mut c_void;
    fn SetThreadAffinityMask(thread: *mut c_void, mask: usize) -> usize;
    fn GetLogicalProcessorInformationEx(
        relationship: u32,
        buffer: *mut c_void,
        length: *mut u32,
    ) -> i32;
    fn VirtualAlloc(addr: *mut c_void, size: usize, alloc_type: u32, protect: u32) -> *mut c_void;
    fn VirtualFree(addr: *mut c_void, size: usize, free_type: u32) -> i32;
    fn FlushInstructionCache(process: *mut c_void, base: *const c_void, size: usize) -> i32;
    fn SetPriorityClass(process: *mut c_void, priority_class: u32) -> i32;
    fn SetProcessInformation(
        process: *mut c_void,
        info_class: u32,
        info: *const c_void,
        info_size: u32,
    ) -> i32;
    fn CreateEventW(
        attrs: *mut c_void,
        manual_reset: i32,
        initial_state: i32,
        name: *const u16,
    ) -> *mut c_void;
    fn SetEvent(handle: *mut c_void) -> i32;
    fn WaitForSingleObject(handle: *mut c_void, timeout_ms: u32) -> u32;
    fn CloseHandle(handle: *mut c_void) -> i32;
    fn CreateFileW(
        name: *const u16,
        access: u32,
        share_mode: u32,
        security: *mut c_void,
        disposition: u32,
        flags: u32,
        template: *mut c_void,
    ) -> *mut c_void;
    fn WriteFile(
        handle: *mut c_void,
        buf: *const c_void,
        len: u32,
        written: *mut u32,
        overlapped: *mut c_void,
    ) -> i32;
    fn ReadFile(
        handle: *mut c_void,
        buf: *mut c_void,
        len: u32,
        read: *mut u32,
        overlapped: *mut c_void,
    ) -> i32;
    fn SetFilePointerEx(handle: *mut c_void, distance: i64, new_pos: *mut i64, method: u32) -> i32;
    fn CreateJobObjectW(attrs: *mut c_void, name: *const u16) -> *mut c_void;
    fn SetInformationJobObject(
        job: *mut c_void,
        info_class: u32,
        info: *const c_void,
        info_len: u32,
    ) -> i32;
    fn AssignProcessToJobObject(job: *mut c_void, process: *mut c_void) -> i32;
}

/// Discovered host physical cores (with SMT sibling lists) and CCX L3 domains.
#[derive(Debug, Clone, Default)]
pub struct HostTopology {
    /// Each physical core's logical CPU IDs (e.g. `[0, 1]` for SMT pair 0).
    pub physical_cores: Vec<Vec<usize>>,
    /// Each L3 CCX domain's logical CPU IDs (e.g. CCX0 `[0..6]`, CCX1 `[6..12]`).
    pub ccx_domains: Vec<Vec<usize>>,
    pub logical_cpus: Vec<usize>,
}

impl HostTopology {
    /// Returns the first physical core with at least 2 SMT siblings `(sib_a, sib_b)`.
    pub fn first_smt_pair(&self) -> Option<(usize, usize)> {
        self.physical_cores
            .iter()
            .find(|core| core.len() >= 2)
            .map(|core| (core[0], core[1]))
    }

    /// Returns one logical CPU per physical core (up to `limit`).
    pub fn physical_primary_cpus(&self, limit: usize) -> Vec<usize> {
        self.physical_cores
            .iter()
            .filter_map(|core| core.first().copied())
            .take(limit)
            .collect()
    }

    /// Returns one primary physical CPU in CCX0 and one in CCX1 if >= 2 CCXs exist.
    pub fn cross_ccx_pair(&self) -> Option<(usize, usize)> {
        if self.ccx_domains.len() < 2 {
            return None;
        }
        let a = *self.ccx_domains[0].first()?;
        let b = *self.ccx_domains[1].first()?;
        Some((a, b))
    }

    /// Returns two distinct physical-core primary CPUs within CCX0.
    pub fn same_ccx_pair(&self) -> Option<(usize, usize)> {
        let ccx0 = self.ccx_domains.first()?;
        let mut primaries = Vec::new();
        for core in &self.physical_cores {
            if let Some(&cpu) = core.first() {
                if ccx0.contains(&cpu) {
                    primaries.push(cpu);
                    if primaries.len() == 2 {
                        return Some((primaries[0], primaries[1]));
                    }
                }
            }
        }
        None
    }
}

#[cfg(windows)]
fn mask_to_cpus(mask: usize) -> Vec<usize> {
    (0..usize::BITS as usize)
        .filter(|bit| (mask & (1usize << bit)) != 0)
        .collect()
}

#[cfg(windows)]
fn field<const N: usize>(bytes: &[u8], offset: usize) -> Option<[u8; N]> {
    bytes.get(offset..offset + N)?.try_into().ok()
}

#[cfg(windows)]
fn query_relation_masks(relationship: u32) -> io::Result<Vec<usize>> {
    let mut len = 0u32;
    // SAFETY: Null buffer with len=0 queries the required byte length.
    let ok = unsafe { GetLogicalProcessorInformationEx(relationship, ptr::null_mut(), &mut len) };
    if ok == 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER) {
            return Err(err);
        }
    }
    let mut buf = vec![0u8; len as usize];
    // SAFETY: `buf` is allocated with `len` writable bytes for the OS to populate.
    let ok = unsafe {
        GetLogicalProcessorInformationEx(relationship, buf.as_mut_ptr().cast(), &mut len)
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut bytes = &buf[..len as usize];
    let mut masks = Vec::new();
    let stride = size_of::<usize>() + 8;
    while !bytes.is_empty() {
        let kind = u32::from_ne_bytes(
            field(bytes, 0).ok_or_else(|| io::Error::other("truncated topology kind"))?,
        );
        let size = u32::from_ne_bytes(
            field(bytes, 4).ok_or_else(|| io::Error::other("truncated topology size"))?,
        ) as usize;
        if size < 8 || size > bytes.len() {
            break;
        }
        let rec = &bytes[..size];
        if kind == relationship {
            let layout = match kind {
                RELATION_PROCESSOR_CORE => Some((30usize, 32usize, false)),
                RELATION_CACHE
                    if field::<1>(rec, 8).is_some_and(|v| v[0] == 3)
                        && field::<4>(rec, 16).is_some_and(|v| u32::from_ne_bytes(v) == 0) =>
                {
                    Some((38usize, 40usize, true))
                }
                _ => None,
            };
            if let Some((count_off, mask_off, legacy)) = layout {
                let raw_count = field::<2>(rec, count_off)
                    .map(u16::from_ne_bytes)
                    .unwrap_or(0) as usize;
                let count = if legacy && raw_count == 0 {
                    1
                } else {
                    raw_count
                };
                if count > 0 && mask_off + count * stride <= size {
                    if let Some(raw_mask) = field::<{ size_of::<usize>() }>(rec, mask_off) {
                        let mask = usize::from_ne_bytes(raw_mask);
                        if mask != 0 {
                            masks.push(mask);
                        }
                    }
                }
            }
        }
        bytes = &bytes[size..];
    }
    Ok(masks)
}

/// Discovers host physical cores, SMT siblings, and CCX L3 domains via Win32 topology APIs.
pub fn discover_topology() -> HostTopology {
    #[cfg(windows)]
    {
        let mut topo = HostTopology::default();
        if let Ok(core_masks) = query_relation_masks(RELATION_PROCESSOR_CORE) {
            for mask in core_masks {
                let cpus = mask_to_cpus(mask);
                topo.logical_cpus.extend_from_slice(&cpus);
                if !cpus.is_empty() {
                    topo.physical_cores.push(cpus);
                }
            }
            topo.logical_cpus.sort_unstable();
            topo.logical_cpus.dedup();
        }
        if let Ok(cache_masks) = query_relation_masks(RELATION_CACHE) {
            for mask in cache_masks {
                let cpus = mask_to_cpus(mask);
                if !cpus.is_empty() {
                    topo.ccx_domains.push(cpus);
                }
            }
        }
        if topo.physical_cores.is_empty() {
            let n = std::thread::available_parallelism()
                .map(|v| v.get())
                .unwrap_or(1);
            topo.logical_cpus = (0..n).collect();
            topo.physical_cores = (0..n).map(|c| vec![c]).collect();
        }
        topo
    }
    #[cfg(not(windows))]
    {
        let n = std::thread::available_parallelism()
            .map(|v| v.get())
            .unwrap_or(1);
        HostTopology {
            physical_cores: (0..n).map(|c| vec![c]).collect(),
            ccx_domains: vec![(0..n).collect()],
            logical_cpus: (0..n).collect(),
        }
    }
}

/// Pins the current thread to logical CPU `cpu_id`.
pub fn pin_current_thread(cpu_id: usize) -> io::Result<()> {
    #[cfg(windows)]
    {
        if cpu_id >= usize::BITS as usize {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("cpu_id {cpu_id} exceeds single-group affinity mask width"),
            ));
        }
        let mask = 1usize << cpu_id;
        // SAFETY: `GetCurrentThread` returns a valid pseudo-handle; `mask` is nonzero.
        let prev = unsafe { SetThreadAffinityMask(GetCurrentThread(), mask) };
        if prev == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = cpu_id;
        Ok(())
    }
}

/// Enables `IDLE_PRIORITY_CLASS` and Windows 11 EcoQoS (`PROCESS_POWER_THROTTLING_EXECUTION_SPEED`).
/// Degrades gracefully if EcoQoS is unsupported on older OS builds while reporting status.
pub fn enable_ecoqos_and_idle_priority() -> (bool, bool) {
    #[cfg(windows)]
    {
        // SAFETY: `GetCurrentProcess` returns a valid pseudo-handle for this process.
        let proc = unsafe { GetCurrentProcess() };
        // SAFETY: `IDLE_PRIORITY_CLASS` is a valid documented Win32 priority class.
        let idle_ok = unsafe { SetPriorityClass(proc, IDLE_PRIORITY_CLASS) } != 0;
        let state = ProcessPowerThrottlingState {
            version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            control_mask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            state_mask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        };
        // SAFETY: `state` matches `PROCESS_POWER_THROTTLING_STATE` ABI and size.
        let eco_ok = unsafe {
            SetProcessInformation(
                proc,
                PROCESS_POWER_THROTTLING,
                (&state as *const ProcessPowerThrottlingState).cast(),
                size_of::<ProcessPowerThrottlingState>() as u32,
            )
        } != 0;
        (idle_ok, eco_ok)
    }
    #[cfg(not(windows))]
    {
        (false, false)
    }
}

/// RAII executable RWX buffer allocated via `VirtualAlloc` and released via `VirtualFree`.
pub struct ExecBuffer {
    ptr: *mut u8,
    len: usize,
}

impl ExecBuffer {
    /// Allocates `size` bytes of `PAGE_EXECUTE_READWRITE` private virtual memory.
    pub fn allocate(size: usize) -> io::Result<Self> {
        if size == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "executable buffer size must be nonzero",
            ));
        }
        #[cfg(windows)]
        {
            // SAFETY: Requesting anonymous committed RWX memory from the OS; checked for null.
            let raw = unsafe {
                VirtualAlloc(
                    ptr::null_mut(),
                    size,
                    MEM_COMMIT | MEM_RESERVE,
                    PAGE_EXECUTE_READWRITE,
                )
            };
            if raw.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(Self {
                ptr: raw.cast(),
                len: size,
            })
        }
        #[cfg(not(windows))]
        {
            let _ = size;
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "VirtualAlloc RWX buffer requires Windows",
            ))
        }
    }

    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: `self.ptr` is valid for `self.len` uniquely owned writable bytes until Drop.
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) }
    }

    pub fn flush_icache(&self) {
        #[cfg(windows)]
        {
            // SAFETY: `self.ptr..self.ptr+self.len` is a valid committed allocation in this process.
            unsafe {
                FlushInstructionCache(GetCurrentProcess(), self.ptr.cast(), self.len);
            }
        }
    }

    /// Invokes the start of the buffer as an `extern "C" fn() -> u64`.
    ///
    /// # Safety
    /// Caller must have written valid x86-64 machine code adhering to the System V/Win64
    /// `extern "C" fn() -> u64` ABI and flushed the instruction cache.
    pub unsafe fn call_u64(&self) -> u64 {
        // SAFETY: Caller guarantees valid machine code at `self.ptr` returning `u64` in `rax`.
        let f: extern "C" fn() -> u64 = unsafe { std::mem::transmute(self.ptr) };
        f()
    }
}

impl Drop for ExecBuffer {
    fn drop(&mut self) {
        #[cfg(windows)]
        if !self.ptr.is_null() {
            // SAFETY: `self.ptr` was allocated by `VirtualAlloc` with `MEM_RESERVE` and freed once.
            unsafe {
                VirtualFree(self.ptr.cast(), 0, MEM_RELEASE);
            }
            self.ptr = ptr::null_mut();
        }
    }
}

/// RAII Win32 auto-reset Event handle (`CloseHandle` on Drop).
pub struct WinEvent {
    handle: *mut c_void,
}

// SAFETY: Win32 Event handles are kernel objects safe to signal/wait across threads.
unsafe impl Send for WinEvent {}
// SAFETY: Win32 `SetEvent` and `WaitForSingleObject` are thread-safe kernel operations.
unsafe impl Sync for WinEvent {}

impl WinEvent {
    pub fn new_auto_reset(initial_signaled: bool) -> io::Result<Self> {
        #[cfg(windows)]
        {
            // SAFETY: Null security attrs and name create an unnamed local auto-reset event.
            let handle = unsafe {
                CreateEventW(ptr::null_mut(), 0, i32::from(initial_signaled), ptr::null())
            };
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(Self { handle })
        }
        #[cfg(not(windows))]
        {
            let _ = initial_signaled;
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "WinEvent requires Windows",
            ))
        }
    }

    pub fn set(&self) {
        #[cfg(windows)]
        {
            // SAFETY: `self.handle` is a valid open event handle until Drop.
            unsafe {
                SetEvent(self.handle);
            }
        }
    }

    pub fn wait(&self) {
        #[cfg(windows)]
        {
            // SAFETY: `self.handle` is a valid open event handle until Drop.
            unsafe {
                WaitForSingleObject(self.handle, INFINITE);
            }
        }
    }
}

impl Drop for WinEvent {
    fn drop(&mut self) {
        #[cfg(windows)]
        if !self.handle.is_null() {
            // SAFETY: `self.handle` is owned by `self` and closed exactly once.
            unsafe {
                CloseHandle(self.handle);
            }
            self.handle = ptr::null_mut();
        }
    }
}

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// RAII unbuffered temporary file in `%TEMP%` (`FILE_FLAG_NO_BUFFERING`) deleted on Drop.
pub struct UnbufferedTempFile {
    path: PathBuf,
    handle: *mut c_void,
}

impl UnbufferedTempFile {
    pub fn create(prefix: &str) -> io::Result<Self> {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("{prefix}_{pid}_{seq}.tmp"));
        Self::create_at(path)
    }

    pub fn create_at(path: PathBuf) -> io::Result<Self> {
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            let wide: Vec<u16> = path
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            // SAFETY: `wide` is NUL-terminated UTF-16 path; invalid handle value checked below.
            let handle = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    0,
                    ptr::null_mut(),
                    CREATE_ALWAYS,
                    FILE_FLAG_NO_BUFFERING | FILE_FLAG_WRITE_THROUGH,
                    ptr::null_mut(),
                )
            };
            let invalid = usize::MAX as *mut c_void;
            if handle.is_null() || handle == invalid {
                return Err(io::Error::last_os_error());
            }
            Ok(Self { path, handle })
        }
        #[cfg(not(windows))]
        {
            fs::File::create(&path)?;
            Ok(Self {
                path,
                handle: ptr::null_mut(),
            })
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn rewind(&self) -> io::Result<()> {
        #[cfg(windows)]
        {
            let mut new_pos = 0i64;
            // SAFETY: `self.handle` is a valid open file handle.
            let ok = unsafe { SetFilePointerEx(self.handle, 0, &mut new_pos, FILE_BEGIN) };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }
        #[cfg(not(windows))]
        {
            Ok(())
        }
    }

    /// Writes a sector-aligned buffer (size and pointer must be multiples of 4096 bytes).
    pub fn write_aligned(&self, buf: &[u8]) -> io::Result<usize> {
        #[cfg(windows)]
        {
            let mut written = 0u32;
            // SAFETY: `self.handle` is valid and `buf` is valid for `buf.len()` bytes.
            let ok = unsafe {
                WriteFile(
                    self.handle,
                    buf.as_ptr().cast(),
                    buf.len() as u32,
                    &mut written,
                    ptr::null_mut(),
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(written as usize)
        }
        #[cfg(not(windows))]
        {
            Ok(buf.len())
        }
    }

    /// Reads into a sector-aligned buffer (size and pointer must be multiples of 4096 bytes).
    pub fn read_aligned(&self, buf: &mut [u8]) -> io::Result<usize> {
        #[cfg(windows)]
        {
            let mut read = 0u32;
            // SAFETY: `self.handle` is valid and `buf` is uniquely writable for `buf.len()` bytes.
            let ok = unsafe {
                ReadFile(
                    self.handle,
                    buf.as_mut_ptr().cast(),
                    buf.len() as u32,
                    &mut read,
                    ptr::null_mut(),
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(read as usize)
        }
        #[cfg(not(windows))]
        {
            Ok(buf.len())
        }
    }
}

impl Drop for UnbufferedTempFile {
    fn drop(&mut self) {
        #[cfg(windows)]
        if !self.handle.is_null() {
            // SAFETY: `self.handle` is owned by `self` and closed before removing the file.
            unsafe {
                CloseHandle(self.handle);
            }
            self.handle = ptr::null_mut();
        }
        let _ = fs::remove_file(&self.path);
    }
}

/// RAII page-aligned buffer allocated via `VirtualAlloc` (`VirtualFree` on Drop)
/// so `FILE_FLAG_NO_BUFFERING` I/O always satisfies sector alignment.
pub struct AlignedBuffer {
    ptr: *mut u8,
    len: usize,
}

impl AlignedBuffer {
    pub fn new(len: usize) -> io::Result<Self> {
        if len == 0 || !len.is_multiple_of(4096) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "aligned buffer length must be a nonzero multiple of 4096",
            ));
        }
        #[cfg(windows)]
        {
            // SAFETY: `VirtualAlloc` always returns 64 KiB-aligned committed RW pages.
            let raw = unsafe { VirtualAlloc(ptr::null_mut(), len, MEM_COMMIT | MEM_RESERVE, 0x04) };
            if raw.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(Self {
                ptr: raw.cast(),
                len,
            })
        }
        #[cfg(not(windows))]
        {
            let mut v = vec![0u8; len].into_boxed_slice();
            let ptr = v.as_mut_ptr();
            std::mem::forget(v);
            Ok(Self { ptr, len })
        }
    }

    pub fn as_slice(&self) -> &[u8] {
        // SAFETY: `self.ptr` is valid for `self.len` bytes until Drop.
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }

    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: `self.ptr` is uniquely owned and writable for `self.len` bytes until Drop.
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) }
    }
}

impl Drop for AlignedBuffer {
    fn drop(&mut self) {
        #[cfg(windows)]
        if !self.ptr.is_null() {
            // SAFETY: `self.ptr` was returned by `VirtualAlloc` and released once.
            unsafe {
                VirtualFree(self.ptr.cast(), 0, MEM_RELEASE);
            }
            self.ptr = ptr::null_mut();
        }
        #[cfg(not(windows))]
        if !self.ptr.is_null() {
            // SAFETY: Reconstructs the boxed slice allocated in `new`.
            unsafe {
                drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(
                    self.ptr, self.len,
                )));
            }
            self.ptr = ptr::null_mut();
        }
    }
}

/// RAII child process guard that kills and reaps the helper process on Drop
/// AND attaches it to a Windows Job Object (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`)
/// so the OS automatically terminates the helper even if the parent is killed abruptly.
pub struct ChildGuard {
    child: Child,
    #[cfg(windows)]
    job: *mut c_void,
}

impl ChildGuard {
    pub fn spawn_self_helper(args: &[&str]) -> io::Result<Self> {
        let exe = std::env::current_exe()?;
        let child = Command::new(exe)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        #[cfg(windows)]
        let job = {
            use std::os::windows::io::AsRawHandle;
            // SAFETY: Creates an unnamed local Windows Job Object.
            let handle = unsafe { CreateJobObjectW(ptr::null_mut(), ptr::null()) };
            if !handle.is_null() {
                let mut info = JobObjectExtendedLimitInformation::default();
                info.basic_limit_information.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                // SAFETY: `info` matches `JOBOBJECT_EXTENDED_LIMIT_INFORMATION` ABI and size.
                let configured = unsafe {
                    SetInformationJobObject(
                        handle,
                        JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
                        (&info as *const JobObjectExtendedLimitInformation).cast(),
                        size_of::<JobObjectExtendedLimitInformation>() as u32,
                    )
                };
                if configured != 0 {
                    // SAFETY: `child.as_raw_handle()` is a valid live process handle.
                    let _ = unsafe { AssignProcessToJobObject(handle, child.as_raw_handle()) };
                }
            }
            handle
        };
        Ok(Self {
            child,
            #[cfg(windows)]
            job,
        })
    }

    pub fn id(&self) -> u32 {
        self.child.id()
    }

    pub fn stop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        #[cfg(windows)]
        if !self.job.is_null() {
            // SAFETY: Closes our owned Job Object handle exactly once.
            unsafe {
                CloseHandle(self.job);
            }
            self.job = ptr::null_mut();
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.stop();
    }
}
