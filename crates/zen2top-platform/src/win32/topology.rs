//! Windows processor topology; CCX boundaries are inferred from shared L3 caches.

use std::{ffi::c_void, io, mem::size_of, ptr, slice};

const RELATION_PROCESSOR_CORE: u32 = 0;
const RELATION_CACHE: u32 = 2;
const ERROR_INSUFFICIENT_BUFFER: i32 = 122;
const ALL_PROCESSOR_GROUPS: u16 = 0xffff;

// SAFETY: These kernel32 declarations match the documented Windows ABI.
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetLogicalProcessorInformationEx(
        relationship: u32,
        buffer: *mut c_void,
        length: *mut u32,
    ) -> i32;
    fn GetActiveProcessorCount(group: u16) -> u32;
}

/// A logical processor mask within one Windows processor group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GroupMask {
    pub group: u16,
    pub mask: usize,
}

/// A physical core and the logical processors that share it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhysicalCore {
    pub masks: Vec<GroupMask>,
}

impl PhysicalCore {
    /// True if more than one active logical processor shares this core.
    pub fn has_smt(&self) -> bool {
        self.masks
            .iter()
            .map(|mask| mask.mask.count_ones())
            .sum::<u32>()
            > 1
    }
}

/// One shared L3 domain (a CCX on Zen 2). The physical core indices refer to
/// `CpuTopology::physical_cores`; group masks retain the OS processor IDs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CcxGroup {
    pub masks: Vec<GroupMask>,
    pub physical_core_indices: Vec<usize>,
}

/// Missing physical-core or L3 information is represented by empty lists and
/// explanatory warnings. Only the logical count is available as a fallback.
#[derive(Debug, Default)]
pub struct CpuTopology {
    pub physical_cores: Vec<PhysicalCore>,
    pub ccx_groups: Vec<CcxGroup>,
    pub logical_processor_count: Option<u32>,
    pub warnings: Vec<String>,
}

/// Discovers actual cores, sibling masks, and shared L3 cache domains. A failed
/// query does not invent physical core numbers or CCX groupings.
pub fn query_topology() -> CpuTopology {
    let mut topology = CpuTopology::default();
    match query_masks(RELATION_PROCESSOR_CORE) {
        Ok(masks) if !masks.is_empty() => {
            topology.physical_cores = masks
                .into_iter()
                .map(|masks| PhysicalCore { masks })
                .collect();
            topology.logical_processor_count = Some(
                topology
                    .physical_cores
                    .iter()
                    .flat_map(|core| &core.masks)
                    .map(|mask| mask.mask.count_ones())
                    .sum(),
            );
        }
        result => {
            topology.warnings.push(match result {
                Ok(_) => "Windows reported no physical cores".into(),
                Err(error) => format!("Physical core topology unavailable: {error}"),
            });
            // SAFETY: ALL_PROCESSOR_GROUPS is the documented all-groups selector.
            let count = unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) };
            if count == 0 {
                topology.warnings.push(format!(
                    "Logical processor count unavailable: {}",
                    io::Error::last_os_error()
                ));
            } else {
                topology.logical_processor_count = Some(count);
            }
        }
    }
    match query_masks(RELATION_CACHE) {
        Ok(masks) if !masks.is_empty() => {
            topology.ccx_groups = group_ccx(&topology.physical_cores, masks)
        }
        Ok(_) => topology
            .warnings
            .push("No shared unified L3 cache topology reported; CCX grouping unavailable".into()),
        Err(error) => topology
            .warnings
            .push(format!("CCX grouping unavailable: {error}")),
    }
    topology
}

fn group_ccx(cores: &[PhysicalCore], domains: Vec<Vec<GroupMask>>) -> Vec<CcxGroup> {
    domains
        .into_iter()
        .map(|masks| {
            let physical_core_indices = cores
                .iter()
                .enumerate()
                .filter_map(|(index, core)| {
                    core.masks
                        .iter()
                        .any(|sibling| {
                            masks.iter().any(|domain| {
                                sibling.group == domain.group && sibling.mask & domain.mask != 0
                            })
                        })
                        .then_some(index)
                })
                .collect();
            CcxGroup {
                masks,
                physical_core_indices,
            }
        })
        .collect()
}

fn query_masks(relationship: u32) -> io::Result<Vec<Vec<GroupMask>>> {
    let mut length = 0;
    let buffer = ptr::null_mut();
    // SAFETY: A null buffer and zero capacity request the required byte length.
    let result = unsafe { GetLogicalProcessorInformationEx(relationship, buffer, &mut length) };
    if result != 0 {
        return Err(invalid_record("unexpected empty topology query"));
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER) {
        return Err(error);
    }
    // Retry if processors are hot-added between the size query and the read.
    for _ in 0..3 {
        if length == 0 {
            return Err(invalid_record("zero topology buffer length"));
        }
        // usize storage provides the alignment required by GROUP_AFFINITY and
        // the union in SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX.
        let mut storage = vec![0usize; (length as usize).div_ceil(size_of::<usize>())];
        let capacity = length;
        // SAFETY: The aligned writable storage covers the advertised byte length.
        let result = unsafe {
            GetLogicalProcessorInformationEx(relationship, storage.as_mut_ptr().cast(), &mut length)
        };
        if result != 0 {
            if length > capacity {
                return Err(invalid_record("topology query exceeded buffer length"));
            }
            let data = storage.as_ptr().cast::<u8>();
            // SAFETY: Storage is fully initialized, aligned, and contains at least length bytes.
            let bytes = unsafe { slice::from_raw_parts(data, length as usize) };
            return parse_masks(bytes, relationship);
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER) {
            return Err(error);
        }
    }
    Err(io::Error::from_raw_os_error(ERROR_INSUFFICIENT_BUFFER))
}

fn invalid_record(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn field<const N: usize>(bytes: &[u8], offset: usize) -> io::Result<[u8; N]> {
    bytes
        .get(offset..offset + N)
        .and_then(|field| field.try_into().ok())
        .ok_or_else(|| invalid_record("truncated topology field"))
}

fn parse_masks(mut bytes: &[u8], relationship: u32) -> io::Result<Vec<Vec<GroupMask>>> {
    let mut groups = Vec::new();
    while !bytes.is_empty() {
        // Every record starts with Relationship (DWORD) and Size (DWORD).
        let kind = u32::from_ne_bytes(field(bytes, 0)?);
        let size = u32::from_ne_bytes(field(bytes, 4)?) as usize;
        if size < 8 || size > bytes.len() {
            return Err(invalid_record("invalid topology record size"));
        }
        let record = &bytes[..size];
        if kind == relationship {
            let layout = match kind {
                // PROCESSOR_RELATIONSHIP: Flags, EfficiencyClass, Reserved[20], GroupCount, GroupMask[].
                RELATION_PROCESSOR_CORE => Some((30, 32, false)),
                // CACHE_RELATIONSHIP: Level, Associativity, LineSize, CacheSize,
                // Type, Reserved[18], GroupCount, GroupMasks[]. CacheUnified=0.
                RELATION_CACHE
                    if field::<1>(record, 8)?[0] == 3
                        && u32::from_ne_bytes(field(record, 16)?) == 0 =>
                {
                    Some((38, 40, true))
                }
                _ => None,
            };
            if let Some((count_offset, masks_offset, legacy_cache)) = layout {
                let count = usize::from(u16::from_ne_bytes(field(record, count_offset)?));
                // Older CACHE_RELATIONSHIP layouts have Reserved[20] and one
                // GroupMask at the same offset, with no GroupCount field.
                let count = if legacy_cache && count == 0 { 1 } else { count };
                let stride = size_of::<usize>() + 8; // KAFFINITY, Group, Reserved[3]
                if count == 0 || masks_offset + count * stride > size {
                    return Err(invalid_record("invalid topology group count"));
                }
                let mut masks = Vec::with_capacity(count);
                for index in 0..count {
                    let offset = masks_offset + index * stride;
                    let mask = usize::from_ne_bytes(field(record, offset)?);
                    let group = u16::from_ne_bytes(field(record, offset + size_of::<usize>())?);
                    if mask == 0 {
                        return Err(invalid_record("empty topology processor mask"));
                    }
                    masks.push(GroupMask { group, mask });
                }
                groups.push(masks);
            }
        }
        bytes = &bytes[size..];
    }
    Ok(groups)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(kind: u32, level: u8, masks: &[GroupMask], legacy: bool) -> Vec<u8> {
        let offset = if kind == RELATION_CACHE { 40 } else { 32 };
        let stride = size_of::<usize>() + 8;
        let size = offset + stride * masks.len();
        let mut bytes = vec![0; size];
        bytes[..4].copy_from_slice(&kind.to_ne_bytes());
        bytes[4..8].copy_from_slice(&(size as u32).to_ne_bytes());
        bytes[8] = level;
        if !legacy {
            bytes[offset - 2..offset].copy_from_slice(&(masks.len() as u16).to_ne_bytes());
        }
        for (index, mask) in masks.iter().enumerate() {
            let start = offset + index * stride;
            bytes[start..start + size_of::<usize>()].copy_from_slice(&mask.mask.to_ne_bytes());
            bytes[start + size_of::<usize>()..start + size_of::<usize>() + 2]
                .copy_from_slice(&mask.group.to_ne_bytes());
        }
        bytes
    }

    #[test]
    fn discovers_nonadjacent_smt_and_group_aware_l3_domains() {
        let first = GroupMask {
            group: 0,
            mask: 0b0101,
        };
        let second = GroupMask {
            group: 0,
            mask: 0b1010,
        };
        let third = GroupMask {
            group: 1,
            mask: 0b0101,
        };
        let core_records = [first, second, third]
            .map(|mask| record(RELATION_PROCESSOR_CORE, 0, &[mask], false))
            .concat();
        let cores: Vec<_> = parse_masks(&core_records, RELATION_PROCESSOR_CORE)
            .unwrap()
            .into_iter()
            .map(|masks| PhysicalCore { masks })
            .collect();
        assert_eq!(cores[0].masks, [first]);
        assert!(cores.iter().all(PhysicalCore::has_smt));
        let cache_records = [
            record(RELATION_CACHE, 2, &[first], false), // L2 ignored
            record(RELATION_CACHE, 3, &[first, third], false), // variable-length L3 record
            record(RELATION_CACHE, 3, &[second], true), // older single-group cache layout
        ]
        .concat();
        let groups = group_ccx(&cores, parse_masks(&cache_records, RELATION_CACHE).unwrap());
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].masks, [first, third]);
        assert_eq!(groups[0].physical_core_indices, [0, 2]);
        assert_eq!(groups[1].masks, [second]);
        assert_eq!(groups[1].physical_core_indices, [1]);
        assert!(!PhysicalCore {
            masks: vec![GroupMask { group: 0, mask: 1 }]
        }
        .has_smt());
    }

    #[test]
    fn rejects_truncated_and_invalid_records() {
        let mut bytes = record(
            RELATION_PROCESSOR_CORE,
            0,
            &[GroupMask { group: 0, mask: 1 }],
            false,
        );
        assert!(parse_masks(&bytes[..bytes.len() - 1], RELATION_PROCESSOR_CORE).is_err());
        bytes[30..32].copy_from_slice(&2u16.to_ne_bytes());
        assert!(parse_masks(&bytes, RELATION_PROCESSOR_CORE).is_err());
        bytes[4..8].fill(0);
        assert!(parse_masks(&bytes, RELATION_PROCESSOR_CORE).is_err());
    }

    #[test]
    fn queries_live_windows_topology() {
        let topology = query_topology();
        assert!(topology
            .logical_processor_count
            .is_some_and(|count| count > 0));
        // A live Windows 11 host must provide core masks; L3 can legitimately
        // be absent on e.g. a virtual machine.
        assert!(
            !topology.physical_cores.is_empty(),
            "{:?}",
            topology.warnings
        );
        assert!(topology
            .physical_cores
            .iter()
            .all(|core| !core.masks.is_empty()));
        if topology.ccx_groups.is_empty() {
            assert!(!topology.warnings.is_empty());
        } else {
            assert!(topology
                .ccx_groups
                .iter()
                .all(|group| !group.masks.is_empty() && !group.physical_core_indices.is_empty()));
        }
    }
}
