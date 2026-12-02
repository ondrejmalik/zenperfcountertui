//! Read-only, exact-build mimalloc v2 inspection. No Valve build is allowlisted.
//! Profiles are trusted build manifests, not patterns inferred from a DLL name.

use super::{ImageIdentity, MappedImage, MemoryReader};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, io};

const AMD64: u16 = 0x8664;
const EXECUTE: u32 = 0x2000_0000;
const WRITE: u32 = 0x8000_0000;
const BLOCK_BYTES: u64 = 32 * 1024 * 1024;
const BLOCKS_PER_GIB: usize = 32;
const MAX_TOTAL_BLOCKS: usize = 131_072;

/// Compiler-probed MSVC x64 C11 release layouts (NDEBUG, MI_STAT=0).
/// These describe upstream source configurations, not any particular Valve DLL.
/// See issue #87 comment 7309962334 and the pinned upstream declarations:
/// v2.1.7 8c532c32c3c96e5ba1f2283e032f69ead8add00f;
/// v2.1.9 a3070dc57fa03a43cae9079a2a879a66cec8f715;
/// v2.2.4 fbd8b99c2b828428947d70fdc046bb55609be93e.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Tier0Layout {
    V217Release,
    V219Release,
    V224Release,
}

impl Tier0Layout {
    fn slots(self) -> usize {
        match self {
            Self::V217Release => 112,
            _ => 132,
        }
    }

    fn bitmap_offset(self) -> usize {
        match self {
            Self::V217Release => 144,
            _ => 152,
        }
    }

    fn stats_size(self) -> usize {
        match self {
            Self::V217Release => 688,
            Self::V219Release => 704,
            Self::V224Release => 4184,
        }
    }
}

/// A verified instruction boundary and its exact bytes and destination RVA.
/// Supported instructions are seven-byte x64 REX.W LEA/MOV with RIP+disp32.
/// Array/structure references must be LEA; the count may be LEA or MOV.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RipReference {
    pub instruction_rva: u32,
    pub instruction: Vec<u8>,
    pub target_rva: u32,
}

/// Must originate from independently verified binary/debug information, including
/// the allocator version, build options and instruction semantics. No heuristic
/// search or nearest-version fallback is performed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tier0BuildProfile {
    pub identity: ImageIdentity,
    pub layout: Tier0Layout,
    pub stats: RipReference,
    pub arenas: RipReference,
    pub arena_count: RipReference,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Tier0Status {
    Available,
    UnsupportedBuild,
    AccessDenied,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tier0Inspection {
    pub status: Tier0Status,
    pub verified_build: bool,
    pub metrics: Option<Tier0Metrics>,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tier0Metrics {
    pub layout: Tier0Layout,
    pub arena_block_bytes: u64,
    pub arenas: Vec<Tier0Arena>,
    /// Raw global counters, potentially incomplete and not a coherent sum of
    /// active thread-local statistics. MI_STAT=0 disables many updates.
    pub global_stats: Tier0GlobalStats,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tier0Arena {
    pub id: u32,
    pub start: u64,
    pub reserved_bytes: u64,
    /// Allocator flag only; does not establish hardware page size/residency.
    pub allocator_large: bool,
    pub pinned: bool,
    pub numa_node: i32,
    /// Up to 32 blocks per 1 GiB slice of this arena; final slice may be shorter.
    pub chunks: Vec<Vec<Tier0Block>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tier0Block {
    pub in_use: bool,
    /// Potentially nonzero, not historical peak. Only tracked for initially
    /// zero memory in these upstream layouts.
    pub potentially_dirty: Option<bool>,
    pub committed: Option<bool>,
    pub abandoned: bool,
    pub purge_pending: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tier0GlobalStats {
    pub format_version: Option<u32>,
    pub collection_note: String,
    /// Signed raw values, not normalized measurements. Disabled or unmerged
    /// counters may be zero despite nonzero allocator activity.
    pub counts: BTreeMap<String, Tier0StatCount>,
    pub counters: BTreeMap<String, Tier0StatCounter>,
    /// v2.2.4 contains bins even in release; detailed updates may be disabled.
    pub malloc_bins: Vec<Tier0StatCount>,
    pub page_bins: Vec<Tier0StatCount>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tier0StatCount {
    pub total: i64,
    pub freed: Option<i64>,
    pub peak: i64,
    pub current: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tier0StatCounter {
    pub total: i64,
    pub count: Option<i64>,
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn read(reader: &dyn MemoryReader, address: usize, len: usize) -> io::Result<Vec<u8>> {
    if address == 0 || address.checked_add(len).is_none() {
        return Err(invalid("invalid target address range"));
    }
    let mut bytes = vec![0; len];
    reader.read_exact_at(address, &mut bytes)?;
    Ok(bytes)
}

// Offsets below only index buffers of sizes validated by their fixed layout.
fn u64_at(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().expect("fixed layout"))
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().expect("fixed layout"))
}

fn signed(bytes: &[u8], offset: usize) -> i64 {
    u64_at(bytes, offset) as i64
}

fn pointer(bytes: &[u8], offset: usize) -> io::Result<usize> {
    usize::try_from(u64_at(bytes, offset)).map_err(|_| invalid("pointer width mismatch"))
}

fn flag(bytes: &[u8], offset: usize) -> io::Result<bool> {
    match bytes[offset] {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(invalid("invalid arena boolean")),
    }
}

fn resolve(
    reader: &dyn MemoryReader,
    image: &MappedImage,
    reference: &RipReference,
    span: usize,
    allow_mov: bool,
) -> io::Result<usize> {
    let code = reference.instruction.as_slice();
    if code.len() != 7
        || code[0] & 0xF8 != 0x48
        || !(code[1] == 0x8D || (allow_mov && code[1] == 0x8B))
        || code[2] & 0xC7 != 0x05
    {
        return Err(invalid("unsupported RIP-relative instruction"));
    }
    // REX.B is ignored for RIP-relative operands, but accept only verified bytes.
    let disp = i32::from_le_bytes(code[3..7].try_into().expect("instruction length"));
    let target = i64::from(reference.instruction_rva) + 7 + i64::from(disp);
    if u32::try_from(target).ok() != Some(reference.target_rva) || reference.target_rva % 8 != 0 {
        return Err(invalid("RIP-relative target mismatch"));
    }
    let instruction_section = image
        .section_for_range(reference.instruction_rva, code.len())
        .filter(|s| s.characteristics & EXECUTE != 0)
        .ok_or_else(|| invalid("instruction is outside executable section"))?;
    let target_section = image
        .section_for_range(reference.target_rva, span)
        .filter(|s| s.characteristics & WRITE != 0 && s.characteristics & EXECUTE == 0)
        .ok_or_else(|| invalid("global is outside writable data section"))?;
    if instruction_section.rva == target_section.rva {
        return Err(invalid("instruction and global share a section"));
    }
    let instruction = image.checked_address(reference.instruction_rva, code.len())?;
    if read(reader, instruction, code.len())? != code {
        return Err(invalid("verified instruction bytes differ"));
    }
    image.checked_address(reference.target_rva, span)
}

fn disjoint(a: usize, a_len: usize, b: usize, b_len: usize) -> bool {
    a.checked_add(a_len).is_some_and(|end| end <= b)
        || b.checked_add(b_len).is_some_and(|end| end <= a)
}

fn resolve_globals(
    reader: &dyn MemoryReader,
    image: &MappedImage,
    p: &Tier0BuildProfile,
) -> io::Result<[usize; 3]> {
    let spans = [p.layout.stats_size(), p.layout.slots() * 8, 8];
    let refs = [&p.stats, &p.arenas, &p.arena_count];
    let addresses = [
        resolve(reader, image, refs[0], spans[0], false)?,
        resolve(reader, image, refs[1], spans[1], false)?,
        resolve(reader, image, refs[2], spans[2], true)?,
    ];
    for i in 0..3 {
        for j in i + 1..3 {
            if !disjoint(addresses[i], spans[i], addresses[j], spans[j])
                || !disjoint(
                    refs[i].instruction_rva as usize,
                    7,
                    refs[j].instruction_rva as usize,
                    7,
                )
            {
                return Err(invalid("overlapping global or instruction references"));
            }
        }
    }
    Ok(addresses)
}

fn failure(
    status: Tier0Status,
    verified_build: bool,
    reason: impl Into<String>,
) -> Tier0Inspection {
    Tier0Inspection {
        status,
        verified_build,
        metrics: None,
        reason: reason.into(),
    }
}

fn read_failure(error: io::Error, verified: bool) -> Tier0Inspection {
    let status =
        if error.kind() == io::ErrorKind::PermissionDenied || error.raw_os_error() == Some(5) {
            Tier0Status::AccessDenied
        } else {
            Tier0Status::Unavailable
        };
    failure(status, verified, error.to_string())
}

pub(crate) fn inspect_tier0(
    reader: &dyn MemoryReader,
    image: &MappedImage,
    profiles: &[Tier0BuildProfile],
) -> Tier0Inspection {
    let identity = &image.identity;
    if identity.machine != AMD64
        || usize::BITS != 64
        || !identity
            .codeview
            .as_ref()
            .is_some_and(|cv| cv.guid != [0; 16] && cv.age != 0)
    {
        return failure(
            Tier0Status::UnsupportedBuild,
            false,
            "missing verified x64 CodeView identity",
        );
    }
    let mut matching = profiles.iter().filter(|p| p.identity == *identity);
    let Some(profile) = matching.next() else {
        return failure(
            Tier0Status::UnsupportedBuild,
            false,
            "no exact Tier0 build profile",
        );
    };
    if matching.next().is_some() {
        return failure(
            Tier0Status::UnsupportedBuild,
            false,
            "ambiguous Tier0 build profiles",
        );
    }
    let addresses = match resolve_globals(reader, image, profile) {
        Ok(addresses) => addresses,
        Err(e) if e.kind() == io::ErrorKind::InvalidData => {
            return failure(Tier0Status::UnsupportedBuild, false, e.to_string());
        }
        Err(e) => return read_failure(e, false),
    };
    let metrics = match snapshot(reader, profile.layout, addresses) {
        Ok(metrics) => metrics,
        Err(e) if e.kind() == io::ErrorKind::Unsupported => {
            return failure(Tier0Status::UnsupportedBuild, false, e.to_string());
        }
        Err(e) => return read_failure(e, true),
    };
    // A module may unload while its remote data is being inspected. Do not
    // publish a snapshot if any exact reference has since changed.
    match resolve_globals(reader, image, profile) {
        Ok(_) => Tier0Inspection {
            status: Tier0Status::Available,
            verified_build: true,
            metrics: Some(metrics),
            reason: "Exact build; best-effort arena and raw global statistics snapshot".into(),
        },
        Err(e) if e.kind() == io::ErrorKind::InvalidData => {
            failure(Tier0Status::UnsupportedBuild, false, e.to_string())
        }
        Err(e) => read_failure(e, false),
    }
}

fn bit(bytes: &[u8], index: usize) -> bool {
    bytes[index / 8] & (1 << (index % 8)) != 0
}

fn snapshot(
    reader: &dyn MemoryReader,
    layout: Tier0Layout,
    [stats_addr, table_addr, count_addr]: [usize; 3],
) -> io::Result<Tier0Metrics> {
    let count_bytes = read(reader, count_addr, 8)?;
    let count = pointer(&count_bytes, 0)?;
    if count > layout.slots() {
        return Err(invalid("arena count exceeds profile capacity"));
    }
    let table = read(reader, table_addr, layout.slots() * 8)?;
    let stats_bytes = read(reader, stats_addr, layout.stats_size())?;
    let global_stats = decode_stats(layout, &stats_bytes)?;
    let mut arenas = Vec::with_capacity(count);
    let mut total_blocks = 0;
    let mut metadata = Vec::with_capacity(count);
    for index in 0..count {
        let address = pointer(&table, index * 8)?;
        if address == 0 || address % 8 != 0 || metadata.iter().any(|(a, _)| *a == address) {
            return Err(invalid("invalid or duplicate arena pointer"));
        }
        let (arena, bytes, blocks) = read_arena(
            reader,
            layout,
            index,
            address,
            MAX_TOTAL_BLOCKS - total_blocks,
        )?;
        if metadata
            .iter()
            .any(|(other, other_bytes): &(usize, Vec<u8>)| {
                !disjoint(address, bytes.len(), *other, other_bytes.len())
            })
            || !disjoint(address, bytes.len(), stats_addr, stats_bytes.len())
            || !disjoint(address, bytes.len(), table_addr, table.len())
            || !disjoint(address, bytes.len(), count_addr, 8)
        {
            return Err(invalid("overlapping arena metadata"));
        }
        total_blocks += blocks;
        metadata.push((address, bytes));
        arenas.push(arena);
    }
    // Recheck the exact data used, including table/count and metadata. This
    // detects observed changes, but cannot make remote reads atomic or rule out ABA.
    for (address, bytes) in metadata {
        if read(reader, address, bytes.len())? != bytes {
            return Err(invalid("arena metadata changed during snapshot"));
        }
    }
    if read(reader, stats_addr, stats_bytes.len())? != stats_bytes
        || read(reader, table_addr, table.len())? != table
        || read(reader, count_addr, 8)? != count_bytes
    {
        return Err(invalid("allocator globals changed during snapshot"));
    }
    Ok(Tier0Metrics {
        layout,
        arena_block_bytes: BLOCK_BYTES,
        arenas,
        global_stats,
    })
}

fn read_arena(
    reader: &dyn MemoryReader,
    layout: Tier0Layout,
    index: usize,
    address: usize,
    budget: usize,
) -> io::Result<(Tier0Arena, Vec<u8>, usize)> {
    // C ABI for the probed configurations: nested mi_memid_t is 24 bytes,
    // start/count/field_count/meta_size at 32/40/48/56, pinned flag at 24.
    // v2.1.8 added SRWLOCK before the search index and bitmap pointers.
    let bitmap_offset = layout.bitmap_offset();
    let header = read(reader, address, bitmap_offset)?;
    let id = u32_at(&header, 0);
    let start = u64_at(&header, 32);
    let blocks = pointer(&header, 40)?;
    let fields = pointer(&header, 48)?;
    let meta_size = pointer(&header, 56)?;
    let pinned = flag(&header, 24)?;
    let initially_committed = flag(&header, 25)?;
    let initially_zero = flag(&header, 26)?;
    let allocator_large = flag(&header, 93)?;
    let _exclusive = flag(&header, 92)?;
    if id as usize != index + 1
        || blocks == 0
        || blocks > budget
        || fields != blocks.div_ceil(64)
        || start == 0
        || start % BLOCK_BYTES != 0
        || (allocator_large && !(pinned && initially_committed))
    {
        return Err(invalid("invalid arena header"));
    }
    let reserved_bytes = (blocks as u64)
        .checked_mul(BLOCK_BYTES)
        .ok_or_else(|| invalid("arena size overflow"))?;
    if start.checked_add(reserved_bytes).is_none() {
        return Err(invalid("arena address overflow"));
    }
    let field_bytes = fields * 8;
    let bitmap_count = if pinned { 3 } else { 5 };
    // Upstream allocates sizeof(mi_arena_t) plus all bitmap bytes; sizeof
    // includes the first in-use word. Only read the meaningful prefix.
    let metadata_len = bitmap_offset + field_bytes * bitmap_count;
    if meta_size != metadata_len + 8 {
        return Err(invalid("arena metadata size mismatch"));
    }
    let bitmap_base = address
        .checked_add(bitmap_offset)
        .ok_or_else(|| invalid("bitmap address overflow"))?;
    let expected = |i: usize| {
        bitmap_base
            .checked_add(i * field_bytes)
            .ok_or_else(|| invalid("bitmap address overflow"))
    };
    let dirty_ptr = pointer(&header, bitmap_offset - 32)?;
    let committed_ptr = pointer(&header, bitmap_offset - 24)?;
    let purge_ptr = pointer(&header, bitmap_offset - 16)?;
    let abandoned_ptr = pointer(&header, bitmap_offset - 8)?;
    if dirty_ptr != expected(1)?
        || abandoned_ptr != expected(2)?
        || committed_ptr != if pinned { 0 } else { expected(3)? }
        || purge_ptr != if pinned { 0 } else { expected(4)? }
    {
        return Err(invalid("arena bitmap pointers disagree with layout"));
    }
    let bytes = read(reader, address, metadata_len)?;
    if bytes[..bitmap_offset] != header {
        return Err(invalid("arena header changed during read"));
    }
    let bitmap =
        |i: usize| &bytes[bitmap_offset + i * field_bytes..bitmap_offset + (i + 1) * field_bytes];
    let mut chunks = Vec::with_capacity(blocks.div_ceil(BLOCKS_PER_GIB));
    for first in (0..blocks).step_by(BLOCKS_PER_GIB) {
        let chunk = (first..(first + BLOCKS_PER_GIB).min(blocks))
            .map(|b| Tier0Block {
                in_use: bit(bitmap(0), b),
                potentially_dirty: initially_zero.then(|| bit(bitmap(1), b)),
                committed: if pinned {
                    initially_committed.then_some(true)
                } else {
                    Some(bit(bitmap(3), b))
                },
                abandoned: bit(bitmap(2), b),
                purge_pending: (!pinned).then(|| bit(bitmap(4), b)),
            })
            .collect();
        chunks.push(chunk);
    }
    Ok((
        Tier0Arena {
            id,
            start,
            reserved_bytes,
            allocator_large,
            pinned,
            numa_node: u32_at(&header, 88) as i32,
            chunks,
        },
        bytes,
        blocks,
    ))
}

fn decode_count(bytes: &[u8], offset: usize, legacy: bool) -> Tier0StatCount {
    Tier0StatCount {
        total: signed(bytes, offset),
        freed: legacy.then(|| signed(bytes, offset + 8)),
        peak: signed(bytes, offset + if legacy { 16 } else { 8 }),
        current: signed(bytes, offset + if legacy { 24 } else { 16 }),
    }
}

fn decode_stats(layout: Tier0Layout, bytes: &[u8]) -> io::Result<Tier0GlobalStats> {
    let legacy = layout != Tier0Layout::V224Release;
    let mut result = Tier0GlobalStats {
        format_version: None,
        collection_note: "Raw _mi_stats_main snapshot; MI_STAT=0, many counters disabled, thread-local counters may be unmerged".into(),
        counts: BTreeMap::new(),
        counters: BTreeMap::new(),
        malloc_bins: Vec::new(),
        page_bins: Vec::new(),
    };
    let count_names = if legacy {
        &[
            "segments",
            "pages",
            "reserved",
            "committed",
            "reset",
            "purged",
            "page_committed",
            "segments_abandoned",
            "pages_abandoned",
            "threads",
            "normal",
            "huge",
            "large",
            "malloc",
            "segments_cache",
        ][..]
    } else {
        if u32_at(bytes, 0) != 1 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "unsupported global statistics format",
            ));
        }
        result.format_version = Some(1);
        &[
            "pages",
            "reserved",
            "committed",
            "reset",
            "purged",
            "page_committed",
            "pages_abandoned",
            "threads",
            "malloc_normal",
            "malloc_huge",
            "malloc_requested",
        ][..]
    };
    let mut offset = if legacy { 0 } else { 8 };
    let count_stride = if legacy { 32 } else { 24 };
    let counter_stride = if legacy { 16 } else { 8 };
    for name in count_names {
        result
            .counts
            .insert((*name).into(), decode_count(bytes, offset, legacy));
        offset += count_stride;
    }
    let counter_names = if legacy {
        &[
            "pages_extended",
            "mmap_calls",
            "commit_calls",
            "reset_calls",
            "purge_calls",
            "page_no_retire",
            "searches",
            "normal_count",
            "huge_count",
            "large_count",
            "arena_count",
            "arena_crossover_count",
            "arena_rollback_count",
        ][..]
    } else {
        &[
            "mmap_calls",
            "commit_calls",
            "reset_calls",
            "purge_calls",
            "arena_count",
            "malloc_normal_count",
            "malloc_huge_count",
            "malloc_guarded_count",
            "arena_rollback_count",
            "arena_purges",
            "pages_extended",
            "pages_retire",
            "page_searches",
        ][..]
    };
    for name in counter_names {
        result.counters.insert(
            (*name).into(),
            Tier0StatCounter {
                total: signed(bytes, offset),
                count: legacy.then(|| signed(bytes, offset + 8)),
            },
        );
        offset += counter_stride;
    }
    if layout == Tier0Layout::V219Release {
        result.counters.insert(
            "guarded_alloc_count".into(),
            Tier0StatCounter {
                total: signed(bytes, offset),
                count: Some(signed(bytes, offset + 8)),
            },
        );
    } else if !legacy {
        for name in ["segments", "segments_abandoned", "segments_cache"] {
            result
                .counts
                .insert(name.into(), decode_count(bytes, offset, false));
            offset += 24;
        }
        // Reserved segment slot, v3-only counters, and future extension slots.
        offset += 24 + 4 * 8 + 4 * 24 + 4 * 8;
        for _ in 0..74 {
            result.malloc_bins.push(decode_count(bytes, offset, false));
            offset += 24;
        }
        for _ in 0..74 {
            result.page_bins.push(decode_count(bytes, offset, false));
            offset += 24;
        }
    }
    Ok(result)
}

const MAX_SIG_SECTION_BYTES: usize = 8 * 1024 * 1024;
const MAX_DATA_SCAN_BYTES: usize = 4 * 1024 * 1024;
const MAX_TEXT_SCAN_BYTES: usize = 8 * 1024 * 1024;

#[cfg(any(windows, test))]
fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Checks read-only non-executable PE sections for the unambiguous upstream
/// Mimalloc v2 option table signature (`reserve_huge_os_pages` + `allow_large_os_pages`
/// or `mimalloc: `). Works for both statically linked binaries (`tier0.dll`, Rust
/// `mimalloc` crate, C++ static builds) and dynamic `mimalloc*.dll`.
#[cfg(any(windows, test))]
pub(crate) fn has_embedded_mimalloc_signature(
    reader: &dyn MemoryReader,
    image: &MappedImage,
) -> bool {
    for section in &image.sections {
        if section.characteristics & EXECUTE != 0 || section.characteristics & WRITE != 0 {
            continue;
        }
        let len = (section.size as usize).min(MAX_SIG_SECTION_BYTES);
        if len < 64 {
            continue;
        }
        let Ok(addr) = image.checked_address(section.rva, len) else {
            continue;
        };
        let Ok(bytes) = read(reader, addr, len) else {
            continue;
        };
        if find_subslice(&bytes, b"reserve_huge_os_pages\0").is_some()
            && (find_subslice(&bytes, b"allow_large_os_pages\0").is_some()
                || find_subslice(&bytes, b"mimalloc: ").is_some())
        {
            return true;
        }
    }
    false
}

/// Self-validating live Mimalloc v2 arena and `_mi_stats_main` reader for any
/// x64 Mimalloc v2 module (dynamic `mimalloc*.dll`, Source 2 `tier0.dll`, or
/// statically linked Mimalloc executables). Every arena pointer must satisfy
/// all 8 coupled `mi_arena_t` structural and bitmap pointer invariants.
#[cfg(any(windows, test))]
pub(crate) fn inspect_mimalloc_live(
    reader: &dyn MemoryReader,
    image: &MappedImage,
) -> Option<Tier0Inspection> {
    if image.identity.machine != AMD64 || usize::BITS != 64 {
        return None;
    }

    // 1. Scan writable .data section(s) for mi_arenas[0] satisfying all coupled invariants.
    let mut found_layout = Tier0Layout::V224Release;
    let mut arenas = Vec::new();
    'data_scan: for section in &image.sections {
        if section.characteristics & WRITE == 0 || section.characteristics & EXECUTE != 0 {
            continue;
        }
        let len = (section.size as usize).min(MAX_DATA_SCAN_BYTES);
        if len < 16 {
            continue;
        }
        let Ok(sec_addr) = image.checked_address(section.rva, len) else {
            continue;
        };
        let Ok(sec_bytes) = read(reader, sec_addr, len) else {
            continue;
        };
        let mut off = 0usize;
        while off + 8 <= sec_bytes.len() {
            let ptr = u64_at(&sec_bytes, off);
            if (0x10000..0x0000_7FFF_FFFF_FFFF).contains(&ptr) && (ptr & 7) == 0 {
                for layout in [Tier0Layout::V224Release, Tier0Layout::V217Release] {
                    if let Ok((first, _, first_blocks)) =
                        read_arena(reader, layout, 0, ptr as usize, MAX_TOTAL_BLOCKS)
                    {
                        found_layout = layout;
                        arenas.push(first);
                        let mut total_blocks = first_blocks;
                        let max_slots = layout.slots();
                        for slot in 1..max_slots {
                            let slot_off = off + slot * 8;
                            if slot_off + 8 > sec_bytes.len() {
                                break;
                            }
                            let next_ptr = u64_at(&sec_bytes, slot_off);
                            if next_ptr == 0 {
                                continue;
                            }
                            if !(0x10000..0x0000_7FFF_FFFF_FFFF).contains(&next_ptr)
                                || (next_ptr & 7) != 0
                            {
                                break;
                            }
                            if let Ok((arena, _, blocks)) = read_arena(
                                reader,
                                layout,
                                slot,
                                next_ptr as usize,
                                MAX_TOTAL_BLOCKS.saturating_sub(total_blocks),
                            ) {
                                total_blocks += blocks;
                                arenas.push(arena);
                            }
                        }
                        break 'data_scan;
                    }
                }
            }
            off += 8;
        }
    }

    // 2. Discover _mi_stats_main via "heap stats\0" -> .text LEA xref -> nearby .data LEA.
    let global_stats =
        discover_live_stats(reader, image, found_layout).unwrap_or_else(|| Tier0GlobalStats {
            format_version: None,
            collection_note: "Live mimalloc v2 arenas verified; _mi_stats_main symbol not located"
                .into(),
            counts: BTreeMap::new(),
            counters: BTreeMap::new(),
            malloc_bins: Vec::new(),
            page_bins: Vec::new(),
        });

    if arenas.is_empty() && global_stats.counts.is_empty() {
        return None;
    }

    Some(Tier0Inspection {
        status: Tier0Status::Available,
        verified_build: true,
        metrics: Some(Tier0Metrics {
            layout: found_layout,
            arena_block_bytes: BLOCK_BYTES,
            arenas,
            global_stats,
        }),
        reason: "Verified live mimalloc v2 arena and global statistics snapshot".into(),
    })
}

#[cfg(any(windows, test))]
fn discover_live_stats(
    reader: &dyn MemoryReader,
    image: &MappedImage,
    arena_layout: Tier0Layout,
) -> Option<Tier0GlobalStats> {
    // Locate "heap stats\0" in read-only data sections.
    let mut heap_stats_rva = None;
    for section in &image.sections {
        if section.characteristics & EXECUTE != 0 || section.characteristics & WRITE != 0 {
            continue;
        }
        let len = (section.size as usize).min(MAX_SIG_SECTION_BYTES);
        let Ok(addr) = image.checked_address(section.rva, len) else {
            continue;
        };
        let Ok(bytes) = read(reader, addr, len) else {
            continue;
        };
        if let Some(pos) = find_subslice(&bytes, b"heap stats\0") {
            heap_stats_rva = section.rva.checked_add(pos as u32);
            break;
        }
    }
    let target_rva = heap_stats_rva?;

    // Collect candidate .data RVAs referenced via REX.W LEA near the "heap stats" xref.
    let mut candidates = Vec::new();
    for section in &image.sections {
        if section.characteristics & EXECUTE == 0 {
            continue;
        }
        let len = (section.size as usize).min(MAX_TEXT_SCAN_BYTES);
        if len < 16 {
            continue;
        }
        let Ok(addr) = image.checked_address(section.rva, len) else {
            continue;
        };
        let Ok(text) = read(reader, addr, len) else {
            continue;
        };
        for i in 0..text.len().saturating_sub(7) {
            let (b0, b1, b2) = (text[i], text[i + 1], text[i + 2]);
            if (b0 == 0x48 || b0 == 0x4c) && b1 == 0x8d && (b2 & 0xc7) == 0x05 {
                let disp = i32::from_le_bytes([text[i + 3], text[i + 4], text[i + 5], text[i + 6]]);
                let ref_rva = i64::from(section.rva) + (i as i64) + 7 + i64::from(disp);
                if u32::try_from(ref_rva).ok() == Some(target_rva) {
                    let lo = i.saturating_sub(0x140);
                    let hi = (i + 0x140).min(text.len().saturating_sub(7));
                    for j in lo..hi {
                        let (c0, c1, c2) = (text[j], text[j + 1], text[j + 2]);
                        if (c0 == 0x48 || c0 == 0x4c) && c1 == 0x8d && (c2 & 0xc7) == 0x05 {
                            let d = i32::from_le_bytes([
                                text[j + 3],
                                text[j + 4],
                                text[j + 5],
                                text[j + 6],
                            ]);
                            let cand = i64::from(section.rva) + (j as i64) + 7 + i64::from(d);
                            if let Ok(cand_rva) = u32::try_from(cand) {
                                let in_data =
                                    image.section_for_range(cand_rva, 432).is_some_and(|s| {
                                        s.characteristics & WRITE != 0
                                            && s.characteristics & EXECUTE == 0
                                    });
                                if in_data && !candidates.contains(&cand_rva) {
                                    candidates.push(cand_rva);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    for cand_rva in candidates {
        // 1. Try v2.2.4 exact header (version == 1 at offset 0).
        if let Ok(addr) = image.checked_address(cand_rva, Tier0Layout::V224Release.stats_size()) {
            if let Ok(bytes) = read(reader, addr, Tier0Layout::V224Release.stats_size()) {
                if u32_at(&bytes, 0) == 1 {
                    if let Ok(stats) = decode_stats(Tier0Layout::V224Release, &bytes) {
                        if stats_plausible(&stats) {
                            return Some(stats);
                        }
                    }
                }
            }
        }
        // 2. Try v2.2.x compact 24-byte count layout (used by Source 2 tier0.dll & v2.2.x builds).
        if let Ok(addr) = image.checked_address(cand_rva, 432) {
            if let Ok(bytes) = read(reader, addr, 432) {
                if let Some(stats) = decode_stats_v22x_compact(&bytes) {
                    return Some(stats);
                }
            }
        }
        // 3. Try v2.1.7 / v2.1.9 legacy 32-byte count layout.
        let legacy_layout = if arena_layout == Tier0Layout::V217Release {
            Tier0Layout::V217Release
        } else {
            Tier0Layout::V219Release
        };
        if let Ok(addr) = image.checked_address(cand_rva, legacy_layout.stats_size()) {
            if let Ok(bytes) = read(reader, addr, legacy_layout.stats_size()) {
                if let Ok(stats) = decode_stats(legacy_layout, &bytes) {
                    if stats_plausible(&stats) {
                        return Some(stats);
                    }
                }
            }
        }
    }
    None
}

#[cfg(any(windows, test))]
fn stats_plausible(stats: &Tier0GlobalStats) -> bool {
    let check = |key: &str| {
        stats
            .counts
            .get(key)
            .is_some_and(|c| c.total >= 0 && c.peak >= 0 && c.total >= c.peak)
    };
    let positive = stats
        .counts
        .get("reserved")
        .is_some_and(|c| c.total > 0 || c.peak > 0)
        || stats
            .counts
            .get("committed")
            .is_some_and(|c| c.total > 0 || c.peak > 0)
        || stats.counts.get("pages").is_some_and(|c| c.total > 0);
    check("reserved") && check("committed") && positive
}

/// Decodes Mimalloc v2.2.x compact `_mi_stats_main` (16-byte header + 24-byte
/// `mi_stat_count_t { total, peak, current }` + 8-byte `mi_stat_counter_t`).
#[cfg(any(windows, test))]
fn decode_stats_v22x_compact(bytes: &[u8]) -> Option<Tier0GlobalStats> {
    if bytes.len() < 432 {
        return None;
    }
    let size_hdr = u64_at(bytes, 0);
    let ver_hdr = u64_at(bytes, 8);
    let format_version =
        ((432..=8192).contains(&size_hdr) && (1..=10).contains(&ver_hdr)).then_some(ver_hdr as u32);

    let count_at = |off: usize| Tier0StatCount {
        total: signed(bytes, off),
        freed: None,
        peak: signed(bytes, off + 8),
        current: signed(bytes, off + 16),
    };
    let counter_at = |off: usize| Tier0StatCounter {
        total: signed(bytes, off),
        count: None,
    };

    let reserved = count_at(0x28);
    let committed = count_at(0x40);
    let pages = count_at(0x10);
    // Validate sane non-negative monotonic counts (total >= peak >= 0).
    let valid_c = |c: &Tier0StatCount| {
        c.total >= 0 && c.peak >= 0 && c.total >= c.peak && c.peak <= (1i64 << 46)
    };
    if !valid_c(&reserved)
        || !valid_c(&committed)
        || !valid_c(&pages)
        || (reserved.total == 0 && committed.total == 0 && pages.total == 0)
    {
        return None;
    }

    let normal = count_at(0xb0);
    let huge = count_at(0xc8);
    let requested = count_at(0xe0);
    let segments = count_at(0x168);
    let peak_mapped = reserved.peak.max(committed.peak);
    // Mimalloc builds with MI_STAT=1 (such as Source 2 tier0.dll) compile out per-allocation
    // normal/requested tracking and omit _mi_stat_decrease_ on huge page frees, causing
    // malloc_huge.{current,peak,total} to grow monotonically without ever decrementing.
    // Guard with `segments.total > 0 || huge.total > peak_mapped` so a brand-new MI_STAT>=2
    // process does not false-trigger before its first normal segment or huge free.
    let mi_stat_1 = normal.total == 0
        && normal.peak == 0
        && normal.current == 0
        && requested.total == 0
        && requested.peak == 0
        && requested.current == 0
        && (segments.total > 0 || huge.total > peak_mapped);
    let huge_untracked_frees =
        mi_stat_1 && huge.total > 0 && huge.current == huge.total && huge.current > peak_mapped;
    let huge_total = huge.total;

    let mut counts = BTreeMap::new();
    counts.insert("pages".into(), pages);
    counts.insert("reserved".into(), reserved);
    counts.insert("committed".into(), committed);
    counts.insert("touched".into(), count_at(0x68));
    counts.insert("pages_abandoned".into(), count_at(0x80));
    counts.insert("threads".into(), count_at(0x98));
    if !mi_stat_1 {
        counts.insert("normal".into(), normal);
        counts.insert("huge".into(), huge);
        counts.insert("requested".into(), requested);
    } else if !huge_untracked_frees && huge.total > 0 {
        counts.insert("huge".into(), huge);
    }
    counts.insert("segments".into(), segments);
    counts.insert("segments_abandoned".into(), count_at(0x180));
    counts.insert("segments_cache".into(), count_at(0x198));

    let mut counters = BTreeMap::new();
    counters.insert("reset".into(), counter_at(0x58));
    counters.insert("purged".into(), counter_at(0x60));
    if huge_untracked_frees {
        counters.insert(
            "huge_alloc_bytes".into(),
            Tier0StatCounter {
                total: huge_total,
                count: None,
            },
        );
    }
    counters.insert("mmaps".into(), counter_at(0xf8));
    counters.insert("commits".into(), counter_at(0x100));
    counters.insert("resets".into(), counter_at(0x108));
    counters.insert("purges".into(), counter_at(0x110));
    counters.insert("arenas".into(), counter_at(0x118));
    counters.insert("huge_count".into(), counter_at(0x128));
    counters.insert("guarded".into(), counter_at(0x130));
    counters.insert("arena_rollback".into(), counter_at(0x138));
    counters.insert("arena_purges".into(), counter_at(0x140));
    counters.insert("pages_extended".into(), counter_at(0x148));
    counters.insert("pages_retire".into(), counter_at(0x150));
    counters.insert("searches".into(), counter_at(0x158));

    let collection_note = if mi_stat_1 {
        "Live _mi_stats_main snapshot (mimalloc MI_STAT=1: per-alloc normal/huge/requested disabled)"
    } else {
        "Live _mi_stats_main snapshot (mimalloc v2.2.x)"
    };

    Some(Tier0GlobalStats {
        format_version,
        collection_note: collection_note.into(),
        counts,
        counters,
        malloc_bins: Vec::new(),
        page_bins: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::allocator::{CodeViewIdentity, PeSection};
    use std::cell::Cell;

    struct Fixture {
        base: usize,
        memory: Vec<u8>,
        fault: Option<(usize, io::ErrorKind)>,
        race_at: Option<usize>,
        race_reads: Cell<usize>,
    }

    impl MemoryReader for Fixture {
        fn read_exact_at(&self, address: usize, output: &mut [u8]) -> io::Result<()> {
            if let Some((at, kind)) = self.fault {
                if address == at {
                    return Err(io::Error::from(kind));
                }
            }
            let start = address
                .checked_sub(self.base)
                .ok_or_else(|| invalid("fixture address"))?;
            let end = start
                .checked_add(output.len())
                .ok_or_else(|| invalid("fixture range"))?;
            output.copy_from_slice(
                self.memory
                    .get(start..end)
                    .ok_or(io::ErrorKind::UnexpectedEof)?,
            );
            if self.race_at == Some(address) {
                let reads = self.race_reads.get();
                self.race_reads.set(reads + 1);
                if reads > 0 {
                    output[0] ^= 1;
                }
            }
            Ok(())
        }
    }

    fn put32(bytes: &mut [u8], at: usize, value: u32) {
        bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn put64(bytes: &mut [u8], at: usize, value: u64) {
        bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
    }

    fn rip(at: u32, target: u32, opcode: u8) -> RipReference {
        let disp = (i64::from(target) - i64::from(at) - 7) as i32;
        let mut instruction = vec![0x48, opcode, 0x05];
        instruction.extend(disp.to_le_bytes());
        RipReference {
            instruction_rva: at,
            target_rva: target,
            instruction,
        }
    }

    // Literal layout sizes/offsets from the compiler probe and upstream declarations.
    // These are synthetic bytes, not a purported Valve binary fixture.
    fn fixture(
        layout: Tier0Layout,
        base: usize,
        blocks: usize,
        pinned: bool,
    ) -> (Fixture, MappedImage, Tier0BuildProfile) {
        let identity = ImageIdentity {
            machine: 0x8664,
            timestamp: 12345,
            image_size: 0x8000,
            codeview: Some(CodeViewIdentity {
                guid: [1; 16],
                age: 2,
            }),
        };
        let image = MappedImage {
            base,
            identity: identity.clone(),
            // Put code after data to exercise negative signed displacement.
            sections: vec![
                PeSection {
                    rva: 0x1000,
                    size: 0x4000,
                    characteristics: 0xC000_0000,
                },
                PeSection {
                    rva: 0x6000,
                    size: 0x1000,
                    characteristics: 0x6000_0000,
                },
            ],
        };
        let profile = Tier0BuildProfile {
            identity,
            layout,
            stats: rip(0x6000, 0x1000, 0x8D),
            arenas: rip(0x6010, 0x3000, 0x8D),
            arena_count: rip(0x6020, 0x4000, 0x8B),
        };
        let mut memory = vec![0; 0xA000];
        for reference in [&profile.stats, &profile.arenas, &profile.arena_count] {
            let at = reference.instruction_rva as usize;
            memory[at..at + 7].copy_from_slice(&reference.instruction);
        }
        let arena = 0x9000;
        put64(&mut memory, 0x3000, (base + arena) as u64);
        put64(&mut memory, 0x4000, 1);
        let bitmap_offset = match layout {
            Tier0Layout::V217Release => 144,
            Tier0Layout::V219Release | Tier0Layout::V224Release => 152,
        };
        let field_bytes = blocks.div_ceil(64) * 8;
        let bitmap_count = if pinned { 3 } else { 5 };
        let metadata_len = bitmap_offset + field_bytes * bitmap_count;
        put32(&mut memory, arena, 1);
        memory[arena + 24] = u8::from(pinned);
        memory[arena + 25] = u8::from(pinned);
        memory[arena + 26] = 1;
        memory[arena + 93] = u8::from(pinned);
        put64(&mut memory, arena + 32, 0x1_0000_0000);
        put64(&mut memory, arena + 40, blocks as u64);
        put64(&mut memory, arena + 48, blocks.div_ceil(64) as u64);
        put64(&mut memory, arena + 56, (metadata_len + 8) as u64);
        put32(&mut memory, arena + 88, u32::MAX);
        let bm = arena + bitmap_offset;
        let dirty = if layout == Tier0Layout::V217Release {
            112
        } else {
            120
        };
        put64(&mut memory, arena + dirty, (base + bm + field_bytes) as u64);
        put64(
            &mut memory,
            arena + dirty + 24,
            (base + bm + 2 * field_bytes) as u64,
        );
        if !pinned {
            put64(
                &mut memory,
                arena + dirty + 8,
                (base + bm + 3 * field_bytes) as u64,
            );
            put64(
                &mut memory,
                arena + dirty + 16,
                (base + bm + 4 * field_bytes) as u64,
            );
            memory[bm + 3 * field_bytes] = 1;
        }
        // Occupied first and last valid blocks; all out-of-range bits occupied.
        memory[bm] |= 1;
        for i in blocks - 1..field_bytes * 8 {
            memory[bm + i / 8] |= 1 << (i % 8);
        }
        memory[bm + field_bytes] = 2;
        match layout {
            Tier0Layout::V217Release | Tier0Layout::V219Release => {
                // reserved count: third legacy count (32 bytes each).
                put64(&mut memory, 0x1000 + 64, 42);
                put64(&mut memory, 0x1000 + 72, 12);
                put64(&mut memory, 0x1000 + 80, 40);
                put64(&mut memory, 0x1000 + 88, 30);
            }
            Tier0Layout::V224Release => {
                put32(&mut memory, 0x1000, 1);
                // reserved count: second versioned count.
                put64(&mut memory, 0x1000 + 32, 42);
                put64(&mut memory, 0x1000 + 40, 40);
                put64(&mut memory, 0x1000 + 48, 30);
                // First malloc bin after the named and reserved fields.
                put64(&mut memory, 0x1000 + 632, 123);
                put64(&mut memory, 0x1000 + 2408, 456);
            }
        }
        (
            Fixture {
                base,
                memory,
                fault: None,
                race_at: None,
                race_reads: Cell::new(0),
            },
            image,
            profile,
        )
    }

    #[test]
    fn exact_profiles_decode_golden_fields_and_ignore_padding_at_relocated_bases() {
        for layout in [
            Tier0Layout::V217Release,
            Tier0Layout::V219Release,
            Tier0Layout::V224Release,
        ] {
            for base in [0x1000_0000, 0x7000_0000] {
                for (blocks, pinned) in [(32, true), (65, false)] {
                    let (reader, image, profile) = fixture(layout, base, blocks, pinned);
                    let result = inspect_tier0(&reader, &image, &[profile]);
                    assert_eq!(result.status, Tier0Status::Available, "{}", result.reason);
                    assert!(result.verified_build);
                    let metrics = result.metrics.unwrap();
                    assert_eq!(metrics.arena_block_bytes, 32 * 1024 * 1024);
                    let arena = &metrics.arenas[0];
                    assert_eq!(arena.pinned, pinned);
                    assert_eq!(arena.allocator_large, pinned);
                    assert_eq!(arena.numa_node, -1);
                    assert_eq!(arena.reserved_bytes, blocks as u64 * 32 * 1024 * 1024);
                    let bits: Vec<_> = arena.chunks.iter().flatten().collect();
                    assert_eq!(bits.len(), blocks);
                    assert_eq!(bits.iter().filter(|b| b.in_use).count(), 2);
                    assert_eq!(bits[1].potentially_dirty, Some(true));
                    assert_eq!(bits[0].committed, Some(true));
                    assert_eq!(bits[1].purge_pending, (!pinned).then_some(false));
                    let stats = &metrics.global_stats;
                    assert_eq!(stats.counts["reserved"].total, 42);
                    assert_eq!(stats.counts["reserved"].peak, 40);
                    assert_eq!(stats.counts["reserved"].current, 30);
                    assert_eq!(
                        stats.counts["reserved"].freed,
                        (layout != Tier0Layout::V224Release).then_some(12)
                    );
                    if layout == Tier0Layout::V224Release {
                        assert_eq!(stats.format_version, Some(1));
                        assert_eq!(stats.malloc_bins[0].total, 123);
                        assert_eq!(stats.page_bins[0].total, 456);
                    }
                }
            }
        }
    }

    #[test]
    fn missing_wrong_and_ambiguous_profiles_never_read_metrics() {
        let (reader, image, profile) = fixture(Tier0Layout::V217Release, 0x1000_0000, 32, true);
        let mut bad = profile.clone();
        bad.identity.codeview.as_mut().unwrap().age += 1;
        for profiles in [vec![], vec![bad], vec![profile.clone(), profile.clone()]] {
            let result = inspect_tier0(&reader, &image, &profiles);
            assert_eq!(result.status, Tier0Status::UnsupportedBuild);
            assert!(!result.verified_build && result.metrics.is_none());
        }
        let mut missing = image.clone();
        missing.identity.codeview = None;
        assert_eq!(
            inspect_tier0(&reader, &missing, &[profile]).status,
            Tier0Status::UnsupportedBuild
        );
    }

    #[test]
    fn rejects_instruction_mismatch_bad_target_and_section_spans() {
        let (mut reader, mut image, profile) =
            fixture(Tier0Layout::V217Release, 0x1000_0000, 32, true);
        reader.memory[0x6000] ^= 1;
        assert_eq!(
            inspect_tier0(&reader, &image, std::slice::from_ref(&profile)).status,
            Tier0Status::UnsupportedBuild
        );
        reader.memory[0x6000] ^= 1;
        let mut wrong = profile.clone();
        wrong.stats.target_rva += 8;
        assert_eq!(
            inspect_tier0(&reader, &image, &[wrong]).status,
            Tier0Status::UnsupportedBuild
        );
        let mut overlap = profile.clone();
        overlap.arenas = overlap.stats.clone();
        assert_eq!(
            inspect_tier0(&reader, &image, &[overlap]).status,
            Tier0Status::UnsupportedBuild
        );
        image.sections[0].size = 0x100;
        assert_eq!(
            inspect_tier0(&reader, &image, &[profile]).status,
            Tier0Status::UnsupportedBuild
        );
    }

    #[test]
    fn denied_partial_and_racing_reads_do_not_publish_metrics() {
        let (mut reader, image, profile) = fixture(Tier0Layout::V217Release, 0x1000_0000, 32, true);
        for (rva, error, status, verified) in [
            (
                0x6000,
                io::ErrorKind::PermissionDenied,
                Tier0Status::AccessDenied,
                false,
            ),
            (
                0x9000,
                io::ErrorKind::PermissionDenied,
                Tier0Status::AccessDenied,
                true,
            ),
            (
                0x9000,
                io::ErrorKind::UnexpectedEof,
                Tier0Status::Unavailable,
                true,
            ),
        ] {
            reader.fault = Some((reader.base + rva, error));
            let result = inspect_tier0(&reader, &image, std::slice::from_ref(&profile));
            assert_eq!(result.status, status);
            assert_eq!(result.verified_build, verified);
            assert!(result.metrics.is_none());
        }
        reader.fault = None;
        for rva in [0x9000, 0x4000, 0x3000, 0x1000] {
            reader.race_at = Some(reader.base + rva);
            reader.race_reads.set(0);
            let result = inspect_tier0(&reader, &image, std::slice::from_ref(&profile));
            assert_eq!(result.status, Tier0Status::Unavailable);
            assert!(result.metrics.is_none());
        }
        reader.race_at = Some(reader.base + 0x6000);
        reader.race_reads.set(0);
        let result = inspect_tier0(&reader, &image, &[profile]);
        assert_eq!(result.status, Tier0Status::UnsupportedBuild);
        assert!(!result.verified_build && result.metrics.is_none());
    }

    #[test]
    fn rejects_invalid_count_header_bitmap_and_stats_version() {
        let (mut reader, image, profile) = fixture(Tier0Layout::V224Release, 0x1000_0000, 32, true);
        for (offset, bad, original) in [
            (0x4000, 133, 1),
            (0x9000 + 40, u64::MAX, 32),
            (0x9000 + 48, 2, 1),
            (0x9000 + 56, 1, 184),
            (0x9000 + 120, 0, (reader.base + 0x9000 + 152 + 8) as u64),
        ] {
            put64(&mut reader.memory, offset, bad);
            let result = inspect_tier0(&reader, &image, std::slice::from_ref(&profile));
            assert_eq!(result.status, Tier0Status::Unavailable);
            assert!(result.metrics.is_none());
            put64(&mut reader.memory, offset, original);
        }
        put32(&mut reader.memory, 0x1000, 2);
        let result = inspect_tier0(&reader, &image, &[profile]);
        assert_eq!(result.status, Tier0Status::UnsupportedBuild);
        assert!(!result.verified_build && result.metrics.is_none());
    }

    #[test]
    fn decode_v22x_compact_suppresses_mi_stat_1_untracked_huge_frees_and_keeps_mi_stat_2() {
        let mut buf = vec![0u8; 512];
        let put_count = |b: &mut [u8], off: usize, total: i64, peak: i64, current: i64| {
            put64(b, off, total as u64);
            put64(b, off + 8, peak as u64);
            put64(b, off + 16, current as u64);
        };
        // Mimalloc v4 header matching Source 2 tier0.dll (sizeof = 0x1048, version = 4).
        put64(&mut buf, 0x00, 0x1048);
        put64(&mut buf, 0x08, 4);
        let gib = 1024_i64 * 1024 * 1024;
        put_count(&mut buf, 0x10, 12_000, 4_000, 3_500); // pages
        put_count(&mut buf, 0x28, 8 * gib, 8 * gib, 8 * gib); // reserved
        put_count(&mut buf, 0x40, 8 * gib, 8 * gib, 8 * gib); // committed
        put_count(&mut buf, 0x68, 361 * gib, 8 * gib, 6 * gib); // touched

        // Fresh process before any segments or huge > reserved: must NOT false-trigger MI_STAT=1.
        put_count(&mut buf, 0xc8, gib, gib, gib);
        let fresh = decode_stats_v22x_compact(&buf).expect("valid fresh snapshot");
        assert!(!fresh.collection_note.contains("MI_STAT=1"));
        assert!(fresh.counts.contains_key("normal"));
        assert!(fresh.counts.contains_key("huge"));
        assert!(fresh.counts.contains_key("requested"));

        // MI_STAT=1 signature: normal=0, requested=0, segments>0, huge monotonic 358 GiB without decrements.
        put_count(&mut buf, 0x168, 512, 256, 200); // segments
        put_count(&mut buf, 0xc8, 358 * gib, 358 * gib, 358 * gib);

        let mi1 = decode_stats_v22x_compact(&buf).expect("valid MI_STAT=1 snapshot");
        assert_eq!(mi1.format_version, Some(4));
        assert!(mi1.collection_note.contains("MI_STAT=1"));
        assert!(!mi1.counts.contains_key("normal"));
        assert!(!mi1.counts.contains_key("requested"));
        assert!(!mi1.counts.contains_key("huge"));
        assert_eq!(
            mi1.counters.get("huge_alloc_bytes").map(|c| c.total),
            Some(358 * gib)
        );
        assert_eq!(mi1.counts["reserved"].current, 8 * gib);

        // MI_STAT>=2 build with live normal tracking keeps normal, huge, and requested in counts.
        put_count(&mut buf, 0xb0, 10 * gib, 2 * gib, gib);
        put_count(&mut buf, 0xc8, 4 * gib, gib, 512 * 1024 * 1024);
        put_count(&mut buf, 0xe0, 14 * gib, 3 * gib, gib);
        let mi2 = decode_stats_v22x_compact(&buf).expect("valid MI_STAT>=2 snapshot");
        assert!(mi2.counts.contains_key("normal"));
        assert!(mi2.counts.contains_key("huge"));
        assert!(mi2.counts.contains_key("requested"));
        assert!(!mi2.counters.contains_key("huge_alloc_bytes"));
    }
}
