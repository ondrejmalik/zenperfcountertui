//! Real-time Windows DXGI / DxgKrnl ETW frame pacing monitor.
//!
//! Tracks exact per-frame QPC intervals for the attached target PID (`FPS`,
//! `Avg ms`, `1% Low`, `0.1% Low`, and observed Flip Mode). Stops and cleans up
//! its private ETW session deterministically on `Drop` (`AG-09`).

use std::{
    collections::VecDeque,
    ffi::c_void,
    mem::size_of,
    ptr,
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::Instant,
};

use crate::headless::PresentEtwSummary;

const EVENT_TRACE_REAL_TIME_MODE: u32 = 0x0000_0100;
const WNODE_FLAG_TRACED_GUID: u32 = 0x0002_0000;
const EVENT_CONTROL_CODE_ENABLE_PROVIDER: u32 = 1;
const TRACE_LEVEL_INFORMATION: u8 = 4;
const PROCESS_TRACE_MODE_REAL_TIME: u32 = 0x0000_0100;
const PROCESS_TRACE_MODE_EVENT_RECORD: u32 = 0x1000_0000;
const INVALID_PROCESSTRACE_HANDLE: u64 = u64::MAX;

/// `Microsoft-Windows-DXGI` (`{CA11C036-0102-4A2D-A6AD-F03CFED5D3C9}`)
const GUID_DXGI: Guid = Guid {
    data1: 0xCA11_C036,
    data2: 0x0102,
    data3: 0x4A2D,
    data4: [0xA6, 0xAD, 0xF0, 0x3C, 0xFE, 0xD5, 0xD3, 0xC9],
};

/// `Microsoft-Windows-DxgKrnl` (`{802EC45A-1E99-4B83-9920-87C98277BA9D}`)
const GUID_DXGKRNL: Guid = Guid {
    data1: 0x802E_C45A,
    data2: 0x1E99,
    data3: 0x4B83,
    data4: [0x99, 0x20, 0x87, 0xC9, 0x82, 0x77, 0xBA, 0x9D],
};

const DXGI_PRESENT_START_ID: u16 = 42;
const DXGI_PRESENT_TEST_FLAG: u32 = 0x0001;
const DXGKRNL_PRESENT_HISTORY_START_ID: u16 = 171;
const DXGKRNL_PRESENT_INFO_ID: u16 = 184;
const DXGKRNL_PRESENT_HISTORY_DETAILED_ID: u16 = 215;
const DXGKRNL_KEYWORD_PRESENT: u64 = 0x0800_0000;

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Default)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct WnodeHeader {
    buffer_size: u32,
    provider_id: u32,
    historical_context: u64,
    timestamp: i64,
    guid: Guid,
    client_context: u32,
    flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct EventTraceProperties {
    wnode: WnodeHeader,
    buffer_size: u32,
    minimum_buffers: u32,
    maximum_buffers: u32,
    maximum_file_size: u32,
    log_file_mode: u32,
    flush_timer: u32,
    enable_flags: u32,
    age_limit: i32,
    number_of_buffers: u32,
    free_buffers: u32,
    events_lost: u32,
    buffers_written: u32,
    log_buffers_lost: u32,
    real_time_buffers_lost: u32,
    logger_thread_id: usize,
    log_file_name_offset: u32,
    logger_name_offset: u32,
}

#[repr(C)]
struct PropertiesBuffer {
    props: EventTraceProperties,
    name: [u16; 128],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct EventDescriptor {
    id: u16,
    version: u8,
    channel: u8,
    level: u8,
    opcode: u8,
    task: u16,
    keyword: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct EventHeader {
    size: u16,
    header_type: u16,
    flags: u16,
    event_property: u16,
    thread_id: u32,
    process_id: u32,
    timestamp: i64,
    provider_id: Guid,
    event_descriptor: EventDescriptor,
    kernel_time: u32,
    user_time: u32,
    activity_id: Guid,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct EtwBufferContext {
    processor_number: u8,
    alignment: u8,
    logger_id: u16,
}

#[repr(C)]
struct EventRecord {
    event_header: EventHeader,
    buffer_context: EtwBufferContext,
    extended_data_count: u16,
    user_data_length: u16,
    extended_data: *const c_void,
    user_data: *const u8,
    user_context: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct EventTraceHeader {
    size: u16,
    field_type_flags: u16,
    version: u32,
    thread_id: u32,
    process_id: u32,
    timestamp: i64,
    guid: Guid,
    kernel_time: u32,
    user_time: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct EventTrace {
    header: EventTraceHeader,
    instance_id: u32,
    parent_instance_id: u32,
    parent_guid: Guid,
    mof_data: usize,
    mof_length: u32,
    client_context: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct TraceLogfileHeader {
    buffer_size: u32,
    version: u32,
    provider_version: u32,
    number_of_processors: u32,
    end_time: i64,
    timer_resolution: u32,
    maximum_file_size: u32,
    log_file_mode: u32,
    buffers_written: u32,
    log_instance_guid: Guid,
    logger_name: usize,
    log_file_name: usize,
    time_zone: [u8; 172],
    boot_time: i64,
    perf_freq: i64,
    start_time: i64,
    reserved_flags: u32,
    buffers_lost: u32,
}

impl Default for TraceLogfileHeader {
    fn default() -> Self {
        Self {
            buffer_size: 0,
            version: 0,
            provider_version: 0,
            number_of_processors: 0,
            end_time: 0,
            timer_resolution: 0,
            maximum_file_size: 0,
            log_file_mode: 0,
            buffers_written: 0,
            log_instance_guid: Guid::default(),
            logger_name: 0,
            log_file_name: 0,
            time_zone: [0; 172],
            boot_time: 0,
            perf_freq: 0,
            start_time: 0,
            reserved_flags: 0,
            buffers_lost: 0,
        }
    }
}

#[repr(C)]
struct EventTraceLogfileW {
    log_file_name: *mut u16,
    logger_name: *mut u16,
    current_time: i64,
    buffers_read: u32,
    process_trace_mode: u32,
    current_event: EventTrace,
    logfile_header: TraceLogfileHeader,
    // SAFETY: ETW invokes this callback on the consumer thread with a valid `EventTraceLogfileW` pointer.
    buffer_callback: Option<unsafe extern "system" fn(*mut EventTraceLogfileW) -> u32>,
    buffer_size: u32,
    filled: u32,
    events_lost: u32,
    // SAFETY: ETW invokes this callback on the consumer thread with a valid `EventRecord` pointer.
    event_record_callback: Option<unsafe extern "system" fn(*mut EventRecord)>,
    is_kernel_trace: u32,
    context: *mut c_void,
}

// SAFETY: These declarations match the documented Windows ETW (advapi32) and QPC (kernel32) ABIs.
#[link(name = "advapi32")]
unsafe extern "system" {
    fn StartTraceW(
        trace_handle: *mut u64,
        instance_name: *const u16,
        properties: *mut EventTraceProperties,
    ) -> u32;
    fn StopTraceW(
        trace_handle: u64,
        instance_name: *const u16,
        properties: *mut EventTraceProperties,
    ) -> u32;
    fn EnableTraceEx2(
        trace_handle: u64,
        provider_id: *const Guid,
        control_code: u32,
        level: u8,
        match_any_keyword: u64,
        match_all_keyword: u64,
        timeout: u32,
        enable_parameters: *const c_void,
    ) -> u32;
    fn OpenTraceW(logfile: *mut EventTraceLogfileW) -> u64;
    fn ProcessTrace(
        handle_array: *const u64,
        handle_count: u32,
        start_time: *const i64,
        end_time: *const i64,
    ) -> u32;
    fn CloseTrace(trace_handle: u64) -> u32;
}

// SAFETY: QueryPerformanceFrequency is a standard kernel32 scalar query.
#[link(name = "kernel32")]
unsafe extern "system" {
    fn QueryPerformanceFrequency(freq: *mut i64) -> i32;
}

#[derive(Default)]
struct PresentRing {
    using_dxgi: bool,
    using_dxgkrnl_history: bool,
    last_ts: Option<i64>,
    last_frame_at: Option<Instant>,
    frames_ms: VecDeque<f64>,
    flip_mode: Option<&'static str>,
    flip_composed: VecDeque<bool>,
    spike_seq: u64,
    spikes: VecDeque<(u64, f64, String)>,
}

impl PresentRing {
    fn record_flip_model(&mut self, model: u32) {
        let classified = match model {
            7 | 8 => Some(("Hardware: Independent Flip", false)),
            2 => Some(("Composed: Flip", true)),
            4 => Some(("Composed: Copy with GPU GDI", true)),
            _ => None,
        };
        if let Some((label, composed)) = classified {
            self.flip_mode = Some(label);
            if self.flip_composed.len() >= 240 {
                self.flip_composed.pop_front();
            }
            self.flip_composed.push_back(composed);
        }
    }

    fn composed_flip_pct(&self) -> Option<f64> {
        if self.flip_composed.is_empty() {
            return None;
        }
        let composed = self.flip_composed.iter().filter(|&&c| c).count();
        Some((composed as f64 / self.flip_composed.len() as f64) * 100.0)
    }

    fn record_ts(&mut self, ts: i64, qpc_freq: f64, source: &'static str) {
        let now = Instant::now();
        if let Some(prev) = self.last_ts.replace(ts) {
            let delta = ts.saturating_sub(prev);
            if delta > 0 {
                let ms = (delta as f64 * 1000.0) / qpc_freq;
                if (0.2..=2000.0).contains(&ms) {
                    if self.frames_ms.len() >= 240 {
                        self.frames_ms.pop_front();
                    }
                    self.frames_ms.push_back(ms);
                    if ms >= 25.0 {
                        self.spike_seq += 1;
                        let seq = self.spike_seq;
                        if self.spikes.len() >= 16 {
                            self.spikes.pop_front();
                        }
                        self.spikes
                            .push_back((seq, ms, format!("{source} frame spike")));
                    }
                }
            }
        }
        self.last_frame_at = Some(now);
    }
}

struct PresentShared {
    target_pid: AtomicU32,
    stop: AtomicBool,
    qpc_freq: f64,
    ring: Mutex<PresentRing>,
}

fn qpc_frequency() -> f64 {
    let mut freq = 0i64;
    // SAFETY: `freq` is a valid stack i64 pointer.
    let ok = unsafe { QueryPerformanceFrequency(&mut freq) };
    if ok != 0 && freq > 0 {
        freq as f64
    } else {
        10_000_000.0
    }
}

fn encode_utf16_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn make_properties_buffer(session_name: &[u16]) -> PropertiesBuffer {
    let mut buf = PropertiesBuffer {
        props: EventTraceProperties::default(),
        name: [0; 128],
    };
    let copy_len = session_name.len().min(buf.name.len() - 1);
    buf.name[..copy_len].copy_from_slice(&session_name[..copy_len]);
    buf.props.wnode.buffer_size = size_of::<PropertiesBuffer>() as u32;
    buf.props.wnode.client_context = 1; // QPC timestamps
    buf.props.wnode.flags = WNODE_FLAG_TRACED_GUID;
    buf.props.buffer_size = 64;
    buf.props.minimum_buffers = 2;
    buf.props.maximum_buffers = 16;
    buf.props.log_file_mode = EVENT_TRACE_REAL_TIME_MODE;
    buf.props.flush_timer = 1;
    buf.props.logger_name_offset = size_of::<EventTraceProperties>() as u32;
    buf
}

fn stop_session_by_name(session_name: &[u16]) {
    let mut buf = make_properties_buffer(session_name);
    // SAFETY: `buf` is properly sized with `wnode.buffer_size` set and NUL-terminated name.
    unsafe {
        let _ = StopTraceW(
            0,
            session_name.as_ptr(),
            &mut buf.props as *mut EventTraceProperties,
        );
    }
}

// SAFETY: Called by Windows ETW on the consumer thread while `UserContext` points
// to a live `Arc<PresentShared>` kept alive until `ProcessTrace` returns.
unsafe extern "system" fn buffer_callback(logfile: *mut EventTraceLogfileW) -> u32 {
    if logfile.is_null() {
        return 0;
    }
    // SAFETY: `logfile` is valid for the duration of the callback; `context` points to `PresentShared`.
    let ctx = unsafe { (*logfile).context } as *const PresentShared;
    if ctx.is_null() {
        return 0;
    }
    // SAFETY: `PresentShared` outlives `ProcessTrace`.
    let shared = unsafe { &*ctx };
    u32::from(!shared.stop.load(Ordering::Relaxed))
}

// SAFETY: Called by Windows ETW on the consumer thread while `UserContext` points
// to a live `Arc<PresentShared>` kept alive until `ProcessTrace` returns.
unsafe extern "system" fn event_record_callback(record: *mut EventRecord) {
    if record.is_null() {
        return;
    }
    // SAFETY: `record` is valid for the duration of the ETW callback.
    let rec = unsafe { &*record };
    if rec.user_context.is_null() {
        return;
    }
    // SAFETY: `user_context` points to `PresentShared` which outlives `ProcessTrace`.
    let shared = unsafe { &*(rec.user_context as *const PresentShared) };
    if shared.stop.load(Ordering::Relaxed) {
        return;
    }
    let target = shared.target_pid.load(Ordering::Relaxed);
    if target == 0 || rec.event_header.process_id != target {
        return;
    }

    let provider = rec.event_header.provider_id;
    let event_id = rec.event_header.event_descriptor.id;

    if provider == GUID_DXGI && event_id == DXGI_PRESENT_START_ID {
        // Check `DXGI_PRESENT_TEST` flag (offset 8: pIDXGISwapChain u64, Flags u32).
        if !rec.user_data.is_null() && rec.user_data_length >= 12 {
            // SAFETY: `user_data` is readable for `user_data_length` bytes (>= 12).
            let flags = unsafe {
                let b = std::slice::from_raw_parts(rec.user_data.add(8), 4);
                u32::from_le_bytes([b[0], b[1], b[2], b[3]])
            };
            if flags & DXGI_PRESENT_TEST_FLAG != 0 {
                return;
            }
        }
        let ts = rec.event_header.timestamp;
        if let Ok(mut ring) = shared.ring.lock() {
            if !ring.using_dxgi {
                ring.using_dxgi = true;
                ring.last_ts = None;
                ring.frames_ms.clear();
            }
            ring.record_ts(ts, shared.qpc_freq, "DXGI Present");
            if ring.flip_mode.is_none() {
                ring.flip_mode = Some("DXGI Present");
            }
        }
    } else if provider == GUID_DXGKRNL
        && (event_id == DXGKRNL_PRESENT_HISTORY_START_ID
            || event_id == DXGKRNL_PRESENT_HISTORY_DETAILED_ID)
    {
        // DxgKrnl PresentHistory_Start (171) / PresentHistoryDetailed_Start (215):
        // hAdapter (8B) + Token (8B) + Model (u32 at offset 16).
        // 2=REDIRECTED_FLIP (Composed), 4=REDIRECTED_BLT, 7=INDEPENDENT_FLIP, 8=HW_INDEPENDENT_FLIP.
        let mut parsed_model = None;
        if !rec.user_data.is_null() && rec.user_data_length >= 20 {
            // SAFETY: `user_data` is readable for `user_data_length` bytes (>= 20).
            let model = unsafe {
                let b = std::slice::from_raw_parts(rec.user_data.add(16), 4);
                u32::from_le_bytes([b[0], b[1], b[2], b[3]])
            };
            parsed_model = Some(model);
        }
        if let Ok(mut ring) = shared.ring.lock() {
            if let Some(model) = parsed_model {
                ring.record_flip_model(model);
            }
            // Fallback frametime tracking for Vulkan / OpenGL / D3D9 titles that bypass DXGI.
            if !ring.using_dxgi {
                if !ring.using_dxgkrnl_history {
                    ring.using_dxgkrnl_history = true;
                    ring.last_ts = None;
                    ring.frames_ms.clear();
                }
                ring.record_ts(
                    rec.event_header.timestamp,
                    shared.qpc_freq,
                    "DxgKrnl Present",
                );
                if ring.flip_mode.is_none() {
                    ring.flip_mode = Some("DxgKrnl Present");
                }
            }
        }
    } else if provider == GUID_DXGKRNL && event_id == DXGKRNL_PRESENT_INFO_ID {
        // DxgKrnl Present_Info (184): fallback for exclusive/direct presents without DXGI or PresentHistory.
        if let Ok(mut ring) = shared.ring.lock() {
            if !ring.using_dxgi && !ring.using_dxgkrnl_history {
                ring.record_ts(
                    rec.event_header.timestamp,
                    shared.qpc_freq,
                    "DxgKrnl Present",
                );
                if ring.flip_mode.is_none() {
                    ring.flip_mode = Some("DxgKrnl Present");
                }
            }
        }
    }
}

/// Live DXGI/DxgKrnl ETW monitor for the attached process; stops cleanly on `Drop`.
pub struct PresentEtwMonitor {
    session_name: Vec<u16>,
    session_handle: u64,
    consumer_handle: u64,
    shared: Arc<PresentShared>,
    thread: Option<JoinHandle<()>>,
}

impl PresentEtwMonitor {
    /// Starts a private real-time DXGI ETW session. Returns `None` cleanly if
    /// elevation/ETW privileges are unavailable so callers degrade gracefully.
    pub fn start() -> Option<Self> {
        let name_str = format!("zen2top-present-{}", std::process::id());
        let session_name = encode_utf16_nul(&name_str);

        // Clean up any stale session with our exact PID name first.
        stop_session_by_name(&session_name);

        let mut props_buf = make_properties_buffer(&session_name);
        let mut session_handle = 0u64;
        // SAFETY: `props_buf` is properly initialized and `session_name` is NUL-terminated UTF-16.
        let status = unsafe {
            StartTraceW(
                &mut session_handle,
                session_name.as_ptr(),
                &mut props_buf.props as *mut EventTraceProperties,
            )
        };
        if status != 0 || session_handle == 0 {
            return None;
        }

        // Enable Microsoft-Windows-DXGI (all keywords, info level).
        // SAFETY: `session_handle` is a valid live ETW session handle; `GUID_DXGI` is static.
        let dxgi_ok = unsafe {
            EnableTraceEx2(
                session_handle,
                &GUID_DXGI,
                EVENT_CONTROL_CODE_ENABLE_PROVIDER,
                TRACE_LEVEL_INFORMATION,
                0xFFFF_FFFF_FFFF_FFFF,
                0,
                0,
                ptr::null(),
            )
        };
        if dxgi_ok != 0 {
            stop_session_by_name(&session_name);
            return None;
        }

        // Best-effort enable Microsoft-Windows-DxgKrnl Present keyword (`0x0800_0000`).
        // SAFETY: `session_handle` is valid; failure is non-fatal (DXGI timestamps still work).
        unsafe {
            let _ = EnableTraceEx2(
                session_handle,
                &GUID_DXGKRNL,
                EVENT_CONTROL_CODE_ENABLE_PROVIDER,
                TRACE_LEVEL_INFORMATION,
                DXGKRNL_KEYWORD_PRESENT,
                0,
                0,
                ptr::null(),
            );
        }

        let shared = Arc::new(PresentShared {
            target_pid: AtomicU32::new(0),
            stop: AtomicBool::new(false),
            qpc_freq: qpc_frequency(),
            ring: Mutex::new(PresentRing::default()),
        });

        let mut logger_name = session_name.clone();
        let mut logfile = EventTraceLogfileW {
            log_file_name: ptr::null_mut(),
            logger_name: logger_name.as_mut_ptr(),
            current_time: 0,
            buffers_read: 0,
            process_trace_mode: PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD,
            current_event: EventTrace::default(),
            logfile_header: TraceLogfileHeader::default(),
            buffer_callback: Some(buffer_callback),
            buffer_size: 0,
            filled: 0,
            events_lost: 0,
            event_record_callback: Some(event_record_callback),
            is_kernel_trace: 0,
            context: Arc::as_ptr(&shared) as *mut c_void,
        };

        // SAFETY: `logfile` references valid UTF-16 `logger_name` and `shared` pointer;
        // `OpenTraceW` copies the logger name internally before returning the handle.
        let consumer_handle = unsafe { OpenTraceW(&mut logfile) };
        if consumer_handle == INVALID_PROCESSTRACE_HANDLE {
            stop_session_by_name(&session_name);
            return None;
        }

        let thread_shared = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name("zen2top-present-etw".into())
            .spawn(move || {
                let _keep_alive = thread_shared;
                let handles = [consumer_handle];
                // SAFETY: `consumer_handle` is valid and `_keep_alive` ensures `PresentShared`
                // stays alive for the entire duration of `ProcessTrace`.
                unsafe {
                    let _ = ProcessTrace(handles.as_ptr(), 1, ptr::null(), ptr::null());
                }
            })
            .ok();

        let Some(thread) = thread else {
            // SAFETY: Close consumer handle and stop trace if thread spawn failed.
            unsafe {
                let _ = CloseTrace(consumer_handle);
            }
            stop_session_by_name(&session_name);
            return None;
        };

        Some(Self {
            session_name,
            session_handle,
            consumer_handle,
            shared,
            thread: Some(thread),
        })
    }

    /// Updates the watched target PID and returns a real-time frame pacing summary
    /// if recent frames (`<= 3s` old) have been observed for that PID.
    pub fn snapshot(&self, pid: Option<u32>) -> Option<PresentEtwSummary> {
        let want = pid.unwrap_or(0);
        let prev = self.shared.target_pid.swap(want, Ordering::Relaxed);
        let mut ring = self.shared.ring.lock().ok()?;
        if prev != want {
            *ring = PresentRing::default();
            return None;
        }
        if want == 0 {
            return None;
        }
        let fresh = ring
            .last_frame_at
            .is_some_and(|t| t.elapsed().as_secs_f64() <= 3.0);
        if !fresh || ring.frames_ms.len() < 3 {
            return None;
        }
        let mut sorted: Vec<f64> = ring.frames_ms.iter().copied().collect();
        let avg = sorted.iter().sum::<f64>() / sorted.len() as f64;
        if !avg.is_finite() || avg <= 0.0 {
            return None;
        }
        sorted.sort_by(|a, b| a.total_cmp(b));
        let pct = |p: f64| -> f64 {
            let idx = ((sorted.len() as f64 - 1.0) * p).round() as usize;
            sorted[idx.min(sorted.len() - 1)]
        };
        let p99 = pct(0.99);
        let p999 = pct(0.999);
        Some(PresentEtwSummary {
            fps: 1000.0 / avg,
            frametime_avg_ms: avg,
            frametime_p99_ms: p99,
            frametime_p999_ms: p999,
            flip_mode: ring.flip_mode.unwrap_or("DXGI Present").to_string(),
            composed_flip_pct: ring.composed_flip_pct(),
            spike_correlations: ring.spikes.iter().cloned().collect(),
        })
    }
}

impl Drop for PresentEtwMonitor {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        stop_session_by_name(&self.session_name);
        if self.session_handle != 0 {
            let mut buf = make_properties_buffer(&self.session_name);
            // SAFETY: Best-effort stop by handle in addition to session name.
            unsafe {
                let _ = StopTraceW(
                    self.session_handle,
                    ptr::null(),
                    &mut buf.props as *mut EventTraceProperties,
                );
            }
        }
        if self.consumer_handle != INVALID_PROCESSTRACE_HANDLE {
            // SAFETY: Closing the consumer handle unblocks `ProcessTrace` cleanly.
            unsafe {
                let _ = CloseTrace(self.consumer_handle);
            }
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn etw_struct_sizes_match_windows_x64_abi() {
        assert_eq!(size_of::<Guid>(), 16);
        assert_eq!(size_of::<WnodeHeader>(), 48);
        assert_eq!(size_of::<EventDescriptor>(), 16);
        assert_eq!(size_of::<EventHeader>(), 80);
        if cfg!(target_pointer_width = "64") {
            assert_eq!(size_of::<EventTraceProperties>(), 120);
            assert_eq!(size_of::<EventTraceHeader>(), 48);
            assert_eq!(size_of::<EventTrace>(), 88);
            assert_eq!(size_of::<TraceLogfileHeader>(), 280);
            assert_eq!(size_of::<EventTraceLogfileW>(), 448);
        }
    }

    #[test]
    fn present_ring_computes_composed_flip_percentage() {
        let mut ring = PresentRing::default();
        assert_eq!(ring.composed_flip_pct(), None);

        ring.record_flip_model(2); // Composed: Flip
        ring.record_flip_model(4); // Composed: Copy with GPU GDI
        assert_eq!(ring.flip_mode, Some("Composed: Copy with GPU GDI"));
        assert_eq!(ring.composed_flip_pct(), Some(100.0));

        ring.record_flip_model(7); // Hardware: Independent Flip
        ring.record_flip_model(8); // Hardware: Independent Flip
        assert_eq!(ring.flip_mode, Some("Hardware: Independent Flip"));
        assert_eq!(ring.composed_flip_pct(), Some(50.0));
    }
}
