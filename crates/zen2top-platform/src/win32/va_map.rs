//! Bounded virtual address-space and resident page-size inspection.
//!
//! Region protection and type come from VirtualQueryEx. Page size comes from
//! QueryWorkingSetEx, never from region size or address alignment. The result
//! is a best-effort snapshot: the target can change its mappings during a scan.

use super::handle::SafeHandle;
use std::{
    ffi::c_void,
    io,
    mem::size_of,
    os::windows::io::{AsRawHandle, RawHandle},
};

const PAGE_4K: usize = 4096;
const PAGE_2M: usize = 2 * 1024 * 1024;
const MAX_REGIONS: usize = 262_144;
const MAX_PAGE_PROBES: usize = 8_388_608;
const BATCH_SIZE: usize = 4096;

const MEM_COMMIT: u32 = 0x1000;
const MEM_PRIVATE: u32 = 0x20000;
const MEM_MAPPED: u32 = 0x40000;
const MEM_IMAGE: u32 = 0x1000000;

const PAGE_READONLY: u32 = 0x02;
const PAGE_READWRITE: u32 = 0x04;
const PAGE_WRITECOPY: u32 = 0x08;
const PAGE_EXECUTE: u32 = 0x10;
const PAGE_EXECUTE_READ: u32 = 0x20;
const PAGE_EXECUTE_READWRITE: u32 = 0x40;
const PAGE_EXECUTE_WRITECOPY: u32 = 0x80;

// PSAPI_WORKING_SET_EX_BLOCK on x64: Valid = bit 0, Shared = bit 15, LargePage = bit 23, Bad = bit 31.
const WS_VALID: usize = 1;
const WS_SHARED: usize = 1 << 15;
const WS_LARGE_PAGE: usize = 1 << 23;
const WS_BAD: usize = 1 << 31;

#[repr(C)]
#[derive(Default)]
struct SystemInfo {
    architecture_union: u32,
    page_size: u32,
    minimum_application_address: usize,
    maximum_application_address: usize,
    active_processor_mask: usize,
    number_of_processors: u32,
    processor_type: u32,
    allocation_granularity: u32,
    processor_level: u16,
    processor_revision: u16,
}

#[repr(C)]
#[derive(Default)]
struct MemoryBasicInformation {
    base_address: usize,
    allocation_base: usize,
    allocation_protect: u32,
    partition_id: u16,
    region_size: usize,
    state: u32,
    protect: u32,
    kind: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct WorkingSetEntry {
    virtual_address: usize,
    flags: usize,
}

// SAFETY: These signatures and repr(C) output structures match the Windows
// SYSTEM_INFO, MEMORY_BASIC_INFORMATION and PSAPI_WORKING_SET_EX_INFORMATION ABI.
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetSystemInfo(info: *mut SystemInfo);
    fn GetLargePageMinimum() -> usize;
    fn VirtualQueryEx(
        process: RawHandle,
        address: *const c_void,
        info: *mut MemoryBasicInformation,
        length: usize,
    ) -> usize;
    fn K32QueryWorkingSetEx(process: RawHandle, entries: *mut c_void, length: u32) -> i32;
}

/// Committed virtual bytes classified by observed page size. Counts describe
/// virtual mappings, not deduplicated physical memory or numbers of pages.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PageBytes {
    pub bytes_4k: u64,
    pub bytes_2m: u64,
    /// Nonresident, invalid, unprobed or otherwise unclassifiable bytes.
    pub unknown_bytes: u64,
}

impl PageBytes {
    fn add_page(&mut self, flags: usize, supports_2m: bool) {
        let bytes = PAGE_4K as u64;
        if flags & WS_VALID == 0 || flags & WS_BAD != 0 {
            self.unknown_bytes += bytes;
        } else if flags & WS_LARGE_PAGE == 0 {
            self.bytes_4k += bytes;
        } else if supports_2m {
            self.bytes_2m += bytes;
        } else {
            self.unknown_bytes += bytes;
        }
    }
}

/// Why region enumeration stopped. Even a complete region scan can contain
/// unknown page sizes or exhaust its separate page-query budget.
#[derive(Debug)]
pub enum VaScanStop {
    Complete,
    RegionLimit,
    RegionQueryFailed { address: usize, error: io::Error },
    InvalidRegion { address: usize },
}

/// Aggregated committed VA map, with explicit coverage and query limitations.
#[derive(Debug)]
pub struct VaMap {
    pub private_rw: PageBytes,
    /// Private executable/readable pages; protection alone does not prove JIT.
    pub private_jit: PageBytes,
    pub mapped: PageBytes,
    pub image: PageBytes,
    /// Other committed mappings, including read-only private regions.
    pub other: PageBytes,
    pub regions_visited: usize,
    /// Number of 4 KiB addresses submitted to QueryWorkingSetEx, even on failure.
    pub pages_probed: usize,
    /// Number of failed QueryWorkingSetEx batches.
    pub failed_page_queries: usize,
    pub first_page_query_error: Option<io::Error>,
    /// Some committed bytes could not be queried within the page budget.
    pub page_budget_exhausted: bool,
    /// Exclusive end of the enumerated address range.
    pub scanned_until: usize,
    pub stop: VaScanStop,
}

impl VaMap {
    fn new(start: usize) -> Self {
        Self {
            private_rw: PageBytes::default(),
            private_jit: PageBytes::default(),
            mapped: PageBytes::default(),
            image: PageBytes::default(),
            other: PageBytes::default(),
            regions_visited: 0,
            pages_probed: 0,
            failed_page_queries: 0,
            first_page_query_error: None,
            page_budget_exhausted: false,
            scanned_until: start,
            stop: VaScanStop::Complete,
        }
    }

    fn bucket(&mut self, kind: u32, protect: u32) -> &mut PageBytes {
        match (kind, protect & 0xff) {
            (MEM_MAPPED, _) => &mut self.mapped,
            (MEM_IMAGE, _) => &mut self.image,
            (MEM_PRIVATE, PAGE_READWRITE) => &mut self.private_rw,
            (MEM_PRIVATE, PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY) => {
                &mut self.private_jit
            }
            _ => &mut self.other,
        }
    }
}

fn query_region(process: &SafeHandle, address: usize) -> io::Result<MemoryBasicInformation> {
    let mut info = MemoryBasicInformation::default();
    // SAFETY: The borrowed process handle stays live, address is an opaque
    // target VA (not dereferenced locally), and info is writable for its size.
    let length = unsafe {
        VirtualQueryEx(
            process.as_raw_handle(),
            address as *const c_void,
            &mut info,
            size_of::<MemoryBasicInformation>(),
        )
    };
    if length == 0 {
        return Err(io::Error::last_os_error());
    }
    if length != size_of::<MemoryBasicInformation>() {
        return Err(io::Error::other("unexpected VirtualQueryEx record size"));
    }
    Ok(info)
}

fn query_pages(process: &SafeHandle, entries: &mut [WorkingSetEntry]) -> io::Result<()> {
    // The scanner supplies at most BATCH_SIZE entries.
    let length = u32::try_from(std::mem::size_of_val(entries))
        .map_err(|_| io::Error::other("working-set query buffer too large"))?;
    // SAFETY: The borrowed handle stays live, entries contain opaque target
    // addresses, and the writable array covers the exact advertised byte size.
    if unsafe { K32QueryWorkingSetEx(process.as_raw_handle(), entries.as_mut_ptr().cast(), length) }
        == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct ScanBounds {
    start: usize,
    end: usize,
    max_regions: usize,
    max_pages: usize,
    supports_2m: bool,
}

/// Scans a retained process handle opened with memory-query access.
///
/// The default budgets permit at most 65,536 region queries and 1,048,576
/// individual page probes (4 GiB of committed VA), with a fixed 1,024-entry
/// working buffer. After the page budget is reached, region enumeration
/// continues within its own budget and unprobed bytes are counted as unknown.
/// No target memory is read, faulted in intentionally, or modified.
pub fn scan_va_map(process: &SafeHandle) -> io::Result<VaMap> {
    let mut info = SystemInfo::default();
    // SAFETY: info is writable and matches SYSTEM_INFO's layout.
    unsafe { GetSystemInfo(&mut info) };
    let start = info.minimum_application_address;
    let end = info
        .maximum_application_address
        .checked_add(1)
        .ok_or_else(|| io::Error::other("invalid maximum application address"))?;
    if info.page_size as usize != PAGE_4K
        || start >= end
        || start % PAGE_4K != 0
        || end % PAGE_4K != 0
    {
        return Err(io::Error::other(
            "unsupported system page size or address range",
        ));
    }
    // SAFETY: GetLargePageMinimum takes no arguments and returns a byte size.
    let supports_2m = unsafe { GetLargePageMinimum() } == PAGE_2M;
    Ok(scan_with(
        ScanBounds {
            start,
            end,
            max_regions: MAX_REGIONS,
            max_pages: MAX_PAGE_PROBES,
            supports_2m,
        },
        |address| query_region(process, address),
        |entries| query_pages(process, entries),
    ))
}

/// Observed page-size, protection, and sharing attributes for one loaded PE module.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ModuleBacking {
    pub large_page: Option<bool>,
    pub shared: Option<bool>,
    pub prot: Option<&'static str>,
}

fn protect_label(protect: u32) -> Option<&'static str> {
    match protect & 0xff {
        PAGE_EXECUTE_READ => Some("RX"),
        PAGE_EXECUTE_READWRITE => Some("RWX"),
        PAGE_EXECUTE_WRITECOPY => Some("RXC"),
        PAGE_EXECUTE => Some("X"),
        PAGE_READWRITE => Some("RW"),
        PAGE_READONLY => Some("R"),
        PAGE_WRITECOPY => Some("WC"),
        _ => None,
    }
}

/// Probes the executable code section (or first committed region) of one loaded
/// PE module via `VirtualQueryEx` + `K32QueryWorkingSetEx`.
pub fn query_module_backing(
    process: &SafeHandle,
    base_address: usize,
    size_bytes: u32,
) -> ModuleBacking {
    let mut result = ModuleBacking::default();
    if base_address == 0 || size_bytes == 0 {
        return result;
    }
    let Some(end) = base_address.checked_add(size_bytes as usize) else {
        return result;
    };
    // SAFETY: GetLargePageMinimum takes no arguments and returns a byte size.
    let supports_2m = unsafe { GetLargePageMinimum() } == PAGE_2M;

    let mut cursor = base_address;
    let mut probe_addr: Option<usize> = None;
    let mut fallback_addr: Option<usize> = None;
    let mut fallback_prot: Option<&'static str> = None;
    let mut visited = 0usize;
    while cursor < end && visited < 64 {
        visited += 1;
        let Ok(region) = query_region(process, cursor) else {
            break;
        };
        let Some(region_end) = region.base_address.checked_add(region.region_size) else {
            break;
        };
        if region_end <= cursor {
            break;
        }
        if region.state == MEM_COMMIT {
            let p = region.protect & 0xff;
            if matches!(
                p,
                PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY | PAGE_EXECUTE
            ) {
                probe_addr = Some(cursor);
                result.prot = protect_label(region.protect);
                break;
            }
            if fallback_addr.is_none() {
                fallback_addr = Some(cursor);
                fallback_prot = protect_label(region.protect);
            }
        }
        cursor = region_end;
    }
    let target_addr = match probe_addr {
        Some(addr) => addr,
        None => {
            result.prot = fallback_prot;
            match fallback_addr {
                Some(addr) => addr,
                None => return result,
            }
        }
    };
    let mut entry = [WorkingSetEntry {
        virtual_address: target_addr,
        flags: 0,
    }];
    if query_pages(process, &mut entry).is_ok() {
        let flags = entry[0].flags;
        if flags & WS_VALID != 0 && flags & WS_BAD == 0 {
            result.large_page = Some(supports_2m && (flags & WS_LARGE_PAGE != 0));
            result.shared = Some(flags & WS_SHARED != 0);
        }
    }
    result
}

fn scan_with(
    bounds: ScanBounds,
    mut region_at: impl FnMut(usize) -> io::Result<MemoryBasicInformation>,
    mut probe: impl FnMut(&mut [WorkingSetEntry]) -> io::Result<()>,
) -> VaMap {
    let mut map = VaMap::new(bounds.start);
    let mut entries = vec![WorkingSetEntry::default(); BATCH_SIZE];
    let mut cursor = bounds.start;
    while cursor < bounds.end {
        if map.regions_visited == bounds.max_regions {
            map.stop = VaScanStop::RegionLimit;
            break;
        }
        let region = match region_at(cursor) {
            Ok(region) => region,
            Err(error) => {
                map.stop = VaScanStop::RegionQueryFailed {
                    address: cursor,
                    error,
                };
                break;
            }
        };
        let Some(region_end) = region.base_address.checked_add(region.region_size) else {
            map.stop = VaScanStop::InvalidRegion { address: cursor };
            break;
        };
        // A mapping may have merged with a preceding one since the last
        // query. Accept its earlier base, but never count that prefix twice.
        if region.base_address > cursor
            || region_end <= cursor
            || region.base_address % PAGE_4K != 0
            || region_end % PAGE_4K != 0
        {
            map.stop = VaScanStop::InvalidRegion { address: cursor };
            break;
        }
        let end = region_end.min(bounds.end);
        map.regions_visited += 1;
        if region.state == MEM_COMMIT {
            let count = (end - cursor) / PAGE_4K;
            let to_probe = count.min(bounds.max_pages - map.pages_probed);
            if to_probe < count {
                map.page_budget_exhausted = true;
                map.bucket(region.kind, region.protect).unknown_bytes +=
                    ((count - to_probe) * PAGE_4K) as u64;
            }

            let mut offset = 0;
            while offset < to_probe {
                let batch_len = (to_probe - offset).min(BATCH_SIZE);
                let batch = &mut entries[..batch_len];
                for (i, entry) in batch.iter_mut().enumerate() {
                    *entry = WorkingSetEntry {
                        virtual_address: cursor + (offset + i) * PAGE_4K,
                        flags: 0,
                    };
                }
                map.pages_probed += batch_len;
                match probe(batch) {
                    Ok(()) => {
                        let bucket = map.bucket(region.kind, region.protect);
                        for entry in batch {
                            bucket.add_page(entry.flags, bounds.supports_2m);
                        }
                    }
                    Err(error) => {
                        map.failed_page_queries += 1;
                        if map.first_page_query_error.is_none() {
                            map.first_page_query_error = Some(error);
                        }
                        map.bucket(region.kind, region.protect).unknown_bytes +=
                            (batch_len * PAGE_4K) as u64;
                    }
                }
                offset += batch_len;
            }
        }
        cursor = end;
        map.scanned_until = cursor;
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win32::process::{open_process, ProcessAccess, ProcessOpen};

    fn region(base: usize, pages: usize, kind: u32, protect: u32) -> MemoryBasicInformation {
        MemoryBasicInformation {
            base_address: base,
            region_size: pages * PAGE_4K,
            state: MEM_COMMIT,
            kind,
            protect,
            ..Default::default()
        }
    }

    fn bounds(pages: usize) -> ScanBounds {
        ScanBounds {
            start: 0,
            end: pages * PAGE_4K,
            max_regions: MAX_REGIONS,
            max_pages: MAX_PAGE_PROBES,
            supports_2m: true,
        }
    }

    #[test]
    fn aggregates_committed_regions_using_only_valid_page_flags() {
        let map = scan_with(
            bounds(9),
            |address| {
                Ok(match address / PAGE_4K {
                    0 => region(0, 3, MEM_PRIVATE, PAGE_READWRITE | 0x100),
                    3 => region(address, 1, MEM_PRIVATE, PAGE_EXECUTE_READ),
                    4 => region(address, 1, MEM_MAPPED, PAGE_READWRITE),
                    5 => region(address, 1, MEM_IMAGE, PAGE_EXECUTE_READWRITE),
                    6 => region(address, 1, MEM_PRIVATE, 0x02),
                    7 => MemoryBasicInformation {
                        state: 0x2000, // MEM_RESERVE
                        ..region(address, 2, MEM_PRIVATE, PAGE_READWRITE)
                    },
                    _ => panic!("unexpected region query"),
                })
            },
            |entries| {
                for entry in entries {
                    entry.flags = match entry.virtual_address / PAGE_4K {
                        0 | 4 => WS_VALID,
                        1 | 3 | 5 => WS_VALID | WS_LARGE_PAGE,
                        2 => WS_LARGE_PAGE, // Invalid: LargePage bit must be ignored.
                        6 => WS_VALID | WS_BAD,
                        _ => panic!("unexpected page query"),
                    };
                }
                Ok(())
            },
        );
        assert_eq!(
            map.private_rw,
            PageBytes {
                bytes_4k: 4096,
                bytes_2m: 4096,
                unknown_bytes: 4096,
            }
        );
        assert_eq!(map.private_jit.bytes_2m, 4096);
        assert_eq!(map.mapped.bytes_4k, 4096);
        assert_eq!(map.image.bytes_2m, 4096);
        assert_eq!(map.other.unknown_bytes, 4096);
        assert_eq!(map.pages_probed, 7);
        assert_eq!(map.regions_visited, 6);
        assert!(matches!(map.stop, VaScanStop::Complete));
    }

    #[test]
    fn aligned_large_region_is_not_itself_large_page_evidence() {
        let map = scan_with(
            bounds(512),
            |_| Ok(region(0, 512, MEM_PRIVATE, PAGE_READWRITE)),
            |entries| {
                for entry in entries {
                    entry.flags = WS_VALID;
                }
                Ok(())
            },
        );
        assert_eq!(map.private_rw.bytes_4k, PAGE_2M as u64);
        assert_eq!(map.private_rw.bytes_2m, 0);
        let map = scan_with(
            bounds(512),
            |_| Ok(region(0, 512, MEM_PRIVATE, PAGE_READWRITE)),
            |entries| {
                for entry in entries {
                    entry.flags = WS_VALID | WS_LARGE_PAGE;
                }
                Ok(())
            },
        );
        assert_eq!(map.private_rw.bytes_2m, PAGE_2M as u64);
        assert_eq!(map.private_rw.bytes_4k, 0);
    }

    #[test]
    fn page_budget_and_failed_batches_are_explicit() {
        let mut limits = bounds(BATCH_SIZE + 5);
        limits.max_pages = BATCH_SIZE + 1;
        let mut calls = 0;
        let map = scan_with(
            limits,
            |address| {
                Ok(if address == 0 {
                    region(0, BATCH_SIZE + 2, MEM_PRIVATE, PAGE_READWRITE)
                } else {
                    region(address, 3, MEM_IMAGE, PAGE_EXECUTE_READ)
                })
            },
            |entries| {
                calls += 1;
                if calls == 1 {
                    assert_eq!(entries.len(), BATCH_SIZE);
                    return Err(io::Error::from_raw_os_error(5));
                }
                assert_eq!(entries.len(), 1);
                assert_eq!(entries[0].virtual_address, BATCH_SIZE * PAGE_4K);
                assert_eq!(entries[0].flags, 0);
                entries[0].flags = WS_VALID;
                Ok(())
            },
        );
        assert_eq!(calls, 2);
        assert_eq!(map.private_rw.bytes_4k, 4096);
        assert_eq!(
            map.private_rw.unknown_bytes,
            ((BATCH_SIZE + 1) * PAGE_4K) as u64
        );
        assert_eq!(map.image.unknown_bytes, 3 * PAGE_4K as u64);
        assert_eq!(map.pages_probed, BATCH_SIZE + 1);
        assert_eq!(map.failed_page_queries, 1);
        assert_eq!(map.first_page_query_error.unwrap().raw_os_error(), Some(5));
        assert!(map.page_budget_exhausted);
        assert!(matches!(map.stop, VaScanStop::Complete));
    }

    #[test]
    fn region_limit_and_bad_progress_stop_without_overcounting() {
        let mut limits = bounds(3);
        limits.max_regions = 1;
        let map = scan_with(
            limits,
            |address| Ok(region(address, 1, MEM_PRIVATE, PAGE_READWRITE)),
            |_| Ok(()),
        );
        assert!(matches!(map.stop, VaScanStop::RegionLimit));
        assert_eq!(map.scanned_until, PAGE_4K);
        assert_eq!(map.private_rw.unknown_bytes, PAGE_4K as u64);

        for (base, size) in [(0, 0), (PAGE_4K, PAGE_4K), (0, 1), (1, usize::MAX)] {
            let map = scan_with(
                bounds(3),
                |_| {
                    Ok(MemoryBasicInformation {
                        base_address: base,
                        region_size: size,
                        ..Default::default()
                    })
                },
                |_| panic!("invalid region must not be probed"),
            );
            assert!(matches!(map.stop, VaScanStop::InvalidRegion { address: 0 }));
            assert_eq!(map.scanned_until, 0);
            assert_eq!(map.regions_visited, 0);
        }
    }

    #[test]
    fn merged_region_prefix_is_not_counted_twice() {
        let map = scan_with(
            bounds(3),
            |address| {
                Ok(region(
                    0,
                    if address == 0 { 1 } else { 3 },
                    MEM_PRIVATE,
                    PAGE_READWRITE,
                ))
            },
            |entries| {
                for entry in entries {
                    entry.flags = WS_VALID;
                }
                Ok(())
            },
        );
        assert_eq!(map.private_rw.bytes_4k, 3 * PAGE_4K as u64);
        assert_eq!(map.pages_probed, 3);
    }

    #[test]
    fn region_query_failure_preserves_partial_coverage() {
        let map = scan_with(
            bounds(2),
            |address| {
                if address == 0 {
                    Ok(region(0, 1, MEM_PRIVATE, PAGE_READWRITE))
                } else {
                    Err(io::Error::from_raw_os_error(5))
                }
            },
            |_| Ok(()),
        );
        assert!(matches!(
            map.stop,
            VaScanStop::RegionQueryFailed {
                address: PAGE_4K,
                ..
            }
        ));
        assert_eq!(map.scanned_until, PAGE_4K);
        assert_eq!(map.private_rw.unknown_bytes, PAGE_4K as u64);
    }

    #[test]
    fn unsupported_large_page_size_stays_unknown() {
        let mut limits = bounds(1);
        limits.supports_2m = false;
        let map = scan_with(
            limits,
            |_| Ok(region(0, 1, MEM_PRIVATE, PAGE_READWRITE)),
            |entries| {
                entries[0].flags = WS_VALID | WS_LARGE_PAGE;
                Ok(())
            },
        );
        assert_eq!(map.private_rw.unknown_bytes, PAGE_4K as u64);
        assert_eq!(map.private_rw.bytes_2m, 0);
        assert!(!map.page_budget_exhausted);
    }

    #[test]
    fn queries_current_process_stack_page() {
        let ProcessOpen::Opened(process) =
            open_process(std::process::id(), ProcessAccess::ReadMemory).unwrap()
        else {
            panic!("cannot open current process");
        };
        let marker = 42u32;
        let address = (&marker as *const u32 as usize) & !(PAGE_4K - 1);
        let map = scan_with(
            ScanBounds {
                start: address,
                end: address + PAGE_4K,
                ..bounds(1)
            },
            |address| query_region(&process, address),
            |entries| query_pages(&process, entries),
        );
        assert_eq!(std::hint::black_box(marker), 42);
        assert!(matches!(map.stop, VaScanStop::Complete));
        assert_eq!(map.pages_probed, 1);
        assert_eq!(map.failed_page_queries, 0);
        assert_eq!(map.private_rw.bytes_4k, PAGE_4K as u64);
    }
}
