//! Vendor-independent, system-wide GPU 3D engine utilization.
use std::{collections::BTreeMap, time::Instant};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
#[repr(C)]
struct Luid {
    low: u32,
    high: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct NodeKey {
    adapter: Luid,
    physical: u16,
    node: u16,
}

#[derive(Clone, Copy, Debug)]
struct Counter {
    running_100ns: u64,
    at: Instant,
}

type Snapshot = BTreeMap<NodeKey, Counter>;

/// Samples the busiest hardware 3D engine across all adapters (0–100%).
///
/// The first call, missing/unsupported telemetry, a changed set of engines,
/// or a reset counter returns `None`. Call again after a sampling interval.
/// No vendor SDK or process handle is required.
#[derive(Debug, Default)]
pub struct GpuSampler {
    previous: Option<Snapshot>,
}

impl GpuSampler {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn sample(&mut self) -> Option<f64> {
        self.record(native::snapshot())
    }

    fn record(&mut self, current: Option<Snapshot>) -> Option<f64> {
        let previous = std::mem::replace(&mut self.previous, current)?;
        busiest(&previous, self.previous.as_ref()?)
    }
}

fn busiest(previous: &Snapshot, current: &Snapshot) -> Option<f64> {
    if current.is_empty() || current.len() != previous.len() {
        return None;
    }
    let mut peak: f64 = 0.0;
    for (key, counter) in current {
        let old = previous.get(key)?;
        let delta = counter.running_100ns.checked_sub(old.running_100ns)?;
        let elapsed = counter.at.checked_duration_since(old.at)?.as_secs_f64();
        if elapsed == 0.0 {
            return None;
        }
        // The scheduler's RunningTime counter uses 100-ns units (despite
        // the historical SDK comment saying microseconds).
        peak = peak.max((delta as f64 / (elapsed * 10_000_000.0) * 100.0).min(100.0));
    }
    Some(peak)
}

#[cfg(target_arch = "x86_64")]
mod native {
    use super::*;
    use std::{
        ffi::c_void,
        mem::{align_of, offset_of, size_of},
        ptr,
    };

    const ADAPTER: u32 = 0;
    const NODE: u32 = 5;
    const ADAPTER2: u32 = 11;
    const NODE2: u32 = 18;
    const ADAPTER_TYPE: u32 = 15;
    const NODE_METADATA: u32 = 25;
    const PHYSICAL_ADAPTER_COUNT: u32 = 30;
    const RENDER_SUPPORTED: u32 = 1;
    const SOFTWARE_DEVICE: u32 = 4;
    const ENGINE_3D: u32 = 1;
    const BUFFER_TOO_SMALL: i32 = 0xc000_0023_u32 as i32;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct AdapterInfo {
        handle: u32,
        luid: Luid,
        num_sources: u32,
        precise_present_regions: i32,
    }

    #[repr(C)]
    struct EnumAdapters {
        count: u32,
        adapters: *mut AdapterInfo,
    }

    #[repr(C)]
    struct CloseAdapter {
        handle: u32,
    }

    #[repr(C)]
    struct QueryAdapterInfo {
        handle: u32,
        kind: u32,
        data: *mut c_void,
        size: u32,
    }

    // d3dkmdt.h packs DXGK_NODEMETADATA/D3DKMT_NODEMETADATA to one byte.
    #[repr(C, packed)]
    #[derive(Default)]
    struct NodeMetadata {
        ordinal_and_adapter: u32,
        engine_type: u32,
        friendly_name: [u16; 32],
        flags: u32,
        gpu_mmu: u8,
        io_mmu: u8,
    }

    // Only read the documented prefixes of the two result variants we use.
    // The full output union's size/alignment is preserved by opaque storage.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct AdapterStatisticsPrefix {
        segments: u32,
        nodes: u32,
    }

    #[repr(C)]
    union StatisticsResult {
        adapter: AdapterStatisticsPrefix,
        node_running_time: i64,
        storage: [u64; 97],
    }

    #[repr(C)]
    struct QueryStatistics {
        kind: u32,
        luid: Luid,
        process: *mut c_void,
        result: StatisticsResult,
        // Union: QueryNode.NodeId (u32), or the two u16 NODE2 fields
        // (physical index in the low word and node ordinal in the high word).
        input: u32,
    }

    // Verified with clang-cl /Zs and sizeof/offsetof against Windows SDK
    // 10.0.22621.0 and 10.0.26100.0, shared d3dkmthk.h and d3dkmdt.h.
    const _: () = {
        assert!(size_of::<AdapterInfo>() == 20);
        assert!(size_of::<EnumAdapters>() == 16);
        assert!(size_of::<CloseAdapter>() == 4);
        assert!(size_of::<QueryAdapterInfo>() == 24);
        assert!(size_of::<NodeMetadata>() == 78);
        assert!(align_of::<NodeMetadata>() == 1);
        assert!(offset_of!(NodeMetadata, engine_type) == 4);
        assert!(size_of::<StatisticsResult>() == 776);
        assert!(offset_of!(AdapterStatisticsPrefix, nodes) == 4);
        assert!(size_of::<QueryStatistics>() == 808);
        assert!(align_of::<QueryStatistics>() == 8);
        assert!(offset_of!(QueryStatistics, result) == 24);
        assert!(offset_of!(QueryStatistics, input) == 800);
    };

    // SAFETY: Signatures and layouts match the SDK x64 GDI32 exports.
    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn D3DKMTEnumAdapters2(query: *mut EnumAdapters) -> i32;
        fn D3DKMTCloseAdapter(query: *const CloseAdapter) -> i32;
        fn D3DKMTQueryAdapterInfo(query: *const QueryAdapterInfo) -> i32;
        fn D3DKMTQueryStatistics(query: *mut QueryStatistics) -> i32;
    }

    // D3DKMT_HANDLE is a 32-bit graphics-kernel handle, not a HANDLE.
    struct Adapters {
        entries: Vec<AdapterInfo>,
        count: usize,
    }

    impl Drop for Adapters {
        fn drop(&mut self) {
            for adapter in &self.entries {
                if adapter.handle != 0 {
                    // SAFETY: Enumeration produced this owned adapter handle;
                    // D3DKMTCloseAdapter is its corresponding release API.
                    unsafe {
                        D3DKMTCloseAdapter(&CloseAdapter {
                            handle: adapter.handle,
                        })
                    };
                }
            }
        }
    }

    fn enumerate() -> Option<Adapters> {
        let mut query = EnumAdapters {
            count: 0,
            adapters: ptr::null_mut(),
        };
        // SAFETY: A null output array and zero count request its required size.
        let status = unsafe { D3DKMTEnumAdapters2(&mut query) };
        if (status < 0 && status != BUFFER_TOO_SMALL) || query.count == 0 {
            return None;
        }
        // A bounded retry accommodates adapter arrival between calls.
        for _ in 0..3 {
            let capacity = usize::try_from(query.count).ok()?;
            if capacity == 0 || capacity > 4096 {
                return None;
            }
            let mut adapters = Adapters {
                entries: vec![AdapterInfo::default(); capacity],
                count: 0,
            };
            query.adapters = adapters.entries.as_mut_ptr();
            // SAFETY: The zero-initialized array has query.count writable entries.
            let status = unsafe { D3DKMTEnumAdapters2(&mut query) };
            if query.count as usize > capacity {
                // Drop any handles returned before retrying with the larger count.
                if status < 0 && status != BUFFER_TOO_SMALL {
                    return None;
                }
                continue;
            }
            if status < 0 || query.count == 0 {
                return None;
            }
            // Entries past the reported count are zero-initialized, but keep
            // them owned until drop so any unexpected nonzero handle is closed.
            adapters.count = query.count as usize;
            if adapters.entries[..adapters.count]
                .iter()
                .any(|a| a.handle == 0)
            {
                return None;
            }
            return Some(adapters);
        }
        None
    }

    fn adapter_info<T>(handle: u32, kind: u32, data: &mut T) -> Option<()> {
        let query = QueryAdapterInfo {
            handle,
            kind,
            data: ptr::from_mut(data).cast(),
            size: size_of::<T>() as u32,
        };
        // SAFETY: All callers pass the SDK-defined writable buffer for this
        // query kind, and the adapter remains owned for the duration.
        (unsafe { D3DKMTQueryAdapterInfo(&query) } >= 0).then_some(())
    }

    fn statistics(luid: Luid, kind: u32, input: u32) -> Option<StatisticsResult> {
        let mut query = QueryStatistics {
            kind,
            luid,
            process: ptr::null_mut(),
            result: StatisticsResult { storage: [0; 97] },
            input,
        };
        // SAFETY: The complete, aligned query and output union are writable.
        // Adapter and node statistics are global, so hProcess is null.
        (unsafe { D3DKMTQueryStatistics(&mut query) } >= 0).then_some(query.result)
    }

    pub(super) fn snapshot() -> Option<Snapshot> {
        let adapters = enumerate()?;
        let mut counters = Snapshot::new();
        for adapter in &adapters.entries[..adapters.count] {
            let mut flags = 0u32;
            adapter_info(adapter.handle, ADAPTER_TYPE, &mut flags)?;
            if flags & RENDER_SUPPORTED == 0 || flags & SOFTWARE_DEVICE != 0 {
                continue;
            }
            let mut physical_count = 0u32;
            adapter_info(adapter.handle, PHYSICAL_ADAPTER_COUNT, &mut physical_count)?;
            if physical_count == 0 || physical_count > u16::MAX as u32 {
                return None;
            }
            for physical in 0..physical_count as u16 {
                let (adapter_kind, node_kind) = if physical_count == 1 {
                    (ADAPTER, NODE)
                } else {
                    // WDDM 3.1 exposes statistics per physical adapter in an LDA.
                    // Earlier systems that cannot query these return unavailable.
                    (ADAPTER2, NODE2)
                };
                let result = statistics(adapter.luid, adapter_kind, u32::from(physical))?;
                // SAFETY: A successful ADAPTER/ADAPTER2 query initializes this union member.
                let node_count = unsafe { result.adapter.nodes };
                if node_count > u16::MAX as u32 {
                    return None;
                }
                for node in 0..node_count as u16 {
                    let mut metadata = NodeMetadata {
                        ordinal_and_adapter: (u32::from(physical) << 16) | u32::from(node),
                        ..Default::default()
                    };
                    adapter_info(adapter.handle, NODE_METADATA, &mut metadata)?;
                    if metadata.engine_type != ENGINE_3D {
                        continue;
                    }
                    let input = if physical_count == 1 {
                        u32::from(node)
                    } else {
                        (u32::from(node) << 16) | u32::from(physical)
                    };
                    let result = statistics(adapter.luid, node_kind, input)?;
                    let at = Instant::now();
                    // SAFETY: NODE/NODE2 initializes the global node information,
                    // whose first field is the signed 64-bit running-time counter.
                    let running_100ns = u64::try_from(unsafe { result.node_running_time }).ok()?;
                    let key = NodeKey {
                        adapter: adapter.luid,
                        physical,
                        node,
                    };
                    if counters
                        .insert(key, Counter { running_100ns, at })
                        .is_some()
                    {
                        return None;
                    }
                }
            }
        }
        (!counters.is_empty()).then_some(counters)
    }
}

#[cfg(not(target_arch = "x86_64"))]
mod native {
    use super::Snapshot;

    pub(super) fn snapshot() -> Option<Snapshot> {
        // Only the 64-bit Windows graphics-kernel ABI has been verified.
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn snapshot(at: Instant, nodes: &[(u32, u16, u64)]) -> Snapshot {
        nodes
            .iter()
            .map(|&(adapter, node, running_100ns)| {
                (
                    NodeKey {
                        adapter: Luid {
                            low: adapter,
                            high: 0,
                        },
                        physical: 0,
                        node,
                    },
                    Counter { running_100ns, at },
                )
            })
            .collect()
    }

    #[test]
    fn normalizes_busiest_3d_engine_without_summing_parallel_engines() {
        let t = Instant::now();
        let before = snapshot(t, &[(1, 0, 100), (1, 1, 500), (2, 0, 200)]);
        let after = snapshot(
            t + Duration::from_secs(2),
            &[(1, 0, 10_000_100), (1, 1, 15_000_500), (2, 0, 8_000_200)],
        );
        assert_eq!(busiest(&before, &after), Some(75.0));
        assert_eq!(
            busiest(
                &before,
                &snapshot(
                    t + Duration::from_secs(1),
                    &[(1, 0, 20_000_100), (1, 1, 500), (2, 0, 200)]
                )
            ),
            Some(100.0)
        );
        assert_eq!(
            busiest(
                &before,
                &snapshot(
                    t + Duration::from_secs(1),
                    &[(1, 0, 100), (1, 1, 500), (2, 0, 200)]
                )
            ),
            Some(0.0)
        );
    }

    #[test]
    fn missing_adapter_invalidates_baseline_and_recovery_requires_two_samples() {
        let t = Instant::now();
        let mut sampler = GpuSampler::new();
        assert_eq!(sampler.record(Some(snapshot(t, &[(1, 0, 100)]))), None);
        assert_eq!(sampler.record(None), None);
        assert_eq!(
            sampler.record(Some(snapshot(
                t + Duration::from_secs(2),
                &[(1, 0, 10_000_100)]
            ))),
            None
        );
        assert_eq!(
            sampler.record(Some(snapshot(
                t + Duration::from_secs(3),
                &[(1, 0, 15_000_100)]
            ))),
            Some(50.0)
        );
    }

    #[test]
    fn rejects_reset_zero_interval_and_changed_engine_set() {
        let t = Instant::now();
        let later = t + Duration::from_secs(1);
        let before = snapshot(t, &[(1, 0, 100), (2, 0, 200)]);
        assert_eq!(
            busiest(&before, &snapshot(t, &[(1, 0, 100), (2, 0, 200)])),
            None
        );
        assert_eq!(
            busiest(&before, &snapshot(later, &[(1, 0, 99), (2, 0, 200)])),
            None
        );
        assert_eq!(busiest(&before, &snapshot(later, &[(1, 0, 100)])), None);
        assert_eq!(
            busiest(&before, &snapshot(later, &[(1, 0, 100), (3, 0, 200)])),
            None
        );
        assert_eq!(busiest(&Snapshot::new(), &Snapshot::new()), None);
    }

    #[test]
    fn live_sample_is_bounded_or_unavailable() {
        let mut sampler = GpuSampler::new();
        assert_eq!(sampler.sample(), None);
        std::thread::sleep(Duration::from_millis(100));
        let sample = sampler.sample();
        eprintln!("Live GPU 3D sample: {sample:?}");
        if let Some(value) = sample {
            assert!((0.0..=100.0).contains(&value));
        }
    }
}
