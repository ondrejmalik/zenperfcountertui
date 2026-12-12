//! Per-logical-processor Windows scheduler and interrupt telemetry.

use std::{ffi::c_void, io, mem::size_of};

const SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION: u32 = 8;

// Matches SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION in winternl.h. The two
// reserved LARGE_INTEGER fields are DpcTime and InterruptTime in the NT ABI;
// the final ULONG is InterruptCount. All time counters are in 100 ns units.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct ProcessorTimes {
    idle: i64,
    kernel: i64,
    user: i64,
    dpc: i64,
    irq: i64,
    interrupt_count: u32,
}

// SAFETY: These signatures match the Windows kernel32 processor-group APIs.
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetActiveProcessorGroupCount() -> u16;
    fn GetActiveProcessorCount(group: u16) -> u32;
}

// SAFETY: The NT query uses a USHORT group selector and an output array of
// SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION records.
#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQuerySystemInformation(
        class: u32,
        output: *mut c_void,
        output_length: u32,
        return_length: *mut u32,
    ) -> i32;
    fn NtQuerySystemInformationEx(
        class: u32,
        input: *const c_void,
        input_length: u32,
        output: *mut c_void,
        output_length: u32,
        return_length: *mut u32,
    ) -> i32;
}

/// A measured interval for one logical processor, identified by Windows group
/// and processor number within that group. Kernel time excludes idle but
/// includes DPC/IRQ; DPC and IRQ are subsets, not additional CPU time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CpuUsage {
    pub group: u16,
    pub processor: u8,
    pub idle_pct: f64,
    pub kernel_pct: f64,
    pub user_pct: f64,
    pub dpc_pct: f64,
    pub irq_pct: f64,
}

/// Stateful sampler. The first call establishes a baseline and returns an
/// empty vector. Failed native queries clear the baseline and return an error;
/// discontinuous individual counters are omitted from the next interval.
#[derive(Debug, Default)]
pub struct SystemPerfSampler {
    previous: Vec<Vec<ProcessorTimes>>,
    current: Vec<Vec<ProcessorTimes>>,
    has_baseline: bool,
    usage: Vec<CpuUsage>,
}

impl SystemPerfSampler {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn sample(&mut self) -> io::Result<Vec<CpuUsage>> {
        Ok(self.sample_reused()?.to_vec())
    }

    /// Borrow the latest interval from persistent output and NT query buffers.
    pub fn sample_reused(&mut self) -> io::Result<&[CpuUsage]> {
        self.usage.clear();
        if let Err(error) = query_times(&mut self.current) {
            self.has_baseline = false;
            return Err(error);
        }
        if self.has_baseline {
            normalize_groups(&self.previous, &self.current, &mut self.usage);
        }
        self.has_baseline = true;
        std::mem::swap(&mut self.previous, &mut self.current);
        Ok(&self.usage)
    }
}

fn query_times(result: &mut Vec<Vec<ProcessorTimes>>) -> io::Result<()> {
    // SAFETY: This parameterless API returns the active group count.
    let groups = unsafe { GetActiveProcessorGroupCount() };
    if groups == 0 {
        return Err(io::Error::last_os_error());
    }
    result.resize_with(usize::from(groups), Vec::new);
    for group in 0..groups {
        // SAFETY: The group is within the active range just returned by Windows.
        let count = unsafe { GetActiveProcessorCount(group) };
        if !(1..=64).contains(&count) {
            return Err(io::Error::other("Invalid active processor count"));
        }
        let times = &mut result[usize::from(group)];
        times.resize(count as usize, ProcessorTimes::default());
        let bytes = count * size_of::<ProcessorTimes>() as u32;
        let mut returned = 0;
        // SAFETY: The group selector and return length remain live throughout
        // the synchronous call. The aligned output holds exactly count records.
        // The ordinary query suffices for a single group; the extended query
        // selects each group explicitly on larger systems.
        let status = unsafe {
            if groups == 1 {
                NtQuerySystemInformation(
                    SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION,
                    times.as_mut_ptr().cast(),
                    bytes,
                    &mut returned,
                )
            } else {
                NtQuerySystemInformationEx(
                    SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION,
                    (&group as *const u16).cast(),
                    size_of::<u16>() as u32,
                    times.as_mut_ptr().cast(),
                    bytes,
                    &mut returned,
                )
            }
        };
        if status < 0 {
            return Err(io::Error::other(format!(
                "Processor group {group} performance query failed (NTSTATUS 0x{status:08X})"
            )));
        }
        if returned != bytes {
            return Err(io::Error::other(
                "Processor performance record count changed",
            ));
        }
    }
    // SAFETY: Same parameterless API as above; reject changes during sampling.
    if unsafe { GetActiveProcessorGroupCount() } != groups {
        return Err(io::Error::other("Active processor groups changed"));
    }
    Ok(())
}

fn delta(old: i64, new: i64) -> Option<u64> {
    let old = u64::try_from(old).ok()?;
    u64::try_from(new).ok()?.checked_sub(old)
}

fn normalize(
    old: ProcessorTimes,
    new: ProcessorTimes,
    group: u16,
    processor: u8,
) -> Option<CpuUsage> {
    let idle = delta(old.idle, new.idle)?;
    let kernel = delta(old.kernel, new.kernel)?;
    let user = delta(old.user, new.user)?;
    let dpc = delta(old.dpc, new.dpc)?;
    let irq = delta(old.irq, new.irq)?;
    let total = kernel.checked_add(user)?;
    let busy_kernel = kernel.checked_sub(idle)?;
    if total == 0 || dpc.checked_add(irq)? > busy_kernel {
        return None;
    }
    let pct = |value: u64| value as f64 / total as f64 * 100.0;
    Some(CpuUsage {
        group,
        processor,
        idle_pct: pct(idle),
        kernel_pct: pct(busy_kernel),
        user_pct: pct(user),
        dpc_pct: pct(dpc),
        irq_pct: pct(irq),
    })
}

fn normalize_groups(
    old: &[Vec<ProcessorTimes>],
    new: &[Vec<ProcessorTimes>],
    usage: &mut Vec<CpuUsage>,
) {
    usage.clear();
    if old.len() != new.len() {
        return;
    }
    usage.extend(
        old.iter()
            .zip(new)
            .enumerate()
            .filter(|(_, (old, new))| old.len() == new.len())
            .flat_map(|(group, (old, new))| {
                old.iter()
                    .zip(new)
                    .enumerate()
                    .filter_map(move |(processor, (&old, &new))| {
                        normalize(old, new, group as u16, processor as u8)
                    })
            }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn times(idle: i64, kernel: i64, user: i64, dpc: i64, irq: i64) -> ProcessorTimes {
        ProcessorTimes {
            idle,
            kernel,
            user,
            dpc,
            irq,
            interrupt_count: 0,
        }
    }

    #[test]
    fn kernel_includes_idle_and_interrupts() {
        let old = times(100, 200, 300, 10, 20);
        let new = times(140, 280, 320, 15, 25);
        let usage = normalize(old, new, 1, 3).unwrap();
        assert_eq!((usage.group, usage.processor), (1, 3));
        assert_eq!(usage.idle_pct, 40.0);
        assert_eq!(usage.kernel_pct, 40.0);
        assert_eq!(usage.user_pct, 20.0);
        assert_eq!(usage.dpc_pct, 5.0);
        assert_eq!(usage.irq_pct, 5.0);
    }

    #[test]
    fn invalid_or_empty_intervals_are_not_reported_as_zero() {
        let old = times(100, 200, 300, 10, 20);
        for new in [
            old,
            times(99, 280, 320, 15, 25),
            times(150, 240, 320, 15, 25),
            times(140, 280, 320, 50, 25),
            times(140, 280, 320, 9, 25),
            times(140, 280, 320, 15, -1),
        ] {
            assert!(normalize(old, new, 0, 0).is_none());
        }
    }

    #[test]
    fn topology_changes_do_not_pair_unrelated_processors() {
        let old = times(0, 0, 0, 0, 0);
        let new = times(40, 80, 20, 5, 5);
        let mut usage = Vec::new();
        normalize_groups(&[vec![old]], &[vec![new], vec![new]], &mut usage);
        assert!(usage.is_empty());
        normalize_groups(
            &[vec![old], vec![old]],
            &[vec![new, new], vec![new]],
            &mut usage,
        );
        assert_eq!(usage.len(), 1);
        assert_eq!((usage[0].group, usage[0].processor), (1, 0));
        let allocation = usage.as_ptr();
        normalize_groups(&[vec![old]], &[vec![new], vec![new]], &mut usage);
        assert!(usage.is_empty());
        normalize_groups(&[vec![old]], &[vec![new]], &mut usage);
        assert_eq!(usage.len(), 1);
        assert_eq!(usage.as_ptr(), allocation);
    }

    #[test]
    fn native_layout_and_query() {
        assert_eq!(size_of::<ProcessorTimes>(), 48);
        assert_eq!(std::mem::offset_of!(ProcessorTimes, dpc), 24);
        assert_eq!(std::mem::offset_of!(ProcessorTimes, irq), 32);
        let mut groups = Vec::new();
        query_times(&mut groups).expect("query Windows processor performance");
        assert!(!groups.is_empty());
        assert!(groups.iter().all(|group| !group.is_empty()));
        let mut sampler = SystemPerfSampler::new();
        assert!(sampler.sample().unwrap().is_empty());
        // Windows time accounting may advance in 15.6 ms ticks.
        std::thread::sleep(std::time::Duration::from_millis(100));
        let usage = sampler.sample().unwrap();
        assert!(!usage.is_empty());
        for cpu in usage {
            assert!((cpu.idle_pct + cpu.kernel_pct + cpu.user_pct - 100.0).abs() < 1e-9);
            assert!(cpu.dpc_pct + cpu.irq_pct <= cpu.kernel_pct + 1e-9);
        }
    }
}
