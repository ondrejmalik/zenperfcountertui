//! Cumulative process I/O and interval rates.
//!
//! Windows counts process I/O to files, devices and other endpoints (including
//! network I/O). These counters do not isolate physical disk traffic.

use super::handle::SafeHandle;
use std::{
    io,
    os::windows::io::{AsRawHandle, RawHandle},
    time::Duration,
};

/// Cumulative process I/O counts, in operations and bytes.
/// The layout matches the native Win32 IO_COUNTERS structure.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct IoCounters {
    pub read_operations: u64,
    pub write_operations: u64,
    pub other_operations: u64,
    pub read_bytes: u64,
    pub write_bytes: u64,
    pub other_bytes: u64,
}

// SAFETY: The signature matches the kernel32 GetProcessIoCounters ABI:
// HANDLE, writable IO_COUNTERS pointer, and a 32-bit BOOL return value.
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetProcessIoCounters(process: RawHandle, counters: *mut IoCounters) -> i32;
}

/// Reads all six cumulative counters from an existing process handle opened
/// with query access. The caller retains ownership; OS errors are propagated.
pub fn read_process_io(process: &SafeHandle) -> io::Result<IoCounters> {
    let mut counters = IoCounters::default();
    // SAFETY: The borrowed handle remains live and counters is writable,
    // initialized storage with the native IO_COUNTERS layout.
    if unsafe { GetProcessIoCounters(process.as_raw_handle(), &mut counters) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(counters)
}

/// Process I/O rates per second, including non-disk I/O.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IoRates {
    pub read_operations_per_sec: f64,
    pub write_operations_per_sec: f64,
    pub other_operations_per_sec: f64,
    pub read_bytes_per_sec: f64,
    pub write_bytes_per_sec: f64,
    pub other_bytes_per_sec: f64,
}

impl IoCounters {
    /// Calculates rates between two observations of the same process instance.
    ///
    /// Retain the same process handle across observations and use the actual
    /// elapsed time. Returns None if elapsed is zero or any cumulative counter
    /// decreased (reset, rollover, or inconsistent samples). In either case,
    /// use the current observation as a new baseline for a subsequent interval.
    pub fn rates_since(self, previous: Self, elapsed: Duration) -> Option<IoRates> {
        if elapsed.is_zero() {
            return None;
        }
        let seconds = elapsed.as_secs_f64();
        let rate =
            |current: u64, old: u64| current.checked_sub(old).map(|delta| delta as f64 / seconds);
        Some(IoRates {
            read_operations_per_sec: rate(self.read_operations, previous.read_operations)?,
            write_operations_per_sec: rate(self.write_operations, previous.write_operations)?,
            other_operations_per_sec: rate(self.other_operations, previous.other_operations)?,
            read_bytes_per_sec: rate(self.read_bytes, previous.read_bytes)?,
            write_bytes_per_sec: rate(self.write_bytes, previous.write_bytes)?,
            other_bytes_per_sec: rate(self.other_bytes, previous.other_bytes)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win32::process::{open_process, ProcessAccess, ProcessOpen};

    #[test]
    fn rates_use_actual_elapsed_time_and_all_six_counters() {
        let previous = IoCounters {
            read_operations: 10,
            write_operations: 20,
            other_operations: 30,
            read_bytes: u64::MAX - 4096,
            write_bytes: 4096,
            other_bytes: 1024,
        };
        let current = IoCounters {
            read_operations: 13,
            write_operations: 24,
            other_operations: 35,
            read_bytes: u64::MAX,
            write_bytes: 8192,
            other_bytes: 1536,
        };
        assert_eq!(
            current.rates_since(previous, Duration::from_millis(500)),
            Some(IoRates {
                read_operations_per_sec: 6.0,
                write_operations_per_sec: 8.0,
                other_operations_per_sec: 10.0,
                read_bytes_per_sec: 8192.0,
                write_bytes_per_sec: 8192.0,
                other_bytes_per_sec: 1024.0,
            })
        );
    }

    #[test]
    fn idle_interval_is_valid_but_zero_duration_is_not() {
        let counters = IoCounters::default();
        assert_eq!(
            counters.rates_since(counters, Duration::from_secs(2)),
            Some(IoRates {
                read_operations_per_sec: 0.0,
                write_operations_per_sec: 0.0,
                other_operations_per_sec: 0.0,
                read_bytes_per_sec: 0.0,
                write_bytes_per_sec: 0.0,
                other_bytes_per_sec: 0.0,
            })
        );
        assert_eq!(counters.rates_since(counters, Duration::ZERO), None);
    }

    #[test]
    fn any_counter_regression_invalidates_the_interval() {
        let previous = IoCounters {
            read_operations: 1,
            write_operations: 1,
            other_operations: 1,
            read_bytes: 1,
            write_bytes: 1,
            other_bytes: 1,
        };
        for current in [
            IoCounters {
                read_operations: 0,
                ..previous
            },
            IoCounters {
                write_operations: 0,
                ..previous
            },
            IoCounters {
                other_operations: 0,
                ..previous
            },
            IoCounters {
                read_bytes: 0,
                ..previous
            },
            IoCounters {
                write_bytes: 0,
                ..previous
            },
            IoCounters {
                other_bytes: 0,
                ..previous
            },
        ] {
            assert_eq!(current.rates_since(previous, Duration::from_secs(1)), None);
        }
    }

    #[test]
    fn reads_current_process_with_query_access() {
        let ProcessOpen::Opened(process) =
            open_process(std::process::id(), ProcessAccess::Query).unwrap()
        else {
            panic!("cannot open current process");
        };
        let started = std::time::Instant::now();
        let previous = read_process_io(&process).unwrap();
        let current = read_process_io(&process).unwrap();
        assert!(current.rates_since(previous, started.elapsed()).is_some());
    }
}
