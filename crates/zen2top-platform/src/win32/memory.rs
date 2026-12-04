//! Process memory counters and system-wide hard-fault-related disk reads.

use super::handle::SafeHandle;
use std::{
    io,
    mem::size_of,
    os::windows::io::{AsRawHandle, RawHandle},
    ptr,
};

#[repr(C)]
#[derive(Default)]
struct ProcessMemoryCountersEx {
    cb: u32,
    page_fault_count: u32,
    peak_working_set_size: usize,
    working_set_size: usize,
    quota_peak_paged_pool_usage: usize,
    quota_paged_pool_usage: usize,
    quota_peak_non_paged_pool_usage: usize,
    quota_non_paged_pool_usage: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
    private_usage: usize,
}

// SAFETY: The declaration and output structure match the PSAPI v2 ABI.
#[link(name = "kernel32")]
unsafe extern "system" {
    fn K32GetProcessMemoryInfo(
        process: RawHandle,
        counters: *mut ProcessMemoryCountersEx,
        size: u32,
    ) -> i32;
}

/// Memory counters for a single retained process instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessMemory {
    /// Resident working set, including shared pages.
    pub working_set_bytes: u64,
    pub peak_working_set_bytes: u64,
    /// Private committed memory; not necessarily resident.
    pub private_bytes: u64,
    /// Windows PagefileUsage (commit charge, not bytes physically on disk).
    pub pagefile_usage_bytes: u64,
    pub peak_pagefile_usage_bytes: u64,
    /// Cumulative page faults (both hard and soft), not a hard-fault count.
    pub page_fault_count: u32,
}

/// Read native memory counters from a handle with process query access.
/// Access denied and other failures are returned rather than replaced by zeros.
pub fn process_memory(process: &SafeHandle) -> io::Result<ProcessMemory> {
    let size = size_of::<ProcessMemoryCountersEx>() as u32;
    let mut counters = ProcessMemoryCountersEx {
        cb: size,
        ..Default::default()
    };
    // SAFETY: The borrowed process handle stays live, and the writable buffer
    // has the declared size and PROCESS_MEMORY_COUNTERS_EX layout.
    if unsafe { K32GetProcessMemoryInfo(process.as_raw_handle(), &mut counters, size) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(ProcessMemory {
        working_set_bytes: counters.working_set_size as u64,
        peak_working_set_bytes: counters.peak_working_set_size as u64,
        private_bytes: counters.private_usage as u64,
        pagefile_usage_bytes: counters.pagefile_usage as u64,
        peak_pagefile_usage_bytes: counters.peak_pagefile_usage as u64,
        page_fault_count: counters.page_fault_count,
    })
}

const PDH_FMT_DOUBLE: u32 = 0x0000_0200;
const PDH_FMT_NOCAP100: u32 = 0x0000_8000;
const PDH_CSTATUS_VALID_DATA: u32 = 0;
const PDH_CSTATUS_NEW_DATA: u32 = 1;

// PDH_FMT_COUNTERVALUE with its union's doubleValue member selected by
// PDH_FMT_DOUBLE. On Windows the union has the size/alignment of a double.
#[repr(C)]
#[derive(Default)]
pub(super) struct FormattedCounterValue {
    pub(super) status: u32,
    pub(super) double_value: f64,
}

// SAFETY: These signatures match the PDH ABI; query/counter handles are opaque
// and are not ordinary CloseHandle-compatible Win32 handles.
#[link(name = "pdh")]
unsafe extern "system" {
    pub(super) fn PdhOpenQueryW(source: *const u16, user_data: usize, query: *mut RawHandle)
        -> i32;
    pub(super) fn PdhAddEnglishCounterW(
        query: RawHandle,
        path: *const u16,
        user_data: usize,
        counter: *mut RawHandle,
    ) -> i32;
    pub(super) fn PdhCollectQueryData(query: RawHandle) -> i32;
    pub(super) fn PdhGetFormattedCounterValue(
        counter: RawHandle,
        format: u32,
        counter_type: *mut u32,
        value: *mut FormattedCounterValue,
    ) -> i32;
    pub(super) fn PdhCloseQuery(query: RawHandle) -> i32;
}

fn pdh_status(operation: &str, status: i32) -> io::Result<()> {
    if status == 0 {
        Ok(())
    } else {
        // PDH returns its own status codes, not Win32 GetLastError codes.
        Err(io::Error::other(format!(
            "{operation} failed with PDH status 0x{:08X}",
            status as u32
        )))
    }
}

struct PdhQuery(RawHandle);

impl PdhQuery {
    fn open() -> io::Result<Self> {
        let mut query = ptr::null_mut();
        // SAFETY: Null source selects live local data; query points to writable
        // storage for the returned handle.
        let status = unsafe { PdhOpenQueryW(ptr::null(), 0, &mut query) };
        pdh_status("PdhOpenQueryW", status)?;
        if query.is_null() {
            return Err(io::Error::other("PDH returned a null query"));
        }
        Ok(Self(query))
    }

    fn collect(&self) -> io::Result<()> {
        // SAFETY: The owned query is live throughout the call.
        pdh_status("PdhCollectQueryData", unsafe {
            PdhCollectQueryData(self.0)
        })
    }
}

impl Drop for PdhQuery {
    fn drop(&mut self) {
        // SAFETY: This uniquely owned PDH query is closed exactly once.
        // PdhCloseQuery also removes all counters associated with it.
        unsafe { PdhCloseQuery(self.0) };
    }
}

/// PDH's system-wide Memory\Page Reads/sec counter.
///
/// This measures disk read operations servicing hard page faults. A single
/// operation may bring in multiple pages; it is not an exact fault count
/// and must never be attributed to an individual process.
pub struct SystemPageReads {
    query: PdhQuery,
    counter: RawHandle,
}

impl SystemPageReads {
    /// Open the local counter and collect the first sample. Missing/disabled
    /// performance counters or permission failures are explicit errors.
    pub fn new() -> io::Result<Self> {
        let query = PdhQuery::open()?;
        let path: Vec<u16> = r"\Memory\Page Reads/sec"
            .encode_utf16()
            .chain([0])
            .collect();
        let mut counter = ptr::null_mut();
        // SAFETY: The query is live, the path is NUL-terminated, and counter
        // is writable. The returned counter belongs to the query.
        let status = unsafe { PdhAddEnglishCounterW(query.0, path.as_ptr(), 0, &mut counter) };
        pdh_status("PdhAddEnglishCounterW", status)?;
        if counter.is_null() {
            return Err(io::Error::other("PDH returned a null counter"));
        }
        query.collect()?;
        Ok(Self { query, counter })
    }

    /// Collect another sample and return system-wide page read operations/sec.
    /// Call at the telemetry sampling interval (typically one second or more);
    /// PDH calculates the rate from successive samples. Invalid or unavailable
    /// samples are errors, never fabricated zero rates.
    pub fn sample(&mut self) -> io::Result<f64> {
        self.query.collect()?;
        let mut value = FormattedCounterValue::default();
        // SAFETY: The counter is owned by the still-live query. The writable
        // output has the double member layout selected by the format flags;
        // null counter_type means that metadata is not requested.
        let status = unsafe {
            PdhGetFormattedCounterValue(
                self.counter,
                PDH_FMT_DOUBLE | PDH_FMT_NOCAP100,
                ptr::null_mut(),
                &mut value,
            )
        };
        pdh_status("PdhGetFormattedCounterValue", status)?;
        page_read_rate(value)
    }
}

fn page_read_rate(value: FormattedCounterValue) -> io::Result<f64> {
    if !matches!(value.status, PDH_CSTATUS_VALID_DATA | PDH_CSTATUS_NEW_DATA) {
        return Err(io::Error::other(format!(
            "PDH counter data unavailable (status 0x{:08X})",
            value.status
        )));
    }
    if !value.double_value.is_finite() || value.double_value < 0.0 {
        return Err(io::Error::other("PDH returned an invalid page read rate"));
    }
    Ok(value.double_value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win32::process::{open_process, ProcessAccess, ProcessOpen};

    #[test]
    fn current_process_has_native_memory_counters() {
        let ProcessOpen::Opened(process) =
            open_process(std::process::id(), ProcessAccess::ReadMemory).unwrap()
        else {
            panic!("cannot open current process");
        };
        let memory = process_memory(&process).unwrap();
        assert!(memory.working_set_bytes > 0);
        assert!(memory.peak_working_set_bytes >= memory.working_set_bytes);
        assert!(memory.private_bytes > 0);
        assert!(memory.pagefile_usage_bytes > 0);
        assert!(memory.peak_pagefile_usage_bytes >= memory.pagefile_usage_bytes);
    }

    #[test]
    fn rate_accepts_valid_zero_and_uncapped_read_rates() {
        for status in [PDH_CSTATUS_VALID_DATA, PDH_CSTATUS_NEW_DATA] {
            for double_value in [0.0, 1234.5] {
                assert_eq!(
                    page_read_rate(FormattedCounterValue {
                        status,
                        double_value,
                    })
                    .unwrap(),
                    double_value
                );
            }
        }
    }

    #[test]
    fn rate_rejects_unavailable_or_invalid_data() {
        assert!(page_read_rate(FormattedCounterValue {
            status: 0xC000_0BC6,
            double_value: 0.0,
        })
        .is_err());
        for double_value in [-1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(page_read_rate(FormattedCounterValue {
                status: PDH_CSTATUS_VALID_DATA,
                double_value,
            })
            .is_err());
        }
        assert!(pdh_status("test", 0xC000_0BC6u32 as i32).is_err());
    }
}
