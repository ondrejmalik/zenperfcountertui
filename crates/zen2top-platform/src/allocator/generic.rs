//! Read-only live allocator evidence from mapped PE images.
//!
//! PE RVAs refer to the target's mapped image, never to offsets in a disk file.
//! Malformed or incomplete evidence cannot authorize a relaunch.

#[cfg(any(windows, test))]
mod pe {
    use super::super::{CodeViewIdentity, ImageIdentity, MappedImage, MemoryReader, PeSection};
    use std::{cell::Cell, io};

    const MAX_SECTIONS: usize = 96;
    const MAX_NAMES: usize = 65_536;
    const MAX_IMPORTS: usize = 16_384;
    const MAX_STRING: usize = 4096;
    const MAX_DEBUG_ENTRIES: usize = 128;

    pub(super) fn invalid(reason: &'static str) -> io::Error {
        io::Error::new(io::ErrorKind::InvalidData, reason)
    }

    fn u16_at(b: &[u8], at: usize) -> u16 {
        u16::from_le_bytes(b[at..at + 2].try_into().expect("fixed field"))
    }
    fn u32_at(b: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(b[at..at + 4].try_into().expect("fixed field"))
    }

    #[derive(Debug, Clone, Copy, Default)]
    struct Directory {
        rva: u32,
        size: u32,
    }

    pub(super) struct ParsedImage {
        pub image: MappedImage,
        pub is_dll: bool,
        width: usize,
        exports: Directory,
        imports: Directory,
        delay_imports: Directory,
    }

    /// Enforce one shared limit on both bytes and native read calls, including
    /// failed reads and reads made by the optional Tier0 decoder.
    pub(super) struct BudgetReader<'a> {
        inner: &'a dyn MemoryReader,
        bytes: Cell<usize>,
        calls: Cell<usize>,
    }

    impl<'a> BudgetReader<'a> {
        pub fn new(inner: &'a dyn MemoryReader) -> Self {
            Self {
                inner,
                bytes: Cell::new(64 * 1024 * 1024),
                calls: Cell::new(250_000),
            }
        }
    }

    impl MemoryReader for BudgetReader<'_> {
        fn read_exact_at(&self, address: usize, output: &mut [u8]) -> io::Result<()> {
            let bytes = self.bytes.get().checked_sub(output.len());
            let calls = self.calls.get().checked_sub(1);
            let (Some(bytes), Some(calls)) = (bytes, calls) else {
                return Err(invalid("live PE inspection budget exceeded"));
            };
            self.bytes.set(bytes);
            self.calls.set(calls);
            self.inner.read_exact_at(address, output)
        }
    }

    fn read_at(
        reader: &dyn MemoryReader,
        base: usize,
        size: usize,
        offset: usize,
        output: &mut [u8],
    ) -> io::Result<()> {
        if output.is_empty() {
            return Ok(());
        }
        let end = offset
            .checked_add(output.len())
            .filter(|&end| end <= size)
            .ok_or_else(|| invalid("mapped PE range outside image"))?;
        base.checked_add(end)
            .ok_or_else(|| invalid("mapped PE address overflow"))?;
        reader.read_exact_at(
            base.checked_add(offset)
                .ok_or_else(|| invalid("mapped PE address overflow"))?,
            output,
        )
    }

    fn read_rva(
        reader: &dyn MemoryReader,
        image: &MappedImage,
        rva: u32,
        out: &mut [u8],
    ) -> io::Result<()> {
        reader.read_exact_at(image.checked_address(rva, out.len())?, out)
    }

    fn checked_directory(image: &MappedImage, dir: Directory) -> io::Result<Option<Directory>> {
        match (dir.rva, dir.size) {
            (0, 0) => Ok(None),
            (0, _) | (_, 0) => Err(invalid("incomplete PE directory")),
            _ => {
                image.checked_address(dir.rva, dir.size as usize)?;
                Ok(Some(dir))
            }
        }
    }

    pub(super) fn parse_image(
        reader: &dyn MemoryReader,
        base: usize,
        mapped_size: u32,
    ) -> io::Result<ParsedImage> {
        let size = mapped_size as usize;
        let mut dos = [0; 64];
        read_at(reader, base, size, 0, &mut dos)?;
        if &dos[..2] != b"MZ" {
            return Err(invalid("invalid DOS signature"));
        }
        let nt = u32_at(&dos, 0x3c) as usize;
        if !(64..=1024 * 1024).contains(&nt) {
            return Err(invalid("invalid PE header offset"));
        }
        let mut coff = [0; 24];
        read_at(reader, base, size, nt, &mut coff)?;
        if &coff[..4] != b"PE\0\0" {
            return Err(invalid("invalid NT signature"));
        }
        let machine = u16_at(&coff, 4);
        let count = u16_at(&coff, 6) as usize;
        let optional_len = u16_at(&coff, 20) as usize;
        if count == 0 || count > MAX_SECTIONS || !(96..=4096).contains(&optional_len) {
            return Err(invalid("invalid PE header lengths"));
        }
        let mut optional = vec![0; optional_len];
        read_at(reader, base, size, nt + 24, &mut optional)?;
        let (width, directory_start) = match (machine, u16_at(&optional, 0)) {
            (0x014c, 0x10b) => (4, 96),
            (0x8664 | 0xaa64, 0x20b) => (8, 112),
            _ => return Err(invalid("unsupported PE machine or magic")),
        };
        if optional.len() < directory_start {
            return Err(invalid("truncated optional PE header"));
        }
        let image_size = u32_at(&optional, 56);
        let headers_size = u32_at(&optional, 60) as usize;
        let sections_start = nt + 24 + optional_len;
        if image_size != mapped_size
            || headers_size > size
            || sections_start + count * 40 > headers_size
        {
            return Err(invalid("inconsistent mapped PE size"));
        }
        let dir_count = u32_at(&optional, directory_start - 4) as usize;
        if dir_count > (optional.len() - directory_start) / 8 {
            return Err(invalid("truncated PE data directories"));
        }
        let directory = |idx: usize| {
            if idx >= dir_count {
                Directory::default()
            } else {
                let offset = directory_start + idx * 8;
                Directory {
                    rva: u32_at(&optional, offset),
                    size: u32_at(&optional, offset + 4),
                }
            }
        };
        let mut sections_raw = vec![0; count * 40];
        read_at(reader, base, size, sections_start, &mut sections_raw)?;
        let mut sections = Vec::new();
        for section in sections_raw.chunks_exact(40) {
            let rva = u32_at(section, 12);
            let size = u32_at(section, 8).max(u32_at(section, 16));
            if size == 0 {
                continue;
            }
            if (rva as usize) < headers_size
                || rva.checked_add(size).is_none_or(|end| end > image_size)
            {
                return Err(invalid("invalid mapped PE section range"));
            }
            sections.push(PeSection {
                rva,
                size,
                characteristics: u32_at(section, 36),
            });
        }
        sections.sort_unstable_by_key(|s| s.rva);
        if sections.windows(2).any(|s| s[0].rva + s[0].size > s[1].rva) {
            return Err(invalid("overlapping mapped PE sections"));
        }
        let mut image = MappedImage {
            base,
            identity: ImageIdentity {
                machine,
                timestamp: u32_at(&coff, 8),
                image_size,
                codeview: None,
            },
            sections,
        };
        image.identity.codeview = read_codeview(reader, &image, directory(6))?;
        Ok(ParsedImage {
            image,
            is_dll: u16_at(&coff, 22) & 0x2000 != 0,
            width,
            exports: directory(0),
            imports: directory(1),
            delay_imports: directory(13),
        })
    }

    fn read_codeview(
        reader: &dyn MemoryReader,
        image: &MappedImage,
        dir: Directory,
    ) -> io::Result<Option<CodeViewIdentity>> {
        let Some(dir) = checked_directory(image, dir)? else {
            return Ok(None);
        };
        let size = dir.size as usize;
        if size % 28 != 0 || size / 28 > MAX_DEBUG_ENTRIES {
            return Err(invalid("invalid PE debug directory length"));
        }
        let mut entries = vec![0; size];
        read_rva(reader, image, dir.rva, &mut entries)?;
        let mut result = None;
        for entry in entries.chunks_exact(28) {
            if u32_at(entry, 12) != 2 {
                continue;
            }
            let length = u32_at(entry, 16);
            let rva = u32_at(entry, 20);
            // Debug information may exist only on disk. A raw file offset is
            // never a substitute for AddressOfRawData in a mapped image.
            if rva == 0 {
                continue;
            }
            if length < 4 {
                return Err(invalid("truncated CodeView record"));
            }
            image.checked_address(rva, length as usize)?;
            let mut signature = [0; 4];
            read_rva(reader, image, rva, &mut signature)?;
            if &signature != b"RSDS" {
                continue;
            }
            if length < 24 {
                return Err(invalid("truncated RSDS record"));
            }
            let mut record = [0; 24];
            read_rva(reader, image, rva, &mut record)?;
            let identity = CodeViewIdentity {
                guid: record[4..20].try_into().expect("fixed GUID"),
                age: u32_at(&record, 20),
            };
            if result
                .as_ref()
                .is_some_and(|existing| existing != &identity)
            {
                return Err(invalid("ambiguous RSDS identity"));
            }
            result = Some(identity);
        }
        Ok(result)
    }

    fn read_string(reader: &dyn MemoryReader, image: &MappedImage, rva: u32) -> io::Result<String> {
        let section = image
            .section_for_range(rva, 1)
            .ok_or_else(|| invalid("PE name outside mapped section"))?;
        let limit = MAX_STRING.min((section.rva + section.size - rva) as usize);
        let mut bytes = Vec::new();
        // Small bounded chunks avoid crossing the section boundary while
        // preventing a remote read per character.
        while bytes.len() < limit {
            let mut chunk = [0; 32];
            let length = chunk.len().min(limit - bytes.len());
            read_rva(
                reader,
                image,
                rva + bytes.len() as u32,
                &mut chunk[..length],
            )?;
            if let Some(end) = chunk[..length].iter().position(|&b| b == 0) {
                bytes.extend_from_slice(&chunk[..end]);
                return String::from_utf8(bytes).map_err(|_| invalid("non-UTF8 PE name"));
            }
            bytes.extend_from_slice(&chunk[..length]);
        }
        Err(invalid("unterminated or oversized PE name"))
    }

    pub(super) fn read_exports(
        reader: &dyn MemoryReader,
        parsed: &ParsedImage,
    ) -> io::Result<Vec<String>> {
        let image = &parsed.image;
        let Some(dir) = checked_directory(image, parsed.exports)? else {
            return Ok(Vec::new());
        };
        if dir.size < 40 {
            return Err(invalid("truncated PE export directory"));
        }
        let mut header = [0; 40];
        read_rva(reader, image, dir.rva, &mut header)?;
        let functions = u32_at(&header, 20) as usize;
        let names = u32_at(&header, 24) as usize;
        if names > MAX_NAMES || functions > MAX_NAMES {
            return Err(invalid("PE export count exceeds budget"));
        }
        if names == 0 {
            return Ok(Vec::new());
        }
        if functions == 0 {
            return Err(invalid("named PE exports without functions"));
        }
        let mut name_rvas = vec![0; names * 4];
        let mut ordinals = vec![0; names * 2];
        let mut function_rvas = vec![0; functions * 4];
        for (rva, table) in [
            (u32_at(&header, 32), &mut name_rvas),
            (u32_at(&header, 36), &mut ordinals),
            (u32_at(&header, 28), &mut function_rvas),
        ] {
            if rva == 0 {
                return Err(invalid("missing PE export table"));
            }
            read_rva(reader, image, rva, table)?;
        }
        let forward_end = dir
            .rva
            .checked_add(dir.size)
            .ok_or_else(|| invalid("export range overflow"))?;
        let mut exports = Vec::new();
        for i in 0..names {
            let index = u16_at(&ordinals, i * 2) as usize;
            if index >= functions {
                return Err(invalid("invalid PE export ordinal"));
            }
            let target = u32_at(&function_rvas, index * 4);
            if target == 0 || (dir.rva..forward_end).contains(&target) {
                // A forwarder is not evidence that the implementation is here.
                continue;
            }
            let section = image
                .section_for_range(target, 1)
                .ok_or_else(|| invalid("export target outside section"))?;
            let name = read_string(reader, image, u32_at(&name_rvas, i * 4))?;
            // The classifier only needs allocator signatures. Code exports must
            // point to executable sections; known data symbols must be writable.
            let is_data = matches!(name.as_str(), "_mi_stats_main" | "mi_arena_count");
            let required = if is_data { 0x8000_0000 } else { 0x2000_0000 };
            if section.characteristics & required != 0
                && matches!(
                    name.as_str(),
                    "mi_malloc"
                        | "mi_version"
                        | "_mi_stats_main"
                        | "mi_arena_count"
                        | "je_malloc"
                        | "je_mallctl"
                        | "scalable_malloc"
                        | "rpmalloc_initialize"
                        | "rpmalloc"
                        | "tc_malloc"
                )
            {
                exports.push(name);
            }
        }
        Ok(exports)
    }

    #[derive(Debug, Default, PartialEq, Eq)]
    pub(super) struct Imports {
        pub crt: bool,
        pub heap: bool,
        pub virtual_alloc: bool,
    }

    impl Imports {
        fn observe(&mut self, dll: &str, name: &str) {
            let dll = dll.to_ascii_lowercase();
            let versioned_msvcr = dll
                .strip_prefix("msvcr")
                .and_then(|s| s.strip_suffix(".dll"))
                .map(|s| s.strip_suffix('d').unwrap_or(s))
                .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()));
            let api_set = |prefix| {
                dll.strip_prefix(prefix)
                    .and_then(|s| s.strip_suffix(".dll"))
                    .and_then(|s| s.strip_prefix('l'))
                    .is_some_and(|s| {
                        let pieces: Vec<_> = s.split('-').collect();
                        pieces.len() == 3
                            && pieces.iter().all(|part| {
                                !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())
                            })
                    })
            };
            let crt = matches!(
                dll.as_str(),
                "ucrtbase.dll" | "ucrtbased.dll" | "msvcrt.dll"
            ) || versioned_msvcr
                || api_set("api-ms-win-crt-heap-");
            let heap = matches!(dll.as_str(), "kernel32.dll" | "kernelbase.dll")
                || api_set("api-ms-win-core-heap-");
            let virtual_alloc = matches!(dll.as_str(), "kernel32.dll" | "kernelbase.dll")
                || api_set("api-ms-win-core-memory-");
            self.crt |= crt
                && matches!(
                    name,
                    "malloc" | "calloc" | "realloc" | "_aligned_malloc" | "_aligned_realloc"
                );
            self.heap |= heap && matches!(name, "HeapAlloc" | "HeapReAlloc");
            self.virtual_alloc |= virtual_alloc && matches!(name, "VirtualAlloc" | "VirtualAlloc2");
        }
    }

    pub(super) fn read_imports(
        reader: &dyn MemoryReader,
        parsed: &ParsedImage,
    ) -> io::Result<Imports> {
        let mut result = Imports::default();
        let mut entries = 0usize;
        for (directory, delayed) in [(parsed.imports, false), (parsed.delay_imports, true)] {
            let Some(dir) = checked_directory(&parsed.image, directory)? else {
                continue;
            };
            let descriptor_size = if delayed { 32 } else { 20 };
            let mut terminated = false;
            for offset in (0..dir.size as usize / descriptor_size).take(1024) {
                let mut descriptor = [0; 32];
                let descriptor = &mut descriptor[..descriptor_size];
                read_rva(
                    reader,
                    &parsed.image,
                    dir.rva + (offset * descriptor_size) as u32,
                    descriptor,
                )?;
                if descriptor.iter().all(|&b| b == 0) {
                    terminated = true;
                    break;
                }
                let (original, dll_rva, iat) = if delayed {
                    // Legacy VA-based delay descriptors are not valid RVA
                    // evidence in a relocated image. Reject unsupported forms.
                    if u32_at(descriptor, 0) != 1 {
                        return Err(invalid("unsupported delay import descriptor attributes"));
                    }
                    (
                        u32_at(descriptor, 16),
                        u32_at(descriptor, 4),
                        u32_at(descriptor, 12),
                    )
                } else {
                    (
                        u32_at(descriptor, 0),
                        u32_at(descriptor, 12),
                        u32_at(descriptor, 16),
                    )
                };
                read_import_table(
                    reader,
                    parsed,
                    original,
                    dll_rva,
                    iat,
                    &mut entries,
                    &mut result,
                )?;
            }
            if !terminated {
                return Err(invalid("unterminated or oversized PE import directory"));
            }
        }
        Ok(result)
    }

    fn read_import_table(
        reader: &dyn MemoryReader,
        parsed: &ParsedImage,
        original: u32,
        dll_rva: u32,
        iat: u32,
        entries: &mut usize,
        result: &mut Imports,
    ) -> io::Result<()> {
        let image = &parsed.image;
        if dll_rva == 0 || iat == 0 || original == 0 {
            // The mapped IAT may already contain resolved addresses.
            // Without the separate name table, evidence is unavailable.
            return Err(invalid("mapped PE import name table unavailable"));
        }
        let dll = read_string(reader, image, dll_rva)?;
        let mut rva = original;
        let mut iat_rva = iat;
        loop {
            *entries += 1;
            if *entries > MAX_IMPORTS {
                return Err(invalid("PE import count exceeds budget"));
            }
            if image.section_for_range(rva, parsed.width).is_none()
                || image.section_for_range(iat_rva, parsed.width).is_none()
            {
                return Err(invalid("PE import thunk outside mapped section"));
            }
            let mut thunk = [0; 8];
            read_rva(reader, image, rva, &mut thunk[..parsed.width])?;
            let value = u64::from_le_bytes(thunk);
            if value == 0 {
                return Ok(());
            }
            let ordinal = 1u64 << (parsed.width * 8 - 1);
            if value & ordinal == 0 {
                let name_rva = u32::try_from(value)
                    .ok()
                    .filter(|&v| image.section_for_range(v, 2).is_some())
                    .and_then(|v| v.checked_add(2))
                    .ok_or_else(|| invalid("invalid PE import name RVA"))?;
                let name = read_string(reader, image, name_rva)?;
                result.observe(&dll, &name);
            } else if value & !(ordinal | 0xffff) != 0 {
                return Err(invalid("invalid PE ordinal import"));
            }
            rva = rva
                .checked_add(parsed.width as u32)
                .ok_or_else(|| invalid("PE import thunk overflow"))?;
            iat_rva = iat_rva
                .checked_add(parsed.width as u32)
                .ok_or_else(|| invalid("PE IAT overflow"))?;
        }
    }
}

#[cfg(windows)]
mod native {
    use super::super::{
        classify_layer1, classify_verified_mimalloc,
        tier0::{
            has_embedded_mimalloc_signature, inspect_mimalloc_live, inspect_tier0,
            Tier0BuildProfile, Tier0Inspection, Tier0Status,
        },
        AllocatorInspector, AllocatorObservation, AllocatorReport, LiveInspection,
        LiveInspectionStatus, MemoryReader, ObservedModule, RminjectMode, RminjectState,
    };
    use super::pe::{parse_image, read_exports, read_imports, BudgetReader};
    use crate::win32::{
        handle::SafeHandle,
        memory::process_memory,
        modules::enumerate_modules,
        process::{open_process, ProcessAccess, ProcessOpen},
    };
    use std::{
        ffi::c_void,
        io,
        os::windows::io::{AsRawHandle, RawHandle},
    };

    // SAFETY: These signatures match the kernel32 Windows ABI.
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn ReadProcessMemory(
            process: RawHandle,
            address: *const c_void,
            buffer: *mut c_void,
            length: usize,
            read: *mut usize,
        ) -> i32;
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> RawHandle;
        fn WaitForSingleObject(handle: RawHandle, milliseconds: u32) -> u32;
    }

    // SAFETY: The Windows SDK exposes this object identity comparison via OneCore.
    #[link(name = "onecore")]
    unsafe extern "system" {
        fn CompareObjectHandles(first: RawHandle, second: RawHandle) -> i32;
    }

    impl MemoryReader for SafeHandle {
        fn read_exact_at(&self, address: usize, output: &mut [u8]) -> io::Result<()> {
            if output.is_empty() {
                return Ok(());
            }
            if address == 0 || address.checked_add(output.len()).is_none() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid target read range",
                ));
            }
            let mut read = 0usize;
            // SAFETY: The borrowed process handle stays live, the local buffer
            // is writable for exactly its length, and the remote address is
            // passed as an opaque value (never dereferenced locally).
            let ok = unsafe {
                ReadProcessMemory(
                    self.as_raw_handle(),
                    address as *const c_void,
                    output.as_mut_ptr().cast(),
                    output.len(),
                    &mut read,
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            if read != output.len() {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "partial target memory read",
                ));
            }
            Ok(())
        }
    }

    fn synchronization_handle(pid: u32, reader: &SafeHandle) -> io::Result<SafeHandle> {
        // SAFETY: SYNCHRONIZE is the sole requested right; this does not
        // permit process mutation.
        let raw = unsafe { OpenProcess(0x0010_0000, 0, pid) };
        // SAFETY: OpenProcess returns a uniquely owned CloseHandle-compatible
        // handle on success, or null, which from_raw_owned rejects.
        let owned = unsafe { SafeHandle::from_raw_owned(raw) };
        let handle = owned.ok_or_else(io::Error::last_os_error)?;
        // SAFETY: Both borrowed handles are live throughout the comparison.
        if unsafe { CompareObjectHandles(reader.as_raw_handle(), handle.as_raw_handle()) } == 0 {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "Target process identity changed",
            ));
        }
        Ok(handle)
    }

    fn still_live(handle: &SafeHandle) -> io::Result<bool> {
        // SAFETY: The retained handle has SYNCHRONIZE rights. Zero timeout
        // checks the actual process object's signaled state without blocking.
        match unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) } {
            0 => Ok(false),
            258 => Ok(true),
            u32::MAX => Err(io::Error::last_os_error()),
            _ => Err(io::Error::other("Unexpected process wait result")),
        }
    }

    /// Read-only inspector tied to the exact process opened at construction.
    /// No later call reopens a potentially recycled PID. Supply an empty profile
    /// list when no verified build-specific Tier0 evidence is available.
    pub struct LiveAllocatorInspector {
        pid: u32,
        handle: Result<(SafeHandle, SafeHandle), (LiveInspectionStatus, String)>,
        profiles: Vec<Tier0BuildProfile>,
    }

    fn failure(error: io::Error) -> (LiveInspectionStatus, String) {
        let status = match error.raw_os_error() {
            Some(5) => LiveInspectionStatus::AccessDenied,
            Some(299) => LiveInspectionStatus::Partial,
            Some(87) => LiveInspectionStatus::TargetUnavailable,
            _ if error.kind() == io::ErrorKind::NotFound => LiveInspectionStatus::TargetUnavailable,
            _ if error.kind() == io::ErrorKind::PermissionDenied => {
                LiveInspectionStatus::AccessDenied
            }
            _ => LiveInspectionStatus::Unavailable,
        };
        (status, error.to_string())
    }

    fn clean_observation(obs: &AllocatorObservation) -> AllocatorObservation {
        let mut clean = obs.clone();
        clean.modules.clear();
        clean.has_crt_malloc = false;
        clean.has_heap_alloc = false;
        clean.has_virtual_alloc = false;
        if !clean.private_rw_reserved_mib.is_finite() || clean.private_rw_reserved_mib < 0.0 {
            clean.private_rw_reserved_mib = 0.0;
            clean.private_rw_large_reservations = 0;
        }
        if !clean.private_rw_huge_2mib_mib.is_finite() || clean.private_rw_huge_2mib_mib < 0.0 {
            clean.private_rw_huge_2mib_mib = 0.0;
        }
        // Working set will be refreshed from the retained native handle.
        clean.ws_mib = 0.0;
        clean.peak_ws_mib = 0.0;
        clean
    }

    fn unavailable_observation(obs: &AllocatorObservation) -> AllocatorObservation {
        let mut clean = clean_observation(obs);
        clean.private_rw_reserved_mib = 0.0;
        clean.private_rw_huge_2mib_mib = 0.0;
        clean.private_rw_large_reservations = 0;
        clean.has_lock_memory_privilege = false;
        // Preserve the host RAM observations and any conservative protection
        // guardrail. Neither requires claiming observations of the old target.
        clean
    }

    fn is_system_module_path(path: &std::path::Path) -> bool {
        let lower = path.to_string_lossy().to_ascii_lowercase();
        lower.contains("\\windows\\system32\\")
            || lower.contains("\\windows\\syswow64\\")
            || lower.contains("\\windows\\winsxs\\")
            || lower.contains("\\driverstore\\")
    }

    fn has_mimalloc_export(exports: &[String]) -> bool {
        exports.iter().any(|e| {
            e.eq_ignore_ascii_case("mi_malloc")
                || e.eq_ignore_ascii_case("mi_version")
                || e.eq_ignore_ascii_case("_mi_stats_main")
                || e.eq_ignore_ascii_case("mi_arena_count")
        })
    }

    fn report(
        obs: &AllocatorObservation,
        status: LiveInspectionStatus,
        reason: Option<String>,
        tier0: Option<Tier0Inspection>,
        verified: Option<(&str, &'static str)>,
    ) -> AllocatorReport {
        let mut result = verified.map_or_else(
            || classify_layer1(obs),
            |(name, method)| classify_verified_mimalloc(obs, name, method),
        );
        if status != LiveInspectionStatus::Complete {
            let eligible = &mut result.rminject_eligibility;
            if eligible.state == RminjectState::Eligible {
                eligible.state = RminjectState::CustomAllocator;
            }
            eligible.can_relaunch = false;
            eligible.recommended_mode = RminjectMode::Standard;
            eligible.recommended_huge_gib = 0;
            if eligible.state != RminjectState::BlockedGuardrail {
                eligible.reason =
                    "Skipped: live allocator evidence incomplete or unavailable.".into();
            }
        }
        result.live = Some(LiveInspection {
            status,
            reason,
            tier0,
        });
        result
    }

    impl LiveAllocatorInspector {
        pub fn new(pid: u32, profiles: Vec<Tier0BuildProfile>) -> Self {
            let handle = match open_process(pid, ProcessAccess::ReadMemory) {
                Ok(ProcessOpen::Opened(handle)) => synchronization_handle(pid, &handle)
                    .map(|sync| (handle, sync))
                    .map_err(failure),
                Ok(ProcessOpen::AccessDenied) => Err((
                    LiveInspectionStatus::AccessDenied,
                    "Read-only process access denied".into(),
                )),
                Ok(ProcessOpen::NotFound) => Err((
                    LiveInspectionStatus::TargetUnavailable,
                    "Target process unavailable".into(),
                )),
                Err(error) => Err(failure(error)),
            };
            Self {
                pid,
                handle,
                profiles,
            }
        }

        fn inspect_live(&self, obs: &AllocatorObservation) -> AllocatorReport {
            let mut clean = clean_observation(obs);
            let (handle, sync) = match &self.handle {
                Ok(handles) => handles,
                Err((status, reason)) => {
                    return report(
                        &unavailable_observation(obs),
                        *status,
                        Some(reason.clone()),
                        None,
                        None,
                    )
                }
            };
            let check_live = || match still_live(sync) {
                Ok(true) => Ok(()),
                Ok(false) => Err((
                    LiveInspectionStatus::TargetUnavailable,
                    "Retained target has exited".into(),
                )),
                Err(error) => Err(failure(error)),
            };
            if let Err((status, reason)) = check_live() {
                return report(
                    &unavailable_observation(obs),
                    status,
                    Some(reason),
                    None,
                    None,
                );
            }
            let modules = match enumerate_modules(self.pid) {
                Ok(modules) => modules,
                Err(error) => {
                    let (status, reason) = check_live().err().unwrap_or_else(|| failure(error));
                    return report(
                        &unavailable_observation(obs),
                        status,
                        Some(reason),
                        None,
                        None,
                    );
                }
            };
            if let Err((status, reason)) = check_live() {
                return report(
                    &unavailable_observation(obs),
                    status,
                    Some(reason),
                    None,
                    None,
                );
            }
            let reader = BudgetReader::new(handle);
            let mut reasons = Vec::new();
            let mut denied = false;
            let mut partial = false;
            match process_memory(handle) {
                Ok(memory) => {
                    clean.ws_mib = memory.working_set_bytes as f64 / (1024.0 * 1024.0);
                    clean.peak_ws_mib = memory.peak_working_set_bytes as f64 / (1024.0 * 1024.0);
                }
                Err(error) => {
                    denied |= error.kind() == io::ErrorKind::PermissionDenied;
                    partial |= error.raw_os_error() == Some(299);
                    reasons.push(format!("Target working set: {error}"));
                }
            }
            let mut usable = 0;
            let mut main_count = 0;
            let mut tier0: Option<Tier0Inspection> = None;
            let mut verified: Option<(String, &'static str)> = None;
            let tier0_candidates = modules
                .iter()
                .filter(|module| {
                    module
                        .name
                        .to_string_lossy()
                        .eq_ignore_ascii_case("tier0.dll")
                })
                .count();
            if modules.len() > 1024 {
                reasons.push("Module count exceeds live inspection budget".into());
            }
            for module in modules.iter().take(1024) {
                let name = module.name.to_string_lossy().into_owned();
                let lower_name = name.to_ascii_lowercase();
                let is_tier0 = lower_name == "tier0.dll";
                // The native snapshot basename is a candidate selector only;
                // truncated paths are never used as build identity.
                let parsed = match parse_image(&reader, module.base_address, module.size_bytes) {
                    Ok(parsed) => parsed,
                    Err(error) => {
                        denied |= error.kind() == io::ErrorKind::PermissionDenied;
                        partial |= error.raw_os_error() == Some(299)
                            || error.kind() == io::ErrorKind::UnexpectedEof;
                        if is_tier0 {
                            tier0 = Some(Tier0Inspection {
                                status: if error.kind() == io::ErrorKind::PermissionDenied {
                                    Tier0Status::AccessDenied
                                } else {
                                    Tier0Status::Unavailable
                                },
                                verified_build: false,
                                metrics: None,
                                reason: error.to_string(),
                            });
                        }
                        reasons.push(format!("{name}: {error}"));
                        continue;
                    }
                };
                usable += 1;
                if !parsed.is_dll {
                    main_count += 1;
                    match read_imports(&reader, &parsed) {
                        Ok(imports) => {
                            clean.has_crt_malloc |= imports.crt;
                            clean.has_heap_alloc |= imports.heap;
                            clean.has_virtual_alloc |= imports.virtual_alloc;
                        }
                        Err(error) => {
                            denied |= error.kind() == io::ErrorKind::PermissionDenied;
                            partial |= error.raw_os_error() == Some(299)
                                || error.kind() == io::ErrorKind::UnexpectedEof;
                            reasons.push(format!("{name} imports: {error}"));
                        }
                    }
                }
                let mut module_has_mi_export = false;
                match read_exports(&reader, &parsed) {
                    Ok(exports) => {
                        module_has_mi_export = has_mimalloc_export(&exports);
                        clean.modules.push(ObservedModule {
                            name: name.clone(),
                            exports,
                        });
                    }
                    Err(error) => {
                        denied |= error.kind() == io::ErrorKind::PermissionDenied;
                        partial |= error.raw_os_error() == Some(299)
                            || error.kind() == io::ErrorKind::UnexpectedEof;
                        reasons.push(format!("{name} exports: {error}"));
                    }
                }

                let is_named_mimalloc = lower_name.ends_with(".dll")
                    && (lower_name.starts_with("mimalloc") || lower_name.starts_with("miheap"));

                if is_tier0 {
                    let mut inspected = if !self.profiles.is_empty() {
                        Some(inspect_tier0(&reader, &parsed.image, &self.profiles))
                    } else {
                        None
                    };
                    if let Some(ref exact) = inspected {
                        if exact.verified_build {
                            verified =
                                Some((name.clone(), "Verified Tier0 mimalloc v2 build signature"));
                            if exact.metrics.is_none() {
                                reasons.push("Tier0 metrics unavailable".into());
                            }
                        }
                    }
                    if verified.is_none()
                        && (module_has_mi_export
                            || has_embedded_mimalloc_signature(&reader, &parsed.image))
                    {
                        verified = Some((name.clone(), "Verified embedded mimalloc v2 signature"));
                        if let Some(live_insp) = inspect_mimalloc_live(&reader, &parsed.image) {
                            inspected = Some(live_insp);
                        } else {
                            inspected = Some(Tier0Inspection {
                                status: Tier0Status::Unavailable,
                                verified_build: true,
                                metrics: None,
                                reason: "Mimalloc v2 signature detected; live arena table not yet initialized".into(),
                            });
                        }
                    }
                    if let Some(insp) = inspected {
                        tier0 = Some(insp);
                    } else {
                        reasons.push("Tier0 build not verified".into());
                        tier0 = Some(inspect_tier0(&reader, &parsed.image, &self.profiles));
                    }
                } else if tier0.as_ref().and_then(|t| t.metrics.as_ref()).is_none() {
                    let has_dedicated_mi_module = tier0_candidates == 1
                        || modules.iter().any(|m| {
                            let n = m.name.to_string_lossy().to_ascii_lowercase();
                            n.ends_with(".dll")
                                && (n.starts_with("mimalloc") || n.starts_with("miheap"))
                        });
                    let detected_method = if is_named_mimalloc {
                        Some("Known mimalloc DLL")
                    } else if module_has_mi_export {
                        Some("Mimalloc PE export signature")
                    } else if !has_dedicated_mi_module
                        && (!parsed.is_dll || !is_system_module_path(&module.path))
                        && has_embedded_mimalloc_signature(&reader, &parsed.image)
                    {
                        Some("Embedded mimalloc v2 signature")
                    } else {
                        None
                    };
                    if let Some(method) = detected_method {
                        if verified.is_none() {
                            verified = Some((name.clone(), method));
                        }
                        if let Some(live_insp) = inspect_mimalloc_live(&reader, &parsed.image) {
                            tier0 = Some(live_insp);
                        }
                    }
                }
            }
            if tier0_candidates > 1 {
                reasons.push("Multiple Tier0 module candidates".into());
                verified = None;
                tier0 = Some(Tier0Inspection {
                    status: Tier0Status::Unavailable,
                    verified_build: false,
                    metrics: None,
                    reason: "Multiple Tier0 module candidates".into(),
                });
            }
            if main_count != 1 {
                clean.has_crt_malloc = false;
                clean.has_heap_alloc = false;
                clean.has_virtual_alloc = false;
                reasons.push("Unique main executable not established".into());
            }
            // Validate the loader snapshot again: modules can be unloaded or
            // replaced while reading. Discard all PE evidence on a mismatch.
            if let Err((status, reason)) = check_live() {
                return report(
                    &unavailable_observation(obs),
                    status,
                    Some(reason),
                    None,
                    None,
                );
            }
            match enumerate_modules(self.pid) {
                Ok(after) if after == modules => {}
                _ => {
                    if let Err((status, reason)) = check_live() {
                        return report(
                            &unavailable_observation(obs),
                            status,
                            Some(reason),
                            None,
                            None,
                        );
                    }
                    return report(
                        &unavailable_observation(obs),
                        LiveInspectionStatus::Partial,
                        Some("Module snapshot changed during inspection".into()),
                        None,
                        None,
                    );
                }
            }
            if let Err((status, reason)) = check_live() {
                return report(
                    &unavailable_observation(obs),
                    status,
                    Some(reason),
                    None,
                    None,
                );
            }
            let status = if reasons.is_empty() {
                LiveInspectionStatus::Complete
            } else if usable > 0 || partial {
                LiveInspectionStatus::Partial
            } else if denied {
                LiveInspectionStatus::AccessDenied
            } else {
                LiveInspectionStatus::Unavailable
            };
            // Include bounded diagnostics, keeping large module lists out of JSON.
            let reason = (!reasons.is_empty()).then(|| {
                let total = reasons.len();
                let mut reason = reasons.into_iter().take(4).collect::<Vec<_>>().join("; ");
                if total > 4 {
                    reason.push_str(&format!("; {} additional failures", total - 4));
                }
                reason
            });
            report(
                &clean,
                status,
                reason,
                tier0,
                verified.as_ref().map(|(n, m)| (n.as_str(), *m)),
            )
        }
    }

    impl AllocatorInspector for LiveAllocatorInspector {
        fn inspect(&self, obs: &AllocatorObservation) -> anyhow::Result<AllocatorReport> {
            Ok(self.inspect_live(obs))
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn native_reads_own_memory_and_rejects_invalid_address() {
            let ProcessOpen::Opened(handle) =
                open_process(std::process::id(), ProcessAccess::ReadMemory).unwrap()
            else {
                panic!("cannot read own process");
            };
            let source = [0x12u8, 0x34, 0x56, 0x78];
            let mut dest = [0; 4];
            handle
                .read_exact_at(source.as_ptr() as usize, &mut dest)
                .unwrap();
            assert_eq!(source, dest);
            assert!(handle.read_exact_at(1, &mut dest).is_err());
            let sync = synchronization_handle(std::process::id(), &handle).unwrap();
            assert!(still_live(&sync).unwrap());
        }

        #[test]
        fn unavailable_target_discards_stale_caller_evidence() {
            let inspector = LiveAllocatorInspector::new(0, vec![]);
            let report = inspector
                .inspect(&AllocatorObservation {
                    modules: vec![ObservedModule {
                        name: "mimalloc.dll".into(),
                        exports: vec!["mi_malloc".into()],
                    }],
                    has_crt_malloc: true,
                    has_heap_alloc: true,
                    private_rw_reserved_mib: 256.0,
                    private_rw_large_reservations: 4,
                    ws_mib: 4096.0,
                    has_lock_memory_privilege: true,
                    total_ram_gib: 32.0,
                    avail_phys_pct: 50.0,
                    ..Default::default()
                })
                .unwrap();
            assert_ne!(report.kind, super::super::super::AllocatorKind::Mimalloc);
            assert_ne!(
                report.kind,
                super::super::super::AllocatorKind::DirectVirtualAlloc
            );
            assert!(!report.rminject_eligibility.can_relaunch);
            assert!(!report.rminject_eligibility.priv_present);
            assert_eq!(report.rminject_eligibility.avail_phys_pct, 50.0);
            assert_eq!(
                report.live.unwrap().status,
                LiveInspectionStatus::TargetUnavailable
            );
        }

        #[test]
        fn native_self_inspection_reads_real_mapped_images() {
            let inspector = LiveAllocatorInspector::new(std::process::id(), vec![]);
            let report = inspector.inspect(&AllocatorObservation::default()).unwrap();
            let live = report.live.unwrap();
            assert_eq!(
                live.status,
                LiveInspectionStatus::Complete,
                "{:?}",
                live.reason
            );
            assert!(live.tier0.is_none());
        }
    }
}

#[cfg(windows)]
pub use native::LiveAllocatorInspector;
#[cfg(test)]
mod tests {
    use super::super::MemoryReader;
    use super::pe::*;
    use std::io;

    const BASE: usize = 0x100000;
    const SIZE: usize = 0x4000;

    struct Fixture {
        bytes: Vec<u8>,
        fault: Option<(usize, i32)>,
    }

    impl MemoryReader for Fixture {
        fn read_exact_at(&self, address: usize, output: &mut [u8]) -> io::Result<()> {
            let start = address
                .checked_sub(BASE)
                .ok_or_else(|| invalid("bad fixture base"))?;
            let end = start
                .checked_add(output.len())
                .ok_or_else(|| invalid("bad fixture length"))?;
            if let Some((at, code)) = self.fault {
                if (start..end).contains(&at) {
                    return Err(io::Error::from_raw_os_error(code));
                }
            }
            output.copy_from_slice(
                self.bytes
                    .get(start..end)
                    .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "short fixture"))?,
            );
            Ok(())
        }
    }

    fn put16(bytes: &mut [u8], at: usize, value: u16) {
        bytes[at..at + 2].copy_from_slice(&value.to_le_bytes());
    }
    fn put32(bytes: &mut [u8], at: usize, value: u32) {
        bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    fn put(bytes: &mut [u8], at: usize, value: &[u8]) {
        bytes[at..at + value.len()].copy_from_slice(value);
    }

    fn fixture(width: usize) -> Fixture {
        let mut bytes = vec![0; SIZE];
        put(&mut bytes, 0, b"MZ");
        put32(&mut bytes, 0x3c, 0x80);
        put(&mut bytes, 0x80, b"PE\0\0");
        put16(&mut bytes, 0x84, if width == 8 { 0x8664 } else { 0x14c });
        put16(&mut bytes, 0x86, 1);
        put32(&mut bytes, 0x88, 123);
        let optional_len = if width == 8 { 240 } else { 224 };
        put16(&mut bytes, 0x94, optional_len);
        let optional = 0x98;
        put16(&mut bytes, optional, if width == 8 { 0x20b } else { 0x10b });
        put32(&mut bytes, optional + 56, SIZE as u32);
        put32(&mut bytes, optional + 60, 0x400);
        let directory = optional + if width == 8 { 112 } else { 96 };
        put32(&mut bytes, directory - 4, 16);
        put32(&mut bytes, directory, 0x1100);
        put32(&mut bytes, directory + 4, 0x200);
        put32(&mut bytes, directory + 8, 0x1500);
        put32(&mut bytes, directory + 12, 60);
        put32(&mut bytes, directory + 48, 0x1800);
        put32(&mut bytes, directory + 52, 28);
        let section = optional + optional_len as usize;
        put32(&mut bytes, section + 8, 0x3000);
        put32(&mut bytes, section + 12, 0x1000);
        put32(&mut bytes, section + 36, 0xe000_0000);

        // mi_malloc is real; mi_version is a forwarder; ordinal 2 is a hole.
        put32(&mut bytes, 0x1100 + 20, 3);
        put32(&mut bytes, 0x1100 + 24, 3);
        put32(&mut bytes, 0x1100 + 28, 0x1140);
        put32(&mut bytes, 0x1100 + 32, 0x1150);
        put32(&mut bytes, 0x1100 + 36, 0x1160);
        put32(&mut bytes, 0x1140, 0x2000);
        put32(&mut bytes, 0x1144, 0x1170);
        put(&mut bytes, 0x1170, b"other.mi_version\0");
        for (i, name) in [b"mi_malloc\0".as_slice(), b"mi_version\0", b"je_malloc\0"]
            .into_iter()
            .enumerate()
        {
            put32(&mut bytes, 0x1150 + i * 4, 0x1400 + (i * 32) as u32);
            put16(&mut bytes, 0x1160 + i * 2, i as u16);
            put(&mut bytes, 0x1400 + i * 32, name);
        }
        // CRT malloc is a real import; HeapAlloc from an unrelated DLL isn't.
        put32(&mut bytes, 0x1500, 0x1600);
        put32(&mut bytes, 0x150c, 0x1700);
        put32(&mut bytes, 0x1510, 0x1650);
        put32(&mut bytes, 0x1514, 0x1680);
        put32(&mut bytes, 0x1520, 0x1720);
        put32(&mut bytes, 0x1524, 0x16c0);
        put(&mut bytes, 0x1700, b"ucrtbase.dll\0");
        put(&mut bytes, 0x1720, b"unrelated.dll\0");
        put32(&mut bytes, 0x1600, 0x1740);
        put32(&mut bytes, 0x1680, 0x1760);
        put(&mut bytes, 0x1742, b"malloc\0");
        put(&mut bytes, 0x1762, b"HeapAlloc\0");
        // Mapped debug information uses RVA, not PointerToRawData.
        put32(&mut bytes, 0x180c, 2);
        put32(&mut bytes, 0x1810, 24);
        put32(&mut bytes, 0x1814, 0x1840);
        put32(&mut bytes, 0x1818, 0xdeadbeef);
        put(&mut bytes, 0x1840, b"RSDS");
        put(&mut bytes, 0x1844, &[42; 16]);
        put32(&mut bytes, 0x1854, 7);
        Fixture { bytes, fault: None }
    }

    #[test]
    fn mapped_pe32_and_pe32_plus_exports_imports_and_identity() {
        for width in [4, 8] {
            let reader = fixture(width);
            let budget = BudgetReader::new(&reader);
            let parsed = parse_image(&budget, BASE, SIZE as u32).unwrap();
            assert!(!parsed.is_dll);
            assert_eq!(parsed.image.identity.timestamp, 123);
            let codeview = parsed.image.identity.codeview.as_ref().unwrap();
            assert_eq!(codeview.guid, [42; 16]);
            assert_eq!(codeview.age, 7);
            assert_eq!(read_exports(&budget, &parsed).unwrap(), ["mi_malloc"]);
            assert_eq!(
                read_imports(&budget, &parsed).unwrap(),
                Imports {
                    crt: true,
                    heap: false,
                    virtual_alloc: false
                }
            );
        }
    }

    #[test]
    fn import_provenance_requires_matching_library_and_unbound_name_table() {
        let mut reader = fixture(8);
        put(&mut reader.bytes, 0x1700, b"other.dll\0");
        put(&mut reader.bytes, 0x1720, b"kernel32.dll\0");
        put32(&mut reader.bytes, 0x1688, 0x1780);
        put(&mut reader.bytes, 0x1782, b"VirtualAlloc\0");
        let parsed = parse_image(&reader, BASE, SIZE as u32).unwrap();
        assert_eq!(
            read_imports(&reader, &parsed).unwrap(),
            Imports {
                crt: false,
                heap: true,
                virtual_alloc: true
            }
        );
        put32(&mut reader.bytes, 0x1500, 0);
        assert!(read_imports(&reader, &parsed).is_err());
    }

    #[test]
    fn delay_import_names_are_checked_and_legacy_descriptors_fail_closed() {
        let mut reader = fixture(8);
        let directory = 0x98 + 112;
        put32(&mut reader.bytes, directory + 13 * 8, 0x1900);
        put32(&mut reader.bytes, directory + 13 * 8 + 4, 64);
        put32(&mut reader.bytes, 0x1900, 1);
        put32(&mut reader.bytes, 0x1904, 0x1980);
        put32(&mut reader.bytes, 0x190c, 0x1a00);
        put32(&mut reader.bytes, 0x1910, 0x19c0);
        put(
            &mut reader.bytes,
            0x1980,
            b"api-ms-win-core-memory-l1-1-0.dll\0",
        );
        put32(&mut reader.bytes, 0x19c0, 0x1a40);
        put(&mut reader.bytes, 0x1a42, b"VirtualAlloc\0");
        let parsed = parse_image(&reader, BASE, SIZE as u32).unwrap();
        assert!(read_imports(&reader, &parsed).unwrap().virtual_alloc);
        put32(&mut reader.bytes, 0x1900, 0);
        assert!(read_imports(&reader, &parsed).is_err());
    }

    #[test]
    fn malformed_pe_and_bounded_exports_fail_closed() {
        let mut reader = fixture(8);
        put32(&mut reader.bytes, 0x3c, u32::MAX);
        assert!(parse_image(&reader, BASE, SIZE as u32).is_err());
        let mut reader = fixture(8);
        put32(&mut reader.bytes, 0x1100 + 24, u32::MAX);
        let parsed = parse_image(&reader, BASE, SIZE as u32).unwrap();
        assert!(read_exports(&reader, &parsed).is_err());
        let mut reader = fixture(8);
        put32(&mut reader.bytes, 0x1140, SIZE as u32);
        let parsed = parse_image(&reader, BASE, SIZE as u32).unwrap();
        assert!(read_exports(&reader, &parsed).is_err());
        let mut reader = fixture(4);
        put16(&mut reader.bytes, 0x1160, 3);
        let parsed = parse_image(&reader, BASE, SIZE as u32).unwrap();
        assert!(read_exports(&reader, &parsed).is_err());
    }

    #[test]
    fn exact_reader_propagates_denial_and_partial_copy() {
        for code in [5, 299] {
            let mut reader = fixture(8);
            reader.fault = Some((0x1150, code));
            let parsed = parse_image(&reader, BASE, SIZE as u32).unwrap();
            assert_eq!(
                read_exports(&reader, &parsed).unwrap_err().raw_os_error(),
                Some(code)
            );
            reader.fault = Some((0x1600, code));
            assert_eq!(
                read_imports(&reader, &parsed).unwrap_err().raw_os_error(),
                Some(code)
            );
        }
    }
}
